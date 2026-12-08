#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod auth;
mod cache;
mod catalog;
mod config;
mod desktop;
mod lyrics;
mod player;
mod preview;
mod spotify_api;
mod state;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use slint::winit_030::winit::window::ResizeDirection;
use slint::winit_030::WinitWindowAccessor;
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer,
    SharedString, Timer, TimerMode, VecModel,
};

use crate::cache::CacheManager;
use crate::catalog::{active_lyric_index, build_catalog, format_secs, lyrics_for_track, TrackSeed};
use crate::config::{redirect_uri_for_port, validate_client_id, AppConfig};
use crate::desktop::hotkeys::HotkeyBridge;
use crate::desktop::smtc::{format_local_cover_url, SmtcBridge, SmtcTrackMetadata};
use crate::desktop::tray::TrayBridge;
use crate::desktop::{win_dwm, DesktopAction, DesktopActionQueue};
use crate::lyrics::{active_lyric_index_ms, LyricsKind, ParsedLyricLine};
use crate::player::QueuedSpotifyTrack;
use crate::spotify_api::{
    CatalogAlbum, CatalogArtist, CatalogPlaylist, CatalogSnapshot, CatalogTrack, LIVE_FILTER_CHIPS,
};
use crate::state::{AuthUiState, CoreCommand, CoreHandle, UiUpdate};

slint::include_modules!();

const PREVIEW_FILTER_CHIPS: [&str; 6] =
    ["All", "Late Night", "Synthwave", "Indie", "Chill", "Liked"];
const SEARCH_DEBOUNCE_MS: u64 = 250;
const COVER_REPAINT_COALESCE_MS: u64 = 32;
const MAX_RAM_COVER_CACHE: usize = 400;
const COVER_WINDOW_BEFORE: usize = 12;
const COVER_WINDOW_AFTER: usize = 36;

struct DesktopBridges {
    smtc: SmtcBridge,
    tray: TrayBridge,
    hotkeys: HotkeyBridge,
}

impl DesktopBridges {
    fn shutdown(&mut self) {
        self.hotkeys.shutdown();
        self.smtc.shutdown();
        self.tray.shutdown();
    }
}

struct AppState {
    config: AppConfig,
    covers_dir: PathBuf,
    seeds: Vec<TrackSeed>,
    preview_tracks: Vec<TrackItem>,
    preview_playlists: Vec<PlaylistItem>,
    preview_albums: Vec<AlbumItem>,
    preview_artists: Vec<ArtistItem>,
    preview_queue_ids: Vec<i32>,
    preview_current_idx: usize,
    preview_elapsed_secs: i32,
    preview_is_playing: bool,
    shuffle_on: bool,
    repeat_mode: i32,
    selected_chip: i32,
    search_query: String,
    active_playlist_id: i32,
    cache_limit_mb: i32,

    // Phase 3 Live Spotify Catalog State
    is_live_catalog: bool,
    home_tracks: Vec<CatalogTrack>,
    saved_tracks: Vec<CatalogTrack>,
    saved_albums: Vec<CatalogAlbum>,
    live_playlists: Vec<CatalogPlaylist>,
    playlist_tracks_cache: HashMap<String, Vec<CatalogTrack>>,
    playlist_tracks_complete: HashSet<String>,
    live_artists: Vec<CatalogArtist>,
    search_results: Vec<CatalogTrack>,
    liked_uris: HashSet<String>,
    live_queue: Vec<QueuedSpotifyTrack>,
    flow_center_idx: usize,
    library_tab: i32,
    active_album_uri: String,
    next_track_id: i32,
    track_id_by_uri: HashMap<String, i32>,
    track_by_id: HashMap<i32, CatalogTrack>,
    cover_images: HashMap<String, slint::Image>,
    requested_cover_urls: HashSet<String>,
    pending_cover_repaint_urls: HashSet<String>,
    visible_tracks_model: Rc<VecModel<TrackItem>>,
    visible_track_cover_urls: Vec<Option<String>>,
    playlists_model: Rc<VecModel<PlaylistItem>>,
    track_list_first_visible: usize,
    track_list_visible_count: usize,
    playlist_list_first_visible: usize,
    playlist_list_visible_count: usize,
    active_live_uri: String,
    active_live_cover_url: Option<String>,

    // Phase 4 Synced Lyrics & Desktop Window State
    live_lyrics: Vec<ParsedLyricLine>,
    live_lyrics_kind: Option<LyricsKind>,
    live_active_lyric_idx: i32,
    live_position_ms: u32,
    live_duration_ms: u32,
    live_is_playing: bool,
    live_stopped: bool,
    main_window_visible: bool,
}

impl AppState {
    fn intern_track(&mut self, tr: &CatalogTrack) -> i32 {
        if let Some(&existing_id) = self.track_id_by_uri.get(&tr.uri) {
            self.track_by_id.insert(existing_id, tr.clone());
            return existing_id;
        }
        let id = self.next_track_id;
        self.next_track_id += 1;
        self.track_id_by_uri.insert(tr.uri.clone(), id);
        self.track_by_id.insert(id, tr.clone());
        id
    }

    fn intern_tracks(&mut self, tracks: &mut [CatalogTrack]) {
        for tr in tracks {
            tr.liked = self.liked_uris.contains(&tr.uri);
            let _ = self.intern_track(tr);
        }
    }

    fn track_to_ui(&self, tr: &CatalogTrack) -> TrackItem {
        let id = self.track_id_by_uri.get(&tr.uri).copied().unwrap_or(0);
        let cover = tr
            .cover_url
            .as_deref()
            .and_then(|url| self.cover_images.get(url))
            .cloned()
            .unwrap_or_default();
        let liked = tr.liked || self.liked_uris.contains(&tr.uri);
        TrackItem {
            id,
            uri: tr.uri.clone().into(),
            title: tr.title.clone().into(),
            artist: tr.artist.clone().into(),
            album: tr.album.clone().into(),
            category: tr.category.clone().into(),
            duration_secs: tr.duration_secs,
            duration_str: format_secs(tr.duration_secs).into(),
            cover,
            liked,
        }
    }

    fn active_live_playlist(&self) -> Option<&CatalogPlaylist> {
        if self.live_playlists.is_empty() {
            return None;
        }
        let idx = (self.active_playlist_id - 1).max(0) as usize;
        self.live_playlists.get(idx)
    }

    fn apply_catalog_snapshot(&mut self, mut snapshot: CatalogSnapshot) {
        self.is_live_catalog = true;
        self.liked_uris = std::mem::take(&mut snapshot.liked_uris);
        self.intern_tracks(&mut snapshot.home_tracks);
        self.intern_tracks(&mut snapshot.saved_tracks);
        for alb in &mut snapshot.saved_albums {
            self.intern_tracks(&mut alb.tracks);
        }

        // Preserve any lazily loaded playlist tracks that remain valid, syncing liked flags.
        let mut pl_cache = std::mem::take(&mut self.playlist_tracks_cache);
        for tracks in pl_cache.values_mut() {
            self.intern_tracks(tracks);
        }
        self.playlist_tracks_cache = pl_cache;
        self.intern_tracks(&mut snapshot.home_tracks);

        self.home_tracks = snapshot.home_tracks;
        self.saved_tracks = snapshot.saved_tracks;
        self.saved_albums = snapshot.saved_albums;
        self.live_playlists = snapshot.playlists;
        self.live_artists = snapshot.artists;

        if self.home_tracks.is_empty() {
            self.flow_center_idx = 0;
        } else {
            self.flow_center_idx %= self.home_tracks.len();
        }
        if !self.live_playlists.is_empty()
            && (self.active_playlist_id < 1
                || self.active_playlist_id as usize > self.live_playlists.len())
        {
            self.active_playlist_id = 1;
        }
        if !self.active_album_uri.is_empty()
            && !self
                .saved_albums
                .iter()
                .any(|a| a.uri == self.active_album_uri)
        {
            self.active_album_uri.clear();
        }
    }

    fn clear_live_catalog(&mut self) {
        self.is_live_catalog = false;
        self.home_tracks.clear();
        self.saved_tracks.clear();
        self.saved_albums.clear();
        self.live_playlists.clear();
        self.playlist_tracks_cache.clear();
        self.playlist_tracks_complete.clear();
        self.live_artists.clear();
        self.search_results.clear();
        self.liked_uris.clear();
        self.live_queue.clear();
        self.track_id_by_uri.clear();
        self.track_by_id.clear();
        self.cover_images.clear();
        self.requested_cover_urls.clear();
        self.pending_cover_repaint_urls.clear();
        self.visible_track_cover_urls.clear();
        self.track_list_first_visible = 0;
        self.playlist_list_first_visible = 0;
        self.active_album_uri.clear();
        self.active_live_uri.clear();
        self.active_live_cover_url = None;
        self.live_lyrics.clear();
        self.live_lyrics_kind = None;
        self.live_active_lyric_idx = -1;
        self.live_position_ms = 0;
        self.live_duration_ms = 0;
        self.live_is_playing = false;
        self.live_stopped = true;
        self.library_tab = 0;
        self.selected_chip = 0;
        self.active_playlist_id = 1;
        self.flow_center_idx = self.preview_current_idx;
    }

    fn apply_like_state(&mut self, uri: &str, liked: bool) {
        if liked {
            self.liked_uris.insert(uri.to_owned());
        } else {
            self.liked_uris.remove(uri);
        }

        for tr in &mut self.home_tracks {
            if tr.uri == uri {
                tr.liked = liked;
            }
        }
        for tr in &mut self.saved_tracks {
            if tr.uri == uri {
                tr.liked = liked;
            }
        }
        for alb in &mut self.saved_albums {
            for tr in &mut alb.tracks {
                if tr.uri == uri {
                    tr.liked = liked;
                }
            }
        }
        for tracks in self.playlist_tracks_cache.values_mut() {
            for tr in tracks {
                if tr.uri == uri {
                    tr.liked = liked;
                }
            }
        }
        for tr in &mut self.search_results {
            if tr.uri == uri {
                tr.liked = liked;
            }
        }
        for tr in self.track_by_id.values_mut() {
            if tr.uri == uri {
                tr.liked = liked;
            }
        }
    }

    fn visible_window(len: usize, first: usize, visible: usize) -> std::ops::Range<usize> {
        if len == 0 {
            return 0..0;
        }
        let clamped_first = first.min(len.saturating_sub(1));
        let start = clamped_first.saturating_sub(COVER_WINDOW_BEFORE);
        let end = clamped_first
            .saturating_add(visible.max(12))
            .saturating_add(COVER_WINDOW_AFTER)
            .min(len);
        start..end
    }

    fn collect_missing_covers(&mut self, active_nav: i32) -> Vec<String> {
        let mut candidates: Vec<String> = Vec::new();
        let mut push_opt = |opt: Option<&str>| {
            if let Some(u) = opt
                && !u.is_empty()
            {
                candidates.push(u.to_owned());
            }
        };

        for tr in self.home_tracks.iter().take(20) {
            push_opt(tr.cover_url.as_deref());
        }
        let pl_range = Self::visible_window(
            self.live_playlists.len(),
            self.playlist_list_first_visible,
            self.playlist_list_visible_count,
        );
        for pl in &self.live_playlists[pl_range] {
            push_opt(pl.cover_url.as_deref());
        }
        for alb in self.saved_albums.iter().take(50) {
            push_opt(alb.cover_url.as_deref());
        }
        for art in self.live_artists.iter().take(50) {
            push_opt(art.cover_url.as_deref());
        }
        for tr in self.search_results.iter().take(20) {
            push_opt(tr.cover_url.as_deref());
        }

        // Prioritize the currently visible scroll window of Saved Tracks / Playlist / Album.
        if active_nav == 3
            && let Some(pl_uri) = self.active_live_playlist().map(|p| p.uri.clone())
            && let Some(tracks) = self.playlist_tracks_cache.get(&pl_uri)
        {
            let range = Self::visible_window(
                tracks.len(),
                self.track_list_first_visible,
                self.track_list_visible_count,
            );
            for tr in &tracks[range] {
                push_opt(tr.cover_url.as_deref());
            }
        } else if active_nav == 1 && !self.active_album_uri.is_empty() {
            if let Some(alb) = self
                .saved_albums
                .iter()
                .find(|a| a.uri == self.active_album_uri)
            {
                let range = Self::visible_window(
                    alb.tracks.len(),
                    self.track_list_first_visible,
                    self.track_list_visible_count,
                );
                for tr in &alb.tracks[range] {
                    push_opt(tr.cover_url.as_deref());
                }
            }
        } else if active_nav == 1 && self.library_tab == 0 {
            let range = Self::visible_window(
                self.saved_tracks.len(),
                self.track_list_first_visible,
                self.track_list_visible_count,
            );
            for tr in &self.saved_tracks[range] {
                push_opt(tr.cover_url.as_deref());
            }
        } else {
            for tr in self.saved_tracks.iter().take(40) {
                push_opt(tr.cover_url.as_deref());
            }
        }

        let mut missing = Vec::new();
        for url in candidates {
            if !self.cover_images.contains_key(&url) && self.requested_cover_urls.insert(url.clone())
            {
                missing.push(url);
            }
        }
        missing
    }

    fn prune_ram_covers_if_needed(&mut self) {
        if self.cover_images.len() <= MAX_RAM_COVER_CACHE {
            return;
        }
        let mut keep: HashSet<String> = HashSet::new();
        let mut mark = |opt: Option<&str>| {
            if let Some(u) = opt {
                keep.insert(u.to_owned());
            }
        };
        for tr in self.home_tracks.iter().take(20) {
            mark(tr.cover_url.as_deref());
        }
        let pl_range = Self::visible_window(
            self.live_playlists.len(),
            self.playlist_list_first_visible,
            self.playlist_list_visible_count,
        );
        for pl in &self.live_playlists[pl_range] {
            mark(pl.cover_url.as_deref());
        }
        for alb in self.saved_albums.iter().take(50) {
            mark(alb.cover_url.as_deref());
        }
        for art in self.live_artists.iter().take(50) {
            mark(art.cover_url.as_deref());
        }
        for tr in &self.search_results {
            mark(tr.cover_url.as_deref());
        }
        let saved_range = Self::visible_window(
            self.saved_tracks.len(),
            self.track_list_first_visible,
            self.track_list_visible_count,
        );
        for tr in &self.saved_tracks[saved_range] {
            mark(tr.cover_url.as_deref());
        }
        if let Some(pl_uri) = self.active_live_playlist().map(|p| p.uri.clone())
            && let Some(tracks) = self.playlist_tracks_cache.get(&pl_uri)
        {
            let pl_tracks_range = Self::visible_window(
                tracks.len(),
                self.track_list_first_visible,
                self.track_list_visible_count,
            );
            for tr in &tracks[pl_tracks_range] {
                mark(tr.cover_url.as_deref());
            }
        }
        if !self.active_album_uri.is_empty()
            && let Some(alb) = self
                .saved_albums
                .iter()
                .find(|a| a.uri == self.active_album_uri)
        {
            let alb_range = Self::visible_window(
                alb.tracks.len(),
                self.track_list_first_visible,
                self.track_list_visible_count,
            );
            for tr in &alb.tracks[alb_range] {
                mark(tr.cover_url.as_deref());
            }
        }
        mark(self.active_live_cover_url.as_deref());

        self.cover_images.retain(|url, _| keep.contains(url));
        self.requested_cover_urls
            .retain(|url| keep.contains(url) || self.cover_images.contains_key(url));
    }
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("lunatify=info,warn"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

fn resolve_covers_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dev_path = manifest_dir.join("assets").join("covers");
    if dev_path.is_dir() {
        return dev_path;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let beside_exe = dir.join("assets").join("covers");
        if beside_exe.is_dir() {
            return beside_exe;
        }
    }
    dev_path
}

fn default_sans_font() -> &'static str {
    // Bundled 4-weight IBM Plex Sans TrueType guarantees crisp Medium/SemiBold rendering on HiDPI dark surfaces.
    "IBM Plex Sans"
}

fn theme_banner(theme_id: i32, sans_font: &str, mono_font: &str) -> String {
    match theme_id {
        1 => format!("Theme: CMD Green • {mono_font} • 0px"),
        2 => format!("Theme: Amber CRT • {mono_font} • 0px"),
        3 => format!("Theme: Cyan Matrix • {mono_font} • 0px"),
        4 => format!("Theme: Paper Swiss • {sans_font} • Rounded"),
        5 => format!("Theme: Lunar • {sans_font} • Rounded"),
        _ => format!("Theme: Pitch Black • {sans_font} • Rounded"),
    }
}

fn apply_theme(app: &AppWindow, mini: &MiniPlayerWindow, theme_id: i32) {
    let clamped = theme_id.clamp(0, 5);
    let app_theme = app.global::<Theme>();
    let sans = app_theme.get_sans_font().to_string();
    let mono = app_theme.get_mono_font().to_string();
    app_theme.set_theme_id(clamped);
    mini.global::<Theme>().set_theme_id(clamped);
    win_dwm::apply_window_chrome(app.window(), clamped, app.get_is_maximized());
    win_dwm::apply_window_chrome(mini.window(), clamped, false);
    app.set_status_banner(theme_banner(clamped, &sans, &mono).into());
}

fn trigger_cover_flow_glide(app: &AppWindow, direction: i32) {
    if direction == 0 {
        return;
    }
    let offset = if direction > 0 { 38.0 } else { -38.0 };
    app.set_flow_slide_offset(offset);
    let app_weak = app.as_weak();
    Timer::single_shot(Duration::from_millis(16), move || {
        if let Some(app) = app_weak.upgrade() {
            app.set_flow_slide_offset(0.0);
        }
    });
}

fn filter_preview_tracks(state: &AppState, active_nav: i32) -> Vec<TrackItem> {
    let query = state.search_query.trim().to_ascii_lowercase();
    if !query.is_empty() {
        return state
            .preview_tracks
            .iter()
            .filter(|t| {
                t.title.to_ascii_lowercase().contains(&query)
                    || t.artist.to_ascii_lowercase().contains(&query)
                    || t.album.to_ascii_lowercase().contains(&query)
                    || t.category.to_ascii_lowercase().contains(&query)
            })
            .cloned()
            .collect();
    }

    if active_nav == 3 {
        let offset = (state.active_playlist_id.max(1) - 1) as usize;
        let mut rotated = state.preview_tracks.clone();
        if !rotated.is_empty() {
            let shift = offset % rotated.len();
            rotated.rotate_left(shift);
        }
        return rotated;
    }

    if active_nav == 1 && !state.active_album_uri.is_empty() {
        let matched: Vec<TrackItem> = state
            .preview_tracks
            .iter()
            .filter(|t| t.album.as_str() == state.active_album_uri)
            .cloned()
            .collect();
        if !matched.is_empty() {
            return matched;
        }
    }

    match state.selected_chip {
        1 => state
            .preview_tracks
            .iter()
            .filter(|t| t.category.as_str() == "Late Night")
            .cloned()
            .collect(),
        2 => state
            .preview_tracks
            .iter()
            .filter(|t| t.category.as_str() == "Synthwave")
            .cloned()
            .collect(),
        3 => state
            .preview_tracks
            .iter()
            .filter(|t| t.category.as_str() == "Indie")
            .cloned()
            .collect(),
        4 => state
            .preview_tracks
            .iter()
            .filter(|t| t.category.as_str() == "Chill")
            .cloned()
            .collect(),
        5 => state
            .preview_tracks
            .iter()
            .filter(|t| t.liked)
            .cloned()
            .collect(),
        _ => state.preview_tracks.clone(),
    }
}

fn wrap_idx(base: usize, offset: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    ((base as isize + offset).rem_euclid(len as isize)) as usize
}

fn chip_models(chips: &[&str; 6]) -> Vec<SharedString> {
    chips.iter().map(|c| SharedString::from(*c)).collect()
}

fn parsed_lyrics_to_ui(lines: &[ParsedLyricLine]) -> ModelRc<LyricLine> {
    let items: Vec<LyricLine> = lines
        .iter()
        .map(|l| LyricLine {
            time_ms: l.time_ms,
            time_secs: l.time_secs,
            time_str: l.time_str.clone().into(),
            text: l.text.clone().into(),
        })
        .collect();
    ModelRc::new(VecModel::from(items))
}

fn sync_desktop_now_playing(
    state: &AppState,
    app: &AppWindow,
    bridges: &mut Option<DesktopBridges>,
    metadata_changed: bool,
    force_timeline: bool,
) {
    let Some(bridges) = bridges.as_mut() else {
        return;
    };

    if app.get_live_playback_active() {
        if metadata_changed || force_timeline {
            let cur = app.get_current_track();
            let title = cur.title.to_string();
            let artist = cur.artist.to_string();
            let album = cur.album.to_string();
            bridges.smtc.update_metadata(SmtcTrackMetadata {
                title: title.clone(),
                artist: artist.clone(),
                album,
                cover_url: state.active_live_cover_url.clone(),
                duration_ms: state.live_duration_ms,
            });
            bridges
                .tray
                .update_now_playing(&title, &artist, state.live_is_playing);
        }
        bridges.smtc.update_playback(
            state.live_is_playing,
            state.live_position_ms,
            state.live_stopped,
            force_timeline,
        );
    } else if !state.is_live_catalog
        && let Some(seed) = state.seeds.get(state.preview_current_idx)
    {
        let duration_ms = (seed.duration_secs.max(0) as u32) * 1000;
        let position_ms = (state.preview_elapsed_secs.max(0) as u32) * 1000;
        if metadata_changed || force_timeline {
            let cover_url = format_local_cover_url(&state.covers_dir.join(seed.cover_file));
            bridges.smtc.update_metadata(SmtcTrackMetadata {
                title: seed.title.to_owned(),
                artist: seed.artist.to_owned(),
                album: seed.album.to_owned(),
                cover_url,
                duration_ms,
            });
            bridges
                .tray
                .update_now_playing(seed.title, seed.artist, state.preview_is_playing);
        }
        bridges.smtc.update_playback(
            state.preview_is_playing,
            position_ms,
            false,
            force_timeline,
        );
    }
}

fn show_and_focus_main_window(app: &AppWindow, state: &mut AppState) {
    let _ = app.show();
    app.window().with_winit_window(|winit_win| {
        winit_win.set_minimized(false);
        winit_win.focus_window();
    });
    win_dwm::focus_window(app.window());
    let theme_id = app.global::<Theme>().get_theme_id();
    win_dwm::apply_window_chrome(app.window(), theme_id, app.get_is_maximized());
    win_dwm::apply_window_icon(app.window());
    state.main_window_visible = true;
}

fn persist_window_config(app: &AppWindow, state: &mut AppState, core: &CoreHandle) {
    state.config.spotify_client_id = app.get_spotify_client_id().to_string().trim().to_owned();
    state.config.volume = app.get_volume().clamp(0.0, 1.0);
    state.config.smtc_enabled = app.get_smtc_enabled();
    state.config.tray_enabled = app.get_tray_enabled();
    state.config.media_keys_enabled = app.get_media_keys_enabled();
    state.config.sidebar_width = (app.get_sidebar_width().round() as i32)
        .clamp(config::MIN_SIDEBAR_WIDTH, config::MAX_SIDEBAR_WIDTH);
    state.config.sidebar_collapsed = app.get_sidebar_collapsed();
    state.config.right_drawer_width = (app.get_right_drawer_width().round() as i32)
        .clamp(config::MIN_RIGHT_DRAWER_WIDTH, config::MAX_RIGHT_DRAWER_WIDTH);
    core.send(CoreCommand::SaveConfig(state.config.clone()));
}

fn perform_clean_quit(
    app: &AppWindow,
    mini: &MiniPlayerWindow,
    state: &mut AppState,
    core: &CoreHandle,
    bridges: &mut Option<DesktopBridges>,
) {
    persist_window_config(app, state, core);
    if let Some(mut b) = bridges.take() {
        b.shutdown();
    }
    state.main_window_visible = false;
    let _ = mini.hide();
    let _ = app.hide();
    let _ = slint::quit_event_loop();
}

fn sync_ui(app: &AppWindow, mini: &MiniPlayerWindow, state: &mut AppState) {
    app.set_selected_chip(state.selected_chip);
    app.set_cache_limit_mb(state.cache_limit_mb);
    app.set_library_tab(state.library_tab);
    app.set_active_album_uri(state.active_album_uri.clone().into());

    let active_nav = app.get_active_nav();
    let live_playback = app.get_live_playback_active();

    if !state.is_live_catalog {
        app.set_filter_chips(ModelRc::new(VecModel::from(chip_models(
            &PREVIEW_FILTER_CHIPS,
        ))));
        state.playlists_model.set_vec(state.preview_playlists.clone());
        app.set_saved_albums(ModelRc::new(VecModel::from(state.preview_albums.clone())));
        app.set_artists(ModelRc::new(VecModel::from(state.preview_artists.clone())));

        if active_nav == 3 {
            let (pl_name, pl_total) = state
                .preview_playlists
                .iter()
                .find(|p| p.id == state.active_playlist_id)
                .map(|p| (p.name.clone(), p.track_count))
                .unwrap_or_else(|| ("Playlist View".into(), 0));
            app.set_active_playlist_name(pl_name);
            app.set_active_playlist_uri("".into());
            app.set_active_playlist_url("".into());
            app.set_active_playlist_total_tracks(pl_total);
        }
        if active_nav == 1 && !state.active_album_uri.is_empty() {
            app.set_active_album_name(state.active_album_uri.clone().into());
            app.set_active_album_url("".into());
        }

        let len = state.preview_tracks.len();
        if len == 0 {
            return;
        }

        let current = state.preview_tracks[state.preview_current_idx].clone();
        let lyrics = lyrics_for_track(&state.seeds, current.id);
        let active_idx = active_lyric_index(&lyrics, state.preview_elapsed_secs);
        let active_line = lyrics
            .get(active_idx as usize)
            .map(|l| l.text.clone())
            .unwrap_or_default();
        let progress = if current.duration_secs > 0 {
            (state.preview_elapsed_secs as f32 / current.duration_secs as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };

        if !live_playback {
            app.set_current_track(current.clone());
            app.set_is_playing(state.preview_is_playing);
            app.set_shuffle_on(state.shuffle_on);
            app.set_repeat_mode(state.repeat_mode);
            app.set_elapsed_secs(state.preview_elapsed_secs);
            app.set_elapsed_str(format_secs(state.preview_elapsed_secs).into());
            app.set_progress(progress);
            app.set_active_lyric_index(active_idx);
            app.set_lyrics_state(0);
            app.set_lyrics_badge("LRCLIB SYNCED".into());
            app.set_lyrics_status_text("".into());
            app.set_lyrics(ModelRc::new(VecModel::from(lyrics)));
        }

        let c = state.flow_center_idx % len;
        app.set_flow_outer_left(state.preview_tracks[wrap_idx(c, -2, len)].clone());
        app.set_flow_inner_left(state.preview_tracks[wrap_idx(c, -1, len)].clone());
        app.set_flow_center(state.preview_tracks[c].clone());
        app.set_flow_inner_right(state.preview_tracks[wrap_idx(c, 1, len)].clone());
        app.set_flow_outer_right(state.preview_tracks[wrap_idx(c, 2, len)].clone());

        let visible = filter_preview_tracks(state, active_nav);
        state.visible_track_cover_urls.clear();
        state.visible_tracks_model.set_vec(visible);
        app.set_all_tracks(ModelRc::new(VecModel::from(state.preview_tracks.clone())));

        if !live_playback {
            let queue_items: Vec<TrackItem> = state
                .preview_queue_ids
                .iter()
                .filter_map(|qid| state.preview_tracks.iter().find(|t| t.id == *qid).cloned())
                .collect();
            app.set_queue_tracks(ModelRc::new(VecModel::from(queue_items)));

            mini.set_current_track(current);
            mini.set_is_playing(state.preview_is_playing);
            mini.set_progress(progress);
            mini.set_current_lyric(active_line);
        }
        return;
    }

    // Live Spotify Catalog Mode
    app.set_filter_chips(ModelRc::new(VecModel::from(chip_models(
        &LIVE_FILTER_CHIPS,
    ))));

    let playlist_items: Vec<PlaylistItem> = state
        .live_playlists
        .iter()
        .enumerate()
        .map(|(idx, pl)| PlaylistItem {
            id: (idx + 1) as i32,
            uri: pl.uri.clone().into(),
            name: pl.name.clone().into(),
            track_count: pl.track_count,
            cover: pl
                .cover_url
                .as_deref()
                .and_then(|u| state.cover_images.get(u))
                .cloned()
                .unwrap_or_default(),
        })
        .collect();
    state.playlists_model.set_vec(playlist_items);

    let album_items: Vec<AlbumItem> = state
        .saved_albums
        .iter()
        .enumerate()
        .map(|(idx, alb)| AlbumItem {
            id: (idx + 1) as i32,
            uri: alb.uri.clone().into(),
            name: alb.name.clone().into(),
            artist: alb.artist.clone().into(),
            release_year: alb.release_year.clone().into(),
            track_count: alb.track_count,
            cover: alb
                .cover_url
                .as_deref()
                .and_then(|u| state.cover_images.get(u))
                .cloned()
                .unwrap_or_default(),
        })
        .collect();
    app.set_saved_albums(ModelRc::new(VecModel::from(album_items)));

    let artist_items: Vec<ArtistItem> = state
        .live_artists
        .iter()
        .map(|art| ArtistItem {
            uri: art.uri.clone().into(),
            name: art.name.clone().into(),
            genre: art.subtitle.clone().into(),
            tracks: 0,
            cover: art
                .cover_url
                .as_deref()
                .and_then(|u| state.cover_images.get(u))
                .cloned()
                .unwrap_or_default(),
        })
        .collect();
    app.set_artists(ModelRc::new(VecModel::from(artist_items)));

    let home_ui: Vec<TrackItem> = state
        .home_tracks
        .iter()
        .map(|t| state.track_to_ui(t))
        .collect();
    let flow_len = home_ui.len();
    if flow_len == 0 {
        app.set_flow_outer_left(TrackItem::default());
        app.set_flow_inner_left(TrackItem::default());
        app.set_flow_center(TrackItem::default());
        app.set_flow_inner_right(TrackItem::default());
        app.set_flow_outer_right(TrackItem::default());
    } else {
        let c = state.flow_center_idx % flow_len;
        app.set_flow_outer_left(home_ui[wrap_idx(c, -2, flow_len)].clone());
        app.set_flow_inner_left(home_ui[wrap_idx(c, -1, flow_len)].clone());
        app.set_flow_center(home_ui[c].clone());
        app.set_flow_inner_right(home_ui[wrap_idx(c, 1, flow_len)].clone());
        app.set_flow_outer_right(home_ui[wrap_idx(c, 2, flow_len)].clone());
    }

    if active_nav == 3 {
        if let Some(pl) = state.active_live_playlist() {
            app.set_active_playlist_name(pl.name.clone().into());
            app.set_active_playlist_uri(pl.uri.clone().into());
            app.set_active_playlist_url(pl.external_url.clone().unwrap_or_default().into());
            app.set_active_playlist_total_tracks(pl.track_count);
        } else {
            app.set_active_playlist_name("Playlists".into());
            app.set_active_playlist_uri("".into());
            app.set_active_playlist_url("".into());
            app.set_active_playlist_total_tracks(0);
        }
    }

    if active_nav == 1 && !state.active_album_uri.is_empty() {
        if let Some(alb) = state
            .saved_albums
            .iter()
            .find(|a| a.uri == state.active_album_uri)
        {
            app.set_active_album_name(alb.name.clone().into());
            app.set_active_album_url(alb.external_url.clone().unwrap_or_default().into());
        } else {
            app.set_active_album_name("Album".into());
            app.set_active_album_url("".into());
        }
    }

    let (visible, visible_cover_urls): (Vec<TrackItem>, Vec<Option<String>>) =
        if !state.search_query.trim().is_empty() {
            (
                state
                    .search_results
                    .iter()
                    .map(|t| state.track_to_ui(t))
                    .collect(),
                state
                    .search_results
                    .iter()
                    .map(|t| t.cover_url.clone())
                    .collect(),
            )
        } else if active_nav == 3 {
            state
                .active_live_playlist()
                .and_then(|pl| state.playlist_tracks_cache.get(&pl.uri))
                .map(|tracks| {
                    (
                        tracks.iter().map(|t| state.track_to_ui(t)).collect(),
                        tracks.iter().map(|t| t.cover_url.clone()).collect(),
                    )
                })
                .unwrap_or_default()
        } else if active_nav == 1 {
            if !state.active_album_uri.is_empty() {
                state
                    .saved_albums
                    .iter()
                    .find(|a| a.uri == state.active_album_uri)
                    .map(|alb| {
                        (
                            alb.tracks.iter().map(|t| state.track_to_ui(t)).collect(),
                            alb.tracks.iter().map(|t| t.cover_url.clone()).collect(),
                        )
                    })
                    .unwrap_or_default()
            } else if state.library_tab == 0 {
                (
                    state
                        .saved_tracks
                        .iter()
                        .map(|t| state.track_to_ui(t))
                        .collect(),
                    state
                        .saved_tracks
                        .iter()
                        .map(|t| t.cover_url.clone())
                        .collect(),
                )
            } else {
                (Vec::new(), Vec::new())
            }
        } else {
            let filtered = spotify_api::filter_home_tracks(
                &state.home_tracks,
                &state.saved_tracks,
                &state.liked_uris,
                state.selected_chip,
            );
            (
                filtered.iter().map(|t| state.track_to_ui(t)).collect(),
                filtered.iter().map(|t| t.cover_url.clone()).collect(),
            )
        };

    state.visible_track_cover_urls = visible_cover_urls;
    state.visible_tracks_model.set_vec(visible);
    app.set_all_tracks(ModelRc::new(VecModel::from(home_ui.clone())));

    // Ensure queued tracks are interned so clicking any queued row plays cleanly.
    let queue_snapshot = state.live_queue.clone();
    let queue_items: Vec<TrackItem> = queue_snapshot
        .into_iter()
        .map(|q| {
            let cat = CatalogTrack {
                uri: q.uri.clone(),
                id: spotify_api::extract_track_id_from_uri(&q.uri)
                    .unwrap_or("")
                    .to_owned(),
                title: q.title,
                artist: q.artist,
                album: q.album,
                album_uri: None,
                category: "Queued".to_owned(),
                duration_secs: q.duration_secs,
                cover_url: q.cover_url,
                external_url: spotify_api::spotify_uri_to_web_url(&q.uri),
                liked: state.liked_uris.contains(&q.uri),
                source_recent: false,
                source_top: false,
                release_year: None,
            };
            let _ = state.intern_track(&cat);
            state.track_to_ui(&cat)
        })
        .collect();
    app.set_queue_tracks(ModelRc::new(VecModel::from(queue_items)));

    if live_playback && !state.active_live_uri.is_empty() {
        let is_liked = state.liked_uris.contains(&state.active_live_uri);
        let mut cur = app.get_current_track();
        if cur.uri.as_str() == state.active_live_uri && cur.liked != is_liked {
            cur.liked = is_liked;
            app.set_current_track(cur);
        }
        let mut mcur = mini.get_current_track();
        if mcur.uri.as_str() == state.active_live_uri && mcur.liked != is_liked {
            mcur.liked = is_liked;
            mini.set_current_track(mcur);
        }
    } else if !live_playback {
        let fallback = home_ui
            .first()
            .cloned()
            .or_else(|| state.saved_tracks.first().map(|t| state.track_to_ui(t)));
        if let Some(track) = fallback {
            app.set_current_track(track.clone());
            app.set_is_playing(false);
            app.set_elapsed_secs(0);
            app.set_elapsed_str("0:00".into());
            app.set_progress(0.0);
            app.set_lyrics(ModelRc::new(VecModel::from(Vec::<LyricLine>::new())));
            mini.set_current_track(track);
            mini.set_is_playing(false);
            mini.set_progress(0.0);
            mini.set_current_lyric("Ready to stream with Lunatify (PC)".into());
        }
    }
}

/// Update only the 5 Cover Flow slots without rebuilding playlists, albums, artists, or track tables.
fn sync_cover_flow_only(app: &AppWindow, state: &AppState) {
    if state.is_live_catalog {
        let len = state.home_tracks.len();
        if len == 0 {
            return;
        }
        let c = state.flow_center_idx % len;
        app.set_flow_outer_left(state.track_to_ui(&state.home_tracks[wrap_idx(c, -2, len)]));
        app.set_flow_inner_left(state.track_to_ui(&state.home_tracks[wrap_idx(c, -1, len)]));
        app.set_flow_center(state.track_to_ui(&state.home_tracks[c]));
        app.set_flow_inner_right(state.track_to_ui(&state.home_tracks[wrap_idx(c, 1, len)]));
        app.set_flow_outer_right(state.track_to_ui(&state.home_tracks[wrap_idx(c, 2, len)]));
    } else {
        let len = state.preview_tracks.len();
        if len == 0 {
            return;
        }
        let c = state.flow_center_idx % len;
        app.set_flow_outer_left(state.preview_tracks[wrap_idx(c, -2, len)].clone());
        app.set_flow_inner_left(state.preview_tracks[wrap_idx(c, -1, len)].clone());
        app.set_flow_center(state.preview_tracks[c].clone());
        app.set_flow_inner_right(state.preview_tracks[wrap_idx(c, 1, len)].clone());
        app.set_flow_outer_right(state.preview_tracks[wrap_idx(c, 2, len)].clone());
    }
}

/// Rebuild only the Up Next queue model without touching other heavy UI lists.
fn sync_queue_only(app: &AppWindow, state: &mut AppState) {
    let queue_snapshot = state.live_queue.clone();
    let queue_items: Vec<TrackItem> = queue_snapshot
        .into_iter()
        .map(|q| {
            let cat = CatalogTrack {
                uri: q.uri.clone(),
                id: spotify_api::extract_track_id_from_uri(&q.uri)
                    .unwrap_or("")
                    .to_owned(),
                title: q.title,
                artist: q.artist,
                album: q.album,
                album_uri: None,
                category: "Queued".to_owned(),
                duration_secs: q.duration_secs,
                cover_url: q.cover_url,
                external_url: spotify_api::spotify_uri_to_web_url(&q.uri),
                liked: state.liked_uris.contains(&q.uri),
                source_recent: false,
                source_top: false,
                release_year: None,
            };
            let _ = state.intern_track(&cat);
            state.track_to_ui(&cat)
        })
        .collect();
    app.set_queue_tracks(ModelRc::new(VecModel::from(queue_items)));
}

/// Patch Like state in-place across visible rows, active track, mini-player, and queue
/// without rebuilding thousands of rows or resetting scroll position.
fn patch_track_like_in_ui(
    app: &AppWindow,
    mini: &MiniPlayerWindow,
    state: &mut AppState,
    uri: &str,
    liked: bool,
) {
    let row_count = state.visible_tracks_model.row_count();
    for row in 0..row_count {
        if let Some(mut item) = state.visible_tracks_model.row_data(row)
            && item.uri.as_str() == uri
            && item.liked != liked
        {
            item.liked = liked;
            state.visible_tracks_model.set_row_data(row, item);
        }
    }

    let mut cur = app.get_current_track();
    if cur.uri.as_str() == uri && cur.liked != liked {
        cur.liked = liked;
        app.set_current_track(cur);
    }
    let mut mcur = mini.get_current_track();
    if mcur.uri.as_str() == uri && mcur.liked != liked {
        mcur.liked = liked;
        mini.set_current_track(mcur);
    }
    if state.live_queue.iter().any(|q| q.uri == uri) {
        sync_queue_only(app, state);
    }
}

/// Patch only UI rows affected by newly decoded cover URLs so scrolling stays at 60 FPS with zero jump.
fn refresh_decoded_covers(
    app: &AppWindow,
    mini: &MiniPlayerWindow,
    state: &mut AppState,
    urls: &HashSet<String>,
) {
    if !state.is_live_catalog || urls.is_empty() {
        return;
    }

    for (row, cover_opt) in state.visible_track_cover_urls.iter().enumerate() {
        if let Some(url) = cover_opt
            && urls.contains(url)
            && let Some(img) = state.cover_images.get(url)
            && let Some(mut item) = state.visible_tracks_model.row_data(row)
        {
            item.cover = img.clone();
            state.visible_tracks_model.set_row_data(row, item);
        }
    }

    for (row, pl) in state.live_playlists.iter().enumerate() {
        if let Some(url) = pl.cover_url.as_deref()
            && urls.contains(url)
            && let Some(img) = state.cover_images.get(url)
            && let Some(mut item) = state.playlists_model.row_data(row)
        {
            item.cover = img.clone();
            state.playlists_model.set_row_data(row, item);
        }
    }

    let touches_home = state
        .home_tracks
        .iter()
        .any(|t| t.cover_url.as_deref().is_some_and(|u| urls.contains(u)));
    if touches_home && !state.home_tracks.is_empty() {
        let home_ui: Vec<TrackItem> = state
            .home_tracks
            .iter()
            .map(|t| state.track_to_ui(t))
            .collect();
        let flow_len = home_ui.len();
        let c = state.flow_center_idx % flow_len;
        app.set_flow_outer_left(home_ui[wrap_idx(c, -2, flow_len)].clone());
        app.set_flow_inner_left(home_ui[wrap_idx(c, -1, flow_len)].clone());
        app.set_flow_center(home_ui[c].clone());
        app.set_flow_inner_right(home_ui[wrap_idx(c, 1, flow_len)].clone());
        app.set_flow_outer_right(home_ui[wrap_idx(c, 2, flow_len)].clone());
        app.set_all_tracks(ModelRc::new(VecModel::from(home_ui)));
    }

    let touches_albums = state
        .saved_albums
        .iter()
        .any(|a| a.cover_url.as_deref().is_some_and(|u| urls.contains(u)));
    if touches_albums {
        let album_items: Vec<AlbumItem> = state
            .saved_albums
            .iter()
            .enumerate()
            .map(|(idx, alb)| AlbumItem {
                id: (idx + 1) as i32,
                uri: alb.uri.clone().into(),
                name: alb.name.clone().into(),
                artist: alb.artist.clone().into(),
                release_year: alb.release_year.clone().into(),
                track_count: alb.track_count,
                cover: alb
                    .cover_url
                    .as_deref()
                    .and_then(|u| state.cover_images.get(u))
                    .cloned()
                    .unwrap_or_default(),
            })
            .collect();
        app.set_saved_albums(ModelRc::new(VecModel::from(album_items)));
    }

    let touches_artists = state
        .live_artists
        .iter()
        .any(|a| a.cover_url.as_deref().is_some_and(|u| urls.contains(u)));
    if touches_artists {
        let artist_items: Vec<ArtistItem> = state
            .live_artists
            .iter()
            .map(|art| ArtistItem {
                uri: art.uri.clone().into(),
                name: art.name.clone().into(),
                genre: art.subtitle.clone().into(),
                tracks: 0,
                cover: art
                    .cover_url
                    .as_deref()
                    .and_then(|u| state.cover_images.get(u))
                    .cloned()
                    .unwrap_or_default(),
            })
            .collect();
        app.set_artists(ModelRc::new(VecModel::from(artist_items)));
    }

    if let Some(active_url) = state.active_live_cover_url.as_deref()
        && urls.contains(active_url)
        && let Some(img) = state.cover_images.get(active_url)
    {
        let mut cur = app.get_current_track();
        cur.cover = img.clone();
        app.set_current_track(cur);
        let mut mcur = mini.get_current_track();
        mcur.cover = img.clone();
        mini.set_current_track(mcur);
    }
}

fn select_preview_track_by_id(state: &mut AppState, track_id: i32) {
    if let Some(idx) = state.preview_tracks.iter().position(|t| t.id == track_id) {
        state.preview_current_idx = idx;
        state.flow_center_idx = idx;
        state.preview_elapsed_secs = 0;
        state.preview_is_playing = true;
    }
}

fn advance_preview_track(state: &mut AppState, step: isize) {
    let len = state.preview_tracks.len();
    if len == 0 {
        return;
    }

    if step > 0 && !state.preview_queue_ids.is_empty() {
        let next_id = state.preview_queue_ids.remove(0);
        select_preview_track_by_id(state, next_id);
        return;
    }

    let next_idx = if state.shuffle_on && len > 1 {
        (state.preview_current_idx + 2) % len
    } else {
        wrap_idx(state.preview_current_idx, step, len)
    };
    state.preview_current_idx = next_idx;
    state.flow_center_idx = next_idx;
    state.preview_elapsed_secs = 0;
    state.preview_is_playing = true;
}

fn live_context_tracks(state: &AppState, active_nav: i32, track_id: i32) -> Vec<CatalogTrack> {
    if !state.search_query.trim().is_empty()
        && state
            .search_results
            .iter()
            .any(|t| state.track_id_by_uri.get(&t.uri) == Some(&track_id))
    {
        return state.search_results.clone();
    }
    if active_nav == 3
        && let Some(tracks) = state
            .active_live_playlist()
            .and_then(|pl| state.playlist_tracks_cache.get(&pl.uri))
        && tracks
            .iter()
            .any(|t| state.track_id_by_uri.get(&t.uri) == Some(&track_id))
    {
        return tracks.clone();
    }
    if active_nav == 1 {
        if !state.active_album_uri.is_empty()
            && let Some(alb) = state
                .saved_albums
                .iter()
                .find(|a| a.uri == state.active_album_uri)
            && alb
                .tracks
                .iter()
                .any(|t| state.track_id_by_uri.get(&t.uri) == Some(&track_id))
        {
            return alb.tracks.clone();
        }
        if state
            .saved_tracks
            .iter()
            .any(|t| state.track_id_by_uri.get(&t.uri) == Some(&track_id))
        {
            return state.saved_tracks.clone();
        }
    }

    let filtered_home = spotify_api::filter_home_tracks(
        &state.home_tracks,
        &state.saved_tracks,
        &state.liked_uris,
        state.selected_chip,
    );
    if filtered_home
        .iter()
        .any(|t| state.track_id_by_uri.get(&t.uri) == Some(&track_id))
    {
        return filtered_home;
    }
    state.home_tracks.clone()
}

fn play_live_track_by_id(
    state: &AppState,
    core: &CoreHandle,
    active_nav: i32,
    track_id: i32,
) {
    let context = live_context_tracks(state, active_nav, track_id);
    if let Some(pos) = context
        .iter()
        .position(|t| state.track_id_by_uri.get(&t.uri) == Some(&track_id))
    {
        let uris: Vec<String> = context.into_iter().map(|t| t.uri).collect();
        core.send(CoreCommand::PlayTrackList {
            uris,
            start_index: pos,
        });
        return;
    }

    if let Some(tr) = state.track_by_id.get(&track_id) {
        core.send(CoreCommand::PlaySpotifyUri(tr.uri.clone()));
    }
}

fn run_interactive(
    covers_dir: &Path,
    sans_font: &str,
    mono_font: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut instance_guard = match desktop::single_instance::SingleInstanceGuard::try_acquire() {
        desktop::single_instance::SingleInstanceAcquire::Primary(guard) => guard,
        desktop::single_instance::SingleInstanceAcquire::AlreadyRunning => {
            tracing::info!("Lunatify is already running; focused existing window");
            return Ok(());
        }
    };

    let cfg = config::load_or_default();
    let initial_theme_id = cfg.theme_id;
    let initial_cache_limit = cfg.cache_limit_mb;
    let initial_audio_bitrate = cfg.audio_bitrate;
    let initial_volume = cfg.volume;
    let initial_client_id = cfg.spotify_client_id.clone();
    let initial_redirect_port = cfg.redirect_port;
    let initial_smtc = cfg.smtc_enabled;
    let initial_tray = cfg.tray_enabled;
    let initial_media_keys = cfg.media_keys_enabled;
    let initial_sidebar_width = cfg.sidebar_width;
    let initial_sidebar_collapsed = cfg.sidebar_collapsed;
    let initial_right_drawer_width = cfg.right_drawer_width;

    let cache_manager = match CacheManager::from_default_dir(initial_cache_limit) {
        Ok(mgr) => mgr,
        Err(err) => {
            tracing::warn!(error = %err, "failed to open default cache dir; falling back to temp dir");
            CacheManager::new(
                std::env::temp_dir().join("lunatify-cache"),
                initial_cache_limit,
            )?
        }
    };
    let initial_usage = cache_manager.measure_usage();

    let preview_catalog = build_catalog(covers_dir);
    let preview_tracks = preview_catalog.tracks;
    let preview_queue_ids = vec![
        preview_tracks[1].id,
        preview_tracks[3].id,
        preview_tracks[5].id,
    ];

    let visible_tracks_model = Rc::new(VecModel::<TrackItem>::default());
    let playlists_model = Rc::new(VecModel::<PlaylistItem>::default());

    let state = Rc::new(RefCell::new(AppState {
        config: cfg.clone(),
        covers_dir: covers_dir.to_path_buf(),
        seeds: preview_catalog.seeds,
        preview_tracks,
        preview_playlists: preview_catalog.playlists,
        preview_albums: preview_catalog.albums,
        preview_artists: preview_catalog.artists,
        preview_queue_ids,
        preview_current_idx: 0,
        preview_elapsed_secs: 45,
        preview_is_playing: true,
        shuffle_on: false,
        repeat_mode: 0,
        selected_chip: 0,
        search_query: String::new(),
        active_playlist_id: 1,
        cache_limit_mb: initial_cache_limit,
        is_live_catalog: false,
        home_tracks: Vec::new(),
        saved_tracks: Vec::new(),
        saved_albums: Vec::new(),
        live_playlists: Vec::new(),
        playlist_tracks_cache: HashMap::new(),
        playlist_tracks_complete: HashSet::new(),
        live_artists: Vec::new(),
        search_results: Vec::new(),
        liked_uris: HashSet::new(),
        live_queue: Vec::new(),
        flow_center_idx: 0,
        library_tab: 0,
        active_album_uri: String::new(),
        next_track_id: 1000,
        track_id_by_uri: HashMap::new(),
        track_by_id: HashMap::new(),
        cover_images: HashMap::new(),
        requested_cover_urls: HashSet::new(),
        pending_cover_repaint_urls: HashSet::new(),
        visible_tracks_model: visible_tracks_model.clone(),
        visible_track_cover_urls: Vec::new(),
        playlists_model: playlists_model.clone(),
        track_list_first_visible: 0,
        track_list_visible_count: 24,
        playlist_list_first_visible: 0,
        playlist_list_visible_count: 30,
        active_live_uri: String::new(),
        active_live_cover_url: None,
        live_lyrics: Vec::new(),
        live_lyrics_kind: None,
        live_active_lyric_idx: -1,
        live_position_ms: 0,
        live_duration_ms: 0,
        live_is_playing: false,
        live_stopped: true,
        main_window_visible: true,
    }));

    let app = AppWindow::new()?;
    let mini = MiniPlayerWindow::new()?;
    app.set_visible_tracks(ModelRc::from(visible_tracks_model));
    app.set_playlists(ModelRc::from(playlists_model));
    let desktop_actions = DesktopActionQueue::new(app.as_weak());
    instance_guard.start_listener(desktop_actions.clone());
    let desktop_bridges: Rc<RefCell<Option<DesktopBridges>>> = Rc::new(RefCell::new(None));
    let core = Rc::new(CoreHandle::spawn(
        app.as_weak(),
        mini.as_weak(),
        cache_manager,
        cfg,
    )?);

    for theme_handle in [app.global::<Theme>(), mini.global::<Theme>()] {
        theme_handle.set_sans_font(sans_font.into());
        theme_handle.set_mono_font(mono_font.into());
        theme_handle.set_theme_id(initial_theme_id);
    }

    app.set_volume(initial_volume);
    app.set_audio_bitrate(initial_audio_bitrate);
    app.set_cache_used_mb(initial_usage.total_mb_rounded());
    app.set_cache_breakdown_text(initial_usage.breakdown_text().into());
    app.set_spotify_client_id(initial_client_id.clone().into());
    app.set_redirect_uri(redirect_uri_for_port(initial_redirect_port).into());
    app.set_smtc_enabled(initial_smtc);
    app.set_tray_enabled(initial_tray);
    app.set_media_keys_enabled(initial_media_keys);
    app.set_sidebar_width(initial_sidebar_width as f32);
    app.set_sidebar_collapsed(initial_sidebar_collapsed);
    app.set_right_drawer_width(initial_right_drawer_width as f32);

    {
        let mut st = state.borrow_mut();
        sync_ui(&app, &mini, &mut st);
    }

    if initial_client_id.trim().is_empty() {
        app.set_auth_state(AuthUiState::SignedOut as i32);
        app.set_user_display_name("Not Signed In".into());
        app.set_auth_badge_text("SIGN IN".into());
        app.set_auth_status_detail(
            "Paste your Spotify Client ID (or open Tutorial) to sign in with Premium.".into(),
        );
        app.set_status_banner("Setup required: enter your Spotify Client ID".into());
        app.set_show_settings(true);
    } else {
        core.send(CoreCommand::RestoreSession {
            client_id: initial_client_id,
            redirect_port: initial_redirect_port,
        });
    }

    let search_debounce_timer = Rc::new(Timer::default());
    let cover_repaint_timer = Rc::new(Timer::default());

    // Coalesced background Core -> Slint UI update dispatcher
    {
        let state = state.clone();
        let core = core.clone();
        let bridges = desktop_bridges.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        let cover_timer = cover_repaint_timer.clone();
        app.on_dispatch_core_updates(move || {
            let updates = core.drain_ui_updates();
            if updates.is_empty() {
                return;
            }
            let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) else {
                return;
            };

            let mut needs_immediate_sync = false;
            let mut needs_cover_repaint = false;
            let mut needs_cover_fetch = false;
            let mut sync_desktop = false;
            let mut desktop_metadata_changed = false;
            let mut force_desktop_timeline = false;

            {
                let mut st = state.borrow_mut();
                for upd in updates {
                    match upd {
                        UiUpdate::CatalogLoading(loading) => {
                            app.set_catalog_loading(loading);
                        }
                        UiUpdate::CatalogLoaded(snapshot) => {
                            st.apply_catalog_snapshot(snapshot);
                            needs_immediate_sync = true;
                            needs_cover_fetch = true;
                        }
                        UiUpdate::CatalogCleared => {
                            st.clear_live_catalog();
                            app.set_catalog_loading(false);
                            app.set_playlist_loading(false);
                            app.set_search_loading(false);
                            app.set_search_status_text("".into());
                            needs_immediate_sync = true;
                            sync_desktop = true;
                            force_desktop_timeline = true;
                        }
                        UiUpdate::PlaylistLoading(loading) => {
                            app.set_playlist_loading(loading);
                        }
                        UiUpdate::PlaylistTracksPage {
                            playlist_uri,
                            mut tracks,
                            total_items,
                            reset,
                            is_done,
                        } => {
                            st.intern_tracks(&mut tracks);
                            if total_items > 0
                                && let Some(pl) = st
                                    .live_playlists
                                    .iter_mut()
                                    .find(|p| p.uri == playlist_uri)
                            {
                                pl.track_count = total_items;
                            }
                            let is_active_pl = app.get_active_nav() == 3
                                && st.search_query.trim().is_empty()
                                && st
                                    .active_live_playlist()
                                    .is_some_and(|p| p.uri == playlist_uri);
                            if is_active_pl && total_items > 0 {
                                app.set_active_playlist_total_tracks(total_items);
                            }

                            if reset {
                                st.playlist_tracks_complete.remove(&playlist_uri);
                                st.playlist_tracks_cache
                                    .insert(playlist_uri.clone(), tracks);
                                needs_immediate_sync = true;
                                needs_cover_fetch = true;
                            } else {
                                let prev_len = st
                                    .playlist_tracks_cache
                                    .get(&playlist_uri)
                                    .map_or(0, Vec::len);
                                if is_active_pl {
                                    for tr in &tracks {
                                        st.visible_track_cover_urls.push(tr.cover_url.clone());
                                        st.visible_tracks_model.push(st.track_to_ui(tr));
                                    }
                                    let cover_horizon = st
                                        .track_list_first_visible
                                        .saturating_add(st.track_list_visible_count)
                                        .saturating_add(COVER_WINDOW_AFTER);
                                    if prev_len < cover_horizon {
                                        needs_cover_fetch = true;
                                    }
                                }
                                st.playlist_tracks_cache
                                    .entry(playlist_uri.clone())
                                    .or_default()
                                    .extend(tracks);
                            }

                            if is_done {
                                st.playlist_tracks_complete.insert(playlist_uri);
                            }
                        }
                        UiUpdate::AlbumTracksLoaded {
                            album_uri,
                            mut tracks,
                        } => {
                            st.intern_tracks(&mut tracks);
                            if let Some(alb) =
                                st.saved_albums.iter_mut().find(|a| a.uri == album_uri)
                            {
                                alb.tracks = tracks;
                            }
                            needs_immediate_sync = true;
                            needs_cover_fetch = true;
                        }
                        UiUpdate::SearchLoading(loading) => {
                            app.set_search_loading(loading);
                        }
                        UiUpdate::SearchResults {
                            query,
                            mut tracks,
                            error,
                        } => {
                            if st.search_query.trim().eq_ignore_ascii_case(query.trim()) {
                                if let Some(err_msg) = error {
                                    st.search_results.clear();
                                    app.set_search_status_text(err_msg.clone().into());
                                    app.set_status_banner(err_msg.into());
                                } else if tracks.is_empty() {
                                    st.search_results.clear();
                                    app.set_search_status_text(
                                        format!("No tracks found on Spotify for \"{query}\"").into(),
                                    );
                                } else {
                                    st.intern_tracks(&mut tracks);
                                    st.search_results = tracks;
                                    app.set_search_status_text("".into());
                                    needs_cover_fetch = true;
                                }
                                needs_immediate_sync = true;
                            }
                        }
                        UiUpdate::TrackLikeUpdated { uri, liked, error } => {
                            st.apply_like_state(&uri, liked);
                            if let Some(err_msg) = error {
                                app.set_status_banner(err_msg.into());
                            }
                            patch_track_like_in_ui(&app, &mini, &mut st, &uri, liked);
                        }
                        UiUpdate::CoverDecoded {
                            url,
                            width,
                            height,
                            rgba,
                        } => {
                            let buf =
                                SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, width, height);
                            let img = slint::Image::from_rgba8(buf);
                            st.cover_images.insert(url.clone(), img);
                            st.pending_cover_repaint_urls.insert(url);
                            st.prune_ram_covers_if_needed();
                            needs_cover_repaint = true;
                        }
                        UiUpdate::LiveTrackChanged { info } => {
                            st.active_live_uri = info.uri.clone();
                            st.active_live_cover_url = info.cover_url.clone();
                            st.live_lyrics.clear();
                            st.live_lyrics_kind = None;
                            st.live_active_lyric_idx = -1;
                            st.live_position_ms = 0;
                            st.live_duration_ms = info.duration_ms;
                            st.live_is_playing = true;
                            st.live_stopped = false;

                            let dur_secs = (info.duration_ms / 1000) as i32;
                            let dur_str = format_secs(dur_secs);
                            let liked = st.liked_uris.contains(&info.uri);
                            let cached_cover = info
                                .cover_url
                                .as_deref()
                                .and_then(|u| st.cover_images.get(u))
                                .cloned()
                                .unwrap_or_default();

                            let track_id = if let Some(&id) = st.track_id_by_uri.get(&info.uri) {
                                id
                            } else {
                                -1
                            };

                            let mut tr = app.get_current_track();
                            tr.id = track_id;
                            tr.uri = info.uri.clone().into();
                            tr.title = info.title.into();
                            tr.artist = info.artist.into();
                            tr.album = info.album.into();
                            tr.category = "Spotify".into();
                            tr.duration_secs = dur_secs;
                            tr.duration_str = dur_str.into();
                            tr.liked = liked;
                            if cached_cover.size().width > 0 {
                                tr.cover = cached_cover;
                            } else {
                                tr.cover = slint::Image::default();
                            }

                            app.set_current_track(tr.clone());
                            app.set_live_playback_active(true);
                            app.set_connect_device_label("Playing: Lunatify (PC)".into());
                            app.set_elapsed_secs(0);
                            app.set_elapsed_str("0:00".into());
                            app.set_progress(0.0);
                            app.set_active_lyric_index(0);
                            app.set_lyrics_state(2);
                            app.set_lyrics_badge("SYNCING...".into());
                            app.set_lyrics_status_text("Fetching synced lyrics from LRCLIB...".into());
                            app.set_lyrics(ModelRc::new(VecModel::from(Vec::<LyricLine>::new())));

                            mini.set_current_track(tr);
                            mini.set_progress(0.0);
                            mini.set_current_lyric("Loading lyrics...".into());
                            sync_desktop = true;
                            desktop_metadata_changed = true;
                            force_desktop_timeline = true;
                        }
                        UiUpdate::LivePositionTick {
                            position_ms,
                            duration_ms,
                            is_playing,
                            stopped,
                        } => {
                            let state_changed =
                                st.live_is_playing != is_playing || st.live_stopped != stopped;
                            let prev_elapsed_secs = (st.live_position_ms / 1000) as i32;
                            st.live_position_ms = position_ms;
                            if duration_ms > 0 {
                                st.live_duration_ms = duration_ms;
                            }
                            st.live_is_playing = is_playing;
                            st.live_stopped = stopped;

                            let effective_dur = st.live_duration_ms;
                            let elapsed_secs = (position_ms / 1000) as i32;
                            let progress = if effective_dur > 0 {
                                (position_ms as f32 / effective_dur as f32).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };

                            if state_changed || app.get_is_playing() != is_playing {
                                app.set_is_playing(is_playing);
                            }
                            if elapsed_secs != prev_elapsed_secs || state_changed {
                                app.set_elapsed_secs(elapsed_secs);
                                app.set_elapsed_str(format_secs(elapsed_secs).into());
                            }
                            app.set_progress(progress);

                            if app.get_mini_player_open() || state_changed {
                                mini.set_is_playing(is_playing);
                                mini.set_progress(progress);
                            }

                            if st.live_lyrics_kind == Some(LyricsKind::Synced)
                                && !st.live_lyrics.is_empty()
                            {
                                let next_idx = active_lyric_index_ms(&st.live_lyrics, position_ms);
                                if next_idx != st.live_active_lyric_idx {
                                    st.live_active_lyric_idx = next_idx;
                                    app.set_active_lyric_index(next_idx);
                                    if let Some(line) = st.live_lyrics.get(next_idx as usize) {
                                        mini.set_current_lyric(line.text.clone().into());
                                    }
                                }
                            }

                            sync_desktop = true;
                            if state_changed {
                                force_desktop_timeline = true;
                            }
                        }
                        UiUpdate::LyricsLoading { track_uri } => {
                            if track_uri == st.active_live_uri {
                                st.live_lyrics.clear();
                                st.live_lyrics_kind = None;
                                st.live_active_lyric_idx = -1;
                                app.set_lyrics_state(2);
                                app.set_lyrics_badge("SYNCING...".into());
                                app.set_lyrics_status_text(
                                    "Fetching synced lyrics from LRCLIB...".into(),
                                );
                                app.set_lyrics(ModelRc::new(VecModel::from(Vec::<LyricLine>::new())));
                                mini.set_current_lyric("Loading lyrics...".into());
                            }
                        }
                        UiUpdate::LyricsLoaded { track_uri, lyrics } => {
                            if track_uri != st.active_live_uri {
                                continue;
                            }
                            st.live_lyrics_kind = Some(lyrics.kind);
                            st.live_lyrics = lyrics.lines;
                            st.live_active_lyric_idx = -1;

                            match lyrics.kind {
                                LyricsKind::Synced => {
                                    let idx = active_lyric_index_ms(&st.live_lyrics, st.live_position_ms);
                                    st.live_active_lyric_idx = idx;
                                    app.set_lyrics_state(0);
                                    app.set_lyrics_badge("LRCLIB SYNCED".into());
                                    app.set_lyrics_status_text("".into());
                                    app.set_lyrics(parsed_lyrics_to_ui(&st.live_lyrics));
                                    app.set_active_lyric_index(idx);
                                    let strip = st
                                        .live_lyrics
                                        .get(idx as usize)
                                        .map(|l| l.text.as_str())
                                        .unwrap_or("Synced lyrics ready");
                                    mini.set_current_lyric(strip.into());
                                }
                                LyricsKind::Plain => {
                                    app.set_lyrics_state(1);
                                    app.set_lyrics_badge("LRCLIB PLAIN".into());
                                    app.set_lyrics_status_text("".into());
                                    app.set_lyrics(parsed_lyrics_to_ui(&st.live_lyrics));
                                    app.set_active_lyric_index(0);
                                    mini.set_current_lyric("Unsynced lyrics available".into());
                                }
                                LyricsKind::Instrumental => {
                                    app.set_lyrics_state(3);
                                    app.set_lyrics_badge("INSTRUMENTAL".into());
                                    app.set_lyrics_status_text("Instrumental track".into());
                                    app.set_lyrics(ModelRc::new(VecModel::from(Vec::<LyricLine>::new())));
                                    app.set_active_lyric_index(0);
                                    mini.set_current_lyric("Instrumental track".into());
                                }
                            }
                        }
                        UiUpdate::LyricsUnavailable { track_uri, message } => {
                            if track_uri != st.active_live_uri {
                                continue;
                            }
                            st.live_lyrics.clear();
                            st.live_lyrics_kind = None;
                            st.live_active_lyric_idx = -1;
                            app.set_lyrics_state(3);
                            app.set_lyrics_badge("NO LYRICS".into());
                            app.set_lyrics_status_text(message.into());
                            app.set_lyrics(ModelRc::new(VecModel::from(Vec::<LyricLine>::new())));
                            app.set_active_lyric_index(0);
                            mini.set_current_lyric("Lyrics not available".into());
                        }
                        UiUpdate::LiveQueueUpdated(queue) => {
                            st.live_queue = queue;
                            sync_queue_only(&app, &mut st);
                        }
                    }
                }

                if needs_cover_fetch {
                    let missing = st.collect_missing_covers(app.get_active_nav());
                    if !missing.is_empty() {
                        core.send(CoreCommand::FetchCovers(missing));
                    }
                }
                if needs_immediate_sync {
                    st.pending_cover_repaint_urls.clear();
                    sync_ui(&app, &mini, &mut st);
                }
                if sync_desktop || needs_immediate_sync {
                    sync_desktop_now_playing(
                        &st,
                        &app,
                        &mut bridges.borrow_mut(),
                        desktop_metadata_changed || needs_immediate_sync,
                        force_desktop_timeline,
                    );
                }
            }

            if needs_cover_repaint && !needs_immediate_sync {
                let state_cl = state.clone();
                let app_cl = app_weak.clone();
                let mini_cl = mini_weak.clone();
                cover_timer.start(
                    TimerMode::SingleShot,
                    Duration::from_millis(COVER_REPAINT_COALESCE_MS),
                    move || {
                        if let (Some(app), Some(mini)) = (app_cl.upgrade(), mini_cl.upgrade()) {
                            let mut st = state_cl.borrow_mut();
                            let pending = std::mem::take(&mut st.pending_cover_repaint_urls);
                            refresh_decoded_covers(&app, &mini, &mut st, &pending);
                        }
                    },
                );
            }
        });
    }

    // OS Desktop Actions dispatcher (Windows SMTC, System Tray, and Global Hotkeys)
    {
        let state = state.clone();
        let core = core.clone();
        let bridges = desktop_bridges.clone();
        let actions_queue = desktop_actions.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_dispatch_desktop_actions(move || {
            let actions = actions_queue.drain();
            if actions.is_empty() {
                return;
            }
            let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) else {
                return;
            };

            for action in actions {
                match action {
                    DesktopAction::Play => {
                        if app.get_connect_ready() {
                            core.send(CoreCommand::PlaybackPlay);
                        } else {
                            let mut st = state.borrow_mut();
                            if !st.is_live_catalog {
                                st.preview_is_playing = true;
                                sync_ui(&app, &mini, &mut st);
                                sync_desktop_now_playing(&st, &app, &mut bridges.borrow_mut(), true, true);
                            }
                        }
                    }
                    DesktopAction::Pause | DesktopAction::Stop => {
                        if app.get_connect_ready() {
                            core.send(CoreCommand::PlaybackPause);
                        } else {
                            let mut st = state.borrow_mut();
                            if !st.is_live_catalog {
                                st.preview_is_playing = false;
                                sync_ui(&app, &mini, &mut st);
                                sync_desktop_now_playing(&st, &app, &mut bridges.borrow_mut(), true, true);
                            }
                        }
                    }
                    DesktopAction::TogglePlay => {
                        app.invoke_toggle_play();
                    }
                    DesktopAction::Next => {
                        app.invoke_next_track();
                    }
                    DesktopAction::Prev => {
                        app.invoke_prev_track();
                    }
                    DesktopAction::SeekMs(ms) => {
                        if app.get_live_playback_active() {
                            core.send(CoreCommand::PlaybackSeekMs(ms));
                        } else {
                            let mut st = state.borrow_mut();
                            if !st.is_live_catalog {
                                let dur = st.preview_tracks[st.preview_current_idx].duration_secs;
                                st.preview_elapsed_secs = ((ms / 1000) as i32).clamp(0, dur);
                                sync_ui(&app, &mini, &mut st);
                                sync_desktop_now_playing(&st, &app, &mut bridges.borrow_mut(), true, true);
                            }
                        }
                    }
                    DesktopAction::SeekRelativeMs(delta_ms) => {
                        if app.get_live_playback_active() {
                            core.send(CoreCommand::PlaybackSeekRelativeMs(delta_ms));
                        } else {
                            let mut st = state.borrow_mut();
                            if !st.is_live_catalog {
                                let dur = st.preview_tracks[st.preview_current_idx].duration_secs;
                                let delta_secs = (delta_ms / 1000) as i32;
                                st.preview_elapsed_secs =
                                    st.preview_elapsed_secs.saturating_add(delta_secs).clamp(0, dur);
                                sync_ui(&app, &mini, &mut st);
                                sync_desktop_now_playing(&st, &app, &mut bridges.borrow_mut(), true, true);
                            }
                        }
                    }
                    DesktopAction::ShowWindow => {
                        let mut st = state.borrow_mut();
                        show_and_focus_main_window(&app, &mut st);
                    }
                    DesktopAction::ToggleWindow => {
                        let mut st = state.borrow_mut();
                        if st.main_window_visible {
                            let _ = app.hide();
                            st.main_window_visible = false;
                        } else {
                            show_and_focus_main_window(&app, &mut st);
                        }
                    }
                    DesktopAction::ToggleMiniPlayer => {
                        app.invoke_toggle_mini_player();
                    }
                    DesktopAction::QuitApp => {
                        let mut st = state.borrow_mut();
                        perform_clean_quit(&app, &mini, &mut st, &core, &mut bridges.borrow_mut());
                        return;
                    }
                }
            }
        });
    }

    // Play specific track
    {
        let state = state.clone();
        let core = core.clone();
        let bridges = desktop_bridges.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_play_track(move |id| {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let mut st = state.borrow_mut();
                if st.is_live_catalog {
                    let active_nav = app.get_active_nav();
                    if let Some(pos) = st
                        .home_tracks
                        .iter()
                        .position(|t| st.track_id_by_uri.get(&t.uri) == Some(&id))
                    {
                        st.flow_center_idx = pos;
                        sync_cover_flow_only(&app, &st);
                    }
                    // Optimistic UI feedback so track click feels instantaneous before librespot buffers.
                    if let Some(tr_cat) = st.track_by_id.get(&id).cloned() {
                        let ui_tr = st.track_to_ui(&tr_cat);
                        app.set_current_track(ui_tr.clone());
                        app.set_is_playing(true);
                        app.set_elapsed_secs(0);
                        app.set_elapsed_str("0:00".into());
                        app.set_progress(0.0);
                        if app.get_mini_player_open() {
                            mini.set_current_track(ui_tr);
                            mini.set_is_playing(true);
                            mini.set_progress(0.0);
                        }
                    }
                    play_live_track_by_id(&st, &core, active_nav, id);
                } else {
                    select_preview_track_by_id(&mut st, id);
                    sync_ui(&app, &mini, &mut st);
                    sync_desktop_now_playing(&st, &app, &mut bridges.borrow_mut(), true, true);
                }
            }
        });
    }

    // Toggle play/pause (App + Mini)
    {
        let state = state.clone();
        let core = core.clone();
        let bridges = desktop_bridges.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_toggle_play(move || {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                if app.get_connect_ready() {
                    if app.get_live_playback_active() {
                        let next_playing = !app.get_is_playing();
                        app.set_is_playing(next_playing);
                        if app.get_mini_player_open() {
                            mini.set_is_playing(next_playing);
                        }
                    }
                    core.send(CoreCommand::PlaybackTogglePlay);
                } else {
                    let mut st = state.borrow_mut();
                    if !st.is_live_catalog {
                        st.preview_is_playing = !st.preview_is_playing;
                        sync_ui(&app, &mini, &mut st);
                        sync_desktop_now_playing(&st, &app, &mut bridges.borrow_mut(), true, true);
                    } else {
                        app.set_status_banner(
                            "Open Settings and click Authorize Audio (or pair Lunatify (PC)) to stream".into(),
                        );
                    }
                }
            }
        });
    }
    {
        let app_weak = app.as_weak();
        mini.on_toggle_play(move || {
            if let Some(app) = app_weak.upgrade() {
                app.invoke_toggle_play();
            }
        });
    }

    // Next / Prev (App + Mini)
    {
        let state = state.clone();
        let core = core.clone();
        let bridges = desktop_bridges.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_next_track(move || {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                if app.get_connect_ready() {
                    core.send(CoreCommand::PlaybackNext);
                } else {
                    let mut st = state.borrow_mut();
                    if !st.is_live_catalog {
                        advance_preview_track(&mut st, 1);
                        sync_ui(&app, &mini, &mut st);
                        sync_desktop_now_playing(&st, &app, &mut bridges.borrow_mut(), true, true);
                        trigger_cover_flow_glide(&app, 1);
                    }
                }
            }
        });
    }
    {
        let app_weak = app.as_weak();
        mini.on_next_track(move || {
            if let Some(app) = app_weak.upgrade() {
                app.invoke_next_track();
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let bridges = desktop_bridges.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_prev_track(move || {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                if app.get_connect_ready() {
                    core.send(CoreCommand::PlaybackPrev);
                } else {
                    let mut st = state.borrow_mut();
                    if !st.is_live_catalog {
                        let glided = if st.preview_elapsed_secs > 5 {
                            st.preview_elapsed_secs = 0;
                            false
                        } else {
                            advance_preview_track(&mut st, -1);
                            true
                        };
                        sync_ui(&app, &mini, &mut st);
                        sync_desktop_now_playing(&st, &app, &mut bridges.borrow_mut(), true, true);
                        if glided {
                            trigger_cover_flow_glide(&app, -1);
                        }
                    }
                }
            }
        });
    }
    {
        let app_weak = app.as_weak();
        mini.on_prev_track(move || {
            if let Some(app) = app_weak.upgrade() {
                app.invoke_prev_track();
            }
        });
    }

    // Seek (App + Mini + Lyric line)
    {
        let state = state.clone();
        let core = core.clone();
        let bridges = desktop_bridges.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_seek_to(move |frac| {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                if app.get_live_playback_active() {
                    core.send(CoreCommand::PlaybackSeekFraction(frac));
                } else {
                    let mut st = state.borrow_mut();
                    if !st.is_live_catalog {
                        let dur = st.preview_tracks[st.preview_current_idx].duration_secs;
                        st.preview_elapsed_secs =
                            ((dur as f32) * frac.clamp(0.0, 1.0)).round() as i32;
                        sync_ui(&app, &mini, &mut st);
                        sync_desktop_now_playing(&st, &app, &mut bridges.borrow_mut(), true, true);
                    }
                }
            }
        });
    }
    {
        let app_weak = app.as_weak();
        mini.on_seek_to(move |frac| {
            if let Some(app) = app_weak.upgrade() {
                app.invoke_seek_to(frac);
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let bridges = desktop_bridges.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_seek_lyric(move |ms| {
            if ms < 0 {
                return;
            }
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                if app.get_live_playback_active() {
                    core.send(CoreCommand::PlaybackSeekMs(ms as u32));
                } else {
                    let mut st = state.borrow_mut();
                    if !st.is_live_catalog {
                        st.preview_elapsed_secs = ms / 1000;
                        sync_ui(&app, &mini, &mut st);
                        sync_desktop_now_playing(&st, &app, &mut bridges.borrow_mut(), true, true);
                    }
                }
            }
        });
    }

    // Volume
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        app.on_set_volume(move |v| {
            let clamped = v.clamp(0.0, 1.0);
            state.borrow_mut().config.volume = clamped;
            if let Some(app) = app_weak.upgrade() {
                app.set_volume(clamped);
            }
            core.send(CoreCommand::PlaybackSetVolume(clamped));
        });
    }

    // Like / Unlike (App + Mini)
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_toggle_like(move |id| {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let mut st = state.borrow_mut();
                if st.is_live_catalog {
                    let target_uri = st
                        .track_by_id
                        .get(&id)
                        .map(|t| t.uri.clone())
                        .or_else(|| {
                            let cur_uri = app.get_current_track().uri.to_string();
                            (!cur_uri.is_empty()).then_some(cur_uri)
                        });
                    if let Some(uri) = target_uri {
                        let target_liked = !st.liked_uris.contains(&uri);
                        st.apply_like_state(&uri, target_liked);
                        patch_track_like_in_ui(&app, &mini, &mut st, &uri, target_liked);
                        core.send(CoreCommand::SetTrackLiked {
                            uri,
                            liked: target_liked,
                        });
                    }
                } else {
                    if let Some(tr) = st.preview_tracks.iter_mut().find(|t| t.id == id) {
                        tr.liked = !tr.liked;
                    }
                    sync_ui(&app, &mini, &mut st);
                }
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        mini.on_toggle_like(move || {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let mut st = state.borrow_mut();
                if st.is_live_catalog {
                    let uri = app.get_current_track().uri.to_string();
                    if !uri.is_empty() {
                        let target_liked = !st.liked_uris.contains(&uri);
                        st.apply_like_state(&uri, target_liked);
                        patch_track_like_in_ui(&app, &mini, &mut st, &uri, target_liked);
                        core.send(CoreCommand::SetTrackLiked {
                            uri,
                            liked: target_liked,
                        });
                    }
                } else {
                    let idx = st.preview_current_idx;
                    st.preview_tracks[idx].liked = !st.preview_tracks[idx].liked;
                    sync_ui(&app, &mini, &mut st);
                }
            }
        });
    }

    // Shuffle & Repeat
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_toggle_shuffle(move || {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let mut st = state.borrow_mut();
                st.shuffle_on = !st.shuffle_on;
                let next = st.shuffle_on;
                app.set_shuffle_on(next);
                if !st.is_live_catalog {
                    sync_ui(&app, &mini, &mut st);
                }
                if app.get_connect_ready() {
                    core.send(CoreCommand::PlaybackSetShuffle(next));
                }
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_cycle_repeat(move || {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let mut st = state.borrow_mut();
                st.repeat_mode = (st.repeat_mode + 1) % 3;
                let mode = st.repeat_mode;
                app.set_repeat_mode(mode);
                if !st.is_live_catalog {
                    sync_ui(&app, &mini, &mut st);
                }
                if app.get_connect_ready() {
                    core.send(CoreCommand::PlaybackSetRepeatMode(mode));
                }
            }
        });
    }

    // Filter chips, Search (250ms debounce), Spotify URI submit, Nav, Library, Albums, Artists, Playlists
    {
        let state = state.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_select_chip(move |chip| {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let mut st = state.borrow_mut();
                st.selected_chip = chip;
                sync_ui(&app, &mini, &mut st);
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        let debounce_timer = search_debounce_timer.clone();
        app.on_search_changed(move |q| {
            let query_str = q.to_string();
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let Some(mini) = mini_weak.upgrade() else {
                return;
            };
            let is_live = {
                let mut st = state.borrow_mut();
                st.search_query = query_str.clone();
                if query_str.trim().is_empty() {
                    st.search_results.clear();
                    app.set_search_loading(false);
                    app.set_search_status_text("".into());
                    sync_ui(&app, &mini, &mut st);
                    if st.is_live_catalog {
                        core.send(CoreCommand::CancelSearch);
                    }
                    debounce_timer.stop();
                    return;
                }
                if player::parse_spotify_uri(&query_str).is_some() {
                    st.search_results.clear();
                    app.set_search_loading(false);
                    app.set_search_status_text("Press Enter to play Spotify URI / URL directly.".into());
                    sync_ui(&app, &mini, &mut st);
                    debounce_timer.stop();
                    return;
                }
                st.is_live_catalog
            };

            if is_live {
                {
                    let mut st = state.borrow_mut();
                    sync_ui(&app, &mini, &mut st);
                }
                let app_cl = app_weak.clone();
                let core_cl = core.clone();
                debounce_timer.start(
                    TimerMode::SingleShot,
                    Duration::from_millis(SEARCH_DEBOUNCE_MS),
                    move || {
                        if let Some(app) = app_cl.upgrade() {
                            let current_q = app.get_search_query().to_string();
                            let trimmed = current_q.trim().to_owned();
                            if !trimmed.is_empty() && player::parse_spotify_uri(&trimmed).is_none() {
                                core_cl.send(CoreCommand::SearchCatalog(trimmed));
                            }
                        }
                    },
                );
            } else {
                let mut st = state.borrow_mut();
                sync_ui(&app, &mini, &mut st);
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        let debounce_timer = search_debounce_timer.clone();
        app.on_submit_search(move |q| {
            debounce_timer.stop();
            let query = q.to_string();
            if player::parse_spotify_uri(&query).is_some() {
                core.send(CoreCommand::PlaySpotifyUri(query));
                if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                    app.set_search_query("".into());
                    app.set_search_status_text("".into());
                    let mut st = state.borrow_mut();
                    st.search_query.clear();
                    sync_ui(&app, &mini, &mut st);
                }
            } else if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let is_live = {
                    let mut st = state.borrow_mut();
                    st.search_query = query.clone();
                    sync_ui(&app, &mini, &mut st);
                    st.is_live_catalog
                };
                if is_live && !query.trim().is_empty() {
                    core.send(CoreCommand::SearchCatalog(query));
                }
            }
        });
    }
    {
        let core = core.clone();
        app.on_transfer_playback_here(move || {
            core.send(CoreCommand::TransferPlaybackHere);
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        app.on_sidebar_layout_changed(move |width_px, collapsed| {
            let clamped = width_px.clamp(config::MIN_SIDEBAR_WIDTH, config::MAX_SIDEBAR_WIDTH);
            let cfg_snapshot = {
                let mut st = state.borrow_mut();
                st.config.sidebar_width = clamped;
                st.config.sidebar_collapsed = collapsed;
                st.config.clone()
            };
            core.send(CoreCommand::SaveConfig(cfg_snapshot));
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        app.on_right_drawer_width_changed(move |width_px| {
            let clamped = width_px.clamp(
                config::MIN_RIGHT_DRAWER_WIDTH,
                config::MAX_RIGHT_DRAWER_WIDTH,
            );
            let cfg_snapshot = {
                let mut st = state.borrow_mut();
                st.config.right_drawer_width = clamped;
                st.config.clone()
            };
            core.send(CoreCommand::SaveConfig(cfg_snapshot));
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_select_playlist(move |pl_id| {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let (load_cmd, missing_covers) = {
                    let mut st = state.borrow_mut();
                    st.active_playlist_id = pl_id;
                    st.track_list_first_visible = 0;
                    app.set_track_table_content_y(0.0);
                    let cmd = if st.is_live_catalog {
                        st.active_live_playlist().and_then(|pl| {
                            if st.playlist_tracks_complete.contains(&pl.uri) {
                                None
                            } else {
                                Some(CoreCommand::LoadPlaylistTracks {
                                    playlist_id: pl.id.clone(),
                                    playlist_uri: pl.uri.clone(),
                                })
                            }
                        })
                    } else {
                        None
                    };
                    if cmd.is_none() {
                        app.set_playlist_loading(false);
                    }
                    sync_ui(&app, &mini, &mut st);
                    let missing = if st.is_live_catalog {
                        st.collect_missing_covers(3)
                    } else {
                        Vec::new()
                    };
                    (cmd, missing)
                };
                if let Some(cmd) = load_cmd {
                    core.send(cmd);
                }
                if !missing_covers.is_empty() {
                    core.send(CoreCommand::FetchCovers(missing_covers));
                }
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        app.on_track_list_scrolled(move |first_row, visible_count| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let missing = {
                let mut st = state.borrow_mut();
                st.track_list_first_visible = first_row.max(0) as usize;
                st.track_list_visible_count = visible_count.clamp(12, 80) as usize;
                if st.is_live_catalog {
                    st.collect_missing_covers(app.get_active_nav())
                } else {
                    Vec::new()
                }
            };
            if !missing.is_empty() {
                core.send(CoreCommand::FetchCovers(missing));
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        app.on_playlist_list_scrolled(move |first_row, visible_count| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let missing = {
                let mut st = state.borrow_mut();
                st.playlist_list_first_visible = first_row.max(0) as usize;
                st.playlist_list_visible_count = visible_count.clamp(12, 80) as usize;
                if st.is_live_catalog {
                    st.collect_missing_covers(app.get_active_nav())
                } else {
                    Vec::new()
                }
            };
            if !missing.is_empty() {
                core.send(CoreCommand::FetchCovers(missing));
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_nav_changed(move |nav| {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let missing = {
                    let mut st = state.borrow_mut();
                    if nav != 1 {
                        st.active_album_uri.clear();
                    }
                    st.track_list_first_visible = 0;
                    app.set_track_table_content_y(0.0);
                    sync_ui(&app, &mini, &mut st);
                    if st.is_live_catalog {
                        st.collect_missing_covers(nav)
                    } else {
                        Vec::new()
                    }
                };
                if !missing.is_empty() {
                    core.send(CoreCommand::FetchCovers(missing));
                }
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_select_library_tab(move |tab| {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let missing = {
                    let mut st = state.borrow_mut();
                    st.library_tab = tab;
                    st.active_album_uri.clear();
                    st.track_list_first_visible = 0;
                    app.set_track_table_content_y(0.0);
                    sync_ui(&app, &mini, &mut st);
                    if st.is_live_catalog {
                        st.collect_missing_covers(1)
                    } else {
                        Vec::new()
                    }
                };
                if !missing.is_empty() {
                    core.send(CoreCommand::FetchCovers(missing));
                }
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_select_album(move |uri_or_name| {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let key = uri_or_name.to_string();
                let (load_cmd, missing) = {
                    let mut st = state.borrow_mut();
                    st.track_list_first_visible = 0;
                    app.set_track_table_content_y(0.0);
                    let cmd = if st.is_live_catalog {
                        st.active_album_uri = key.clone();
                        st.saved_albums
                            .iter()
                            .find(|a| a.uri == key)
                            .and_then(|alb| {
                                if (alb.track_count as usize) > alb.tracks.len()
                                    || alb.tracks.is_empty()
                                {
                                    Some(CoreCommand::LoadAlbumTracks { album: alb.clone() })
                                } else {
                                    None
                                }
                            })
                    } else {
                        st.active_album_uri = key;
                        None
                    };
                    sync_ui(&app, &mini, &mut st);
                    let missing = if st.is_live_catalog {
                        st.collect_missing_covers(1)
                    } else {
                        Vec::new()
                    };
                    (cmd, missing)
                };
                if let Some(cmd) = load_cmd {
                    core.send(cmd);
                }
                if !missing.is_empty() {
                    core.send(CoreCommand::FetchCovers(missing));
                }
            }
        });
    }
    {
        let state = state.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_close_album(move || {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let mut st = state.borrow_mut();
                st.active_album_uri.clear();
                st.track_list_first_visible = 0;
                app.set_track_table_content_y(0.0);
                sync_ui(&app, &mini, &mut st);
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_select_artist(move |uri, name| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let Some(mini) = mini_weak.upgrade() else {
                return;
            };
            let uri_str = uri.to_string();
            let name_str = name.to_string();
            let is_live = state.borrow().is_live_catalog;
            if is_live && app.get_connect_ready() && !uri_str.is_empty() {
                core.send(CoreCommand::PlaySpotifyUri(uri_str));
                app.set_status_banner(format!("Playing artist: {name_str}").into());
            } else {
                app.set_search_query(name_str.clone().into());
                let mut st = state.borrow_mut();
                st.search_query = name_str.clone();
                sync_ui(&app, &mini, &mut st);
                if is_live && !name_str.trim().is_empty() {
                    core.send(CoreCommand::SearchCatalog(name_str));
                }
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_play_context_uri(move |uri| {
            let uri_str = uri.to_string();
            if player::parse_spotify_uri(&uri_str).is_some() {
                core.send(CoreCommand::PlaySpotifyUri(uri_str));
            } else if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let mut st = state.borrow_mut();
                if !st.is_live_catalog {
                    let first_id = st.preview_tracks.first().map(|t| t.id).unwrap_or(1);
                    select_preview_track_by_id(&mut st, first_id);
                    sync_ui(&app, &mini, &mut st);
                }
            }
        });
    }
    {
        let app_weak = app.as_weak();
        app.on_open_in_spotify(move |raw| {
            let Some(url) = spotify_api::spotify_uri_to_web_url(&raw) else {
                if let Some(app) = app_weak.upgrade() {
                    app.set_status_banner("Invalid Spotify URL".into());
                }
                return;
            };
            let res = desktop::open_external_url(&url);
            if let Some(app) = app_weak.upgrade() {
                app.set_status_banner(
                    match res {
                        Ok(()) => "Opened in Spotify".to_owned(),
                        Err(err) => format!("Could not open browser: {err}"),
                    }
                    .into(),
                );
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        app.on_refresh_catalog(move || {
            let is_live = {
                let mut st = state.borrow_mut();
                st.requested_cover_urls.clear();
                st.playlist_tracks_complete.clear();
                st.is_live_catalog
            };
            if is_live {
                core.send(CoreCommand::RefreshCatalog);
            }
        });
    }

    // Cover Flow navigation with smooth glide
    {
        let state = state.clone();
        let app_weak = app.as_weak();
        app.on_step_cover_flow(move |dir| {
            if let Some(app) = app_weak.upgrade() {
                let mut st = state.borrow_mut();
                let len = if st.is_live_catalog {
                    st.home_tracks.len()
                } else {
                    st.preview_tracks.len()
                };
                if len > 0 {
                    st.flow_center_idx = wrap_idx(st.flow_center_idx, dir as isize, len);
                    sync_cover_flow_only(&app, &st);
                    trigger_cover_flow_glide(&app, dir);
                }
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_center_cover_flow(move |id| {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let mut st = state.borrow_mut();
                let prev_center = st.flow_center_idx;
                if st.is_live_catalog {
                    if let Some(pos) = st
                        .home_tracks
                        .iter()
                        .position(|t| st.track_id_by_uri.get(&t.uri) == Some(&id))
                    {
                        st.flow_center_idx = pos;
                        let uris: Vec<String> =
                            st.home_tracks.iter().map(|t| t.uri.clone()).collect();
                        core.send(CoreCommand::PlayTrackList {
                            uris,
                            start_index: pos,
                        });
                    }
                    let dir = if st.flow_center_idx >= prev_center {
                        1
                    } else {
                        -1
                    };
                    sync_cover_flow_only(&app, &st);
                    trigger_cover_flow_glide(&app, dir);
                } else {
                    select_preview_track_by_id(&mut st, id);
                    let dir = if st.flow_center_idx >= prev_center {
                        1
                    } else {
                        -1
                    };
                    sync_ui(&app, &mini, &mut st);
                    trigger_cover_flow_glide(&app, dir);
                }
            }
        });
    }

    // Queue management
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_add_to_queue(move |id| {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let mut st = state.borrow_mut();
                if st.is_live_catalog {
                    if let Some(tr) = st.track_by_id.get(&id).cloned() {
                        core.send(CoreCommand::QueueAddUri(QueuedSpotifyTrack {
                            uri: tr.uri,
                            title: tr.title,
                            artist: tr.artist,
                            album: tr.album,
                            duration_secs: tr.duration_secs,
                            cover_url: tr.cover_url,
                        }));
                    }
                } else {
                    st.preview_queue_ids.push(id);
                    app.set_status_banner("Added track to Queue".into());
                    sync_ui(&app, &mini, &mut st);
                }
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_remove_from_queue(move |idx| {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let mut st = state.borrow_mut();
                if st.is_live_catalog {
                    if idx >= 0 {
                        core.send(CoreCommand::QueueRemoveAt(idx as usize));
                    }
                } else {
                    if (idx as usize) < st.preview_queue_ids.len() {
                        st.preview_queue_ids.remove(idx as usize);
                    }
                    sync_ui(&app, &mini, &mut st);
                }
            }
        });
    }

    // Bounded Cache Controls
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        app.on_set_cache_limit(move |limit| {
            if let Some(app) = app_weak.upgrade() {
                let clamped = limit.clamp(100, 2048);
                {
                    let mut st = state.borrow_mut();
                    st.cache_limit_mb = clamped;
                    st.config.cache_limit_mb = clamped;
                }
                app.set_cache_limit_mb(clamped);
                core.send(CoreCommand::SetCacheLimitMb(clamped));
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        app.on_set_audio_bitrate(move |kbps| {
            if let Some(app) = app_weak.upgrade() {
                let normalized = config::normalize_audio_bitrate(kbps);
                {
                    let mut st = state.borrow_mut();
                    st.config.audio_bitrate = normalized;
                }
                app.set_audio_bitrate(normalized);
                core.send(CoreCommand::SetAudioBitrate(normalized));
            }
        });
    }
    {
        let core = core.clone();
        app.on_clear_cache(move || {
            core.send(CoreCommand::ClearCache);
        });
    }

    // 6-Theme Switcher (syncs both main window & mini-player)
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_toggle_theme(move || {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let next_id = (app.global::<Theme>().get_theme_id() + 1) % 6;
                apply_theme(&app, &mini, next_id);
                let mut st = state.borrow_mut();
                st.config.theme_id = next_id;
                core.send(CoreCommand::SaveConfig(st.config.clone()));
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_set_theme(move |theme_id| {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let clamped = theme_id.clamp(0, 5);
                apply_theme(&app, &mini, clamped);
                let mut st = state.borrow_mut();
                st.config.theme_id = clamped;
                core.send(CoreCommand::SaveConfig(st.config.clone()));
            }
        });
    }

    // Mini-Player Window lifecycle + native frameless drag
    {
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_toggle_mini_player(move || {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let open = !app.get_mini_player_open();
                app.set_mini_player_open(open);
                if open {
                    mini.set_current_track(app.get_current_track());
                    mini.set_is_playing(app.get_is_playing());
                    mini.set_progress(app.get_progress());
                    let _ = mini.show();
                    let theme_id = app.global::<Theme>().get_theme_id();
                    win_dwm::apply_window_chrome(mini.window(), theme_id, false);
                    let _ = win_dwm::apply_window_icon(mini.window());
                    let mini_icon_weak = mini.as_weak();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(m) = mini_icon_weak.upgrade() {
                            let _ = win_dwm::apply_window_icon(m.window());
                        }
                    });
                } else {
                    let _ = mini.hide();
                }
            }
        });
    }
    {
        let state = state.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        mini.on_expand_main(move || {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                app.set_mini_player_open(false);
                let _ = mini.hide();
                let mut st = state.borrow_mut();
                show_and_focus_main_window(&app, &mut st);
            }
        });
    }
    {
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        mini.on_close_mini(move || {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                app.set_mini_player_open(false);
                let _ = mini.hide();
            }
        });
    }
    {
        let mini_weak = mini.as_weak();
        mini.on_start_drag(move || {
            if let Some(mini) = mini_weak.upgrade() {
                mini.window().with_winit_window(|winit_win| {
                    let _ = winit_win.drag_window();
                });
            }
        });
    }

    // Auth, Client ID & Config Persistence
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        app.on_save_client_id(move |raw_id| {
            let trimmed = raw_id.trim().to_owned();
            let (changed, cfg_snapshot) = {
                let mut st = state.borrow_mut();
                let changed = st.config.spotify_client_id != trimmed;
                st.config.spotify_client_id = trimmed.clone();
                (changed, st.config.clone())
            };

            if let Some(app) = app_weak.upgrade() {
                app.set_spotify_client_id(trimmed.clone().into());
                if changed {
                    match validate_client_id(&trimmed) {
                        Ok(_) => {
                            app.set_auth_status_detail(
                                "Client ID saved to config.toml. Click Login with Spotify."
                                    .into(),
                            );
                            app.set_status_banner("Spotify Client ID saved".into());
                        }
                        Err(msg) if !trimmed.is_empty() => {
                            app.set_auth_status_detail(msg.into());
                            app.set_status_banner(msg.into());
                        }
                        Err(_) => {
                            app.set_auth_status_detail(
                                "Client ID cleared. Enter your Spotify Client ID to sign in."
                                    .into(),
                            );
                        }
                    }
                }
            }

            if changed {
                core.send(CoreCommand::SaveConfig(cfg_snapshot));
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let app_weak = app.as_weak();
        app.on_start_spotify_login(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let trimmed = app.get_spotify_client_id().to_string().trim().to_owned();
            app.set_spotify_client_id(trimmed.clone().into());

            let (redirect_port, cfg_snapshot) = {
                let mut st = state.borrow_mut();
                st.config.spotify_client_id = trimmed.clone();
                (st.config.redirect_port, st.config.clone())
            };
            core.send(CoreCommand::SaveConfig(cfg_snapshot));

            match validate_client_id(&trimmed) {
                Ok(valid_id) => {
                    core.send(CoreCommand::StartLogin {
                        client_id: valid_id,
                        redirect_port,
                    });
                }
                Err(msg) => {
                    app.set_auth_state(AuthUiState::Error as i32);
                    app.set_auth_badge_text("INVALID ID".into());
                    app.set_auth_status_detail(msg.into());
                    app.set_status_banner(msg.into());
                }
            }
        });
    }
    {
        let core = core.clone();
        app.on_cancel_spotify_login(move || {
            core.send(CoreCommand::CancelLogin);
        });
    }
    {
        let core = core.clone();
        app.on_authorize_audio_playback(move || {
            core.send(CoreCommand::AuthorizeAudioPlayback);
        });
    }
    {
        let core = core.clone();
        app.on_cancel_audio_playback_auth(move || {
            core.send(CoreCommand::CancelAudioPlaybackAuth);
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let bridges = desktop_bridges.clone();
        let app_weak = app.as_weak();
        app.on_save_preferences(move || {
            if let Some(app) = app_weak.upgrade() {
                let smtc = app.get_smtc_enabled();
                let tray = app.get_tray_enabled();
                let media_keys = app.get_media_keys_enabled();
                let mut st = state.borrow_mut();
                st.config.smtc_enabled = smtc;
                st.config.tray_enabled = tray;
                st.config.media_keys_enabled = media_keys;
                st.config.volume = app.get_volume().clamp(0.0, 1.0);
                core.send(CoreCommand::SaveConfig(st.config.clone()));

                let mut bridges_guard = bridges.borrow_mut();
                if let Some(b) = bridges_guard.as_mut() {
                    b.smtc.set_enabled(smtc);
                    b.tray.set_enabled(tray);
                    b.hotkeys.apply_settings(media_keys, !smtc);
                }
                sync_desktop_now_playing(&st, &app, &mut bridges_guard, true, true);
            }
        });
    }
    {
        let core = core.clone();
        app.on_trigger_logout(move || {
            core.send(CoreCommand::Logout);
        });
    }
    {
        let app_weak = app.as_weak();
        app.on_open_spotify_dashboard(move || {
            let res = desktop::open_external_url("https://developer.spotify.com/dashboard");
            if let Some(app) = app_weak.upgrade() {
                app.set_status_banner(
                    match res {
                        Ok(()) => "Opened developer.spotify.com/dashboard".to_owned(),
                        Err(err) => {
                            format!("Open https://developer.spotify.com/dashboard ({err})")
                        }
                    }
                    .into(),
                );
            }
        });
    }
    {
        let state = state.clone();
        let app_weak = app.as_weak();
        app.on_copy_redirect_uri(move || {
            use std::io::Write;
            use std::process::{Command, Stdio};

            let redirect_uri = redirect_uri_for_port(state.borrow().config.redirect_port);
            let mut cmd = Command::new("clip");
            cmd.stdin(Stdio::piped());
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }

            let copied = cmd
                .spawn()
                .and_then(|mut child| {
                    if let Some(mut stdin) = child.stdin.take() {
                        stdin.write_all(redirect_uri.as_bytes())?;
                    }
                    child.wait()
                })
                .is_ok_and(|status| status.success());

            if let Some(app) = app_weak.upgrade() {
                app.set_status_banner(
                    if copied {
                        format!("Copied: {redirect_uri}")
                    } else {
                        format!("Redirect URI: {redirect_uri}")
                    }
                    .into(),
                );
            }
        });
    }
    {
        let app_weak = app.as_weak();
        app.on_start_window_drag(move || {
            if let Some(app) = app_weak.upgrade() {
                app.window().with_winit_window(|winit_win| {
                    let _ = winit_win.drag_window();
                });
            }
        });
    }
    {
        let app_weak = app.as_weak();
        app.on_start_window_resize(move |code| {
            let dir = match code {
                0 => ResizeDirection::North,
                1 => ResizeDirection::South,
                2 => ResizeDirection::West,
                3 => ResizeDirection::East,
                4 => ResizeDirection::NorthWest,
                5 => ResizeDirection::NorthEast,
                6 => ResizeDirection::SouthWest,
                _ => ResizeDirection::SouthEast,
            };
            if let Some(app) = app_weak.upgrade() {
                app.window().with_winit_window(|winit_win| {
                    let _ = winit_win.drag_resize_window(dir);
                });
            }
        });
    }
    {
        let app_weak = app.as_weak();
        app.on_minimize_window(move || {
            if let Some(app) = app_weak.upgrade() {
                app.window().with_winit_window(|winit_win| {
                    winit_win.set_minimized(true);
                });
            }
        });
    }
    {
        let app_weak = app.as_weak();
        app.on_toggle_maximize_window(move || {
            if let Some(app) = app_weak.upgrade() {
                app.window().with_winit_window(|winit_win| {
                    let next = !winit_win.is_maximized();
                    winit_win.set_maximized(next);
                    app.set_is_maximized(next);
                });
                let theme_id = app.global::<Theme>().get_theme_id();
                win_dwm::apply_window_chrome(app.window(), theme_id, app.get_is_maximized());
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let bridges = desktop_bridges.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.on_close_window(move || {
            let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) else {
                return;
            };
            let mut st = state.borrow_mut();
            let mut bridges_guard = bridges.borrow_mut();
            let minimize_to_tray = app.get_tray_enabled()
                && bridges_guard.as_ref().is_some_and(|b| b.tray.is_active());
            if minimize_to_tray {
                persist_window_config(&app, &mut st, &core);
                let _ = app.hide();
                st.main_window_visible = false;
            } else {
                perform_clean_quit(&app, &mini, &mut st, &core, &mut bridges_guard);
            }
        });
    }
    {
        let state = state.clone();
        let core = core.clone();
        let bridges = desktop_bridges.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        app.window().on_close_requested(move || {
            if let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) {
                let mut st = state.borrow_mut();
                let mut bridges_guard = bridges.borrow_mut();
                let minimize_to_tray = app.get_tray_enabled()
                    && bridges_guard.as_ref().is_some_and(|b| b.tray.is_active());
                if minimize_to_tray {
                    persist_window_config(&app, &mut st, &core);
                    st.main_window_visible = false;
                } else {
                    perform_clean_quit(&app, &mini, &mut st, &core, &mut bridges_guard);
                }
            }
            CloseRequestResponse::HideWindow
        });
    }

    // 1-second mock playback & synced karaoke timer (yields to live librespot & live catalog)
    let timer = Timer::default();
    {
        let state = state.clone();
        let bridges = desktop_bridges.clone();
        let app_weak = app.as_weak();
        let mini_weak = mini.as_weak();
        timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            let (Some(app), Some(mini)) = (app_weak.upgrade(), mini_weak.upgrade()) else {
                return;
            };
            if app.get_live_playback_active() {
                return;
            }
            let mut st = state.borrow_mut();
            if st.is_live_catalog || !st.preview_is_playing {
                return;
            }
            let dur = st.preview_tracks[st.preview_current_idx].duration_secs;
            st.preview_elapsed_secs += 1;
            let track_changed = if st.preview_elapsed_secs >= dur {
                if st.repeat_mode == 2 {
                    st.preview_elapsed_secs = 0;
                    true
                } else {
                    advance_preview_track(&mut st, 1);
                    true
                }
            } else {
                false
            };
            sync_ui(&app, &mini, &mut st);
            sync_desktop_now_playing(&st, &app, &mut bridges.borrow_mut(), track_changed, track_changed);
        });
    }

    app.show()?;

    // In Slint 1.19 + winit 0.30, the native Win32 HWND is created once the event loop resumes.
    // Poll briefly from the UI event loop until the HWND is live, then bind DWM chrome, the
    // multi-resolution taskbar icon (WM_SETICON ICON_BIG/ICON_SMALL), and Windows SMTC/Tray/Hotkeys.
    let desktop_init_timer = Rc::new(Timer::default());
    {
        let init_timer_cl = desktop_init_timer.clone();
        let app_weak = app.as_weak();
        let state_cl = state.clone();
        let bridges_cl = desktop_bridges.clone();
        let actions_cl = desktop_actions.clone();
        let attempts = Rc::new(std::cell::Cell::new(0u32));
        desktop_init_timer.start(TimerMode::Repeated, Duration::from_millis(40), move || {
            let Some(app) = app_weak.upgrade() else {
                init_timer_cl.stop();
                return;
            };
            let n = attempts.get() + 1;
            attempts.set(n);
            let icon_ready = win_dwm::apply_window_icon(app.window());
            if !icon_ready && n < 25 {
                return;
            }
            init_timer_cl.stop();
            win_dwm::apply_window_chrome(
                app.window(),
                app.global::<Theme>().get_theme_id(),
                app.get_is_maximized(),
            );
            let smtc = SmtcBridge::new(app.window(), actions_cl.clone(), initial_smtc);
            let tray = TrayBridge::new(actions_cl.clone(), initial_tray);
            let hotkeys = HotkeyBridge::new(
                actions_cl.clone(),
                initial_media_keys,
                !initial_smtc,
            );
            let mut bridges_guard = bridges_cl.borrow_mut();
            *bridges_guard = Some(DesktopBridges { smtc, tray, hotkeys });
            let st = state_cl.borrow();
            sync_desktop_now_playing(&st, &app, &mut bridges_guard, true, true);
        });
    }

    slint::run_event_loop_until_quit()?;
    if let Some(mut b) = desktop_bridges.borrow_mut().take() {
        b.shutdown();
    }
    core.shutdown();
    drop(instance_guard);
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    init_logging();
    let covers_dir = resolve_covers_dir();
    let sans_font = default_sans_font();
    let mono_font = "JetBrains Mono";

    let mut args = std::env::args().skip(1);
    if let Some(flag) = args.next()
        && flag == "--render-preview"
    {
        let out_dir = args
            .next()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("previews"));
        return preview::render_all_previews(&out_dir, &covers_dir, sans_font, mono_font);
    }

    run_interactive(&covers_dir, sans_font, mono_font)
}
