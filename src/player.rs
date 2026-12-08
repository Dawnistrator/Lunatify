use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait};
use librespot_connect::{
    ConnectConfig, LoadRequest, LoadRequestOptions, PlayingTrack, Spirc,
};
use librespot_core::authentication::Credentials;
use librespot_core::config::DeviceType;
use librespot_core::{Session, SessionConfig};
use librespot_discovery::Discovery;
use librespot_metadata::audio::{AudioItem, UniqueFields};
use librespot_playback::audio_backend::{Sink, SinkError, SinkResult};
use librespot_playback::config::{
    Bitrate, NormalisationMethod, NormalisationType, PlayerConfig,
};
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;
use librespot_playback::mixer::{self, Mixer, MixerConfig};
use librespot_playback::player::{Player, PlayerEventChannel};
use librespot_playback::{NUM_CHANNELS, SAMPLE_RATE};
use librespot_protocol::authentication::AuthenticationType;
use thiserror::Error;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use url::Url;

use crate::cache::CacheManager;

/// Low-latency Rodio WASAPI audio sink replacing librespot's stock `RodioSink`.
///
/// Key improvements over librespot's built-in `RodioSink`:
/// - `stop()` pauses immediately instead of blocking up to ~1s inside `sleep_until_end()`.
/// - `flush_flag` immediately clears stale buffered audio (~10ms) on explicit seek/skip/track clicks
///   while leaving natural gapless end-of-track transitions untouched.
/// - Lower backpressure depth (`MAX_QUEUED_CHUNKS = 10`, ~200ms) keeps volume/seek snappy.
const MAX_QUEUED_CHUNKS: usize = 10;

struct LowLatencyRodioSink {
    rodio_sink: Option<rodio::Sink>,
    _stream: Option<rodio::OutputStream>,
    flush_flag: Arc<AtomicBool>,
}

impl LowLatencyRodioSink {
    fn open(flush_flag: Arc<AtomicBool>) -> Self {
        match create_low_latency_rodio_stream() {
            Ok((sink, stream)) => Self {
                rodio_sink: Some(sink),
                _stream: Some(stream),
                flush_flag,
            },
            Err(err) => {
                tracing::error!(error = %err, "failed to initialize low-latency Rodio output stream");
                Self {
                    rodio_sink: None,
                    _stream: None,
                    flush_flag,
                }
            }
        }
    }

    fn ensure_connected(&mut self) -> SinkResult<&rodio::Sink> {
        if self.rodio_sink.is_none() {
            match create_low_latency_rodio_stream() {
                Ok((sink, stream)) => {
                    self.rodio_sink = Some(sink);
                    self._stream = Some(stream);
                }
                Err(err) => {
                    return Err(SinkError::ConnectionRefused(err));
                }
            }
        }
        self.rodio_sink
            .as_ref()
            .ok_or_else(|| SinkError::NotConnected("audio sink unavailable".to_owned()))
    }
}

fn create_low_latency_rodio_stream() -> Result<(rodio::Sink, rodio::OutputStream), String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no default audio output device available".to_owned())?;

    let default_config = device
        .default_output_config()
        .map_err(|e| format!("failed to query default output config: {e}"))?;
    let chosen_config = device
        .supported_output_configs()
        .ok()
        .and_then(|mut cfgs| {
            cfgs.find(|c| c.channels() == NUM_CHANNELS as cpal::ChannelCount)
                .and_then(|c| {
                    c.try_with_sample_rate(cpal::SampleRate(SAMPLE_RATE))
                        .or_else(|| c.try_with_sample_rate(default_config.sample_rate()))
                })
        })
        .unwrap_or(default_config);

    let mut stream = match rodio::OutputStreamBuilder::default()
        .with_device(device.clone())
        .with_config(&chosen_config.config())
        .with_sample_format(cpal::SampleFormat::F32)
        .open_stream()
    {
        Ok(exact) => exact,
        Err(err) => {
            tracing::debug!(error = %err, "exact 44.1kHz F32 stream unavailable; falling back to device default");
            rodio::OutputStreamBuilder::from_device(device)
                .map_err(|e| format!("failed to build fallback audio stream: {e}"))?
                .open_stream_or_fallback()
                .map_err(|e| format!("failed to open fallback audio stream: {e}"))?
        }
    };
    stream.log_on_drop(false);
    let sink = rodio::Sink::connect_new(stream.mixer());
    Ok((sink, stream))
}

impl Sink for LowLatencyRodioSink {
    fn start(&mut self) -> SinkResult<()> {
        let sink = self.ensure_connected()?;
        sink.play();
        Ok(())
    }

    fn stop(&mut self) -> SinkResult<()> {
        if let Some(sink) = self.rodio_sink.as_ref() {
            // Pause immediately without blocking in `sleep_until_end()`.
            sink.pause();
        }
        Ok(())
    }

    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        let samples = packet
            .samples()
            .map_err(|e| SinkError::OnWrite(e.to_string()))?;
        let samples_f32: &[f32] = &converter.f64_to_f32(samples);
        let source = rodio::buffer::SamplesBuffer::new(
            NUM_CHANNELS as cpal::ChannelCount,
            SAMPLE_RATE,
            samples_f32,
        );

        let flush_flag = self.flush_flag.clone();
        let flush_now = flush_flag.swap(false, Ordering::AcqRel);
        let sink = self.ensure_connected()?;
        if flush_now {
            sink.clear();
            sink.play();
        }
        sink.append(source);

        while sink.len() > MAX_QUEUED_CHUNKS && !flush_flag.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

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

/// Map UI bitrate in kbps (`96`, `160`, `320`) into `librespot`'s `Bitrate` enum.
#[must_use]
pub fn bitrate_from_kbps(kbps: i32) -> Bitrate {
    match kbps {
        96 => Bitrate::Bitrate96,
        160 => Bitrate::Bitrate160,
        _ => Bitrate::Bitrate320,
    }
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
    activated: AtomicBool,
    flush_flag: Arc<AtomicBool>,
}

impl SpotifyPlayerEngine {
    /// Connect to Spotify via `librespot` using verified playback or Zeroconf credentials.
    ///
    /// Returns the engine, live `PlayerEventChannel`, and a oneshot receiver that fires if the
    /// background `Spirc` task terminates unexpectedly (for example, on dealer WebSocket drops).
    pub async fn start(
        credentials: Credentials,
        device_id: Option<String>,
        initial_volume: f32,
        bitrate: Bitrate,
        cache: &CacheManager,
    ) -> Result<(Self, PlayerEventChannel, oneshot::Receiver<()>), PlayerEngineError> {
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

        if cpal::default_host().default_output_device().is_none() {
            return Err(PlayerEngineError::AudioBackendUnavailable);
        }
        let mixer_fn = mixer::find(None)
            .ok_or_else(|| PlayerEngineError::Mixer("no soft mixer available".to_owned()))?;
        let mixer = mixer_fn(MixerConfig::default())
            .map_err(|e| PlayerEngineError::Mixer(e.to_string()))?;
        let initial_vol_u16 = volume_f32_to_u16(initial_volume);
        mixer.set_volume(initial_vol_u16);

        let player_config = PlayerConfig {
            bitrate,
            gapless: true,
            normalisation: true,
            normalisation_type: NormalisationType::Auto,
            normalisation_method: NormalisationMethod::Dynamic,
            position_update_interval: Some(Duration::from_millis(200)),
            ..Default::default()
        };

        let flush_flag = Arc::new(AtomicBool::new(false));
        let sink_flush = flush_flag.clone();
        let player = Player::new(
            player_config,
            session.clone(),
            mixer.get_soft_volume(),
            move || Box::new(LowLatencyRodioSink::open(sink_flush.clone())),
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

        let (exit_tx, exit_rx) = oneshot::channel();
        let spirc_task = tokio::spawn(async move {
            spirc_fut.await;
            let _ = exit_tx.send(());
        });

        Ok((
            Self {
                session,
                player,
                spirc,
                mixer,
                device_id: persisted_device_id,
                spirc_task,
                activated: AtomicBool::new(false),
                flush_flag,
            },
            events,
            exit_rx,
        ))
    }

    /// Mark Spotify Connect as inactive (e.g. after `SessionDisconnected`) so the next load re-activates.
    pub fn mark_inactive(&self) {
        self.activated.store(false, Ordering::Release);
    }

    /// Mark Spotify Connect as active (e.g. when `SessionConnected` or remote playback arrives).
    pub fn mark_active(&self) {
        self.activated.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_session_invalid(&self) -> bool {
        self.session.is_invalid()
    }

    fn ensure_activated(&self) -> Result<(), PlayerEngineError> {
        if !self.activated.swap(true, Ordering::AcqRel)
            && let Err(err) = self.spirc.activate()
        {
            self.activated.store(false, Ordering::Release);
            return Err(PlayerEngineError::Command(err.to_string()));
        }
        Ok(())
    }

    /// Request an immediate audio buffer flush (~10ms) before the next decoded packet plays.
    pub fn flush_audio(&self) {
        self.flush_flag.store(true, Ordering::Release);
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
        self.ensure_activated()?;
        self.flush_audio();
        self.spirc
            .load(req)
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn load_tracks(&self, uris: Vec<String>, start_index: usize) -> Result<(), PlayerEngineError> {
        self.load_tracks_with_flush(uris, start_index, true)
    }

    pub fn load_tracks_with_flush(
        &self,
        uris: Vec<String>,
        start_index: usize,
        flush_audio: bool,
    ) -> Result<(), PlayerEngineError> {
        self.load_tracks_with_options(uris, start_index, 0, true, flush_audio)
    }

    pub fn load_tracks_with_options(
        &self,
        uris: Vec<String>,
        start_index: usize,
        seek_to_ms: u32,
        start_playing: bool,
        flush_audio: bool,
    ) -> Result<(), PlayerEngineError> {
        if uris.is_empty() {
            return Err(PlayerEngineError::Command("no tracks to load".to_owned()));
        }
        let idx = start_index.min(uris.len().saturating_sub(1)) as u32;
        self.ensure_activated()?;
        if flush_audio {
            self.flush_audio();
        }
        self.spirc
            .load(LoadRequest::from_tracks(
                uris,
                LoadRequestOptions {
                    start_playing,
                    seek_to: seek_to_ms,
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
        self.flush_audio();
        self.spirc
            .next()
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn prev(&self) -> Result<(), PlayerEngineError> {
        self.flush_audio();
        self.spirc
            .prev()
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    pub fn seek_ms(&self, position_ms: u32) -> Result<(), PlayerEngineError> {
        self.flush_audio();
        self.spirc
            .set_position_ms(position_ms)
            .map_err(|e| PlayerEngineError::Command(e.to_string()))
    }

    /// Apply volume locally to the soft DSP mixer with zero network latency.
    pub fn set_local_volume(&self, volume: f32) {
        let v = volume_f32_to_u16(volume);
        self.mixer.set_volume(v);
    }

    /// Synchronize debounced volume state to Spotify Connect (`Spirc`).
    pub fn sync_connect_volume(&self, volume: f32) -> Result<(), PlayerEngineError> {
        let v = volume_f32_to_u16(volume);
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

    #[test]
    fn bitrate_from_kbps_maps_supported_tiers() {
        assert_eq!(bitrate_from_kbps(96), Bitrate::Bitrate96);
        assert_eq!(bitrate_from_kbps(160), Bitrate::Bitrate160);
        assert_eq!(bitrate_from_kbps(320), Bitrate::Bitrate320);
        assert_eq!(bitrate_from_kbps(128), Bitrate::Bitrate320);
        assert_eq!(bitrate_from_kbps(-1), Bitrate::Bitrate320);
    }
}
