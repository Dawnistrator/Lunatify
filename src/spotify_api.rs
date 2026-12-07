use std::collections::{HashMap, HashSet};

use rspotify::clients::{BaseClient, OAuthClient};
use rspotify::http::HttpError;
use rspotify::model::{
    AlbumId, FullArtist, FullTrack, Image, LibraryId, PlaylistId, PlaylistItem, SavedAlbum,
    SearchResult, SearchType, SimplifiedAlbum, SimplifiedArtist, SimplifiedPlaylist,
    SimplifiedTrack, TimeRange, TrackId,
};
use rspotify::prelude::Id;
use rspotify::{AuthCodePkceSpotify, ClientError};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

pub const LIVE_FILTER_CHIPS: [&str; 6] =
    ["All", "Recent", "Top Tracks", "2020s", "Classics", "Liked"];

const SEARCH_LIMIT: u32 = 10;
const LIBRARY_CONTAINS_BATCH: usize = 40;
const CATALOG_THUMB_MIN_WIDTH: u32 = 300;
const HOME_MIN_TRACKS: usize = 5;
const HOME_MAX_TRACKS: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogTrack {
    pub uri: String,
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_uri: Option<String>,
    pub category: String,
    pub duration_secs: i32,
    pub cover_url: Option<String>,
    pub external_url: Option<String>,
    pub liked: bool,
    pub source_recent: bool,
    pub source_top: bool,
    pub release_year: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogAlbum {
    pub uri: String,
    pub id: String,
    pub name: String,
    pub artist: String,
    pub release_year: String,
    pub track_count: i32,
    pub cover_url: Option<String>,
    pub external_url: Option<String>,
    pub tracks: Vec<CatalogTrack>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogPlaylist {
    pub uri: String,
    pub id: String,
    pub name: String,
    pub owner: String,
    pub track_count: i32,
    pub cover_url: Option<String>,
    pub external_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogArtist {
    pub uri: String,
    pub id: String,
    pub name: String,
    pub subtitle: String,
    pub cover_url: Option<String>,
    pub external_url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogSnapshot {
    pub home_tracks: Vec<CatalogTrack>,
    pub saved_tracks: Vec<CatalogTrack>,
    pub saved_albums: Vec<CatalogAlbum>,
    pub playlists: Vec<CatalogPlaylist>,
    pub artists: Vec<CatalogArtist>,
    pub liked_uris: HashSet<String>,
    pub partial_warnings: Vec<String>,
}

#[derive(Debug, Error)]
pub enum SpotifyApiError {
    #[error("invalid Spotify identifier: {0}")]
    InvalidId(String),
    #[error("Spotify session expired or unauthorized")]
    Unauthorized,
    #[error("Spotify rate limit reached; retry shortly")]
    RateLimited,
    #[error("Spotify API access forbidden: {0}")]
    Forbidden(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("Spotify API error: {0}")]
    Api(String),
}

impl SpotifyApiError {
    #[must_use]
    pub fn user_message(&self) -> String {
        match self {
            Self::InvalidId(msg) => format!("Invalid Spotify ID: {msg}"),
            Self::Unauthorized => {
                "Spotify session expired. Open Settings and sign in again.".to_owned()
            }
            Self::RateLimited => {
                "Spotify API rate-limited requests. Wait a moment and retry.".to_owned()
            }
            Self::Forbidden(detail) => {
                if detail.is_empty() {
                    "Spotify returned 403 Forbidden for this endpoint.".to_owned()
                } else {
                    format!("Spotify access forbidden: {detail}")
                }
            }
            Self::Network(_) => {
                "Could not reach Spotify Web API. Check your connection.".to_owned()
            }
            Self::Api(msg) => format!("Spotify API error: {msg}"),
        }
    }
}

async fn classify_api_error(err: ClientError) -> SpotifyApiError {
    match err {
        ClientError::Http(http_err) => match *http_err {
            HttpError::StatusCode(resp) => {
                let status = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                match status {
                    401 => SpotifyApiError::Unauthorized,
                    403 => SpotifyApiError::Forbidden(body),
                    429 => SpotifyApiError::RateLimited,
                    _ => SpotifyApiError::Api(format!("HTTP {status}: {body}")),
                }
            }
            HttpError::Client(req_err) => SpotifyApiError::Network(req_err.to_string()),
        },
        ClientError::InvalidToken => SpotifyApiError::Unauthorized,
        other => SpotifyApiError::Api(other.to_string()),
    }
}

/// Extract a 4-digit release year from a Spotify `release_date` string (`YYYY`, `YYYY-MM`, `YYYY-MM-DD`).
#[must_use]
pub fn parse_release_year(release_date: Option<&str>) -> Option<u16> {
    let raw = release_date?.trim();
    let prefix = raw.get(..4)?;
    if !prefix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: u16 = prefix.parse().ok()?;
    (1000..=3000).contains(&year).then_some(year)
}

/// Select the smallest non-empty image at least `min_preferred_width` wide, falling back to largest.
#[must_use]
pub fn select_cover_url(images: &[Image], min_preferred_width: u32) -> Option<String> {
    let valid: Vec<&Image> = images
        .iter()
        .filter(|img| !img.url.trim().is_empty())
        .collect();
    if valid.is_empty() {
        return None;
    }

    if let Some(best_fit) = valid
        .iter()
        .filter(|img| img.width.is_some_and(|w| w >= min_preferred_width))
        .min_by_key(|img| img.width.unwrap_or(u32::MAX))
    {
        return Some(best_fit.url.clone());
    }

    valid
        .iter()
        .max_by_key(|img| img.width.unwrap_or(0))
        .map(|img| img.url.clone())
}

/// Extract the raw track ID from a `spotify:track:<id>` URI.
#[must_use]
pub fn extract_track_id_from_uri(uri: &str) -> Option<&str> {
    let id = uri.trim().strip_prefix("spotify:track:")?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(id)
}

/// Convert a music `spotify:` URI or `open.spotify.com` URL to an external HTTPS web URL.
///
/// Rejects `episode`, `show`, and any non-Spotify host.
#[must_use]
pub fn spotify_uri_to_web_url(uri_or_url: &str) -> Option<String> {
    let trimmed = uri_or_url.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(rest) = trimmed.strip_prefix("spotify:") {
        let mut parts = rest.split(':');
        let kind = parts.next()?;
        let id = parts.next()?;
        if parts.next().is_some() || id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return None;
        }
        return match kind {
            "track" | "album" | "playlist" | "artist" => {
                Some(format!("https://open.spotify.com/{kind}/{id}"))
            }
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
            "track" | "album" | "playlist" | "artist" => {
                Some(format!("https://open.spotify.com/{kind}/{id}"))
            }
            _ => None,
        };
    }

    None
}

/// Merge Recently Played, Top Tracks, and Saved fallback into a deduplicated Home rotation list.
#[must_use]
pub fn merge_home_tracks(
    recent: Vec<CatalogTrack>,
    top: Vec<CatalogTrack>,
    saved_fallback: &[CatalogTrack],
) -> Vec<CatalogTrack> {
    let mut merged: Vec<CatalogTrack> = Vec::with_capacity(HOME_MAX_TRACKS);
    let mut index_by_uri: HashMap<String, usize> = HashMap::new();

    for mut tr in recent {
        tr.source_recent = true;
        if let Some(&idx) = index_by_uri.get(&tr.uri) {
            merged[idx].source_recent = true;
        } else if merged.len() < HOME_MAX_TRACKS {
            index_by_uri.insert(tr.uri.clone(), merged.len());
            merged.push(tr);
        }
    }

    for mut tr in top {
        tr.source_top = true;
        if let Some(&idx) = index_by_uri.get(&tr.uri) {
            merged[idx].source_top = true;
            if merged[idx].category == "Recent" {
                merged[idx].category = "Recent • Top".to_owned();
            }
        } else if merged.len() < HOME_MAX_TRACKS {
            index_by_uri.insert(tr.uri.clone(), merged.len());
            merged.push(tr);
        }
    }

    if merged.len() < HOME_MIN_TRACKS {
        for tr in saved_fallback {
            if merged.len() >= HOME_MAX_TRACKS {
                break;
            }
            if !index_by_uri.contains_key(&tr.uri) {
                index_by_uri.insert(tr.uri.clone(), merged.len());
                merged.push(tr.clone());
            }
        }
    }

    merged
}

/// Filter Home tracks by one of the 6 `LIVE_FILTER_CHIPS` indices (`0..=5`).
#[must_use]
pub fn filter_home_tracks(
    home: &[CatalogTrack],
    saved: &[CatalogTrack],
    liked_uris: &HashSet<String>,
    chip: i32,
) -> Vec<CatalogTrack> {
    let mut result = match chip {
        1 => home.iter().filter(|t| t.source_recent).cloned().collect(),
        2 => home.iter().filter(|t| t.source_top).cloned().collect(),
        3 => home
            .iter()
            .filter(|t| t.release_year.is_some_and(|y| y >= 2020))
            .cloned()
            .collect(),
        4 => home
            .iter()
            .filter(|t| t.release_year.is_some_and(|y| y < 2020))
            .cloned()
            .collect(),
        5 => {
            let mut seen = HashSet::new();
            let mut liked_list = Vec::new();
            for tr in home.iter().chain(saved.iter()) {
                let is_liked = tr.liked || liked_uris.contains(&tr.uri);
                if is_liked && seen.insert(tr.uri.clone()) {
                    let mut copy = tr.clone();
                    copy.liked = true;
                    liked_list.push(copy);
                }
            }
            liked_list
        }
        _ => home.to_vec(),
    };

    if chip != 5 {
        for tr in &mut result {
            tr.liked = liked_uris.contains(&tr.uri);
        }
    }
    result
}

/// Extract playable music tracks from Spotify playlist items, discarding episodes/local/unknown items.
#[must_use]
pub fn extract_music_tracks_from_playlist_items(
    items: Vec<PlaylistItem>,
    liked_uris: &HashSet<String>,
) -> Vec<CatalogTrack> {
    items
        .into_iter()
        .filter_map(|pl_item| match pl_item.item {
            Some(rspotify::model::PlayableItem::Track(tr)) => {
                map_full_track(tr, "Playlist", liked_uris, false, false)
            }
            _ => None,
        })
        .collect()
}

fn format_artists(artists: &[SimplifiedArtist]) -> String {
    let joined = artists
        .iter()
        .map(|a| a.name.trim())
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    if joined.is_empty() {
        "Unknown Artist".to_owned()
    } else {
        joined
    }
}

fn map_full_track(
    tr: FullTrack,
    category: &str,
    liked_uris: &HashSet<String>,
    source_recent: bool,
    source_top: bool,
) -> Option<CatalogTrack> {
    if tr.is_local {
        return None;
    }
    let id = tr.id?;
    let uri = id.uri();
    let track_id = id.id().to_owned();
    let artist = format_artists(&tr.artists);
    let release_year = parse_release_year(tr.album.release_date.as_deref());
    let cover_url = select_cover_url(&tr.album.images, CATALOG_THUMB_MIN_WIDTH);
    let album_uri = tr.album.id.as_ref().map(|aid| aid.uri());
    let external_url = tr
        .external_urls
        .get("spotify")
        .cloned()
        .or_else(|| spotify_uri_to_web_url(&uri));
    let liked = liked_uris.contains(&uri);

    Some(CatalogTrack {
        uri,
        id: track_id,
        title: tr.name,
        artist,
        album: tr.album.name,
        album_uri,
        category: category.to_owned(),
        duration_secs: tr.duration.num_seconds().max(0) as i32,
        cover_url,
        external_url,
        liked,
        source_recent,
        source_top,
        release_year,
    })
}

fn map_simplified_track_for_album(
    tr: SimplifiedTrack,
    album: &SimplifiedAlbum,
    album_cover: Option<&str>,
    album_year: Option<u16>,
    liked_uris: &HashSet<String>,
) -> Option<CatalogTrack> {
    if tr.is_local {
        return None;
    }
    let id = tr.id?;
    let uri = id.uri();
    let track_id = id.id().to_owned();
    let artist = format_artists(&tr.artists);
    let cover_url = tr
        .album
        .as_ref()
        .and_then(|a| select_cover_url(&a.images, CATALOG_THUMB_MIN_WIDTH))
        .or_else(|| album_cover.map(ToOwned::to_owned));
    let album_name = tr
        .album
        .as_ref()
        .map(|a| a.name.clone())
        .unwrap_or_else(|| album.name.clone());
    let album_uri = album.id.as_ref().map(|aid| aid.uri());
    let external_url = tr
        .external_urls
        .get("spotify")
        .cloned()
        .or_else(|| spotify_uri_to_web_url(&uri));
    let liked = liked_uris.contains(&uri);

    Some(CatalogTrack {
        uri,
        id: track_id,
        title: tr.name,
        artist,
        album: album_name,
        album_uri,
        category: "Album".to_owned(),
        duration_secs: tr.duration.num_seconds().max(0) as i32,
        cover_url,
        external_url,
        liked,
        source_recent: false,
        source_top: false,
        release_year: album_year,
    })
}

fn map_saved_album(saved: SavedAlbum, liked_uris: &HashSet<String>) -> CatalogAlbum {
    let album = saved.album;
    let uri = album.id.uri();
    let id = album.id.id().to_owned();
    let artist = format_artists(&album.artists);
    let parsed_year = parse_release_year(Some(&album.release_date));
    let release_year = parsed_year
        .map(|y| y.to_string())
        .unwrap_or_else(|| album.release_date.clone());
    let cover_url = select_cover_url(&album.images, CATALOG_THUMB_MIN_WIDTH);
    let external_url = album
        .external_urls
        .get("spotify")
        .cloned()
        .or_else(|| spotify_uri_to_web_url(&uri));
    let track_count = album.tracks.total.max(album.tracks.items.len() as u32) as i32;

    let stub_album = SimplifiedAlbum {
        id: Some(album.id.clone()),
        name: album.name.clone(),
        ..Default::default()
    };
    let tracks = album
        .tracks
        .items
        .into_iter()
        .filter_map(|tr| {
            map_simplified_track_for_album(
                tr,
                &stub_album,
                cover_url.as_deref(),
                parsed_year,
                liked_uris,
            )
        })
        .collect();

    CatalogAlbum {
        uri,
        id,
        name: album.name,
        artist,
        release_year,
        track_count,
        cover_url,
        external_url,
        tracks,
    }
}

fn map_playlist(pl: SimplifiedPlaylist) -> CatalogPlaylist {
    let uri = pl.id.uri();
    let id = pl.id.id().to_owned();
    let owner = pl
        .owner
        .display_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| pl.owner.id.id().to_owned());
    let cover_url = select_cover_url(&pl.images, CATALOG_THUMB_MIN_WIDTH);
    let external_url = pl
        .external_urls
        .get("spotify")
        .cloned()
        .or_else(|| spotify_uri_to_web_url(&uri));

    CatalogPlaylist {
        uri,
        id,
        name: pl.name,
        owner,
        track_count: pl.items.total as i32,
        cover_url,
        external_url,
    }
}

fn map_artist(artist: FullArtist) -> CatalogArtist {
    let uri = artist.id.uri();
    let id = artist.id.id().to_owned();
    let cover_url = select_cover_url(&artist.images, CATALOG_THUMB_MIN_WIDTH);
    let external_url = artist
        .external_urls
        .get("spotify")
        .cloned()
        .or_else(|| spotify_uri_to_web_url(&uri));

    #[expect(
        deprecated,
        reason = "Spotify 2026 may omit artist genres; fallback to 'Followed Artist' when empty"
    )]
    let subtitle = artist
        .genres
        .into_iter()
        .find(|g| !g.trim().is_empty())
        .unwrap_or_else(|| "Followed Artist".to_owned());

    CatalogArtist {
        uri,
        id,
        name: artist.name,
        subtitle,
        cover_url,
        external_url,
    }
}

/// Check saved status (`Liked`) for up to any number of `spotify:track:<id>` URIs in batches of 40.
pub async fn check_tracks_saved(
    client: &AuthCodePkceSpotify,
    track_uris: &[String],
) -> Result<HashMap<String, bool>, SpotifyApiError> {
    let mut results = HashMap::new();
    let mut unique_pairs: Vec<(String, String)> = Vec::new();
    let mut seen = HashSet::new();

    for uri in track_uris {
        if let Some(id) = extract_track_id_from_uri(uri)
            && seen.insert(uri.clone())
        {
            unique_pairs.push((uri.clone(), id.to_owned()));
        }
    }

    for chunk in unique_pairs.chunks(LIBRARY_CONTAINS_BATCH) {
        let mut library_ids = Vec::with_capacity(chunk.len());
        let mut chunk_uris = Vec::with_capacity(chunk.len());
        for (uri, id) in chunk {
            if let Ok(tid) = TrackId::from_id(id.as_str()) {
                library_ids.push(LibraryId::Track(tid));
                chunk_uris.push(uri.clone());
            }
        }
        if library_ids.is_empty() {
            continue;
        }
        let flags = match client.library_contains(library_ids).await {
            Ok(flags) => flags,
            Err(err) => return Err(classify_api_error(err).await),
        };
        for (uri, saved) in chunk_uris.into_iter().zip(flags) {
            results.insert(uri, saved);
        }
    }

    Ok(results)
}

/// Save or remove a track from the user's Spotify Library (`me/library`).
pub async fn set_track_liked(
    client: &AuthCodePkceSpotify,
    track_uri: &str,
    liked: bool,
) -> Result<(), SpotifyApiError> {
    let id = extract_track_id_from_uri(track_uri)
        .ok_or_else(|| SpotifyApiError::InvalidId(track_uri.to_owned()))?;
    let tid = TrackId::from_id(id)
        .map_err(|e| SpotifyApiError::InvalidId(format!("{track_uri}: {e}")))?;
    let res = if liked {
        client.library_add([LibraryId::Track(tid)]).await
    } else {
        client.library_remove([LibraryId::Track(tid)]).await
    };
    match res {
        Ok(()) => Ok(()),
        Err(err) => Err(classify_api_error(err).await),
    }
}

async fn apply_liked_checks(
    client: &AuthCodePkceSpotify,
    tracks: &mut [CatalogTrack],
    known_liked: &mut HashSet<String>,
) {
    let unchecked: Vec<String> = tracks
        .iter()
        .filter(|t| !known_liked.contains(&t.uri))
        .map(|t| t.uri.clone())
        .collect();
    if !unchecked.is_empty()
        && let Ok(checked) = check_tracks_saved(client, &unchecked).await
    {
        for (uri, saved) in checked {
            if saved {
                known_liked.insert(uri);
            }
        }
    }
    for tr in tracks {
        tr.liked = known_liked.contains(&tr.uri);
    }
}

async fn fetch_top_tracks_with_fallback(
    client: &AuthCodePkceSpotify,
) -> Result<Vec<CatalogTrack>, SpotifyApiError> {
    let empty_set = HashSet::new();
    match client
        .current_user_top_tracks_manual(Some(TimeRange::ShortTerm), Some(20), Some(0))
        .await
    {
        Ok(page) if !page.items.is_empty() => Ok(page
            .items
            .into_iter()
            .filter_map(|tr| map_full_track(tr, "Top", &empty_set, false, true))
            .collect()),
        Ok(_) => match client
            .current_user_top_tracks_manual(Some(TimeRange::MediumTerm), Some(20), Some(0))
            .await
        {
            Ok(page) => Ok(page
                .items
                .into_iter()
                .filter_map(|tr| map_full_track(tr, "Top", &empty_set, false, true))
                .collect()),
            Err(err) => Err(classify_api_error(err).await),
        },
        Err(err) => Err(classify_api_error(err).await),
    }
}

/// Fetch Home, Saved Tracks, Saved Albums, Playlists, and Followed Artists concurrently.
pub async fn fetch_catalog_snapshot(client: &AuthCodePkceSpotify) -> CatalogSnapshot {
    // Refresh token once upfront so parallel requests share a fresh bearer token.
    if let Err(err) = client.auto_reauth().await {
        tracing::debug!(error = %err, "pre-catalog auto_reauth returned error; continuing with endpoint checks");
    }

    let (recent_res, top_res, saved_tracks_res, saved_albums_res, playlists_res, artists_res) = tokio::join!(
        client.current_user_recently_played(Some(20), None),
        fetch_top_tracks_with_fallback(client),
        client.current_user_saved_tracks_manual(None, Some(50), Some(0)),
        client.current_user_saved_albums_manual(None, Some(20), Some(0)),
        client.current_user_playlists_manual(Some(30), Some(0)),
        client.current_user_followed_artists(None, Some(30)),
    );

    let mut snapshot = CatalogSnapshot::default();

    let mut liked_uris = HashSet::new();
    match saved_tracks_res {
        Ok(page) => {
            for saved in page.items {
                if let Some(mut tr) =
                    map_full_track(saved.track, "Library", &liked_uris, false, false)
                {
                    tr.liked = true;
                    liked_uris.insert(tr.uri.clone());
                    snapshot.saved_tracks.push(tr);
                }
            }
        }
        Err(err) => {
            let api_err = classify_api_error(err).await;
            tracing::warn!(error = %api_err, "failed to load saved tracks");
            snapshot
                .partial_warnings
                .push(format!("Saved tracks: {}", api_err.user_message()));
        }
    }

    let recent_tracks: Vec<CatalogTrack> = match recent_res {
        Ok(page) => page
            .items
            .into_iter()
            .filter_map(|h| map_full_track(h.track, "Recent", &liked_uris, true, false))
            .collect(),
        Err(err) => {
            let api_err = classify_api_error(err).await;
            tracing::warn!(error = %api_err, "failed to load recently played");
            snapshot
                .partial_warnings
                .push(format!("Recently played: {}", api_err.user_message()));
            Vec::new()
        }
    };

    let top_tracks: Vec<CatalogTrack> = match top_res {
        Ok(tracks) => tracks,
        Err(err) => {
            tracing::warn!(error = %err, "failed to load top tracks");
            snapshot
                .partial_warnings
                .push(format!("Top tracks: {}", err.user_message()));
            Vec::new()
        }
    };

    snapshot.home_tracks = merge_home_tracks(recent_tracks, top_tracks, &snapshot.saved_tracks);
    apply_liked_checks(client, &mut snapshot.home_tracks, &mut liked_uris).await;

    match saved_albums_res {
        Ok(page) => {
            snapshot.saved_albums = page
                .items
                .into_iter()
                .map(|alb| map_saved_album(alb, &liked_uris))
                .collect();
        }
        Err(err) => {
            let api_err = classify_api_error(err).await;
            tracing::warn!(error = %api_err, "failed to load saved albums");
            snapshot
                .partial_warnings
                .push(format!("Saved albums: {}", api_err.user_message()));
        }
    }

    match playlists_res {
        Ok(page) => {
            snapshot.playlists = page.items.into_iter().map(map_playlist).collect();
        }
        Err(err) => {
            let api_err = classify_api_error(err).await;
            tracing::warn!(error = %api_err, "failed to load playlists");
            snapshot
                .partial_warnings
                .push(format!("Playlists: {}", api_err.user_message()));
        }
    }

    match artists_res {
        Ok(page) => {
            snapshot.artists = page.items.into_iter().map(map_artist).collect();
        }
        Err(err) => {
            let api_err = classify_api_error(err).await;
            tracing::warn!(error = %api_err, "failed to load followed artists");
            snapshot
                .partial_warnings
                .push(format!("Followed artists: {}", api_err.user_message()));
        }
    }

    snapshot.liked_uris = liked_uris;
    snapshot
}

/// Fetch music tracks for a specific playlist via `GET /v1/playlists/{id}/items`.
pub async fn fetch_playlist_tracks(
    client: &AuthCodePkceSpotify,
    playlist_id: &str,
    known_liked: &HashSet<String>,
) -> Result<Vec<CatalogTrack>, SpotifyApiError> {
    let pid = PlaylistId::from_id(playlist_id)
        .map_err(|e| SpotifyApiError::InvalidId(format!("{playlist_id}: {e}")))?;
    let page = match client
        .playlist_items_manual(pid, None, None, Some(50), Some(0))
        .await
    {
        Ok(page) => page,
        Err(err) => return Err(classify_api_error(err).await),
    };

    let mut liked_cache = known_liked.clone();
    let mut tracks = extract_music_tracks_from_playlist_items(page.items, &liked_cache);
    apply_liked_checks(client, &mut tracks, &mut liked_cache).await;
    Ok(tracks)
}

/// Fetch all tracks for a saved album via `GET /v1/albums/{id}/tracks`.
pub async fn fetch_album_tracks(
    client: &AuthCodePkceSpotify,
    album: &CatalogAlbum,
    known_liked: &HashSet<String>,
) -> Result<Vec<CatalogTrack>, SpotifyApiError> {
    let aid = AlbumId::from_id(album.id.as_str())
        .map_err(|e| SpotifyApiError::InvalidId(format!("{}: {e}", album.id)))?;
    let page = match client.album_track_manual(aid, None, Some(50), Some(0)).await {
        Ok(page) => page,
        Err(err) => return Err(classify_api_error(err).await),
    };

    let parsed_year = parse_release_year(Some(&album.release_year));
    let stub_album = SimplifiedAlbum {
        id: AlbumId::from_id(album.id.as_str()).ok().map(|id| id.into_static()),
        name: album.name.clone(),
        ..Default::default()
    };

    let mut liked_cache = known_liked.clone();
    let mut tracks: Vec<CatalogTrack> = page
        .items
        .into_iter()
        .filter_map(|tr| {
            map_simplified_track_for_album(
                tr,
                &stub_album,
                album.cover_url.as_deref(),
                parsed_year,
                &liked_cache,
            )
        })
        .collect();
    apply_liked_checks(client, &mut tracks, &mut liked_cache).await;
    Ok(tracks)
}

/// Search Spotify tracks (`SearchType::Track`, limit capped at 10 per Feb 2026 API).
pub async fn search_tracks(
    client: &AuthCodePkceSpotify,
    query: &str,
    known_liked: &HashSet<String>,
) -> Result<Vec<CatalogTrack>, SpotifyApiError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let result = match client
        .search(trimmed, SearchType::Track, None, None, Some(SEARCH_LIMIT), None)
        .await
    {
        Ok(res) => res,
        Err(err) => return Err(classify_api_error(err).await),
    };

    let mut liked_cache = known_liked.clone();
    let mut tracks = match result {
        SearchResult::Tracks(page) => page
            .items
            .into_iter()
            .filter_map(|tr| map_full_track(tr, "Search", &liked_cache, false, false))
            .collect(),
        _ => Vec::new(),
    };
    apply_liked_checks(client, &mut tracks, &mut liked_cache).await;
    Ok(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspotify::model::{FullEpisode, PlayableItem};

    fn sample_track(id: &str, title: &str, year: Option<u16>, recent: bool, top: bool) -> CatalogTrack {
        CatalogTrack {
            uri: format!("spotify:track:{id}"),
            id: id.to_owned(),
            title: title.to_owned(),
            artist: "Artist".to_owned(),
            album: "Album".to_owned(),
            album_uri: None,
            category: if recent { "Recent" } else { "Top" }.to_owned(),
            duration_secs: 200,
            cover_url: None,
            external_url: None,
            liked: false,
            source_recent: recent,
            source_top: top,
            release_year: year,
        }
    }

    #[test]
    fn parse_release_year_handles_full_partial_and_invalid_dates() {
        assert_eq!(parse_release_year(Some("2024-11-05")), Some(2024));
        assert_eq!(parse_release_year(Some("1997-06")), Some(1997));
        assert_eq!(parse_release_year(Some("1979")), Some(1979));
        assert_eq!(parse_release_year(Some("0000")), None);
        assert_eq!(parse_release_year(Some("abcd")), None);
        assert_eq!(parse_release_year(None), None);
    }

    #[test]
    fn select_cover_url_prefers_medium_thumbnail_and_falls_back() {
        let images = vec![
            Image {
                height: Some(640),
                width: Some(640),
                url: "https://img/640.jpg".to_owned(),
            },
            Image {
                height: Some(300),
                width: Some(300),
                url: "https://img/300.jpg".to_owned(),
            },
            Image {
                height: Some(64),
                width: Some(64),
                url: "https://img/64.jpg".to_owned(),
            },
        ];
        assert_eq!(
            select_cover_url(&images, 300).as_deref(),
            Some("https://img/300.jpg")
        );

        let small_only = vec![
            Image {
                height: Some(64),
                width: Some(64),
                url: "https://img/64.jpg".to_owned(),
            },
            Image {
                height: Some(200),
                width: Some(200),
                url: "https://img/200.jpg".to_owned(),
            },
        ];
        assert_eq!(
            select_cover_url(&small_only, 300).as_deref(),
            Some("https://img/200.jpg")
        );
        assert_eq!(select_cover_url(&[], 300), None);
    }

    #[test]
    fn spotify_uri_to_web_url_converts_music_and_rejects_podcasts_and_foreign_hosts() {
        assert_eq!(
            spotify_uri_to_web_url("spotify:track:4iV5W9uYEdYUVa79Axb7Rh").as_deref(),
            Some("https://open.spotify.com/track/4iV5W9uYEdYUVa79Axb7Rh")
        );
        assert_eq!(
            spotify_uri_to_web_url(
                "https://open.spotify.com/intl-id/album/2noRn2Aes5aoNVsU6iWThc?si=xyz"
            )
            .as_deref(),
            Some("https://open.spotify.com/album/2noRn2Aes5aoNVsU6iWThc")
        );
        assert_eq!(
            spotify_uri_to_web_url("spotify:episode:512ojhOuo1ktJprKbVcKyQ"),
            None
        );
        assert_eq!(
            spotify_uri_to_web_url("https://open.spotify.com/show/4rOoJ6Egrf8K2IrywzwOMk"),
            None
        );
        assert_eq!(
            spotify_uri_to_web_url("https://evil.example/track/4iV5W9uYEdYUVa79Axb7Rh"),
            None
        );
    }

    #[test]
    fn merge_home_tracks_deduplicates_merges_flags_and_tops_up_from_saved() {
        let recent = vec![
            sample_track("1", "Track One", Some(2024), true, false),
            sample_track("2", "Track Two", Some(2015), true, false),
        ];
        let top = vec![
            sample_track("2", "Track Two", Some(2015), false, true),
            sample_track("3", "Track Three", Some(2022), false, true),
        ];
        let saved = vec![
            sample_track("3", "Track Three", Some(2022), false, false),
            sample_track("4", "Track Four", Some(1999), false, false),
            sample_track("5", "Track Five", Some(2021), false, false),
        ];

        let merged = merge_home_tracks(recent, top, &saved);
        assert_eq!(merged.len(), 5);
        assert_eq!(merged[0].id, "1");
        assert!(merged[0].source_recent);
        assert!(!merged[0].source_top);

        assert_eq!(merged[1].id, "2");
        assert!(merged[1].source_recent);
        assert!(merged[1].source_top);
        assert_eq!(merged[1].category, "Recent • Top");

        assert_eq!(merged[2].id, "3");
        assert_eq!(merged[3].id, "4");
        assert_eq!(merged[4].id, "5");
    }

    #[test]
    fn filter_home_tracks_applies_all_six_local_chips() {
        let home = vec![
            sample_track("1", "Recent 2024", Some(2024), true, false),
            sample_track("2", "Top 2012", Some(2012), false, true),
            sample_track("3", "Both 2020", Some(2020), true, true),
        ];
        let saved = vec![
            sample_track("4", "Saved Only", Some(2018), false, false),
        ];
        let mut liked = HashSet::new();
        liked.insert("spotify:track:2".to_owned());
        liked.insert("spotify:track:4".to_owned());

        assert_eq!(filter_home_tracks(&home, &saved, &liked, 0).len(), 3);
        assert_eq!(
            filter_home_tracks(&home, &saved, &liked, 1)
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec!["1", "3"]
        );
        assert_eq!(
            filter_home_tracks(&home, &saved, &liked, 2)
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec!["2", "3"]
        );
        assert_eq!(
            filter_home_tracks(&home, &saved, &liked, 3)
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec!["1", "3"]
        );
        assert_eq!(
            filter_home_tracks(&home, &saved, &liked, 4)
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec!["2"]
        );
        let liked_filtered = filter_home_tracks(&home, &saved, &liked, 5);
        assert_eq!(
            liked_filtered.into_iter().map(|t| t.id).collect::<Vec<_>>(),
            vec!["2", "4"]
        );
    }

    #[test]
    fn extract_music_tracks_from_playlist_items_skips_episodes_and_local_tracks() {
        let valid_track: FullTrack = serde_json::from_value(serde_json::json!({
            "album": {
                "album_type": "album",
                "artists": [{"name": "Jon Hickman", "external_urls": {}}],
                "available_markets": [],
                "external_urls": {},
                "href": "",
                "id": "2noRn2Aes5aoNVsU6iWThc",
                "images": [],
                "name": "Test Album",
                "release_date": "2023-05-01",
                "release_date_precision": "day",
                "total_tracks": 1,
                "type": "album",
                "uri": "spotify:album:2noRn2Aes5aoNVsU6iWThc"
            },
            "artists": [{"name": "Jon Hickman", "external_urls": {}}],
            "available_markets": [],
            "disc_number": 1,
            "duration_ms": 210000,
            "explicit": false,
            "external_ids": {},
            "external_urls": {},
            "href": null,
            "id": "4iV5W9uYEdYUVa79Axb7Rh",
            "is_local": false,
            "is_playable": true,
            "name": "Music Only Track",
            "popularity": 0,
            "preview_url": null,
            "track_number": 1,
            "type": "track",
            "uri": "spotify:track:4iV5W9uYEdYUVa79Axb7Rh"
        }))
        .expect("valid full track");

        let mut local_track = valid_track.clone();
        local_track.is_local = true;
        local_track.id = None;
        local_track.name = "Local File".to_owned();

        let episode_json = serde_json::json!({
            "audio_preview_url": null,
            "description": "Podcast ep",
            "duration_ms": 600000,
            "explicit": false,
            "external_urls": {},
            "href": "https://api.spotify.com/v1/episodes/512ojhOuo1ktJprKbVcKyQ",
            "id": "512ojhOuo1ktJprKbVcKyQ",
            "images": [],
            "is_externally_hosted": false,
            "is_playable": true,
            "language": "en",
            "languages": ["en"],
            "name": "Podcast Episode",
            "release_date": "2024-01-01",
            "release_date_precision": "day",
            "resume_point": null,
            "type": "episode",
            "show": {
                "available_markets": [],
                "copyrights": [],
                "description": "",
                "explicit": false,
                "external_urls": {},
                "href": "",
                "id": "4rOoJ6Egrf8K2IrywzwOMk",
                "images": [],
                "is_externally_hosted": false,
                "languages": ["en"],
                "media_type": "audio",
                "name": "Pod Show",
                "publisher": "Pub",
                "total_episodes": 1
            }
        });
        let episode: FullEpisode = serde_json::from_value(episode_json).expect("valid episode");

        let items = vec![
            PlaylistItem {
                item: Some(PlayableItem::Track(valid_track)),
                ..Default::default()
            },
            PlaylistItem {
                item: Some(PlayableItem::Track(local_track)),
                ..Default::default()
            },
            PlaylistItem {
                item: Some(PlayableItem::Episode(episode)),
                ..Default::default()
            },
            PlaylistItem {
                item: Some(PlayableItem::Unknown(serde_json::json!({"id": "unknown"}))),
                ..Default::default()
            },
        ];

        let mut liked = HashSet::new();
        liked.insert("spotify:track:4iV5W9uYEdYUVa79Axb7Rh".to_owned());

        let extracted = extract_music_tracks_from_playlist_items(items, &liked);
        assert_eq!(extracted.len(), 1);
        assert_eq!(extracted[0].title, "Music Only Track");
        assert!(extracted[0].liked);
        assert_eq!(extracted[0].release_year, Some(2023));
    }
}
