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

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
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
}

#[cfg(not(target_os = "windows"))]
mod imp {
    pub fn apply_window_chrome(_window: &slint::Window, _theme_id: i32, _maximized: bool) {}
}

pub use imp::apply_window_chrome;
