use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use librespot_core::authentication::Credentials;
use librespot_discovery::Discovery;
use librespot_playback::player::{PlayerEvent, PlayerEventChannel};
use rspotify::AuthCodePkceSpotify;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use tokio::sync::{mpsc, oneshot, Semaphore};
use tokio::time::Instant as TokioInstant;

use crate::auth::{
    self, AuthError, AuthenticatedSession, KeyringPlaybackCredStore, KeyringTokenStore,
    PlaybackCredStore, TokenStore,
};
use crate::cache::{CacheManager, CacheUsage};
use crate::config::AppConfig;
use crate::lyrics::{self, LyricsOutcome, LyricsQuery, TrackLyrics};
use crate::player::{
    self, LiveTrackInfo, ParsedSpotifyUri, PlayerEngineError, QueuedSpotifyTrack,
    SpotifyPlayerEngine,
};
use crate::spotify_api::{
    self, CatalogAlbum, CatalogSnapshot, CatalogTrack, SpotifyApiError,
};
use crate::{AppWindow, MiniPlayerWindow};

const COMMAND_CHANNEL_CAPACITY: usize = 64;
const MAX_CONCURRENT_COVER_FETCHES: usize = 6;
const CACHE_USAGE_REFRESH_THROTTLE_MS: u64 = 3000;
const AUDIO_CACHE_ENFORCE_THROTTLE_MS: u64 = 60_000;
const MAX_PLAYBACK_WINDOW: usize = 250;
const EOT_WATCHDOG_MS: u64 = 1800;
const UNAVAILABLE_WATCHDOG_MS: u64 = 1200;
const VOLUME_SYNC_DEBOUNCE_MS: u64 = 300;
const MAX_AUTO_RECONNECT_ATTEMPTS: u32 = 5;

#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthUiState {
    SignedOut = 0,
    SigningIn = 1,
    SignedIn = 2,
    Error = 3,
}

#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackAuthUiState {
    Idle = 0,
    Linking = 1,
    Ready = 2,
    NeedsPair = 3,
}

#[derive(Debug)]
pub enum UiUpdate {
    CatalogLoading(bool),
    CatalogLoaded(CatalogSnapshot),
    CatalogCleared,
    PlaylistLoading(bool),
    PlaylistTracksPage {
        playlist_uri: String,
        tracks: Vec<CatalogTrack>,
        total_items: i32,
        reset: bool,
        is_done: bool,
    },
    AlbumTracksLoaded {
        album_uri: String,
        tracks: Vec<CatalogTrack>,
    },
    SearchLoading(bool),
    SearchResults {
        query: String,
        tracks: Vec<CatalogTrack>,
        error: Option<String>,
    },
    TrackLikeUpdated {
        uri: String,
        liked: bool,
        error: Option<String>,
    },
    CoverDecoded {
        url: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    LiveTrackChanged {
        info: LiveTrackInfo,
    },
    LivePositionTick {
        position_ms: u32,
        duration_ms: u32,
        is_playing: bool,
        stopped: bool,
    },
    LyricsLoading {
        track_uri: String,
    },
    LyricsLoaded {
        track_uri: String,
        lyrics: TrackLyrics,
    },
    LyricsUnavailable {
        track_uri: String,
        message: String,
    },
    LiveQueueUpdated(Vec<QueuedSpotifyTrack>),
}

#[derive(Debug, Clone)]
pub enum CoreCommand {
    RestoreSession {
        client_id: String,
        redirect_port: u16,
    },
    StartLogin {
        client_id: String,
        redirect_port: u16,
    },
    CancelLogin,
    AuthorizeAudioPlayback,
    CancelAudioPlaybackAuth,
    Logout,
    SaveConfig(AppConfig),
    PlaybackPlay,
    PlaybackPause,
    PlaybackTogglePlay,
    PlaybackNext,
    PlaybackPrev,
    PlaybackSeekFraction(f32),
    PlaybackSeekMs(u32),
    PlaybackSeekRelativeMs(i64),
    PlaybackSetVolume(f32),
    PlaybackSetShuffle(bool),
    PlaybackSetRepeatMode(i32),
    PlaySpotifyUri(String),
    PlayTrackList {
        uris: Vec<String>,
        start_index: usize,
    },
    TransferPlaybackHere,
    QueueAddUri(QueuedSpotifyTrack),
    QueueRemoveAt(usize),
    RefreshCatalog,
    LoadPlaylistTracks {
        playlist_id: String,
        playlist_uri: String,
    },
    LoadAlbumTracks {
        album: CatalogAlbum,
    },
    SearchCatalog(String),
    CancelSearch,
    SetTrackLiked {
        uri: String,
        liked: bool,
    },
    FetchCovers(Vec<String>),
    SetCacheLimitMb(i32),
    SetAudioBitrate(i32),
    ClearCache,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthTaskKind {
    Restore,
    InteractiveLogin,
}

struct AuthTaskOutcome {
    generation: u64,
    kind: AuthTaskKind,
    result: Result<Option<AuthenticatedSession>, AuthError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectSource {
    Stored,
    PlaybackOAuth,
    Zeroconf,
}

struct ConnectStartOutcome {
    generation: u64,
    source: ConnectSource,
    result: Result<(SpotifyPlayerEngine, PlayerEventChannel, oneshot::Receiver<()>), PlayerEngineError>,
}

struct PendingResume {
    uris: Vec<String>,
    start_index: usize,
    seek_to_ms: u32,
    start_playing: bool,
}

struct PlaybackOAuthOutcome {
    generation: u64,
    result: Result<String, AuthError>,
}

struct CatalogFetchOutcome {
    generation: u64,
    user_id: String,
    snapshot: CatalogSnapshot,
    from_cache: bool,
    is_final: bool,
}

enum PlaylistStreamEvent {
    Page(spotify_api::PlaylistPageBatch),
    Error(SpotifyApiError),
}

struct PlaylistTracksOutcome {
    generation: u64,
    playlist_uri: String,
    event: PlaylistStreamEvent,
}

struct AlbumTracksOutcome {
    generation: u64,
    album_uri: String,
    result: Result<Vec<CatalogTrack>, SpotifyApiError>,
}

struct SearchTracksOutcome {
    generation: u64,
    query: String,
    result: Result<Vec<CatalogTrack>, SpotifyApiError>,
}

struct LikeUpdateOutcome {
    uri: String,
    liked: bool,
    result: Result<(), SpotifyApiError>,
}

struct CheckedLikedOutcome {
    flags: Vec<(String, bool)>,
}

struct LyricsFetchOutcome {
    generation: u64,
    track_uri: String,
    outcome: LyricsOutcome,
}

/// Handle held by the Slint UI thread to send non-blocking commands to the Tokio core.
pub struct CoreHandle {
    tx: mpsc::Sender<CoreCommand>,
    ui_updates: Arc<Mutex<VecDeque<UiUpdate>>>,
    ui_dispatch_scheduled: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl CoreHandle {
    /// Spawn the dedicated `"lunatify-core"` OS thread hosting a 4-worker Tokio runtime.
    pub fn spawn(
        app_weak: slint::Weak<AppWindow>,
        mini_weak: slint::Weak<MiniPlayerWindow>,
        cache: CacheManager,
        initial_config: AppConfig,
    ) -> Result<Self, std::io::Error> {
        let (tx, rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let ui_updates = Arc::new(Mutex::new(VecDeque::new()));
        let ui_dispatch_scheduled = Arc::new(AtomicBool::new(false));
        let updates_cl = ui_updates.clone();
        let scheduled_cl = ui_dispatch_scheduled.clone();

        let worker = std::thread::Builder::new()
            .name("lunatify-core".to_owned())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        tracing::error!(error = %err, "failed to initialize Tokio runtime");
                        return;
                    }
                };
                runtime.block_on(run_coordinator(
                    app_weak,
                    mini_weak,
                    cache,
                    initial_config,
                    updates_cl,
                    scheduled_cl,
                    rx,
                ));
            })?;

        Ok(Self {
            tx,
            ui_updates,
            ui_dispatch_scheduled,
            worker: Mutex::new(Some(worker)),
        })
    }

    /// Send a command from the Slint UI thread without blocking.
    pub fn send(&self, cmd: CoreCommand) {
        if let Err(err) = self.tx.try_send(cmd) {
            tracing::warn!(error = %err, "failed to queue CoreCommand");
        }
    }

    /// Drain pending background UI updates on the Slint main thread.
    #[must_use]
    pub fn drain_ui_updates(&self) -> Vec<UiUpdate> {
        self.ui_dispatch_scheduled.store(false, Ordering::Release);
        let Ok(mut guard) = self.ui_updates.lock() else {
            return Vec::new();
        };
        guard.drain(..).collect()
    }

    /// Signal shutdown and wait for background tasks (including pending config writes) to finish.
    pub fn shutdown(&self) {
        let _ = self.tx.blocking_send(CoreCommand::Shutdown);
        if let Ok(mut guard) = self.worker.lock()
            && let Some(worker) = guard.take()
        {
            let _ = worker.join();
        }
    }
}

fn emit_ui_update(
    app_weak: &slint::Weak<AppWindow>,
    ui_updates: &Arc<Mutex<VecDeque<UiUpdate>>>,
    ui_dispatch_scheduled: &Arc<AtomicBool>,
    update: UiUpdate,
) {
    if let Ok(mut guard) = ui_updates.lock() {
        // Coalesce consecutive position ticks so UI never processes stale intermediate positions.
        if matches!(update, UiUpdate::LivePositionTick { .. })
            && guard
                .back()
                .is_some_and(|prev| matches!(prev, UiUpdate::LivePositionTick { .. }))
        {
            guard.pop_back();
        }
        guard.push_back(update);
    }
    if ui_dispatch_scheduled
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let app_cl = app_weak.clone();
        let sched_cl = ui_dispatch_scheduled.clone();
        if slint::invoke_from_event_loop(move || {
            if let Some(app) = app_cl.upgrade() {
                app.invoke_dispatch_core_updates();
            } else {
                sched_cl.store(false, Ordering::Release);
            }
        })
        .is_err()
        {
            ui_dispatch_scheduled.store(false, Ordering::Release);
        }
    }
}

fn push_auth_ui(
    app_weak: &slint::Weak<AppWindow>,
    state: AuthUiState,
    display_name: impl Into<String>,
    badge_text: impl Into<String>,
    status_detail: impl Into<String>,
    status_banner: Option<String>,
) {
    let app_weak = app_weak.clone();
    let display_name = display_name.into();
    let badge_text = badge_text.into();
    let status_detail = status_detail.into();

    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = app_weak.upgrade() {
            app.set_auth_state(state as i32);
            app.set_user_display_name(display_name.into());
            app.set_auth_badge_text(badge_text.into());
            app.set_auth_status_detail(status_detail.into());
            if let Some(banner) = status_banner {
                app.set_status_banner(banner.into());
            }
        }
    });
}

fn push_cache_usage_ui(app_weak: &slint::Weak<AppWindow>, limit_mb: i32, usage: CacheUsage) {
    let app_weak = app_weak.clone();
    let used_mb = usage.total_mb_rounded();
    let breakdown = usage.breakdown_text();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = app_weak.upgrade() {
            app.set_cache_limit_mb(limit_mb);
            app.set_cache_used_mb(used_mb);
            app.set_cache_breakdown_text(breakdown.into());
        }
    });
}

fn push_connect_status_ui(
    app_weak: &slint::Weak<AppWindow>,
    connect_ready: bool,
    live_active: bool,
    label: impl Into<String>,
    banner: Option<String>,
) {
    let app_weak = app_weak.clone();
    let label = label.into();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = app_weak.upgrade() {
            app.set_connect_ready(connect_ready);
            app.set_live_playback_active(live_active);
            app.set_connect_device_label(label.into());
            if let Some(msg) = banner {
                app.set_status_banner(msg.into());
            }
        }
    });
}

fn push_status_banner(app_weak: &slint::Weak<AppWindow>, msg: impl Into<String>) {
    let app_weak = app_weak.clone();
    let msg = msg.into();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = app_weak.upgrade() {
            app.set_status_banner(msg.into());
        }
    });
}

fn push_playback_auth_ui(
    app_weak: &slint::Weak<AppWindow>,
    state: PlaybackAuthUiState,
    detail: impl Into<String>,
) {
    let app_weak = app_weak.clone();
    let detail = detail.into();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = app_weak.upgrade() {
            app.set_playback_auth_state(state as i32);
            app.set_playback_status_detail(detail.into());
        }
    });
}

fn catalog_cache_key(user_id: &str) -> String {
    format!("catalog_{user_id}")
}

fn snapshot_to_bootstrap_tracks(snapshot: &CatalogSnapshot) -> Vec<QueuedSpotifyTrack> {
    let source = if !snapshot.home_tracks.is_empty() {
        &snapshot.home_tracks
    } else {
        &snapshot.saved_tracks
    };
    source
        .iter()
        .take(20)
        .map(|tr| QueuedSpotifyTrack {
            uri: tr.uri.clone(),
            title: tr.title.clone(),
            artist: tr.artist.clone(),
            album: tr.album.clone(),
            duration_secs: tr.duration_secs,
            cover_url: tr.cover_url.clone(),
        })
        .collect()
}

fn stop_zeroconf(zeroconf_discovery: &mut Option<Discovery>) {
    if let Some(disc) = zeroconf_discovery.take() {
        tokio::spawn(async move {
            disc.shutdown().await;
        });
    }
}

fn ensure_zeroconf_running(zeroconf_discovery: &mut Option<Discovery>, device_id: &str) -> bool {
    if zeroconf_discovery.is_some() {
        return true;
    }
    match player::start_zeroconf_discovery(device_id) {
        Ok(disc) => {
            *zeroconf_discovery = Some(disc);
            true
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to start Spotify Connect Zeroconf discovery");
            false
        }
    }
}

/// Slice a large playback URI list into a bounded window centered around `start_index`.
///
/// Keeps Spirc state frames compact even when starting playback deep inside multi-thousand-track playlists.
#[must_use]
pub fn slice_playback_window(
    uris: Vec<String>,
    start_index: usize,
    max_window: usize,
) -> (Vec<String>, usize) {
    let len = uris.len();
    if len == 0 || max_window == 0 {
        return (Vec::new(), 0);
    }
    let clamped_start = start_index.min(len - 1);
    if len <= max_window {
        return (uris, clamped_start);
    }
    let lead_in = max_window / 5;
    let max_window_start = len - max_window;
    let window_start = clamped_start.saturating_sub(lead_in).min(max_window_start);
    let window_end = window_start + max_window;
    let sliced = uris
        .into_iter()
        .skip(window_start)
        .take(window_end - window_start)
        .collect();
    (sliced, clamped_start - window_start)
}

/// Authoritative coordinator-side playback queue & context tracker.
///
/// Preserves the full playlist/album context beyond `Spirc`'s 250-track window and prevents
/// manual queue pops, `Spirc` `EndOfTrack` drops, or dealer reconnects from stalling playback.
#[derive(Debug, Default)]
pub struct PlaybackQueueController {
    context_uris: Vec<String>,
    current_index: Option<usize>,
    manual_queue: VecDeque<QueuedSpotifyTrack>,
    shuffle_on: bool,
    repeat_mode: i32, // 0: Off, 1: All/Context, 2: One/Track
    shuffle_step: usize,
}

impl PlaybackQueueController {
    pub fn set_context(
        &mut self,
        uris: Vec<String>,
        start_index: usize,
        max_window: usize,
    ) -> (Vec<String>, usize) {
        if uris.is_empty() {
            self.context_uris.clear();
            self.current_index = None;
            return (Vec::new(), 0);
        }
        let clamped = start_index.min(uris.len() - 1);
        self.context_uris = uris;
        self.current_index = Some(clamped);
        slice_playback_window(self.context_uris.clone(), clamped, max_window)
    }

    pub fn set_single_track(&mut self, uri: String) {
        if let Some(pos) = self.context_uris.iter().position(|u| u == &uri) {
            self.current_index = Some(pos);
        } else {
            self.context_uris = vec![uri];
            self.current_index = Some(0);
        }
    }

    pub fn sync_playing_uri(&mut self, uri: &str) {
        if self.context_uris.is_empty() {
            return;
        }
        if let Some(cur) = self.current_index {
            if self.context_uris.get(cur).is_some_and(|u| u == uri) {
                return;
            }
            if cur + 1 < self.context_uris.len()
                && self.context_uris[cur + 1] == uri
            {
                self.current_index = Some(cur + 1);
                return;
            }
            if cur > 0 && self.context_uris[cur - 1] == uri {
                self.current_index = Some(cur - 1);
                return;
            }
        }
        if let Some(pos) = self.context_uris.iter().position(|u| u == uri) {
            self.current_index = Some(pos);
        }
    }

    pub fn push_queue(&mut self, track: QueuedSpotifyTrack) -> Vec<QueuedSpotifyTrack> {
        self.manual_queue.push_back(track);
        self.manual_queue.iter().cloned().collect()
    }

    pub fn remove_queue(&mut self, idx: usize) -> Option<Vec<QueuedSpotifyTrack>> {
        if idx < self.manual_queue.len() {
            let _ = self.manual_queue.remove(idx);
            Some(self.manual_queue.iter().cloned().collect())
        } else {
            None
        }
    }

    #[must_use]
    pub fn has_manual_queue(&self) -> bool {
        !self.manual_queue.is_empty()
    }

    pub fn set_shuffle(&mut self, enabled: bool) {
        self.shuffle_on = enabled;
    }

    pub fn set_repeat_mode(&mut self, mode: i32) {
        self.repeat_mode = mode.clamp(0, 2);
    }

    pub fn clear(&mut self) {
        self.context_uris.clear();
        self.current_index = None;
        self.manual_queue.clear();
        self.shuffle_step = 0;
    }

    fn build_continuation_after_current(&self, max_tail: usize) -> Vec<String> {
        let len = self.context_uris.len();
        if len == 0 || max_tail == 0 {
            return Vec::new();
        }
        let start = self.current_index.map_or(0, |idx| idx + 1);
        let mut tail = Vec::with_capacity(max_tail.min(len));
        if start < len {
            tail.extend(self.context_uris[start..].iter().take(max_tail).cloned());
        }
        if self.repeat_mode == 1 && tail.len() < max_tail {
            let remaining = max_tail - tail.len();
            tail.extend(self.context_uris.iter().take(remaining).cloned());
        }
        tail
    }

    /// Compute the next playback window `(uris, start_index, optional_queue_snapshot)`.
    ///
    /// - When `manual_queue` has a track, pops it and appends the remaining playlist context so
    ///   playback seamlessly resumes the playlist right after the queued track.
    /// - When advancing naturally past a 250-track `Spirc` window or recovering from a dropped
    ///   `EndOfTrack`, slides cleanly to the next window in the full context.
    pub fn advance_next(
        &mut self,
        max_window: usize,
        explicit_skip: bool,
    ) -> Option<(Vec<String>, usize, Option<Vec<QueuedSpotifyTrack>>)> {
        if max_window == 0 {
            return None;
        }

        if !explicit_skip
            && self.repeat_mode == 2
            && let Some(cur) = self.current_index
            && cur < self.context_uris.len()
        {
            let (win, start) = slice_playback_window(self.context_uris.clone(), cur, max_window);
            return Some((win, start, None));
        }

        if let Some(queued) = self.manual_queue.pop_front() {
            let mut combined = Vec::with_capacity(max_window);
            combined.push(queued.uri);
            combined.extend(self.build_continuation_after_current(max_window.saturating_sub(1)));
            let snapshot: Vec<QueuedSpotifyTrack> = self.manual_queue.iter().cloned().collect();
            return Some((combined, 0, Some(snapshot)));
        }

        let len = self.context_uris.len();
        if len == 0 {
            return None;
        }
        let cur = self.current_index.unwrap_or(0).min(len - 1);
        let next_idx = if self.shuffle_on && len > 1 {
            self.shuffle_step = self.shuffle_step.wrapping_add(1);
            let stride = 1 + ((self.shuffle_step * 7 + 3) % (len - 1));
            (cur + stride) % len
        } else if cur + 1 < len {
            cur + 1
        } else if self.repeat_mode == 1 {
            0
        } else {
            return None;
        };

        self.current_index = Some(next_idx);
        let (win, start) = slice_playback_window(self.context_uris.clone(), next_idx, max_window);
        Some((win, start, None))
    }

    /// Return the current window around `current_index` (used to resume after a Spirc reconnect).
    #[must_use]
    pub fn current_window(&self, max_window: usize) -> Option<(Vec<String>, usize)> {
        let cur = self.current_index?;
        if cur >= self.context_uris.len() || max_window == 0 {
            return None;
        }
        Some(slice_playback_window(self.context_uris.clone(), cur, max_window))
    }
}

fn reconnect_backoff(attempt: u32) -> Duration {
    match attempt {
        0 => Duration::from_secs(2),
        1 => Duration::from_secs(5),
        _ => Duration::from_secs(10),
    }
}

fn spawn_catalog_sync(
    client: AuthCodePkceSpotify,
    user_id: String,
    cache: CacheManager,
    catalog_gen: u64,
    catalog_tx: mpsc::Sender<CatalogFetchOutcome>,
    load_cached_first: bool,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if load_cached_first {
            let cache_cl = cache.clone();
            let key = catalog_cache_key(&user_id);
            if let Ok(Some(raw_json)) =
                tokio::task::spawn_blocking(move || cache_cl.read_metadata(&key)).await
                && let Ok(cached_snapshot) = serde_json::from_str::<CatalogSnapshot>(&raw_json)
            {
                let _ = catalog_tx
                    .send(CatalogFetchOutcome {
                        generation: catalog_gen,
                        user_id: user_id.clone(),
                        snapshot: cached_snapshot,
                        from_cache: true,
                        is_final: false,
                    })
                    .await;
            }
        }

        let (mut live_snapshot, cursor) =
            spotify_api::fetch_catalog_snapshot_initial(&client).await;
        let has_more = cursor.has_more();
        if catalog_tx
            .send(CatalogFetchOutcome {
                generation: catalog_gen,
                user_id: user_id.clone(),
                snapshot: live_snapshot.clone(),
                from_cache: false,
                is_final: !has_more,
            })
            .await
            .is_err()
        {
            return;
        }

        if has_more {
            spotify_api::complete_catalog_snapshot(&client, &mut live_snapshot, cursor).await;
            let _ = catalog_tx
                .send(CatalogFetchOutcome {
                    generation: catalog_gen,
                    user_id,
                    snapshot: live_snapshot,
                    from_cache: false,
                    is_final: true,
                })
                .await;
        }
    })
}

struct EngineStartConfig {
    source: ConnectSource,
    device_id: String,
    volume: f32,
    bitrate_kbps: i32,
    connect_gen: u64,
}

fn spawn_engine_start(
    credentials: Credentials,
    cfg: EngineStartConfig,
    cache: CacheManager,
    connect_tx: mpsc::Sender<ConnectStartOutcome>,
) {
    tokio::spawn(async move {
        let dev_id = (!cfg.device_id.trim().is_empty()).then_some(cfg.device_id);
        let bitrate = player::bitrate_from_kbps(cfg.bitrate_kbps);
        let outcome =
            SpotifyPlayerEngine::start(credentials, dev_id, cfg.volume, bitrate, &cache).await;
        let _ = connect_tx
            .send(ConnectStartOutcome {
                generation: cfg.connect_gen,
                source: cfg.source,
                result: outcome,
            })
            .await;
    });
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

async fn run_coordinator(
    app_weak: slint::Weak<AppWindow>,
    mini_weak: slint::Weak<MiniPlayerWindow>,
    cache: CacheManager,
    mut current_config: AppConfig,
    ui_updates: Arc<Mutex<VecDeque<UiUpdate>>>,
    ui_dispatch_scheduled: Arc<AtomicBool>,
    mut cmd_rx: mpsc::Receiver<CoreCommand>,
) {
    let store: Arc<dyn TokenStore> = Arc::new(KeyringTokenStore::default());
    let playback_store: Arc<dyn PlaybackCredStore> = Arc::new(KeyringPlaybackCredStore::default());
    let http_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .unwrap_or_default();

    let mut active_session: Option<AuthenticatedSession> = None;
    let mut login_cancel: Option<oneshot::Sender<()>> = None;
    let mut auth_generation: u64 = 0;

    let mut playback_auth_cancel: Option<oneshot::Sender<()>> = None;
    let mut playback_auth_generation: u64 = 0;
    let mut zeroconf_discovery: Option<Discovery> = None;

    let mut player_engine: Option<SpotifyPlayerEngine> = None;
    let mut player_events: Option<PlayerEventChannel> = None;
    let mut spirc_exited_rx: Option<oneshot::Receiver<()>> = None;
    let mut connect_generation: u64 = 0;
    let mut reconnect_deadline: Option<TokioInstant> = None;
    let mut reconnect_attempts: u32 = 0;
    let mut pending_resume: Option<PendingResume> = None;

    let cover_generation = Arc::new(AtomicU64::new(0));
    let mut current_live_uri: Option<String> = None;
    let mut current_live_duration_ms: u32 = 0;
    let mut live_position_ms: u32 = 0;
    let mut has_loaded_track = false;
    let mut user_paused = false;
    let mut eot_watchdog_deadline: Option<TokioInstant> = None;
    let mut eot_expected_next_playing = false;
    let mut volume_sync_deadline: Option<TokioInstant> = None;
    let mut pending_sync_volume: Option<f32> = None;
    let mut last_audio_cache_enforce_ms: u64 = 0;
    let mut bootstrap_tracks: Vec<QueuedSpotifyTrack> = Vec::new();
    let mut queue_ctrl = PlaybackQueueController::default();

    // Phase 3 Web API Catalog & Phase 4 LRCLIB Lyrics Coordinator State
    let catalog_generation = Arc::new(AtomicU64::new(0));
    let mut playlist_generation: u64 = 0;
    let mut album_generation: u64 = 0;
    let mut search_generation: u64 = 0;
    let mut lyrics_generation: u64 = 0;
    let mut active_catalog_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut active_playlist_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut active_search_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut active_lyrics_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut known_liked_uris: HashSet<String> = HashSet::new();
    let mut known_liked_complete = false;
    let cover_semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_COVER_FETCHES));
    let in_flight_covers: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let last_usage_refresh_ms = Arc::new(AtomicU64::new(0));

    let (auth_tx, mut auth_rx) = mpsc::channel::<AuthTaskOutcome>(4);
    let (playback_auth_tx, mut playback_auth_rx) = mpsc::channel::<PlaybackOAuthOutcome>(4);
    let (connect_tx, mut connect_rx) = mpsc::channel::<ConnectStartOutcome>(4);
    let (catalog_tx, mut catalog_rx) = mpsc::channel::<CatalogFetchOutcome>(8);
    let (playlist_tx, mut playlist_rx) = mpsc::channel::<PlaylistTracksOutcome>(32);
    let (album_tx, mut album_rx) = mpsc::channel::<AlbumTracksOutcome>(4);
    let (search_tx, mut search_rx) = mpsc::channel::<SearchTracksOutcome>(8);
    let (like_tx, mut like_rx) = mpsc::channel::<LikeUpdateOutcome>(16);
    let (checked_like_tx, mut checked_like_rx) = mpsc::channel::<CheckedLikedOutcome>(8);
    let (lyrics_tx, mut lyrics_rx) = mpsc::channel::<LyricsFetchOutcome>(4);

    // Measure disk cache usage off the coordinator loop on startup.
    {
        let cache_cl = cache.clone();
        let app_cl = app_weak.clone();
        let limit_mb = cache.limit_mb();
        tokio::spawn(async move {
            if let Ok(usage) = tokio::task::spawn_blocking(move || cache_cl.measure_usage()).await {
                push_cache_usage_ui(&app_cl, limit_mb, usage);
            }
        });
    }

    loop {
        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };
                match cmd {
                    CoreCommand::RestoreSession { client_id, redirect_port } => {
                        if let Some(cancel) = login_cancel.take() {
                            let _ = cancel.send(());
                        }
                        auth_generation = auth_generation.wrapping_add(1);
                        let gen_id = auth_generation;
                        let store_cl = store.clone();
                        let tx_cl = auth_tx.clone();
                        let app_cl = app_weak.clone();

                        tokio::spawn(async move {
                            if !auth::has_stored_token(store_cl.clone()).await {
                                let _ = tx_cl.send(AuthTaskOutcome {
                                    generation: gen_id,
                                    kind: AuthTaskKind::Restore,
                                    result: Ok(None),
                                }).await;
                                return;
                            }

                            push_auth_ui(
                                &app_cl,
                                AuthUiState::SigningIn,
                                "Restoring...",
                                "CHECKING",
                                "Restoring saved Spotify Premium session...",
                                None,
                            );

                            let res = auth::restore_session(client_id, redirect_port, store_cl).await;
                            let _ = tx_cl.send(AuthTaskOutcome {
                                generation: gen_id,
                                kind: AuthTaskKind::Restore,
                                result: res,
                            }).await;
                        });
                    }
                    CoreCommand::StartLogin { client_id, redirect_port } => {
                        if let Some(cancel) = login_cancel.take() {
                            let _ = cancel.send(());
                        }
                        auth_generation = auth_generation.wrapping_add(1);
                        let gen_id = auth_generation;
                        let (cancel_tx, cancel_rx) = oneshot::channel();
                        login_cancel = Some(cancel_tx);

                        push_auth_ui(
                            &app_weak,
                            AuthUiState::SigningIn,
                            "Signing In...",
                            "WAITING",
                            format!("Waiting for Spotify authorization on 127.0.0.1:{redirect_port}/callback..."),
                            Some("Complete sign-in in your browser".to_owned()),
                        );

                        let store_cl = store.clone();
                        let tx_cl = auth_tx.clone();
                        tokio::spawn(async move {
                            let res = auth::login_interactive(client_id, redirect_port, store_cl, cancel_rx)
                                .await
                                .map(Some);
                            let _ = tx_cl.send(AuthTaskOutcome {
                                generation: gen_id,
                                kind: AuthTaskKind::InteractiveLogin,
                                result: res,
                            }).await;
                        });
                    }
                    CoreCommand::CancelLogin => {
                        auth_generation = auth_generation.wrapping_add(1);
                        if let Some(cancel) = login_cancel.take() {
                            let _ = cancel.send(());
                        }
                        if active_session.is_none() {
                            push_auth_ui(
                                &app_weak,
                                AuthUiState::SignedOut,
                                "Not Signed In",
                                "SIGN IN",
                                "Sign-in cancelled. Enter your Client ID and click Login with Spotify.",
                                Some("Spotify sign-in cancelled".to_owned()),
                            );
                        }
                    }
                    CoreCommand::AuthorizeAudioPlayback => {
                        if active_session.is_none() {
                            push_status_banner(
                                &app_weak,
                                "Sign in with Spotify Premium first before authorizing audio.",
                            );
                            continue;
                        }
                        if let Some(cancel) = playback_auth_cancel.take() {
                            let _ = cancel.send(());
                        }
                        playback_auth_generation = playback_auth_generation.wrapping_add(1);
                        let gen_id = playback_auth_generation;
                        let (cancel_tx, cancel_rx) = oneshot::channel();
                        playback_auth_cancel = Some(cancel_tx);

                        if player_engine.is_none() {
                            let ensured = player::ensure_device_id(&current_config.device_id);
                            if current_config.device_id != ensured {
                                current_config.device_id = ensured;
                                let cfg_save = current_config.clone();
                                tokio::spawn(async move {
                                    let _ = tokio::task::spawn_blocking(move || cfg_save.save()).await;
                                });
                            }
                            let _ = ensure_zeroconf_running(
                                &mut zeroconf_discovery,
                                &current_config.device_id,
                            );
                        }

                        push_playback_auth_ui(
                            &app_weak,
                            PlaybackAuthUiState::Linking,
                            "Waiting for playback authorization on 127.0.0.1:8898/login...",
                        );
                        if player_engine.is_none() {
                            push_connect_status_ui(
                                &app_weak,
                                false,
                                false,
                                "Audio: Authorizing...",
                                Some("Approve playback access in your browser".to_owned()),
                            );
                        } else {
                            push_status_banner(
                                &app_weak,
                                "Approve playback access in your browser",
                            );
                        }

                        let tx_cl = playback_auth_tx.clone();
                        tokio::spawn(async move {
                            let res = auth::authorize_playback_grant(cancel_rx).await;
                            let _ = tx_cl
                                .send(PlaybackOAuthOutcome {
                                    generation: gen_id,
                                    result: res,
                                })
                                .await;
                        });
                    }
                    CoreCommand::CancelAudioPlaybackAuth => {
                        playback_auth_generation = playback_auth_generation.wrapping_add(1);
                        if let Some(cancel) = playback_auth_cancel.take() {
                            let _ = cancel.send(());
                        }
                        if player_engine.is_some() {
                            push_connect_status_ui(
                                &app_weak,
                                true,
                                has_loaded_track,
                                if has_loaded_track {
                                    "Playing: Lunatify (PC)"
                                } else {
                                    "Connect: Lunatify (PC)"
                                },
                                Some("Audio re-authorization cancelled".to_owned()),
                            );
                            push_playback_auth_ui(
                                &app_weak,
                                PlaybackAuthUiState::Ready,
                                format!(
                                    "Lunatify (PC) ready • {} kbps • Saved in Windows Credential Manager",
                                    current_config.audio_bitrate
                                ),
                            );
                        } else if active_session.is_some() {
                            let _ = ensure_zeroconf_running(
                                &mut zeroconf_discovery,
                                &current_config.device_id,
                            );
                            push_connect_status_ui(
                                &app_weak,
                                false,
                                false,
                                "Pair: Lunatify (PC)",
                                Some("Audio authorization cancelled".to_owned()),
                            );
                            push_playback_auth_ui(
                                &app_weak,
                                PlaybackAuthUiState::NeedsPair,
                                "Audio authorization cancelled. Click Authorize Audio or select Lunatify (PC) in Spotify.",
                            );
                        }
                    }
                    CoreCommand::Logout => {
                        auth_generation = auth_generation.wrapping_add(1);
                        playback_auth_generation = playback_auth_generation.wrapping_add(1);
                        connect_generation = connect_generation.wrapping_add(1);
                        cover_generation.fetch_add(1, Ordering::Relaxed);
                        catalog_generation.fetch_add(1, Ordering::Relaxed);
                        playlist_generation = playlist_generation.wrapping_add(1);
                        album_generation = album_generation.wrapping_add(1);
                        search_generation = search_generation.wrapping_add(1);
                        lyrics_generation = lyrics_generation.wrapping_add(1);

                        if let Some(handle) = active_catalog_task.take() {
                            handle.abort();
                        }
                        if let Some(handle) = active_playlist_task.take() {
                            handle.abort();
                        }
                        if let Some(handle) = active_search_task.take() {
                            handle.abort();
                        }
                        if let Some(handle) = active_lyrics_task.take() {
                            handle.abort();
                        }
                        if let Some(cancel) = login_cancel.take() {
                            let _ = cancel.send(());
                        }
                        if let Some(cancel) = playback_auth_cancel.take() {
                            let _ = cancel.send(());
                        }
                        stop_zeroconf(&mut zeroconf_discovery);
                        if let Some(engine) = player_engine.take() {
                            engine.shutdown();
                        }
                        player_events = None;
                        spirc_exited_rx = None;
                        reconnect_deadline = None;
                        reconnect_attempts = 0;
                        pending_resume = None;
                        eot_watchdog_deadline = None;
                        eot_expected_next_playing = false;
                        user_paused = false;
                        volume_sync_deadline = None;
                        pending_sync_volume = None;

                        if let Some(prev_session) = active_session.take() {
                            let cache_cl = cache.clone();
                            let key = catalog_cache_key(&prev_session.profile.user_id);
                            let _ = tokio::task::spawn_blocking(move || cache_cl.remove_metadata(&key)).await;
                        }

                        has_loaded_track = false;
                        current_live_uri = None;
                        current_live_duration_ms = 0;
                        live_position_ms = 0;
                        bootstrap_tracks.clear();
                        queue_ctrl.clear();
                        known_liked_uris.clear();
                        known_liked_complete = false;
                        if let Ok(mut guard) = in_flight_covers.lock() {
                            guard.clear();
                        }

                        emit_ui_update(&app_weak, &ui_updates, &ui_dispatch_scheduled, UiUpdate::LiveQueueUpdated(Vec::new()));
                        emit_ui_update(&app_weak, &ui_updates, &ui_dispatch_scheduled, UiUpdate::CatalogCleared);
                        push_connect_status_ui(
                            &app_weak,
                            false,
                            false,
                            "Audio: Preview Mode",
                            None,
                        );
                        push_playback_auth_ui(
                            &app_weak,
                            PlaybackAuthUiState::Idle,
                            "Sign in to link audio engine (Lunatify PC).",
                        );

                        if let Err(err) = auth::logout(store.clone()).await {
                            tracing::warn!(error = %err, "failed to clear keyring credential during logout");
                        }
                        if let Err(err) = auth::clear_playback_creds(playback_store.clone()).await {
                            tracing::warn!(error = %err, "failed to clear playback keyring credential during logout");
                        }
                        push_auth_ui(
                            &app_weak,
                            AuthUiState::SignedOut,
                            "Not Signed In",
                            "SIGN IN",
                            "Signed out. Credentials cleared from Windows Credential Manager.",
                            Some("Signed out of Spotify".to_owned()),
                        );
                    }
                    CoreCommand::SaveConfig(cfg) => {
                        current_config = cfg.sanitized();
                        let cfg_to_save = current_config.clone();
                        tokio::spawn(async move {
                            if let Err(err) = tokio::task::spawn_blocking(move || cfg_to_save.save())
                                .await
                                .map_err(|e| e.to_string())
                                .and_then(|r| r.map_err(|e| e.to_string()))
                            {
                                tracing::warn!(error = %err, "failed to save config.toml");
                            }
                        });
                    }
                    CoreCommand::PlaybackPlay => {
                        user_paused = false;
                        eot_watchdog_deadline = None;
                        if let Some(engine) = player_engine.as_ref() {
                            let res = if !has_loaded_track && !bootstrap_tracks.is_empty() {
                                let uris: Vec<String> =
                                    bootstrap_tracks.iter().map(|t| t.uri.clone()).collect();
                                let (win, start) =
                                    queue_ctrl.set_context(uris, 0, MAX_PLAYBACK_WINDOW);
                                engine.load_tracks(win, start)
                            } else if !has_loaded_track {
                                engine.transfer_here()
                            } else {
                                engine.play()
                            };
                            if let Err(err) = res {
                                push_status_banner(&app_weak, format!("Playback error: {err}"));
                            }
                        }
                    }
                    CoreCommand::PlaybackPause => {
                        user_paused = true;
                        eot_watchdog_deadline = None;
                        eot_expected_next_playing = false;
                        if let Some(engine) = player_engine.as_ref()
                            && let Err(err) = engine.pause()
                        {
                            push_status_banner(&app_weak, format!("Pause error: {err}"));
                        }
                    }
                    CoreCommand::PlaybackTogglePlay => {
                        eot_watchdog_deadline = None;
                        if let Some(engine) = player_engine.as_ref() {
                            let res = if !has_loaded_track && !bootstrap_tracks.is_empty() {
                                user_paused = false;
                                let uris: Vec<String> =
                                    bootstrap_tracks.iter().map(|t| t.uri.clone()).collect();
                                let (win, start) =
                                    queue_ctrl.set_context(uris, 0, MAX_PLAYBACK_WINDOW);
                                engine.load_tracks(win, start)
                            } else if !has_loaded_track {
                                user_paused = false;
                                engine.transfer_here()
                            } else {
                                user_paused = !user_paused;
                                if user_paused {
                                    eot_expected_next_playing = false;
                                }
                                engine.play_pause()
                            };
                            if let Err(err) = res {
                                push_status_banner(&app_weak, format!("Playback error: {err}"));
                            }
                        }
                    }
                    CoreCommand::PlaybackNext => {
                        user_paused = false;
                        eot_expected_next_playing = true;
                        if let Some(engine) = player_engine.as_ref() {
                            if queue_ctrl.has_manual_queue() {
                                if let Some((win, start, queue_snap)) =
                                    queue_ctrl.advance_next(MAX_PLAYBACK_WINDOW, true)
                                {
                                    if let Some(snapshot) = queue_snap {
                                        emit_ui_update(
                                            &app_weak,
                                            &ui_updates,
                                            &ui_dispatch_scheduled,
                                            UiUpdate::LiveQueueUpdated(snapshot),
                                        );
                                    }
                                    if let Err(err) = engine.load_tracks(win, start) {
                                        push_status_banner(&app_weak, format!("Next track error: {err}"));
                                    }
                                }
                            } else {
                                match engine.next() {
                                    Ok(()) => {
                                        // Guard against reaching the 250-track Spirc window boundary on manual Next.
                                        eot_watchdog_deadline =
                                            Some(TokioInstant::now() + Duration::from_millis(1200));
                                    }
                                    Err(err) => {
                                        push_status_banner(&app_weak, format!("Next track error: {err}"));
                                    }
                                }
                            }
                        }
                    }
                    CoreCommand::PlaybackPrev => {
                        user_paused = false;
                        eot_watchdog_deadline = None;
                        if let Some(engine) = player_engine.as_ref()
                            && let Err(err) = engine.prev()
                        {
                            push_status_banner(&app_weak, format!("Previous track error: {err}"));
                        }
                    }
                    CoreCommand::PlaybackSeekFraction(frac) => {
                        eot_watchdog_deadline = None;
                        if let Some(engine) = player_engine.as_ref()
                            && current_live_duration_ms > 0
                        {
                            let pos_ms = ((current_live_duration_ms as f32) * frac.clamp(0.0, 1.0))
                                .round() as u32;
                            if let Err(err) = engine.seek_ms(pos_ms) {
                                push_status_banner(&app_weak, format!("Seek error: {err}"));
                            }
                        }
                    }
                    CoreCommand::PlaybackSeekMs(pos_ms) => {
                        eot_watchdog_deadline = None;
                        if let Some(engine) = player_engine.as_ref()
                            && let Err(err) = engine.seek_ms(pos_ms)
                        {
                            push_status_banner(&app_weak, format!("Seek error: {err}"));
                        }
                    }
                    CoreCommand::PlaybackSeekRelativeMs(delta_ms) => {
                        eot_watchdog_deadline = None;
                        if let Some(engine) = player_engine.as_ref() {
                            let max_ms = i64::from(current_live_duration_ms);
                            let target = if max_ms > 0 {
                                (i64::from(live_position_ms) + delta_ms).clamp(0, max_ms) as u32
                            } else {
                                (i64::from(live_position_ms) + delta_ms).max(0) as u32
                            };
                            if let Err(err) = engine.seek_ms(target) {
                                push_status_banner(&app_weak, format!("Seek error: {err}"));
                            }
                        }
                    }
                    CoreCommand::PlaybackSetVolume(vol) => {
                        let clamped = if vol.is_finite() { vol.clamp(0.0, 1.0) } else { 0.78 };
                        current_config.volume = clamped;
                        if let Some(engine) = player_engine.as_ref() {
                            // Apply locally to DSP mixer immediately (0ms), debounce remote Connect sync.
                            engine.set_local_volume(clamped);
                            pending_sync_volume = Some(clamped);
                            volume_sync_deadline = Some(
                                TokioInstant::now() + Duration::from_millis(VOLUME_SYNC_DEBOUNCE_MS),
                            );
                        }
                    }
                    CoreCommand::PlaybackSetShuffle(enabled) => {
                        queue_ctrl.set_shuffle(enabled);
                        if let Some(engine) = player_engine.as_ref()
                            && let Err(err) = engine.set_shuffle(enabled)
                        {
                            push_status_banner(&app_weak, format!("Shuffle error: {err}"));
                        }
                    }
                    CoreCommand::PlaybackSetRepeatMode(mode) => {
                        queue_ctrl.set_repeat_mode(mode);
                        if let Some(engine) = player_engine.as_ref()
                            && let Err(err) = engine.set_repeat_mode(mode)
                        {
                            push_status_banner(&app_weak, format!("Repeat error: {err}"));
                        }
                    }
                    CoreCommand::PlaySpotifyUri(raw_uri) => {
                        let Some(parsed) = player::parse_spotify_uri(&raw_uri) else {
                            continue;
                        };
                        if matches!(parsed, ParsedSpotifyUri::UnsupportedPodcast) {
                            push_status_banner(
                                &app_weak,
                                "Lunatify is music-only (podcasts are not supported)",
                            );
                            continue;
                        }
                        user_paused = false;
                        eot_watchdog_deadline = None;
                        eot_expected_next_playing = true;
                        if let ParsedSpotifyUri::Track(ref uri) = parsed {
                            queue_ctrl.set_single_track(uri.clone());
                        }
                        if let Some(engine) = player_engine.as_ref() {
                            if let Err(err) = engine.play_uri(&parsed) {
                                push_status_banner(&app_weak, format!("Could not play URI: {err}"));
                            }
                        } else if active_session.is_some() {
                            push_status_banner(
                                &app_weak,
                                "Open Settings and click Authorize Audio (or pick Lunatify (PC) in Spotify Connect) to stream",
                            );
                        } else {
                            push_status_banner(
                                &app_weak,
                                "Sign in with Spotify Premium to stream tracks",
                            );
                        }
                    }
                    CoreCommand::PlayTrackList { uris, start_index } => {
                        let mut filtered = Vec::with_capacity(uris.len());
                        let mut mapped_start = 0usize;
                        for (idx, raw) in uris.into_iter().enumerate() {
                            if let Some(ParsedSpotifyUri::Track(clean_uri)) =
                                player::parse_spotify_uri(&raw)
                            {
                                if idx == start_index {
                                    mapped_start = filtered.len();
                                }
                                filtered.push(clean_uri);
                            }
                        }
                        if filtered.is_empty() {
                            push_status_banner(&app_weak, "No playable music tracks in selection");
                            continue;
                        }
                        user_paused = false;
                        eot_watchdog_deadline = None;
                        eot_expected_next_playing = true;
                        let (window_uris, window_start) =
                            queue_ctrl.set_context(filtered, mapped_start, MAX_PLAYBACK_WINDOW);
                        if let Some(engine) = player_engine.as_ref() {
                            if let Err(err) = engine.load_tracks(window_uris.clone(), window_start) {
                                if engine.is_session_invalid() {
                                    pending_resume = Some(PendingResume {
                                        uris: window_uris,
                                        start_index: window_start,
                                        seek_to_ms: 0,
                                        start_playing: true,
                                    });
                                    reconnect_deadline = Some(TokioInstant::now());
                                }
                                push_status_banner(&app_weak, format!("Playback error: {err}"));
                            }
                        } else if active_session.is_some() {
                            pending_resume = Some(PendingResume {
                                uris: window_uris,
                                start_index: window_start,
                                seek_to_ms: 0,
                                start_playing: true,
                            });
                            if reconnect_deadline.is_some() {
                                push_status_banner(&app_weak, "Reconnecting audio engine...");
                            } else {
                                push_status_banner(
                                    &app_weak,
                                    "Open Settings and click Authorize Audio (or pick Lunatify (PC) in Spotify Connect) to stream",
                                );
                            }
                        } else {
                            push_status_banner(
                                &app_weak,
                                "Sign in with Spotify Premium to stream tracks",
                            );
                        }
                    }
                    CoreCommand::TransferPlaybackHere => {
                        if let Some(engine) = player_engine.as_ref() {
                            if let Err(err) = engine.transfer_here() {
                                push_status_banner(&app_weak, format!("Connect transfer failed: {err}"));
                            } else {
                                push_status_banner(&app_weak, "Transferring Spotify playback to Lunatify (PC)...");
                            }
                        }
                    }
                    CoreCommand::QueueAddUri(track) => {
                        let snapshot = queue_ctrl.push_queue(track);
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::LiveQueueUpdated(snapshot),
                        );
                        push_status_banner(&app_weak, "Added track to Queue");
                    }
                    CoreCommand::QueueRemoveAt(idx) => {
                        if let Some(snapshot) = queue_ctrl.remove_queue(idx) {
                            emit_ui_update(
                                &app_weak,
                                &ui_updates,
                                &ui_dispatch_scheduled,
                                UiUpdate::LiveQueueUpdated(snapshot),
                            );
                        }
                    }
                    CoreCommand::RefreshCatalog => {
                        let Some(session) = active_session.as_ref() else {
                            continue;
                        };
                        if let Some(handle) = active_catalog_task.take() {
                            handle.abort();
                        }
                        let cat_gen = catalog_generation.fetch_add(1, Ordering::Relaxed) + 1;
                        emit_ui_update(&app_weak, &ui_updates, &ui_dispatch_scheduled, UiUpdate::CatalogLoading(true));
                        active_catalog_task = Some(spawn_catalog_sync(
                            session.client.clone(),
                            session.profile.user_id.clone(),
                            cache.clone(),
                            cat_gen,
                            catalog_tx.clone(),
                            false,
                        ));
                    }
                    CoreCommand::LoadPlaylistTracks { playlist_id, playlist_uri } => {
                        let Some(session) = active_session.as_ref() else {
                            continue;
                        };
                        playlist_generation = playlist_generation.wrapping_add(1);
                        let pl_gen = playlist_generation;
                        if let Some(handle) = active_playlist_task.take() {
                            handle.abort();
                        }
                        emit_ui_update(&app_weak, &ui_updates, &ui_dispatch_scheduled, UiUpdate::PlaylistLoading(true));
                        let client_cl = session.client.clone();
                        let liked_cl = known_liked_uris.clone();
                        let liked_complete = known_liked_complete;
                        let tx_cl = playlist_tx.clone();
                        active_playlist_task = Some(tokio::spawn(async move {
                            let res = spotify_api::fetch_playlist_tracks_streaming(
                                &client_cl,
                                &playlist_id,
                                &liked_cl,
                                liked_complete,
                                |batch| {
                                    let tx_page = tx_cl.clone();
                                    let uri_page = playlist_uri.clone();
                                    async move {
                                        tx_page
                                            .send(PlaylistTracksOutcome {
                                                generation: pl_gen,
                                                playlist_uri: uri_page,
                                                event: PlaylistStreamEvent::Page(batch),
                                            })
                                            .await
                                            .is_ok()
                                    }
                                },
                            )
                            .await;
                            if let Err(err) = res {
                                let _ = tx_cl
                                    .send(PlaylistTracksOutcome {
                                        generation: pl_gen,
                                        playlist_uri,
                                        event: PlaylistStreamEvent::Error(err),
                                    })
                                    .await;
                            }
                        }));
                    }
                    CoreCommand::LoadAlbumTracks { album } => {
                        let Some(session) = active_session.as_ref() else {
                            continue;
                        };
                        album_generation = album_generation.wrapping_add(1);
                        let alb_gen = album_generation;
                        let album_uri = album.uri.clone();
                        let client_cl = session.client.clone();
                        let liked_cl = known_liked_uris.clone();
                        let liked_complete = known_liked_complete;
                        let tx_cl = album_tx.clone();
                        tokio::spawn(async move {
                            let res = spotify_api::fetch_album_tracks(
                                &client_cl,
                                &album,
                                &liked_cl,
                                liked_complete,
                            )
                            .await;
                            let _ = tx_cl
                                .send(AlbumTracksOutcome {
                                    generation: alb_gen,
                                    album_uri,
                                    result: res,
                                })
                                .await;
                        });
                    }
                    CoreCommand::SearchCatalog(query) => {
                        let trimmed = query.trim().to_owned();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Some(session) = active_session.as_ref() else {
                            continue;
                        };
                        search_generation = search_generation.wrapping_add(1);
                        let s_gen = search_generation;
                        if let Some(prev) = active_search_task.take() {
                            prev.abort();
                        }
                        emit_ui_update(&app_weak, &ui_updates, &ui_dispatch_scheduled, UiUpdate::SearchLoading(true));
                        let client_cl = session.client.clone();
                        let liked_cl = known_liked_uris.clone();
                        let tx_cl = search_tx.clone();
                        active_search_task = Some(tokio::spawn(async move {
                            let res = spotify_api::search_tracks(&client_cl, &trimmed, &liked_cl).await;
                            let _ = tx_cl
                                .send(SearchTracksOutcome {
                                    generation: s_gen,
                                    query: trimmed,
                                    result: res,
                                })
                                .await;
                        }));
                    }
                    CoreCommand::CancelSearch => {
                        search_generation = search_generation.wrapping_add(1);
                        if let Some(prev) = active_search_task.take() {
                            prev.abort();
                        }
                        emit_ui_update(&app_weak, &ui_updates, &ui_dispatch_scheduled, UiUpdate::SearchLoading(false));
                    }
                    CoreCommand::SetTrackLiked { uri, liked } => {
                        let Some(session) = active_session.as_ref() else {
                            continue;
                        };
                        if liked {
                            known_liked_uris.insert(uri.clone());
                        } else {
                            known_liked_uris.remove(&uri);
                        }
                        let client_cl = session.client.clone();
                        let tx_cl = like_tx.clone();
                        tokio::spawn(async move {
                            let res = spotify_api::set_track_liked(&client_cl, &uri, liked).await;
                            let _ = tx_cl
                                .send(LikeUpdateOutcome {
                                    uri,
                                    liked,
                                    result: res,
                                })
                                .await;
                        });
                    }
                    CoreCommand::FetchCovers(urls) => {
                        let expected_cat_gen = catalog_generation.load(Ordering::Relaxed);
                        for raw_url in urls {
                            let url = raw_url.trim().to_owned();
                            if url.is_empty() {
                                continue;
                            }
                            let inserted = match in_flight_covers.lock() {
                                Ok(mut set) => set.insert(url.clone()),
                                Err(_) => false,
                            };
                            if !inserted {
                                continue;
                            }

                            let sem = cover_semaphore.clone();
                            let in_flight = in_flight_covers.clone();
                            let http_cl = http_client.clone();
                            let cache_cl = cache.clone();
                            let app_cl = app_weak.clone();
                            let updates_cl = ui_updates.clone();
                            let sched_cl = ui_dispatch_scheduled.clone();
                            let cat_gen_ref = catalog_generation.clone();
                            let refresh_ts = last_usage_refresh_ms.clone();

                            tokio::spawn(async move {
                                let _permit = sem.acquire_owned().await;
                                let decoded = player::fetch_and_decode_cover_resized(
                                    &http_cl,
                                    &cache_cl,
                                    &url,
                                    Some(320),
                                )
                                .await;
                                if let Ok(mut set) = in_flight.lock() {
                                    set.remove(&url);
                                }
                                if cat_gen_ref.load(Ordering::Relaxed) != expected_cat_gen {
                                    return;
                                }
                                if let Some((width, height, rgba)) = decoded {
                                    emit_ui_update(
                                        &app_cl,
                                        &updates_cl,
                                        &sched_cl,
                                        UiUpdate::CoverDecoded {
                                            url,
                                            width,
                                            height,
                                            rgba,
                                        },
                                    );
                                    let now = now_epoch_ms();
                                    let prev = refresh_ts.load(Ordering::Relaxed);
                                    if now.saturating_sub(prev) >= CACHE_USAGE_REFRESH_THROTTLE_MS
                                        && refresh_ts
                                            .compare_exchange(
                                                prev,
                                                now,
                                                Ordering::Relaxed,
                                                Ordering::Relaxed,
                                            )
                                            .is_ok()
                                    {
                                        let limit_mb = cache_cl.limit_mb();
                                        if let Ok(usage) =
                                            tokio::task::spawn_blocking(move || cache_cl.measure_usage())
                                                .await
                                        {
                                            push_cache_usage_ui(&app_cl, limit_mb, usage);
                                        }
                                    }
                                }
                            });
                        }
                    }
                    CoreCommand::SetCacheLimitMb(limit_mb) => {
                        let clamped = limit_mb.clamp(100, 2048);
                        current_config.cache_limit_mb = clamped;
                        let cache_cl = cache.clone();
                        let cfg_save = current_config.clone();
                        let app_cl = app_weak.clone();
                        tokio::spawn(async move {
                            match tokio::task::spawn_blocking(move || {
                                let usage = cache_cl.set_limit_mb(clamped)?;
                                let _ = cfg_save.save();
                                Ok::<(i32, CacheUsage), std::io::Error>((cache_cl.limit_mb(), usage))
                            })
                            .await
                            {
                                Ok(Ok((new_limit, usage))) => {
                                    push_cache_usage_ui(&app_cl, new_limit, usage);
                                }
                                Ok(Err(err)) => {
                                    push_status_banner(&app_cl, format!("Cache resize error: {err}"));
                                }
                                Err(err) => {
                                    tracing::warn!(error = %err, "cache resize join error");
                                }
                            }
                        });
                    }
                    CoreCommand::SetAudioBitrate(raw_kbps) => {
                        let kbps = crate::config::normalize_audio_bitrate(raw_kbps);
                        if current_config.audio_bitrate == kbps {
                            continue;
                        }
                        current_config.audio_bitrate = kbps;
                        let cfg_to_save = current_config.clone();
                        tokio::spawn(async move {
                            if let Err(err) = tokio::task::spawn_blocking(move || cfg_to_save.save())
                                .await
                                .map_err(|e| e.to_string())
                                .and_then(|r| r.map_err(|e| e.to_string()))
                            {
                                tracing::warn!(error = %err, "failed to save config.toml");
                            }
                        });

                        if let Some(old_engine) = player_engine.take() {
                            let reusable = old_engine.reusable_credentials();
                            let creds = match reusable {
                                Some(c) => Some(c),
                                None => auth::load_playback_creds(playback_store.clone())
                                    .await
                                    .ok()
                                    .flatten(),
                            };

                            if let Some(creds) = creds {
                                if has_loaded_track {
                                    let resume_target = queue_ctrl
                                        .current_window(MAX_PLAYBACK_WINDOW)
                                        .or_else(|| current_live_uri.clone().map(|u| (vec![u], 0)));
                                    if let Some((uris, start_index)) = resume_target {
                                        pending_resume = Some(PendingResume {
                                            uris,
                                            start_index,
                                            seek_to_ms: live_position_ms,
                                            start_playing: !user_paused,
                                        });
                                    }
                                }
                                old_engine.shutdown();
                                player_events = None;
                                spirc_exited_rx = None;
                                reconnect_deadline = None;
                                reconnect_attempts = 0;
                                eot_watchdog_deadline = None;
                                connect_generation = connect_generation.wrapping_add(1);
                                let dev_id = player::ensure_device_id(&current_config.device_id);
                                current_config.device_id = dev_id.clone();

                                spawn_engine_start(
                                    creds,
                                    EngineStartConfig {
                                        source: ConnectSource::Stored,
                                        device_id: dev_id,
                                        volume: current_config.volume,
                                        bitrate_kbps: kbps,
                                        connect_gen: connect_generation,
                                    },
                                    cache.clone(),
                                    connect_tx.clone(),
                                );
                                push_connect_status_ui(
                                    &app_weak,
                                    false,
                                    false,
                                    "Audio: Switching...",
                                    Some(format!("Switching audio quality to {kbps} kbps...")),
                                );
                                push_playback_auth_ui(
                                    &app_weak,
                                    PlaybackAuthUiState::Linking,
                                    format!("Applying {kbps} kbps Ogg Vorbis..."),
                                );
                            } else {
                                player_engine = Some(old_engine);
                                push_status_banner(
                                    &app_weak,
                                    format!("Audio quality set to {kbps} kbps (applies on reconnect)"),
                                );
                            }
                        } else {
                            push_status_banner(
                                &app_weak,
                                format!("Audio quality set to {kbps} kbps"),
                            );
                        }
                    }
                    CoreCommand::ClearCache => {
                        let cache_cl = cache.clone();
                        let app_cl = app_weak.clone();
                        let limit_mb = cache.limit_mb();
                        tokio::spawn(async move {
                            match tokio::task::spawn_blocking(move || cache_cl.clear_all()).await {
                                Ok(Ok(usage)) => {
                                    push_cache_usage_ui(&app_cl, limit_mb, usage);
                                    push_status_banner(
                                        &app_cl,
                                        format!("Cache cleared ({} MB active)", usage.total_mb_rounded()),
                                    );
                                }
                                Ok(Err(err)) => {
                                    push_status_banner(&app_cl, format!("Clear cache error: {err}"));
                                }
                                Err(err) => {
                                    tracing::warn!(error = %err, "clear cache join error");
                                }
                            }
                        });
                    }
                    CoreCommand::Shutdown => {
                        if let Some(handle) = active_catalog_task.take() {
                            handle.abort();
                        }
                        if let Some(handle) = active_playlist_task.take() {
                            handle.abort();
                        }
                        if let Some(handle) = active_search_task.take() {
                            handle.abort();
                        }
                        if let Some(handle) = active_lyrics_task.take() {
                            handle.abort();
                        }
                        if let Some(cancel) = login_cancel.take() {
                            let _ = cancel.send(());
                        }
                        if let Some(cancel) = playback_auth_cancel.take() {
                            let _ = cancel.send(());
                        }
                        if let Some(engine) = player_engine.take() {
                            engine.shutdown();
                        }
                        if let Some(disc) = zeroconf_discovery.take() {
                            let _ = tokio::time::timeout(Duration::from_secs(1), disc.shutdown()).await;
                        }
                        break;
                    }
                }
            }
            Some(outcome) = auth_rx.recv() => {
                if outcome.generation != auth_generation {
                    continue;
                }
                if outcome.kind == AuthTaskKind::InteractiveLogin {
                    login_cancel = None;
                }
                match outcome.result {
                    Ok(Some(session)) => {
                        let name = session.profile.display_name.clone();
                        let banner = format!("Signed in as {name} (Premium verified)");
                        let detail = format!("Signed in as {name} • Spotify Premium verified");
                        tracing::info!(user_id = %session.profile.user_id, verification = ?session.profile.verification, "Spotify Premium session active");

                        let ensured_device_id = player::ensure_device_id(&current_config.device_id);
                        if current_config.device_id != ensured_device_id {
                            current_config.device_id = ensured_device_id.clone();
                            let cfg_save = current_config.clone();
                            let _ = tokio::task::spawn_blocking(move || cfg_save.save()).await;
                        }

                        if let Some(cancel) = playback_auth_cancel.take() {
                            let _ = cancel.send(());
                        }
                        playback_auth_generation = playback_auth_generation.wrapping_add(1);
                        stop_zeroconf(&mut zeroconf_discovery);
                        if let Some(old_engine) = player_engine.take() {
                            old_engine.shutdown();
                        }
                        player_events = None;
                        spirc_exited_rx = None;
                        reconnect_deadline = None;
                        reconnect_attempts = 0;
                        has_loaded_track = false;
                        connect_generation = connect_generation.wrapping_add(1);

                        if let Some(handle) = active_catalog_task.take() {
                            handle.abort();
                        }
                        let cat_gen = catalog_generation.fetch_add(1, Ordering::Relaxed) + 1;
                        emit_ui_update(&app_weak, &ui_updates, &ui_dispatch_scheduled, UiUpdate::CatalogLoading(true));
                        active_catalog_task = Some(spawn_catalog_sync(
                            session.client.clone(),
                            session.profile.user_id.clone(),
                            cache.clone(),
                            cat_gen,
                            catalog_tx.clone(),
                            true,
                        ));

                        active_session = Some(session);
                        push_auth_ui(
                            &app_weak,
                            AuthUiState::SignedIn,
                            name,
                            "PREMIUM",
                            detail,
                            Some(banner),
                        );

                        match auth::load_playback_creds(playback_store.clone()).await {
                            Ok(Some(saved_creds)) => {
                                spawn_engine_start(
                                    saved_creds,
                                    EngineStartConfig {
                                        source: ConnectSource::Stored,
                                        device_id: ensured_device_id,
                                        volume: current_config.volume,
                                        bitrate_kbps: current_config.audio_bitrate,
                                        connect_gen: connect_generation,
                                    },
                                    cache.clone(),
                                    connect_tx.clone(),
                                );
                                push_connect_status_ui(
                                    &app_weak,
                                    false,
                                    false,
                                    "Audio: Reconnecting...",
                                    None,
                                );
                                push_playback_auth_ui(
                                    &app_weak,
                                    PlaybackAuthUiState::Linking,
                                    "Reconnecting saved Lunatify (PC) audio session...",
                                );
                            }
                            other => {
                                if let Err(err) = other {
                                    tracing::warn!(error = %err, "stored playback creds unreadable; clearing entry");
                                    let _ = auth::clear_playback_creds(playback_store.clone()).await;
                                }
                                let mdns_ok = ensure_zeroconf_running(
                                    &mut zeroconf_discovery,
                                    &ensured_device_id,
                                );
                                let playback_detail = if mdns_ok {
                                    "Click Authorize Audio or select Lunatify (PC) in Spotify Connect"
                                } else {
                                    "Click Authorize Audio to link Lunatify (PC) audio"
                                };
                                push_connect_status_ui(
                                    &app_weak,
                                    false,
                                    false,
                                    "Pair: Lunatify (PC)",
                                    None,
                                );
                                push_playback_auth_ui(
                                    &app_weak,
                                    PlaybackAuthUiState::NeedsPair,
                                    playback_detail,
                                );
                            }
                        }
                    }
                    Ok(None) => {
                        active_session = None;
                        push_auth_ui(
                            &app_weak,
                            AuthUiState::SignedOut,
                            "Not Signed In",
                            "SIGN IN",
                            "Enter your Spotify Client ID and sign in with a Spotify Premium account.",
                            None,
                        );
                        push_playback_auth_ui(
                            &app_weak,
                            PlaybackAuthUiState::Idle,
                            "Sign in to link audio engine (Lunatify PC).",
                        );
                    }
                    Err(err) => {
                        let msg = err.user_message();
                        let is_cancelled = matches!(err, AuthError::Cancelled);
                        let (ui_state, badge) = if is_cancelled {
                            (AuthUiState::SignedOut, "SIGN IN")
                        } else if matches!(err, AuthError::PremiumRequired { .. }) {
                            (AuthUiState::Error, "PREMIUM REQ")
                        } else {
                            (AuthUiState::Error, "AUTH ERROR")
                        };
                        active_session = None;
                        push_auth_ui(
                            &app_weak,
                            ui_state,
                            "Not Signed In",
                            badge,
                            msg.clone(),
                            Some(msg),
                        );
                        push_playback_auth_ui(
                            &app_weak,
                            PlaybackAuthUiState::Idle,
                            "Sign in to link audio engine (Lunatify PC).",
                        );
                    }
                }
            }
            Some(cat_outcome) = catalog_rx.recv() => {
                if cat_outcome.generation != catalog_generation.load(Ordering::Relaxed) {
                    continue;
                }
                if cat_outcome.from_cache {
                    if known_liked_uris.is_empty() {
                        known_liked_uris = cat_outcome.snapshot.liked_uris.clone();
                        known_liked_complete = cat_outcome.snapshot.saved_tracks_complete;
                    }
                } else {
                    known_liked_uris = cat_outcome.snapshot.liked_uris.clone();
                    known_liked_complete = cat_outcome.snapshot.saved_tracks_complete;
                }
                bootstrap_tracks = snapshot_to_bootstrap_tracks(&cat_outcome.snapshot);

                if !cat_outcome.from_cache && cat_outcome.is_final {
                    active_catalog_task = None;
                    emit_ui_update(&app_weak, &ui_updates, &ui_dispatch_scheduled, UiUpdate::CatalogLoading(false));
                    if !cat_outcome.snapshot.partial_warnings.is_empty() {
                        let first_warn = &cat_outcome.snapshot.partial_warnings[0];
                        push_status_banner(&app_weak, format!("Catalog synced with partial warning: {first_warn}"));
                    }
                    if let Ok(json) = serde_json::to_string(&cat_outcome.snapshot) {
                        let cache_cl = cache.clone();
                        let app_cl = app_weak.clone();
                        let key = catalog_cache_key(&cat_outcome.user_id);
                        let limit_mb = cache.limit_mb();
                        tokio::spawn(async move {
                            let res = tokio::task::spawn_blocking(move || {
                                let _ = cache_cl.write_metadata(&key, &json);
                                cache_cl.measure_usage()
                            })
                            .await;
                            if let Ok(usage) = res {
                                push_cache_usage_ui(&app_cl, limit_mb, usage);
                            }
                        });
                    }
                }

                emit_ui_update(
                    &app_weak,
                    &ui_updates,
                    &ui_dispatch_scheduled,
                    UiUpdate::CatalogLoaded(cat_outcome.snapshot),
                );
            }
            Some(pl_outcome) = playlist_rx.recv() => {
                if pl_outcome.generation != playlist_generation {
                    continue;
                }
                match pl_outcome.event {
                    PlaylistStreamEvent::Page(batch) => {
                        for tr in &batch.tracks {
                            if tr.liked {
                                known_liked_uris.insert(tr.uri.clone());
                            }
                        }
                        if batch.is_done {
                            active_playlist_task = None;
                            emit_ui_update(&app_weak, &ui_updates, &ui_dispatch_scheduled, UiUpdate::PlaylistLoading(false));
                        }
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::PlaylistTracksPage {
                                playlist_uri: pl_outcome.playlist_uri,
                                tracks: batch.tracks,
                                total_items: batch.total_items as i32,
                                reset: batch.is_first_page,
                                is_done: batch.is_done,
                            },
                        );
                    }
                    PlaylistStreamEvent::Error(err) => {
                        active_playlist_task = None;
                        emit_ui_update(&app_weak, &ui_updates, &ui_dispatch_scheduled, UiUpdate::PlaylistLoading(false));
                        push_status_banner(&app_weak, err.user_message());
                    }
                }
            }
            Some(alb_outcome) = album_rx.recv() => {
                if alb_outcome.generation != album_generation {
                    continue;
                }
                match alb_outcome.result {
                    Ok(tracks) => {
                        for tr in &tracks {
                            if tr.liked {
                                known_liked_uris.insert(tr.uri.clone());
                            }
                        }
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::AlbumTracksLoaded {
                                album_uri: alb_outcome.album_uri,
                                tracks,
                            },
                        );
                    }
                    Err(err) => {
                        push_status_banner(&app_weak, err.user_message());
                    }
                }
            }
            Some(search_outcome) = search_rx.recv() => {
                if search_outcome.generation != search_generation {
                    continue;
                }
                active_search_task = None;
                emit_ui_update(&app_weak, &ui_updates, &ui_dispatch_scheduled, UiUpdate::SearchLoading(false));
                match search_outcome.result {
                    Ok(tracks) => {
                        for tr in &tracks {
                            if tr.liked {
                                known_liked_uris.insert(tr.uri.clone());
                            }
                        }
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::SearchResults {
                                query: search_outcome.query,
                                tracks,
                                error: None,
                            },
                        );
                    }
                    Err(err) => {
                        let msg = err.user_message();
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::SearchResults {
                                query: search_outcome.query,
                                tracks: Vec::new(),
                                error: Some(msg),
                            },
                        );
                    }
                }
            }
            Some(like_outcome) = like_rx.recv() => {
                match like_outcome.result {
                    Ok(()) => {
                        push_status_banner(
                            &app_weak,
                            if like_outcome.liked {
                                "Saved to Liked Songs"
                            } else {
                                "Removed from Liked Songs"
                            },
                        );
                    }
                    Err(err) => {
                        let reverted = !like_outcome.liked;
                        if reverted {
                            known_liked_uris.insert(like_outcome.uri.clone());
                        } else {
                            known_liked_uris.remove(&like_outcome.uri);
                        }
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::TrackLikeUpdated {
                                uri: like_outcome.uri,
                                liked: reverted,
                                error: Some(err.user_message()),
                            },
                        );
                    }
                }
            }
            Some(checked) = checked_like_rx.recv() => {
                for (uri, liked) in checked.flags {
                    if liked {
                        known_liked_uris.insert(uri.clone());
                    } else {
                        known_liked_uris.remove(&uri);
                    }
                    emit_ui_update(
                        &app_weak,
                        &ui_updates,
                        &ui_dispatch_scheduled,
                        UiUpdate::TrackLikeUpdated {
                            uri,
                            liked,
                            error: None,
                        },
                    );
                }
            }
            Some(lrc_outcome) = lyrics_rx.recv() => {
                if lrc_outcome.generation != lyrics_generation {
                    continue;
                }
                active_lyrics_task = None;
                match lrc_outcome.outcome {
                    LyricsOutcome::Loaded(track_lyrics) => {
                        if !track_lyrics.from_cache {
                            let cache_cl = cache.clone();
                            let app_cl = app_weak.clone();
                            let limit_mb = cache.limit_mb();
                            tokio::spawn(async move {
                                if let Ok(usage) =
                                    tokio::task::spawn_blocking(move || cache_cl.measure_usage()).await
                                {
                                    push_cache_usage_ui(&app_cl, limit_mb, usage);
                                }
                            });
                        }
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::LyricsLoaded {
                                track_uri: lrc_outcome.track_uri,
                                lyrics: track_lyrics,
                            },
                        );
                    }
                    LyricsOutcome::NotFound => {
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::LyricsUnavailable {
                                track_uri: lrc_outcome.track_uri,
                                message: "Lyrics not available for this track".to_owned(),
                            },
                        );
                    }
                    LyricsOutcome::Error(err) => {
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::LyricsUnavailable {
                                track_uri: lrc_outcome.track_uri,
                                message: format!("Lyrics lookup failed ({err})"),
                            },
                        );
                    }
                }
            }
            Some(playback_outcome) = playback_auth_rx.recv() => {
                if playback_outcome.generation != playback_auth_generation {
                    continue;
                }
                playback_auth_cancel = None;
                match playback_outcome.result {
                    Ok(playback_token) => {
                        if active_session.is_none() {
                            continue;
                        }
                        if let Some(old_engine) = player_engine.take() {
                            old_engine.shutdown();
                        }
                        player_events = None;
                        spirc_exited_rx = None;
                        reconnect_deadline = None;
                        reconnect_attempts = 0;
                        has_loaded_track = false;
                        connect_generation = connect_generation.wrapping_add(1);
                        let dev_id = player::ensure_device_id(&current_config.device_id);
                        current_config.device_id = dev_id.clone();

                        spawn_engine_start(
                            Credentials::with_access_token(playback_token),
                            EngineStartConfig {
                                source: ConnectSource::PlaybackOAuth,
                                device_id: dev_id,
                                volume: current_config.volume,
                                bitrate_kbps: current_config.audio_bitrate,
                                connect_gen: connect_generation,
                            },
                            cache.clone(),
                            connect_tx.clone(),
                        );
                        push_playback_auth_ui(
                            &app_weak,
                            PlaybackAuthUiState::Linking,
                            "Connecting Lunatify (PC) audio engine...",
                        );
                        push_connect_status_ui(
                            &app_weak,
                            false,
                            false,
                            "Connect: Starting...",
                            None,
                        );
                    }
                    Err(AuthError::Cancelled) => {}
                    Err(err) => {
                        let msg = err.user_message();
                        if player_engine.is_none() && active_session.is_some() {
                            let _ = ensure_zeroconf_running(
                                &mut zeroconf_discovery,
                                &current_config.device_id,
                            );
                            push_connect_status_ui(
                                &app_weak,
                                false,
                                false,
                                "Pair: Lunatify (PC)",
                                Some(msg.clone()),
                            );
                            push_playback_auth_ui(
                                &app_weak,
                                PlaybackAuthUiState::NeedsPair,
                                msg,
                            );
                        } else {
                            push_status_banner(&app_weak, msg);
                        }
                    }
                }
            }
            maybe_zeroconf = async {
                match zeroconf_discovery.as_mut() {
                    Some(disc) => disc.next().await,
                    None => std::future::pending().await,
                }
            } => {
                match maybe_zeroconf {
                    Some(creds) if active_session.is_some() => {
                        stop_zeroconf(&mut zeroconf_discovery);
                        if let Some(cancel) = playback_auth_cancel.take() {
                            let _ = cancel.send(());
                        }
                        playback_auth_generation = playback_auth_generation.wrapping_add(1);
                        if let Some(old_engine) = player_engine.take() {
                            old_engine.shutdown();
                        }
                        player_events = None;
                        spirc_exited_rx = None;
                        reconnect_deadline = None;
                        reconnect_attempts = 0;
                        has_loaded_track = false;
                        connect_generation = connect_generation.wrapping_add(1);
                        let dev_id = player::ensure_device_id(&current_config.device_id);
                        current_config.device_id = dev_id.clone();

                        spawn_engine_start(
                            creds,
                            EngineStartConfig {
                                source: ConnectSource::Zeroconf,
                                device_id: dev_id,
                                volume: current_config.volume,
                                bitrate_kbps: current_config.audio_bitrate,
                                connect_gen: connect_generation,
                            },
                            cache.clone(),
                            connect_tx.clone(),
                        );
                        push_playback_auth_ui(
                            &app_weak,
                            PlaybackAuthUiState::Linking,
                            "Pairing Lunatify (PC) via Spotify Connect...",
                        );
                        push_connect_status_ui(
                            &app_weak,
                            false,
                            false,
                            "Connect: Pairing...",
                            Some("Spotify Connect pairing received — connecting Lunatify (PC)...".to_owned()),
                        );
                    }
                    Some(_) => {
                        stop_zeroconf(&mut zeroconf_discovery);
                    }
                    None => {
                        tracing::warn!("Spotify Connect Zeroconf discovery stream ended");
                        zeroconf_discovery = None;
                    }
                }
            }
            Some(connect_outcome) = connect_rx.recv() => {
                if connect_outcome.generation != connect_generation {
                    if let Ok((engine, _, _)) = connect_outcome.result {
                        engine.shutdown();
                    }
                    continue;
                }
                match connect_outcome.result {
                    Ok((engine, events, exit_rx)) => {
                        stop_zeroconf(&mut zeroconf_discovery);
                        if let Some(cancel) = playback_auth_cancel.take() {
                            let _ = cancel.send(());
                        }
                        playback_auth_generation = playback_auth_generation.wrapping_add(1);
                        reconnect_deadline = None;
                        reconnect_attempts = 0;

                        if let Some(reusable) = engine.reusable_credentials() {
                            let playback_store_cl = playback_store.clone();
                            tokio::spawn(async move {
                                if let Err(err) = auth::save_playback_creds(playback_store_cl, reusable).await {
                                    tracing::warn!(error = %err, "failed to save playback credentials to keyring");
                                }
                            });
                        }

                        let dev_id = engine.device_id().to_owned();
                        if current_config.device_id != dev_id {
                            current_config.device_id = dev_id;
                            let cfg_save = current_config.clone();
                            tokio::spawn(async move {
                                let _ = tokio::task::spawn_blocking(move || cfg_save.save()).await;
                            });
                        }
                        if queue_ctrl.shuffle_on {
                            let _ = engine.set_shuffle(true);
                        }
                        if queue_ctrl.repeat_mode != 0 {
                            let _ = engine.set_repeat_mode(queue_ctrl.repeat_mode);
                        }
                        player_engine = Some(engine);
                        player_events = Some(events);
                        spirc_exited_rx = Some(exit_rx);

                        let resuming = pending_resume.take();
                        push_connect_status_ui(
                            &app_weak,
                            true,
                            resuming.as_ref().is_some_and(|r| r.start_playing),
                            "Connect: Lunatify (PC)",
                            Some(if resuming.is_some() {
                                "Audio engine reconnected: resuming playback".to_owned()
                            } else {
                                "Spotify Connect ready: Lunatify (PC)".to_owned()
                            }),
                        );
                        push_playback_auth_ui(
                            &app_weak,
                            PlaybackAuthUiState::Ready,
                            format!(
                                "Lunatify (PC) ready • {} kbps • Saved in Windows Credential Manager",
                                current_config.audio_bitrate
                            ),
                        );

                        if let Some(resume) = resuming
                            && let Some(eng) = player_engine.as_ref()
                        {
                            user_paused = !resume.start_playing;
                            eot_expected_next_playing = resume.start_playing;
                            if let Err(err) = eng.load_tracks_with_options(
                                resume.uris,
                                resume.start_index,
                                resume.seek_to_ms,
                                resume.start_playing,
                                true,
                            ) {
                                tracing::warn!(error = %err, "failed to resume playback after reconnect");
                            }
                        }
                    }
                    Err(err) => {
                        tracing::error!(source = ?connect_outcome.source, error = %err, "librespot connect startup failed");
                        let err_str = err.to_string();
                        let is_auth_rejection = matches!(
                            err,
                            PlayerEngineError::Connect {
                                premium_required: true,
                                ..
                            }
                        ) || err_str.contains("INVALID_CREDENTIALS")
                            || err_str.contains("BadCredentials");

                        if connect_outcome.source == ConnectSource::Stored && !is_auth_rejection && active_session.is_some() && reconnect_attempts < MAX_AUTO_RECONNECT_ATTEMPTS {
                            let delay = reconnect_backoff(reconnect_attempts);
                            reconnect_attempts += 1;
                            reconnect_deadline = Some(TokioInstant::now() + delay);
                            push_connect_status_ui(
                                &app_weak,
                                false,
                                false,
                                "Audio: Retrying...",
                                Some(format!(
                                    "Audio connection interrupted; retrying in {}s...",
                                    delay.as_secs()
                                )),
                            );
                            continue;
                        }

                        if connect_outcome.source == ConnectSource::Stored && is_auth_rejection {
                            let _ = auth::clear_playback_creds(playback_store.clone()).await;
                        }
                        let _ = ensure_zeroconf_running(
                            &mut zeroconf_discovery,
                            &current_config.device_id,
                        );
                        let msg = match &err {
                            PlayerEngineError::Connect { premium_required: true, .. } => {
                                "Spotify Premium is required for audio streaming.".to_owned()
                            }
                            _ if connect_outcome.source == ConnectSource::Stored => {
                                "Saved audio session expired. Click Authorize Audio or select Lunatify (PC) in Spotify."
                                    .to_owned()
                            }
                            _ if err_str.contains("INVALID_CREDENTIALS") => {
                                "Spotify rejected OAuth token for login5. Open Spotify app & select Lunatify (PC) (Zeroconf) to pair."
                                    .to_owned()
                            }
                            _ => format!("Audio engine error: {err}"),
                        };
                        push_connect_status_ui(
                            &app_weak,
                            false,
                            false,
                            "Pair: Lunatify (PC)",
                            Some(msg.clone()),
                        );
                        push_playback_auth_ui(
                            &app_weak,
                            PlaybackAuthUiState::NeedsPair,
                            msg,
                        );
                    }
                }
            }
            _ = async {
                match spirc_exited_rx.as_mut() {
                    Some(rx) => {
                        let _ = rx.await;
                    }
                    None => std::future::pending().await,
                }
            } => {
                spirc_exited_rx = None;
                tracing::warn!("Spotify Connect Spirc task exited unexpectedly; scheduling automatic reconnect");
                if let Some(dead_engine) = player_engine.take() {
                    dead_engine.shutdown();
                }
                player_events = None;
                eot_watchdog_deadline = None;
                if !user_paused && pending_resume.is_none() {
                    if let Some((win, start, queue_snap)) =
                        queue_ctrl.advance_next(MAX_PLAYBACK_WINDOW, false)
                    {
                        if let Some(snapshot) = queue_snap {
                            emit_ui_update(
                                &app_weak,
                                &ui_updates,
                                &ui_dispatch_scheduled,
                                UiUpdate::LiveQueueUpdated(snapshot),
                            );
                        }
                        pending_resume = Some(PendingResume {
                            uris: win,
                            start_index: start,
                            seek_to_ms: 0,
                            start_playing: !user_paused,
                        });
                    } else if let Some((win, start)) = queue_ctrl.current_window(MAX_PLAYBACK_WINDOW) {
                        pending_resume = Some(PendingResume {
                            uris: win,
                            start_index: start,
                            seek_to_ms: live_position_ms,
                            start_playing: !user_paused,
                        });
                    }
                }
                if active_session.is_some() {
                    let delay = reconnect_backoff(reconnect_attempts);
                    reconnect_attempts += 1;
                    reconnect_deadline = Some(TokioInstant::now() + delay);
                    push_connect_status_ui(
                        &app_weak,
                        false,
                        false,
                        "Audio: Reconnecting...",
                        Some("Spotify Connect session dropped; reconnecting...".to_owned()),
                    );
                }
            }
            _ = async {
                match reconnect_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                reconnect_deadline = None;
                if active_session.is_none() || player_engine.is_some() {
                    continue;
                }
                match auth::load_playback_creds(playback_store.clone()).await {
                    Ok(Some(saved_creds)) => {
                        connect_generation = connect_generation.wrapping_add(1);
                        let dev_id = player::ensure_device_id(&current_config.device_id);
                        current_config.device_id = dev_id.clone();
                        spawn_engine_start(
                            saved_creds,
                            EngineStartConfig {
                                source: ConnectSource::Stored,
                                device_id: dev_id,
                                volume: current_config.volume,
                                bitrate_kbps: current_config.audio_bitrate,
                                connect_gen: connect_generation,
                            },
                            cache.clone(),
                            connect_tx.clone(),
                        );
                    }
                    _ => {
                        let _ = ensure_zeroconf_running(
                            &mut zeroconf_discovery,
                            &current_config.device_id,
                        );
                        push_connect_status_ui(
                            &app_weak,
                            false,
                            false,
                            "Pair: Lunatify (PC)",
                            Some("Reconnect failed: click Authorize Audio in Settings".to_owned()),
                        );
                    }
                }
            }
            _ = async {
                match eot_watchdog_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                eot_watchdog_deadline = None;
                if user_paused {
                    continue;
                }
                if let Some((win, start, queue_snap)) =
                    queue_ctrl.advance_next(MAX_PLAYBACK_WINDOW, false)
                {
                    if let Some(snapshot) = queue_snap {
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::LiveQueueUpdated(snapshot),
                        );
                    }
                    if let Some(engine) = player_engine.as_ref() {
                        tracing::info!(
                            track_count = win.len(),
                            start_index = start,
                            "EndOfTrack watchdog advancing playback to next track"
                        );
                        eot_expected_next_playing = true;
                        if let Err(err) = engine.load_tracks_with_flush(win.clone(), start, false) {
                            tracing::warn!(error = %err, "watchdog load_tracks failed; triggering Spirc reconnect");
                            pending_resume = Some(PendingResume {
                                uris: win,
                                start_index: start,
                                seek_to_ms: 0,
                                start_playing: !user_paused,
                            });
                            if let Some(dead) = player_engine.take() {
                                dead.shutdown();
                            }
                            player_events = None;
                            spirc_exited_rx = None;
                            reconnect_deadline = Some(TokioInstant::now());
                        }
                    } else if active_session.is_some() {
                        pending_resume = Some(PendingResume {
                            uris: win,
                            start_index: start,
                            seek_to_ms: 0,
                            start_playing: !user_paused,
                        });
                        if reconnect_deadline.is_none() {
                            reconnect_deadline = Some(TokioInstant::now());
                        }
                    }
                }
            }
            _ = async {
                match volume_sync_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                volume_sync_deadline = None;
                if let Some(vol) = pending_sync_volume.take()
                    && let Some(engine) = player_engine.as_ref()
                    && let Err(err) = engine.sync_connect_volume(vol)
                {
                    tracing::debug!(error = %err, "failed to sync debounced librespot volume");
                }
            }
            maybe_event = async {
                match player_events.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                let Some(event) = maybe_event else {
                    player_events = None;
                    continue;
                };
                match event {
                    PlayerEvent::TrackChanged { audio_item } => {
                        let info = player::extract_track_metadata(&audio_item);
                        if info.is_podcast {
                            if let Some(engine) = player_engine.as_ref() {
                                let _ = engine.pause();
                            }
                            push_status_banner(
                                &app_weak,
                                "Lunatify is music-only (podcast playback skipped)",
                            );
                            continue;
                        }

                        has_loaded_track = true;
                        eot_watchdog_deadline = None;
                        current_live_uri = Some(info.uri.clone());
                        current_live_duration_ms = info.duration_ms;
                        live_position_ms = 0;
                        queue_ctrl.sync_playing_uri(&info.uri);

                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::LiveTrackChanged { info: info.clone() },
                        );

                        // Cancel any stale lyrics fetch and query cache/LRCLIB for the new track.
                        lyrics_generation = lyrics_generation.wrapping_add(1);
                        let lrc_gen = lyrics_generation;
                        if let Some(prev) = active_lyrics_task.take() {
                            prev.abort();
                        }
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::LyricsLoading {
                                track_uri: info.uri.clone(),
                            },
                        );
                        let lrc_query = LyricsQuery {
                            track_uri: info.uri.clone(),
                            title: info.title.clone(),
                            artist: info.artist.clone(),
                            album: info.album.clone(),
                            duration_secs: (info.duration_ms + 500) / 1000,
                        };
                        let http_lrc = http_client.clone();
                        let cache_lrc = cache.clone();
                        let lrc_tx_cl = lyrics_tx.clone();
                        active_lyrics_task = Some(tokio::spawn(async move {
                            let outcome = lyrics::fetch_lyrics(&http_lrc, &cache_lrc, &lrc_query).await;
                            let _ = lrc_tx_cl
                                .send(LyricsFetchOutcome {
                                    generation: lrc_gen,
                                    track_uri: lrc_query.track_uri,
                                    outcome,
                                })
                                .await;
                        }));

                        // Query live Saved status for the playing track so external Spotify Connect tracks also reflect Like state.
                        if let Some(session) = active_session.as_ref()
                            && spotify_api::extract_track_id_from_uri(&info.uri).is_some()
                        {
                            let client_cl = session.client.clone();
                            let uri_cl = info.uri.clone();
                            let tx_cl = checked_like_tx.clone();
                            tokio::spawn(async move {
                                if let Ok(map) = spotify_api::check_tracks_saved(&client_cl, &[uri_cl]).await {
                                    let flags = map.into_iter().collect();
                                    let _ = tx_cl.send(CheckedLikedOutcome { flags }).await;
                                }
                            });
                        }

                        // Throttle audio disk cache pruning to at most once per minute so song transitions stay snappy.
                        let now_ms = now_epoch_ms();
                        if now_ms.saturating_sub(last_audio_cache_enforce_ms) >= AUDIO_CACHE_ENFORCE_THROTTLE_MS {
                            last_audio_cache_enforce_ms = now_ms;
                            let cache_cl = cache.clone();
                            let app_cl = app_weak.clone();
                            let limit_mb = cache.limit_mb();
                            tokio::spawn(async move {
                                if let Ok(Ok(usage)) =
                                    tokio::task::spawn_blocking(move || cache_cl.enforce_audio_limit())
                                        .await
                                {
                                    push_cache_usage_ui(&app_cl, limit_mb, usage);
                                }
                            });
                        }

                        // Async fetch + decode high-resolution cover art for active player with generation guard.
                        if let Some(cover_url) = info.cover_url {
                            let expected_gen = cover_generation.fetch_add(1, Ordering::Relaxed) + 1;
                            let gen_ref = cover_generation.clone();
                            let http_cl = http_client.clone();
                            let cache_cl = cache.clone();
                            let app_cl = app_weak.clone();
                            let mini_cl = mini_weak.clone();
                            tokio::spawn(async move {
                                if let Some((w, h, rgba)) =
                                    player::fetch_and_decode_cover(&http_cl, &cache_cl, &cover_url)
                                        .await
                                {
                                    if gen_ref.load(Ordering::Relaxed) != expected_gen {
                                        return;
                                    }
                                    let _ = slint::invoke_from_event_loop(move || {
                                        if gen_ref.load(Ordering::Relaxed) != expected_gen {
                                            return;
                                        }
                                        let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                                            &rgba, w, h,
                                        );
                                        let img = slint::Image::from_rgba8(buf);
                                        if let Some(app) = app_cl.upgrade() {
                                            let mut tr = app.get_current_track();
                                            tr.cover = img.clone();
                                            app.set_current_track(tr);
                                        }
                                        if let Some(mini) = mini_cl.upgrade() {
                                            let mut mtr = mini.get_current_track();
                                            mtr.cover = img;
                                            mini.set_current_track(mtr);
                                        }
                                    });
                                }
                            });
                        }
                    }
                    PlayerEvent::Playing { position_ms, .. }
                    | PlayerEvent::PositionChanged { position_ms, .. }
                    | PlayerEvent::PositionCorrection { position_ms, .. }
                    | PlayerEvent::Seeked { position_ms, .. } => {
                        live_position_ms = position_ms;
                        eot_watchdog_deadline = None;
                        eot_expected_next_playing = false;
                        user_paused = false;
                        if let Some(engine) = player_engine.as_ref() {
                            engine.mark_active();
                        }
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::LivePositionTick {
                                position_ms,
                                duration_ms: current_live_duration_ms,
                                is_playing: true,
                                stopped: false,
                            },
                        );
                    }
                    PlayerEvent::Paused { position_ms, .. } => {
                        live_position_ms = position_ms;
                        // Defeat librespot's stale `connect_state.is_playing() == false` race on EndOfTrack:
                        // if Spirc auto-loaded the next track paused right after track end while the user
                        // did not pause, resume it immediately once.
                        if eot_expected_next_playing && !user_paused && position_ms <= 2500 {
                            eot_expected_next_playing = false;
                            if let Some(engine) = player_engine.as_ref() {
                                tracing::info!("auto-resuming next track loaded paused after EndOfTrack");
                                let _ = engine.play();
                                continue;
                            }
                        }
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::LivePositionTick {
                                position_ms,
                                duration_ms: current_live_duration_ms,
                                is_playing: false,
                                stopped: false,
                            },
                        );
                    }
                    PlayerEvent::Stopped { .. } => {
                        let ended_near_tail = !user_paused
                            && current_live_duration_ms > 5_000
                            && live_position_ms.saturating_add(3_500) >= current_live_duration_ms;
                        live_position_ms = 0;
                        emit_ui_update(
                            &app_weak,
                            &ui_updates,
                            &ui_dispatch_scheduled,
                            UiUpdate::LivePositionTick {
                                position_ms: 0,
                                duration_ms: current_live_duration_ms,
                                is_playing: false,
                                stopped: true,
                            },
                        );
                        if ended_near_tail && eot_watchdog_deadline.is_none() {
                            eot_watchdog_deadline =
                                Some(TokioInstant::now() + Duration::from_millis(600));
                        }
                    }
                    PlayerEvent::VolumeChanged { volume } => {
                        let norm = player::volume_u16_to_f32(volume);
                        current_config.volume = norm;
                        let app_cl = app_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = app_cl.upgrade() {
                                app.set_volume(norm);
                            }
                        });
                    }
                    PlayerEvent::ShuffleChanged { shuffle } => {
                        queue_ctrl.set_shuffle(shuffle);
                        let app_cl = app_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = app_cl.upgrade() {
                                app.set_shuffle_on(shuffle);
                            }
                        });
                    }
                    PlayerEvent::RepeatChanged { context, track } => {
                        let mode = if track {
                            2
                        } else if context {
                            1
                        } else {
                            0
                        };
                        queue_ctrl.set_repeat_mode(mode);
                        let app_cl = app_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = app_cl.upgrade() {
                                app.set_repeat_mode(mode);
                            }
                        });
                    }
                    PlayerEvent::EndOfTrack { .. } => {
                        if queue_ctrl.has_manual_queue() {
                            if let Some((win, start, queue_snap)) =
                                queue_ctrl.advance_next(MAX_PLAYBACK_WINDOW, false)
                            {
                                if let Some(snapshot) = queue_snap {
                                    emit_ui_update(
                                        &app_weak,
                                        &ui_updates,
                                        &ui_dispatch_scheduled,
                                        UiUpdate::LiveQueueUpdated(snapshot),
                                    );
                                }
                                if let Some(engine) = player_engine.as_ref() {
                                    eot_expected_next_playing = !user_paused;
                                    let _ = engine.load_tracks_with_flush(win, start, false);
                                }
                            }
                        } else if !user_paused {
                            // Let Spirc's native gapless transition run first; recover cleanly if it stalls.
                            eot_expected_next_playing = true;
                            eot_watchdog_deadline =
                                Some(TokioInstant::now() + Duration::from_millis(EOT_WATCHDOG_MS));
                        }
                    }
                    PlayerEvent::Unavailable { .. } => {
                        push_status_banner(&app_weak, "Track unavailable; skipping to next");
                        if !user_paused && eot_watchdog_deadline.is_none() {
                            eot_expected_next_playing = true;
                            eot_watchdog_deadline = Some(
                                TokioInstant::now() + Duration::from_millis(UNAVAILABLE_WATCHDOG_MS),
                            );
                        }
                    }
                    PlayerEvent::SessionConnected { .. } => {
                        if let Some(engine) = player_engine.as_ref() {
                            engine.mark_active();
                        }
                    }
                    PlayerEvent::SessionDisconnected { .. } => {
                        if let Some(engine) = player_engine.as_ref() {
                            engine.mark_inactive();
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_queued(uri: &str) -> QueuedSpotifyTrack {
        QueuedSpotifyTrack {
            uri: uri.to_owned(),
            title: uri.to_owned(),
            artist: "Artist".to_owned(),
            album: "Album".to_owned(),
            duration_secs: 180,
            cover_url: None,
        }
    }

    #[test]
    fn slice_playback_window_keeps_small_lists_and_windows_large_playlists() {
        let small: Vec<String> = (0..10).map(|i| format!("spotify:track:t{i}")).collect();
        let (sliced, idx) = slice_playback_window(small.clone(), 7, 250);
        assert_eq!(sliced, small);
        assert_eq!(idx, 7);

        let large: Vec<String> = (0..1000).map(|i| format!("spotify:track:t{i}")).collect();
        let (mid_slice, mid_idx) = slice_playback_window(large.clone(), 500, 250);
        assert_eq!(mid_slice.len(), 250);
        assert_eq!(mid_slice[mid_idx], "spotify:track:t500");
        assert_eq!(mid_idx, 50);

        let (tail_slice, tail_idx) = slice_playback_window(large, 995, 250);
        assert_eq!(tail_slice.len(), 250);
        assert_eq!(tail_slice[tail_idx], "spotify:track:t995");
        assert_eq!(tail_idx, 245);
    }

    #[test]
    fn queue_controller_advances_across_window_boundary_and_preserves_playlist_after_manual_queue() {
        let mut ctrl = PlaybackQueueController::default();
        let full: Vec<String> = (0..600).map(|i| format!("spotify:track:pl{i}")).collect();

        // Start right at the edge of the first 250-track Spirc window.
        let (win0, start0) = ctrl.set_context(full.clone(), 249, 250);
        assert_eq!(win0[start0], "spotify:track:pl249");

        // Enqueue a manual track: popping it must keep remaining playlist tracks behind it.
        let snap = ctrl.push_queue(sample_queued("spotify:track:queued1"));
        assert_eq!(snap.len(), 1);
        let (q_win, q_start, q_snap) = ctrl
            .advance_next(250, false)
            .expect("manual queue pop should return combined window");
        assert_eq!(q_start, 0);
        assert_eq!(q_win[0], "spotify:track:queued1");
        assert_eq!(q_win[1], "spotify:track:pl250");
        assert_eq!(q_snap.expect("queue snapshot").len(), 0);

        // Next advance continues seamlessly past track 250 into the rest of the 600-track playlist.
        let (next_win, next_start, _) = ctrl
            .advance_next(250, false)
            .expect("should slide window to track 250");
        assert_eq!(next_win[next_start], "spotify:track:pl250");
        assert_eq!(next_win[next_start + 1], "spotify:track:pl251");
    }

    #[test]
    fn queue_controller_handles_repeat_modes_and_end_of_playlist() {
        let mut ctrl = PlaybackQueueController::default();
        let list = vec![
            "spotify:track:a".to_owned(),
            "spotify:track:b".to_owned(),
        ];
        ctrl.set_context(list, 1, 250);

        // Repeat Off at last track stops cleanly.
        ctrl.set_repeat_mode(0);
        assert!(ctrl.advance_next(250, false).is_none());

        // Repeat One replays current track on natural EndOfTrack, but skips on explicit Next.
        ctrl.set_repeat_mode(2);
        let (rep_win, rep_idx, _) = ctrl.advance_next(250, false).expect("repeat one");
        assert_eq!(rep_win[rep_idx], "spotify:track:b");

        // Repeat All wraps back to index 0.
        ctrl.set_repeat_mode(1);
        let (wrap_win, wrap_idx, _) = ctrl.advance_next(250, false).expect("repeat context wrap");
        assert_eq!(wrap_win[wrap_idx], "spotify:track:a");
    }

    #[test]
    fn queue_controller_shuffle_advances_to_distinct_track() {
        let mut ctrl = PlaybackQueueController::default();
        let list: Vec<String> = (0..12).map(|i| format!("spotify:track:s{i}")).collect();
        ctrl.set_context(list, 0, 250);
        ctrl.set_shuffle(true);

        let (win1, idx1, _) = ctrl.advance_next(250, false).expect("first shuffle");
        assert_ne!(win1[idx1], "spotify:track:s0");
        let (win2, idx2, _) = ctrl.advance_next(250, false).expect("second shuffle");
        assert_ne!(win2[idx2], win1[idx1]);
    }
}
