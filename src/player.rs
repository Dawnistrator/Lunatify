use std::sync::Arc;
use std::time::Duration;

use librespot_connect::{
    ConnectConfig, LoadRequest, LoadRequestOptions, PlayingTrack, Spirc,
};
use librespot_core::authentication::Credentials;
use librespot_core::config::DeviceType;
use librespot_core::{Session, SessionConfig};
use librespot_discovery::Discovery;
use librespot_metadata::audio::{AudioItem, UniqueFields};
use librespot_playback::audio_backend;
use librespot_playback::config::{
    AudioFormat, Bitrate, NormalisationMethod, NormalisationType, PlayerConfig,
};
use librespot_playback::mixer::{self, Mixer, MixerConfig};
use librespot_playback::player::{Player, PlayerEventChannel};
use librespot_protocol::authentication::AuthenticationType;
use thiserror::Error;
use tokio::task::JoinHandle;
use url::Url;

use crate::cache::CacheManager;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedSpotifyUri {
    Track(String),
    Context(String),
    UnsupportedPodcast,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveTrackInfo {
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
    pub cover_url: Option<String>,
    pub is_podcast: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedSpotifyTrack {
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: i32,
    pub cover_url: Option<String>,
}

#[derive(Debug, Error)]
pub enum PlayerEngineError {
    #[error("audio cache initialization failed: {0}")]
    Cache(String),
    #[error("no system audio output backend available")]
    AudioBackendUnavailable,
    #[error("audio mixer initialization failed: {0}")]
    Mixer(String),
    #[error("Spotify Connect error: {message}")]
    Connect {
        message: String,
        premium_required: bool,
    },
    #[error("playback command failed: {0}")]
    Command(String),
}

/// Convert normalized UI volume `[0.0, 1.0]` into `librespot`'s `u16` scale.
#[must_use]
pub fn volume_f32_to_u16(volume: f32) -> u16 {
    let clamped = if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        0.78
    };
    (clamped * f32::from(u16::MAX)).round().clamp(0.0, f32::from(u16::MAX)) as u16
}

/// Convert `librespot` `u16` volume back into normalized `[0.0, 1.0]`.
#[must_use]
pub fn volume_u16_to_f32(volume: u16) -> f32 {
    (f32::from(volume) / f32::from(u16::MAX)).clamp(0.0, 1.0)
}

/// Parse a `spotify:` URI or `open.spotify.com` URL into a playable music target or podcast guard.
#[must_use]
pub fn parse_spotify_uri(input: &str) -> Option<ParsedSpotifyUri> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(rest) = trimmed.strip_prefix("spotify:") {
        let mut parts = rest.split(':');
        let kind = parts.next()?;
        let id = parts.next()?;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        return match kind {
            "track" => Some(ParsedSpotifyUri::Track(format!("spotify:track:{id}"))),
            "album" | "playlist" | "artist" => {
                Some(ParsedSpotifyUri::Context(format!("spotify:{kind}:{id}")))
            }
            "episode" | "show" => Some(ParsedSpotifyUri::UnsupportedPodcast),
            _ => None,
        };
    }

    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        let parsed = Url::parse(trimmed).ok()?;
        if parsed.host_str() != Some("open.spotify.com") {
            return None;
        }
        let mut segments: Vec<&str> = parsed
            .path_segments()?
            .filter(|s| !s.is_empty())
            .collect();
        if segments.first().is_some_and(|s| s.starts_with("intl-")) {
            segments.remove(0);
        }
        if segments.len() < 2 {
            return None;
        }
        let kind = segments[0];
        let id = segments[1];
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        return match kind {
            "track" => Some(ParsedSpotifyUri::Track(format!("spotify:track:{id}"))),
            "album" | "playlist" | "artist" => {
                Some(ParsedSpotifyUri::Context(format!("spotify:{kind}:{id}")))
            }
            "episode" | "show" => Some(ParsedSpotifyUri::UnsupportedPodcast),
            _ => None,
        };
    }

    None
}

/// Extract displayable metadata from a `librespot` `AudioItem` while flagging podcast episodes.
#[must_use]
pub fn extract_track_metadata(item: &AudioItem) -> LiveTrackInfo {
    let (artist, album, is_podcast) = match &item.unique_fields {
        UniqueFields::Track { artists, album, .. } => {
            let artist_names = artists
                .0
                .iter()
                .map(|a| a.name.as_str())
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            (
                if artist_names.is_empty() {
                    "Unknown Artist".to_owned()
                } else {
                    artist_names
                },
                album.clone(),
                false,
            )
        }
        UniqueFields::Local {
            artists, album, ..
        } => (
            artists.clone().unwrap_or_else(|| "Local File".to_owned()),
            album.clone().unwrap_or_default(),
            false,
        ),
        UniqueFields::Episode { show_name, .. } => (show_name.clone(), "Podcast".to_owned(), true),
    };

    LiveTrackInfo {
        uri: item.uri.clone(),
        title: item.name.clone(),
        artist,
        album,
        duration_ms: item.duration_ms,
        cover_url: item.covers.first().map(|c| c.url.clone()),
        is_podcast,
    }
}

/// Return `existing` when non-empty, or generate a fresh `librespot` device UUID.
#[must_use]
pub fn ensure_device_id(existing: &str) -> String {
    let trimmed = existing.trim();
    if trimmed.is_empty() {
        SessionConfig::default().device_id
    } else {
        trimmed.to_owned()
    }
}

/// Start Spotify Connect Zeroconf mDNS discovery advertising `Lunatify (PC)` on LAN.
pub fn start_zeroconf_discovery(device_id: &str) -> Result<Discovery, PlayerEngineError> {
    let client_id = SessionConfig::default().client_id;
    Discovery::builder(ensure_device_id(device_id), client_id)
        .name("Lunatify (PC)")
        .device_type(DeviceType::Computer)
        .launch()
        .map_err(|err| PlayerEngineError::Connect {
            message: err.to_string(),
            premium_required: false,
        })
}

/// Active `librespot` audio playback + Spotify Connect device (`Lunatify (PC)`).
pub struct SpotifyPlayerEngine {
    session: Session,
    player: Arc<Player>,
    spirc: Spirc,
    mixer: Arc<dyn Mixer>,
    device_id: String,
    spirc_task: JoinHandle<()>,
}

impl SpotifyPlayerEngine {
    /// Connect to Spotify via `librespot` using verified playback or Zeroconf credentials.
    pub async fn start(
        credentials: Credentials,
        device_id: Option<String>,
        initial_volume: f32,
        cache: &CacheManager,
    ) -> Result<(Self, PlayerEventChannel), PlayerEngineError> {
        // Keep `SessionConfig::default().client_id` so librespot Login5 accepts playback credentials.
        let mut session_config = SessionConfig::default();
        if let Some(id) = device_id {
            session_config.device_id = ensure_device_id(&id);
        }
        let persisted_device_id = session_config.device_id.clone();

        let librespot_cache = cache
            .librespot_cache()
            .map_err(|e| PlayerEngineError::Cache(e.to_string()))?;

        let session = Session::new(session_config, Some(librespot_cache));

        let backend = audio_backend::find(None).ok_or(PlayerEngineError::AudioBackendUnavailable)?;
        let mixer_fn = mixer::find(None)
            .ok_or_else(|| PlayerEngineError::Mixer("no soft mixer available".to_owned()))?;
        let mixer = mixer_fn(MixerConfig::default())
            .map_err(|e| PlayerEngineError::Mixer(e.to_string()))?;
        let initial_vol_u16 = volume_f32_to_u16(initial_volume);
        mixer.set_volume(initial_vol_u16);

        let player_config = PlayerConfig {
            bitrate: Bitrate::Bitrate320,
            gapless: true,
            normalisation: true,
            normalisation_type: NormalisationType::Auto,
            normalisation_method: NormalisationMethod::Dynamic,
            position_update_interval: Some(Duration::from_millis(200)),
            ..Default::default()
        };

        let player = Player::new(
            player_config,
            session.clone(),
            mixer.get_soft_volume(),
            move || (backend)(None, AudioFormat::F32),
        );
        let events = player.get_player_event_channel();

        let connect_config = ConnectConfig {
            name: "Lunatify (PC)".to_owned(),
            device_type: DeviceType::Computer,
            initial_volume: initial_vol_u16,
            volume_steps: 64,
            ..Default::default()
        };

        let (spirc, spirc_fut) = Spirc::new(
            connect_config,
            session.clone(),
            credentials,
            player.clone(),
            mixer.clone(),
        )
        .await
        .map_err(|err| {
            let msg = err.to_string();
            let premium_required = msg.to_ascii_lowercase().contains("premium");
            PlayerEngineError::Connect {
                message: msg,
                premium_required,
            }
        })?;

        let spirc_task = tokio::spawn(spirc_fut);

        Ok((
            Self {
                session,
                player,
                spirc,
                mixer,
                device_id: persisted_device_id,
                spirc_task,
            },
            events,
        ))
    }

    #[must_use]
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// Return reusable Spotify stored credentials after authentication, if populated.
    #[must_use]
    pub fn reusable_credentials(&self) -> Option<Credentials> {
        let username = self.session.username();
        let auth_data = self.session.auth_data();
        if username.is_empty() || auth_data.is_empty() {
            return None;
        }
        Some(Credentials {
            username: Some(username),
            auth_type: AuthenticationType::AUTHENTICATION_STORED_SPOTIFY_CREDENTIALS,
            auth_data,
        })
    }

    pub fn play_uri(&self, parsed: &ParsedSpotifyUri) -> Result<(), PlayerEngineError> {
        let req = match parsed {
            ParsedSpotifyUri::Track(uri) => LoadRequest::from_tracks(
                vec![uri.clone()],
                LoadRequestOptions {
                    start_playing: true,
                    ..Default::default()
                },
            ),
            ParsedSpotifyUri::Context(uri) => LoadRequest::from_context_uri(
                uri.clone(),
                LoadRequestOptions {
                    start_playing: true,
                    ..Default::default()
                },
            ),
            ParsedSpotifyUri::UnsupportedPodcast => {
                return Err(PlayerEngineError::Command(
                    "podcasts are disabled in Lunatify".to_owned(),
                ));
            }
        };
        self.spirc
            .activate()
            .map_err(|e| PlayerEngineError::Command(e.to_string()))?;
        self.spirc
            .load(req)
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn load_tracks(&self, uris: Vec<String>, start_index: usize) -> Result<(), PlayerEngineError> {
        if uris.is_empty() {
            return Err(PlayerEngineError::Command("no tracks to load".to_owned()));
        }
        let idx = start_index.min(uris.len().saturating_sub(1)) as u32;
        self.spirc
            .activate()
            .map_err(|e| PlayerEngineError::Command(e.to_string()))?;
        self.spirc
            .load(LoadRequest::from_tracks(
                uris,
                LoadRequestOptions {
                    start_playing: true,
                    playing_track: Some(PlayingTrack::Index(idx)),
                    ..Default::default()
                },
            ))
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn play(&self) -> Result<(), PlayerEngineError> {
        self.spirc
            .play()
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn play_pause(&self) -> Result<(), PlayerEngineError> {
        self.spirc
            .play_pause()
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn pause(&self) -> Result<(), PlayerEngineError> {
        self.spirc
            .pause()
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn next(&self) -> Result<(), PlayerEngineError> {
        self.spirc
            .next()
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn prev(&self) -> Result<(), PlayerEngineError> {
        self.spirc
            .prev()
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn seek_ms(&self, position_ms: u32) -> Result<(), PlayerEngineError> {
        self.spirc
            .set_position_ms(position_ms)
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn set_volume(&self, volume: f32) -> Result<(), PlayerEngineError> {
        let v = volume_f32_to_u16(volume);
        self.mixer.set_volume(v);
        self.spirc
            .set_volume(v)
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn set_shuffle(&self, enabled: bool) -> Result<(), PlayerEngineError> {
        self.spirc
            .shuffle(enabled)
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn set_repeat_mode(&self, mode: i32) -> Result<(), PlayerEngineError> {
        match mode {
            1 => {
                self.spirc
                    .repeat(true)
                    .map_err(|e| PlayerEngineError::Command(e.to_string()))?;
                self.spirc
                    .repeat_track(false)
                    .map_err(|e| PlayerEngineError::Command(e.to_string()))
            }
            2 => {
                self.spirc
                    .repeat(false)
                    .map_err(|e| PlayerEngineError::Command(e.to_string()))?;
                self.spirc
                    .repeat_track(true)
                    .map_err(|e| PlayerEngineError::Command(e.to_string()))
            }
            _ => {
                self.spirc
                    .repeat(false)
                    .map_err(|e| PlayerEngineError::Command(e.to_string()))?;
                self.spirc
                    .repeat_track(false)
                    .map_err(|e| PlayerEngineError::Command(e.to_string()))
            }
        }
    }

    pub fn transfer_here(&self) -> Result<(), PlayerEngineError> {
        self.spirc
            .transfer(None)
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn shutdown(self) {
        let _ = self.spirc.shutdown();
        self.player.stop();
        self.session.shutdown();
        self.spirc_task.abort();
    }
}

/// Fetch cover art from the bounded LRU cache or HTTP, then decode (and optionally downscale) into RGBA8.
pub async fn fetch_and_decode_cover_resized(
    http: &reqwest::Client,
    cache: &CacheManager,
    url: &str,
    max_dim: Option<u32>,
) -> Option<(u32, u32, Vec<u8>)> {
    let cache_read = cache.clone();
    let url_read = url.to_owned();
    let cached = tokio::task::spawn_blocking(move || cache_read.read_cover(&url_read))
        .await
        .ok()
        .flatten();

    let raw_bytes = match cached {
        Some(bytes) => bytes,
        None => {
            let response = http.get(url).send().await.ok()?;
            if !response.status().is_success() {
                return None;
            }
            let downloaded = response.bytes().await.ok()?.to_vec();
            let cache_cl = cache.clone();
            let url_owned = url.to_owned();
            let bytes_cl = downloaded.clone();
            let _ = tokio::task::spawn_blocking(move || cache_cl.write_cover(&url_owned, &bytes_cl))
                .await;
            downloaded
        }
    };

    tokio::task::spawn_blocking(move || {
        let mut dyn_img = image::load_from_memory(&raw_bytes).ok()?;
        if let Some(limit) = max_dim {
            let w = dyn_img.width();
            let h = dyn_img.height();
            if w > limit || h > limit {
                dyn_img = dyn_img.resize(limit, limit, image::imageops::FilterType::Triangle);
            }
        }
        let rgba = dyn_img.into_rgba8();
        let (w, h) = rgba.dimensions();
        Some((w, h, rgba.into_raw()))
    })
    .await
    .ok()
    .flatten()
}

/// Fetch cover art from the bounded LRU cache or HTTP, then decode into full-resolution RGBA8.
pub async fn fetch_and_decode_cover(
    http: &reqwest::Client,
    cache: &CacheManager,
    url: &str,
) -> Option<(u32, u32, Vec<u8>)> {
    fetch_and_decode_cover_resized(http, cache, url, None).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use librespot_core::SpotifyUri;
    use librespot_metadata::artist::{ArtistRole, ArtistWithRole, ArtistsWithRole};
    use librespot_metadata::audio::item::CoverImage;
    use librespot_metadata::audio::AudioFiles;
    use librespot_metadata::image::ImageSize;

    #[test]
    fn volume_conversion_round_trip_and_clamping() {
        assert_eq!(volume_f32_to_u16(-0.5), 0);
        assert_eq!(volume_f32_to_u16(0.0), 0);
        assert_eq!(volume_f32_to_u16(1.0), u16::MAX);
        assert_eq!(volume_f32_to_u16(2.5), u16::MAX);
        assert!((volume_u16_to_f32(u16::MAX) - 1.0).abs() < 0.0001);
        assert!((volume_u16_to_f32(0) - 0.0).abs() < 0.0001);
        let mid = volume_f32_to_u16(0.5);
        assert!((volume_u16_to_f32(mid) - 0.5).abs() < 0.001);
    }

    #[test]
    fn parse_spotify_uri_handles_uris_urls_and_rejects_podcasts() {
        assert_eq!(
            parse_spotify_uri("spotify:track:4iV5W9uYEdYUVa79Axb7Rh"),
            Some(ParsedSpotifyUri::Track(
                "spotify:track:4iV5W9uYEdYUVa79Axb7Rh".to_owned()
            ))
        );
        assert_eq!(
            parse_spotify_uri("https://open.spotify.com/intl-id/track/4iV5W9uYEdYUVa79Axb7Rh?si=abc"),
            Some(ParsedSpotifyUri::Track(
                "spotify:track:4iV5W9uYEdYUVa79Axb7Rh".to_owned()
            ))
        );
        assert_eq!(
            parse_spotify_uri("https://open.spotify.com/album/2noRn2Aes5aoNVsU6iWThc"),
            Some(ParsedSpotifyUri::Context(
                "spotify:album:2noRn2Aes5aoNVsU6iWThc".to_owned()
            ))
        );
        assert_eq!(
            parse_spotify_uri("spotify:episode:512ojhOuo1ktJprKbVcKyQ"),
            Some(ParsedSpotifyUri::UnsupportedPodcast)
        );
        assert_eq!(
            parse_spotify_uri("https://open.spotify.com/show/4rOoJ6Egrf8K2IrywzwOMk"),
            Some(ParsedSpotifyUri::UnsupportedPodcast)
        );
        assert_eq!(parse_spotify_uri("Daft Punk Discovery"), None);
    }

    #[test]
    fn extract_track_metadata_reads_track_fields_and_flags_episodes() {
        let track_uri = SpotifyUri::from_uri("spotify:track:4iV5W9uYEdYUVa79Axb7Rh")
            .expect("valid track uri");
        let track_item = AudioItem {
            track_id: track_uri.clone(),
            uri: "spotify:track:4iV5W9uYEdYUVa79Axb7Rh".to_owned(),
            files: AudioFiles::default(),
            name: "Midnight Signal".to_owned(),
            covers: vec![CoverImage {
                url: "https://i.scdn.co/image/cover123".to_owned(),
                size: ImageSize::LARGE,
                width: 640,
                height: 640,
            }],
            language: vec![],
            duration_ms: 215_000,
            is_explicit: false,
            availability: Ok(()),
            alternatives: None,
            unique_fields: UniqueFields::Track {
                artists: ArtistsWithRole(vec![
                    ArtistWithRole {
                        id: SpotifyUri::from_uri("spotify:artist:1vCWHaC5f2uS3yhpwWbIA6")
                            .expect("artist uri"),
                        name: "Jon Hickman".to_owned(),
                        role: ArtistRole::ARTIST_ROLE_MAIN_ARTIST,
                    },
                    ArtistWithRole {
                        id: SpotifyUri::from_uri("spotify:artist:2CIMQHirSU0MQqyYHq0eOx")
                            .expect("artist uri"),
                        name: "Mirei".to_owned(),
                        role: ArtistRole::ARTIST_ROLE_FEATURED_ARTIST,
                    },
                ]),
                album: "Crimson Sessions".to_owned(),
                album_artists: vec!["Jon Hickman".to_owned()],
                popularity: 80,
                number: 1,
                disc_number: 1,
            },
        };

        let meta = extract_track_metadata(&track_item);
        assert!(!meta.is_podcast);
        assert_eq!(meta.title, "Midnight Signal");
        assert_eq!(meta.artist, "Jon Hickman, Mirei");
        assert_eq!(meta.album, "Crimson Sessions");
        assert_eq!(meta.duration_ms, 215_000);
        assert_eq!(
            meta.cover_url.as_deref(),
            Some("https://i.scdn.co/image/cover123")
        );

        let ep_item = AudioItem {
            track_id: SpotifyUri::from_uri("spotify:episode:512ojhOuo1ktJprKbVcKyQ")
                .expect("episode uri"),
            uri: "spotify:episode:512ojhOuo1ktJprKbVcKyQ".to_owned(),
            files: AudioFiles::default(),
            name: "Talk Show".to_owned(),
            covers: vec![],
            language: vec![],
            duration_ms: 600_000,
            is_explicit: false,
            availability: Ok(()),
            alternatives: None,
            unique_fields: UniqueFields::Episode {
                description: String::new(),
                publish_time: librespot_core::date::Date::now_utc(),
                show_name: "Daily Pod".to_owned(),
            },
        };

        let ep_meta = extract_track_metadata(&ep_item);
        assert!(ep_meta.is_podcast);
        assert_eq!(ep_meta.artist, "Daily Pod");
    }

    #[test]
    fn ensure_device_id_preserves_existing_and_generates_when_blank() {
        assert_eq!(ensure_device_id("  custom-device-123  "), "custom-device-123");
        let generated = ensure_device_id("   ");
        assert!(!generated.is_empty());
        assert_eq!(generated.len(), 36);
        assert_ne!(generated, ensure_device_id(""));
    }
}
