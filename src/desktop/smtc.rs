use std::path::Path;
use std::time::{Duration, Instant};

use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};

use crate::desktop::{DesktopAction, DesktopActionQueue};

const TIMELINE_SYNC_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmtcTrackMetadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover_url: Option<String>,
    pub duration_ms: u32,
}

/// Format a local cover file path into the `file://` URI form expected by `souvlaki` on Windows.
#[must_use]
pub fn format_local_cover_url(path: &Path) -> Option<String> {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = abs.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    if stripped.is_empty() {
        None
    } else {
        Some(format!("file://{stripped}"))
    }
}

fn map_media_event(event: MediaControlEvent) -> Option<DesktopAction> {
    match event {
        MediaControlEvent::Play => Some(DesktopAction::Play),
        MediaControlEvent::Pause => Some(DesktopAction::Pause),
        MediaControlEvent::Toggle => Some(DesktopAction::TogglePlay),
        MediaControlEvent::Stop => Some(DesktopAction::Stop),
        MediaControlEvent::Next => Some(DesktopAction::Next),
        MediaControlEvent::Previous => Some(DesktopAction::Prev),
        MediaControlEvent::SetPosition(MediaPosition(dur)) => {
            let ms = dur.as_millis().min(u128::from(u32::MAX)) as u32;
            Some(DesktopAction::SeekMs(ms))
        }
        MediaControlEvent::Seek(SeekDirection::Forward) => Some(DesktopAction::SeekRelativeMs(10_000)),
        MediaControlEvent::Seek(SeekDirection::Backward) => {
            Some(DesktopAction::SeekRelativeMs(-10_000))
        }
        MediaControlEvent::SeekBy(SeekDirection::Forward, dur) => {
            let ms = dur.as_millis().min(i64::MAX as u128) as i64;
            Some(DesktopAction::SeekRelativeMs(ms))
        }
        MediaControlEvent::SeekBy(SeekDirection::Backward, dur) => {
            let ms = dur.as_millis().min(i64::MAX as u128) as i64;
            Some(DesktopAction::SeekRelativeMs(-ms))
        }
        MediaControlEvent::Raise => Some(DesktopAction::ShowWindow),
        MediaControlEvent::Quit => Some(DesktopAction::QuitApp),
        _ => None,
    }
}

/// Bridge between Lunatify playback state and OS media transport controls (Windows SMTC).
pub struct SmtcBridge {
    controls: Option<MediaControls>,
    actions: DesktopActionQueue,
    enabled: bool,
    attached: bool,
    last_metadata: Option<SmtcTrackMetadata>,
    last_playing: Option<bool>,
    last_stopped: bool,
    last_position_ms: u32,
    last_timeline_push: Instant,
}

impl SmtcBridge {
    /// Initialize OS media controls attached to the Slint window's native handle.
    pub fn new(window: &slint::Window, actions: DesktopActionQueue, enabled: bool) -> Self {
        let hwnd = extract_native_hwnd(window);
        let controls = if cfg!(target_os = "windows") && hwnd.is_none() {
            tracing::warn!("main window HWND unavailable; skipping Windows SMTC initialization");
            None
        } else {
            let config = PlatformConfig {
                dbus_name: "lunatify",
                display_name: "Lunatify",
                hwnd,
            };
            match MediaControls::new(config) {
                Ok(ctrl) => Some(ctrl),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to initialize OS media controls (SMTC)");
                    None
                }
            }
        };

        let mut bridge = Self {
            controls,
            actions,
            enabled: false,
            attached: false,
            last_metadata: None,
            last_playing: None,
            last_stopped: true,
            last_position_ms: 0,
            last_timeline_push: Instant::now() - TIMELINE_SYNC_INTERVAL,
        };
        bridge.set_enabled(enabled);
        bridge
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;

        let Some(controls) = self.controls.as_mut() else {
            return;
        };

        if enabled {
            let queue = self.actions.clone();
            match controls.attach(move |event| {
                if let Some(action) = map_media_event(event) {
                    queue.push(action);
                }
            }) {
                Ok(()) => {
                    self.attached = true;
                    tracing::info!("Windows SMTC attached");
                    if let Some(meta) = self.last_metadata.clone() {
                        self.push_metadata_now(&meta);
                    }
                    if let Some(playing) = self.last_playing {
                        self.push_playback_now(playing, self.last_position_ms, self.last_stopped);
                    }
                }
                Err(err) => {
                    self.attached = false;
                    tracing::warn!(error = %err, "failed to attach Windows SMTC");
                }
            }
        } else if self.attached {
            if let Err(err) = controls.detach() {
                tracing::debug!(error = %err, "failed to detach Windows SMTC");
            }
            self.attached = false;
            tracing::info!("Windows SMTC detached");
        }
    }

    pub fn update_metadata(&mut self, meta: SmtcTrackMetadata) {
        if self.last_metadata.as_ref() == Some(&meta) {
            return;
        }
        if self.enabled && self.attached {
            self.push_metadata_now(&meta);
        }
        self.last_metadata = Some(meta);
    }

    pub fn update_playback(&mut self, is_playing: bool, position_ms: u32, stopped: bool, force: bool) {
        let state_changed = self.last_playing != Some(is_playing) || self.last_stopped != stopped;
        let position_jumped = position_ms.abs_diff(self.last_position_ms) >= 1500;
        let interval_elapsed = self.last_timeline_push.elapsed() >= TIMELINE_SYNC_INTERVAL;

        self.last_playing = Some(is_playing);
        self.last_stopped = stopped;
        self.last_position_ms = position_ms;

        if !self.enabled || !self.attached {
            return;
        }
        if force || state_changed || position_jumped || (is_playing && interval_elapsed) {
            self.push_playback_now(is_playing, position_ms, stopped);
        }
    }

    pub fn shutdown(&mut self) {
        self.set_enabled(false);
    }

    fn push_metadata_now(&mut self, meta: &SmtcTrackMetadata) {
        let Some(controls) = self.controls.as_mut() else {
            return;
        };
        let duration = (meta.duration_ms > 0).then(|| Duration::from_millis(u64::from(meta.duration_ms)));
        let smtc_meta = MediaMetadata {
            title: (!meta.title.is_empty()).then_some(meta.title.as_str()),
            artist: (!meta.artist.is_empty()).then_some(meta.artist.as_str()),
            album: (!meta.album.is_empty()).then_some(meta.album.as_str()),
            cover_url: meta.cover_url.as_deref(),
            duration,
        };
        if let Err(err) = controls.set_metadata(smtc_meta) {
            tracing::debug!(error = %err, "SMTC set_metadata failed");
        }
    }

    fn push_playback_now(&mut self, is_playing: bool, position_ms: u32, stopped: bool) {
        let Some(controls) = self.controls.as_mut() else {
            return;
        };
        let progress = Some(MediaPosition(Duration::from_millis(u64::from(position_ms))));
        let playback = if stopped {
            MediaPlayback::Stopped
        } else if is_playing {
            MediaPlayback::Playing { progress }
        } else {
            MediaPlayback::Paused { progress }
        };
        if let Err(err) = controls.set_playback(playback) {
            tracing::debug!(error = %err, "SMTC set_playback failed");
        }
        self.last_timeline_push = Instant::now();
    }
}

impl Drop for SmtcBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(target_os = "windows")]
fn extract_native_hwnd(window: &slint::Window) -> Option<*mut core::ffi::c_void> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;

    let mut result = None;
    window.with_winit_window(|winit_win| {
        if let Ok(handle) = winit_win.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            result = Some(win32.hwnd.get() as *mut core::ffi::c_void);
        }
    });
    result
}

#[cfg(not(target_os = "windows"))]
fn extract_native_hwnd(_window: &slint::Window) -> Option<*mut core::ffi::c_void> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_smtc_events_to_desktop_actions() {
        assert_eq!(map_media_event(MediaControlEvent::Play), Some(DesktopAction::Play));
        assert_eq!(map_media_event(MediaControlEvent::Pause), Some(DesktopAction::Pause));
        assert_eq!(
            map_media_event(MediaControlEvent::Toggle),
            Some(DesktopAction::TogglePlay)
        );
        assert_eq!(map_media_event(MediaControlEvent::Next), Some(DesktopAction::Next));
        assert_eq!(
            map_media_event(MediaControlEvent::Previous),
            Some(DesktopAction::Prev)
        );
        assert_eq!(
            map_media_event(MediaControlEvent::SetPosition(MediaPosition(
                Duration::from_millis(42_500)
            ))),
            Some(DesktopAction::SeekMs(42_500))
        );
        assert_eq!(
            map_media_event(MediaControlEvent::Seek(SeekDirection::Backward)),
            Some(DesktopAction::SeekRelativeMs(-10_000))
        );
    }

    #[test]
    fn local_cover_url_strips_windows_verbatim_prefix() {
        let url = format_local_cover_url(Path::new(r"C:\Temp\cover-01.png"))
            .expect("format local path");
        assert!(url.starts_with("file://"));
        assert!(!url.contains(r"\\?\"));
    }
}
