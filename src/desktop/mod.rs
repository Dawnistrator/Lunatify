pub mod hotkeys;
pub mod single_instance;
pub mod smtc;
pub mod tray;
pub mod win_dwm;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::AppWindow;

/// OS-originated actions delivered from Windows SMTC, System Tray, and Global Hotkeys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopAction {
    Play,
    Pause,
    TogglePlay,
    Stop,
    Next,
    Prev,
    SeekMs(u32),
    SeekRelativeMs(i64),
    ShowWindow,
    ToggleWindow,
    ToggleMiniPlayer,
    QuitApp,
}

/// Thread-safe queue that wakes the Slint main event loop when OS callbacks fire.
#[derive(Clone)]
pub struct DesktopActionQueue {
    app_weak: slint::Weak<AppWindow>,
    queue: Arc<Mutex<VecDeque<DesktopAction>>>,
}

impl DesktopActionQueue {
    #[must_use]
    pub fn new(app_weak: slint::Weak<AppWindow>) -> Self {
        Self {
            app_weak,
            queue: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn push(&self, action: DesktopAction) {
        if let Ok(mut guard) = self.queue.lock() {
            guard.push_back(action);
        }
        let app_cl = self.app_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = app_cl.upgrade() {
                app.invoke_dispatch_desktop_actions();
            }
        });
    }

    #[must_use]
    pub fn drain(&self) -> Vec<DesktopAction> {
        let Ok(mut guard) = self.queue.lock() else {
            return Vec::new();
        };
        guard.drain(..).collect()
    }
}

/// Open an external `http://` or `https://` URL in the OS default browser.
pub fn open_external_url(url: &str) -> Result<(), String> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err("refusing to open non-HTTP(S) URL".to_owned());
    }

    #[cfg(target_os = "windows")]
    {
        use core::ffi::c_void;
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::ptr::null;

        const SW_SHOWNORMAL: i32 = 1;

        #[link(name = "shell32")]
        unsafe extern "system" {
            fn ShellExecuteW(
                hwnd: *mut c_void,
                lp_operation: *const u16,
                lp_file: *const u16,
                lp_parameters: *const u16,
                lp_directory: *const u16,
                n_show_cmd: i32,
            ) -> isize;
        }

        let op: Vec<u16> = OsStr::new("open").encode_wide().chain([0]).collect();
        let target: Vec<u16> = OsStr::new(url).encode_wide().chain([0]).collect();

        // SAFETY: `op` and `target` are valid, NUL-terminated UTF-16 buffers that outlive
        // the synchronous `ShellExecuteW` call; null pointers are valid for optional args.
        let result = unsafe {
            ShellExecuteW(
                core::ptr::null_mut(),
                op.as_ptr(),
                target.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            )
        };

        if result > 32 {
            Ok(())
        } else {
            Err(format!("ShellExecuteW failed with code {result}"))
        }
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("failed to launch browser: {e}"))
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("failed to launch browser: {e}"))
    }
}
