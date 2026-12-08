#[cfg(target_os = "windows")]
mod imp {
    use core::ffi::c_void;
    use core::mem::size_of_val;

    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWA_BORDER_COLOR: u32 = 34;

    const DWMWCP_DONOTROUND: u32 = 1;
    const DWMWCP_ROUND: u32 = 2;

    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;
    const IMAGE_ICON: u32 = 1;
    const LR_DEFAULTCOLOR: u32 = 0x0000;
    const LR_SHARED: u32 = 0x8000;
    const SM_CXICON: i32 = 11;
    const SM_CYICON: i32 = 12;
    const SM_CXSMICON: i32 = 49;
    const SM_CYSMICON: i32 = 50;
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn BringWindowToTop(hwnd: *mut c_void) -> i32;
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn IsIconic(hwnd: *mut c_void) -> i32;
        fn LoadImageW(
            h_inst: *mut c_void,
            name: *const u16,
            img_type: u32,
            cx: i32,
            cy: i32,
            fu_load: u32,
        ) -> *mut c_void;
        fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
        fn ShowWindow(hwnd: *mut c_void, n_cmd_show: i32) -> i32;
    }

    fn border_colorref(theme_id: i32) -> u32 {
        // COLORREF layout is 0x00BBGGRR
        match theme_id {
            1 => 0x0041_FF00, // CMD Green (#00FF41)
            2 => 0x0000_B0FF, // Amber CRT (#FFB000)
            3 => 0x00FF_F000, // Cyan Matrix (#00F0FF)
            4 => 0x00BF_BFBF, // Paper Swiss (#BFBFBF)
            5 => 0x00FF_528C, // Lunar Violet (#8C52FF)
            _ => 0x004A_4A4A, // Pitch Black subtle border (#4A4A4A)
        }
    }

    /// Bind the embedded multi-resolution `lunatify.ico` (resource ID 1) onto the Win32 `HWND`
    /// so Windows 11 taskbar, taskbar preview thumbnail, and Alt-Tab always show the crisp brand icon.
    ///
    /// Returns `true` when the live Win32 `HWND` was available and `ICON_BIG` was applied.
    pub fn apply_window_icon(window: &slint::Window) -> bool {
        let mut applied = false;
        window.with_winit_window(|winit_win| {
            let Ok(handle) = winit_win.window_handle() else {
                return;
            };
            let RawWindowHandle::Win32(win32) = handle.as_raw() else {
                return;
            };
            let hwnd = win32.hwnd.get() as *mut c_void;

            // SAFETY: `hwnd` is a live Win32 HWND. `GetModuleHandleW(null)` returns the current
            // process module handle containing `winresource` icon resource ID 1 (`MAKEINTRESOURCEW(1)`).
            // `LR_SHARED` hands icon lifetime management to Windows without leaking GDI handles.
            unsafe {
                let hinst = GetModuleHandleW(core::ptr::null());
                if hinst.is_null() {
                    return;
                }
                // Win32 MAKEINTRESOURCEW(1): integer resource ID 1 encoded as a pointer-width value.
                let res_id = core::ptr::without_provenance::<u16>(1);
                let big_cx = GetSystemMetrics(SM_CXICON).max(32);
                let big_cy = GetSystemMetrics(SM_CYICON).max(32);
                let small_cx = GetSystemMetrics(SM_CXSMICON).max(16);
                let small_cy = GetSystemMetrics(SM_CYSMICON).max(16);

                let hicon_big = LoadImageW(
                    hinst,
                    res_id,
                    IMAGE_ICON,
                    big_cx,
                    big_cy,
                    LR_DEFAULTCOLOR | LR_SHARED,
                );
                if !hicon_big.is_null() {
                    let _ = SendMessageW(hwnd, WM_SETICON, ICON_BIG, hicon_big as isize);
                    applied = true;
                }
                let hicon_small = LoadImageW(
                    hinst,
                    res_id,
                    IMAGE_ICON,
                    small_cx,
                    small_cy,
                    LR_DEFAULTCOLOR | LR_SHARED,
                );
                if !hicon_small.is_null() {
                    let _ = SendMessageW(hwnd, WM_SETICON, ICON_SMALL, hicon_small as isize);
                }
            }
        });
        applied
    }

    pub fn apply_window_chrome(window: &slint::Window, theme_id: i32, maximized: bool) {
        let is_terminal = matches!(theme_id, 1..=3);
        let corner_pref: u32 = if maximized || is_terminal {
            DWMWCP_DONOTROUND
        } else {
            DWMWCP_ROUND
        };
        let border_color: u32 = border_colorref(theme_id);

        window.with_winit_window(|winit_win| {
            let Ok(handle) = winit_win.window_handle() else {
                return;
            };
            let RawWindowHandle::Win32(win32) = handle.as_raw() else {
                return;
            };
            let hwnd = win32.hwnd.get() as *mut c_void;

            // SAFETY: `hwnd` is a live Win32 HWND obtained from `winit_win.window_handle()`,
            // and both `corner_pref` and `border_color` are stack-pinned `u32` values matching
            // the 4-byte size expected by `DWMWA_WINDOW_CORNER_PREFERENCE` and `DWMWA_BORDER_COLOR`.
            unsafe {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    (&raw const corner_pref).cast(),
                    size_of_val(&corner_pref) as u32,
                );
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_BORDER_COLOR,
                    (&raw const border_color).cast(),
                    size_of_val(&border_color) as u32,
                );
            }
        });
    }

    /// Restore a minimized/hidden Win32 `HWND` and bring it into foreground focus.
    pub fn focus_window(window: &slint::Window) {
        window.with_winit_window(|winit_win| {
            let Ok(handle) = winit_win.window_handle() else {
                return;
            };
            let RawWindowHandle::Win32(win32) = handle.as_raw() else {
                return;
            };
            let hwnd = win32.hwnd.get() as *mut c_void;

            // SAFETY: `hwnd` is a live Win32 HWND obtained from `winit_win.window_handle()`.
            unsafe {
                let cmd = if IsIconic(hwnd) != 0 { SW_RESTORE } else { SW_SHOW };
                let _ = ShowWindow(hwnd, cmd);
                let _ = BringWindowToTop(hwnd);
                let _ = SetForegroundWindow(hwnd);
            }
        });
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    pub fn apply_window_chrome(_window: &slint::Window, _theme_id: i32, _maximized: bool) {}
    pub fn apply_window_icon(_window: &slint::Window) -> bool {
        true
    }
    pub fn focus_window(_window: &slint::Window) {}
}

pub use imp::{apply_window_chrome, apply_window_icon, focus_window};
