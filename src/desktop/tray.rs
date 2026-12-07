use std::sync::{Arc, OnceLock};

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::desktop::{DesktopAction, DesktopActionQueue};

static TRAY_HANDLERS_INSTALLED: OnceLock<()> = OnceLock::new();

#[derive(Clone)]
struct TrayMenuIds {
    show_hide: MenuId,
    play_pause: MenuId,
    next: MenuId,
    prev: MenuId,
    mini: MenuId,
    quit: MenuId,
}

/// Windows system tray icon and quick context menu bridge.
pub struct TrayBridge {
    tray: Option<TrayIcon>,
    play_pause_item: MenuItem,
    enabled: bool,
    last_tooltip: String,
    last_playing: Option<bool>,
}

impl TrayBridge {
    /// Build the system tray icon and install event handlers bound to `actions`.
    pub fn new(actions: DesktopActionQueue, enabled: bool) -> Self {
        let menu = Menu::new();
        let show_hide_item = MenuItem::new("Show / Hide Lunatify", true, None);
        let play_pause_item = MenuItem::new("Play / Pause", true, None);
        let next_item = MenuItem::new("Next Track", true, None);
        let prev_item = MenuItem::new("Previous Track", true, None);
        let mini_item = MenuItem::new("Toggle Mini-Player", true, None);
        let quit_item = MenuItem::new("Quit Lunatify", true, None);

        let _ = menu.append(&show_hide_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&play_pause_item);
        let _ = menu.append(&next_item);
        let _ = menu.append(&prev_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&mini_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&quit_item);

        let ids = TrayMenuIds {
            show_hide: show_hide_item.id().clone(),
            play_pause: play_pause_item.id().clone(),
            next: next_item.id().clone(),
            prev: prev_item.id().clone(),
            mini: mini_item.id().clone(),
            quit: quit_item.id().clone(),
        };

        install_handlers_once(actions, ids);

        let rgba = build_lunatify_tray_rgba(32);
        let tray = match Icon::from_rgba(rgba, 32, 32) {
            Ok(icon) => match TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("Lunatify")
                .with_icon(icon)
                .with_menu_on_left_click(false)
                .build()
            {
                Ok(built) => {
                    if !enabled {
                        let _ = built.set_visible(false);
                    }
                    Some(built)
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to create Windows system tray icon");
                    None
                }
            },
            Err(err) => {
                tracing::warn!(error = %err, "failed to build tray icon bitmap");
                None
            }
        };

        Self {
            tray,
            play_pause_item,
            enabled,
            last_tooltip: "Lunatify".to_owned(),
            last_playing: None,
        }
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled && self.tray.is_some()
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if let Some(tray) = self.tray.as_ref()
            && let Err(err) = tray.set_visible(enabled)
        {
            tracing::debug!(error = %err, "failed to update tray icon visibility");
        }
    }

    pub fn update_now_playing(&mut self, title: &str, artist: &str, is_playing: bool) {
        if self.last_playing != Some(is_playing) {
            self.last_playing = Some(is_playing);
            self.play_pause_item
                .set_text(if is_playing { "Pause" } else { "Play" });
        }

        let tooltip = if title.trim().is_empty() {
            "Lunatify".to_owned()
        } else if artist.trim().is_empty() {
            format!("Lunatify: {title}")
        } else {
            format!("Lunatify: {title} ({artist})")
        };

        // Windows NOTIFYICONDATAW tooltips truncate beyond 127 UTF-16 code units.
        let bounded: String = tooltip.chars().take(120).collect();
        if self.last_tooltip != bounded {
            self.last_tooltip = bounded.clone();
            if let Some(tray) = self.tray.as_ref() {
                let _ = tray.set_tooltip(Some(bounded));
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.tray = None;
    }
}

fn install_handlers_once(actions: DesktopActionQueue, ids: TrayMenuIds) {
    TRAY_HANDLERS_INSTALLED.get_or_init(|| {
        let icon_queue = actions.clone();
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => {
                icon_queue.push(DesktopAction::ShowWindow);
            }
            _ => {}
        }));

        let menu_queue = actions;
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let action = if event.id == ids.show_hide {
                Some(DesktopAction::ToggleWindow)
            } else if event.id == ids.play_pause {
                Some(DesktopAction::TogglePlay)
            } else if event.id == ids.next {
                Some(DesktopAction::Next)
            } else if event.id == ids.prev {
                Some(DesktopAction::Prev)
            } else if event.id == ids.mini {
                Some(DesktopAction::ToggleMiniPlayer)
            } else if event.id == ids.quit {
                Some(DesktopAction::QuitApp)
            } else {
                None
            };
            if let Some(act) = action {
                menu_queue.push(act);
            }
        })));
    });
}

/// Render Lunatify's geometric crescent-and-soundbars mark into an anti-aliased RGBA icon.
#[must_use]
pub fn build_lunatify_tray_rgba(size: u32) -> Vec<u8> {
    let dim = size.max(16);
    let mut rgba = vec![0u8; (dim * dim * 4) as usize];
    let s = dim as f32;
    let samples = 4u32;
    let inv_samples = 1.0 / (samples * samples) as f32;

    for py in 0..dim {
        for px in 0..dim {
            let mut r_acc = 0.0f32;
            let mut g_acc = 0.0f32;
            let mut b_acc = 0.0f32;
            let mut a_acc = 0.0f32;

            for sy in 0..samples {
                for sx in 0..samples {
                    let u = ((px as f32 + (sx as f32 + 0.5) / samples as f32) / s) * 24.0;
                    let v = ((py as f32 + (sy as f32 + 0.5) / samples as f32) / s) * 24.0;

                    let (r, g, b, a) = sample_lunatify_mark(u, v);
                    r_acc += r * a;
                    g_acc += g * a;
                    b_acc += b * a;
                    a_acc += a;
                }
            }

            let alpha = (a_acc * inv_samples).clamp(0.0, 1.0);
            let idx = ((py * dim + px) * 4) as usize;
            if alpha > 0.001 {
                let inv_a = 1.0 / (a_acc.max(0.001));
                rgba[idx] = (r_acc * inv_a * 255.0).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = (g_acc * inv_a * 255.0).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = (b_acc * inv_a * 255.0).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    rgba
}

fn sample_lunatify_mark(x: f32, y: f32) -> (f32, f32, f32, f32) {
    // Rounded dark obsidian tile so the white mark stays sharp on light and dark taskbars.
    let tile_sdf = rounded_box_sdf(x - 12.0, y - 12.0, 11.2, 11.2, 5.2);
    if tile_sdf > 0.0 {
        return (0.0, 0.0, 0.0, 0.0);
    }

    // Crescent moon on left (outer disk minus offset inner disk) + 2 vertical soundbars on right.
    let outer_moon = ((x - 9.8).powi(2) + (y - 12.0).powi(2)).sqrt() - 5.9;
    let inner_cut = ((x - 12.8).powi(2) + (y - 12.0).powi(2)).sqrt() - 4.7;
    let in_crescent = outer_moon <= 0.0 && inner_cut >= 0.0;

    let bar_short = rounded_box_sdf(x - 15.8, y - 12.0, 1.05, 3.1, 0.9) <= 0.0;
    let bar_tall = rounded_box_sdf(x - 19.0, y - 12.0, 1.05, 4.9, 0.9) <= 0.0;

    if in_crescent || bar_short || bar_tall {
        return (1.0, 1.0, 1.0, 1.0);
    }

    // Crisp 1px-equivalent rim around the obsidian tile for legibility on pure-black taskbars.
    if tile_sdf > -0.95 {
        return (0.32, 0.32, 0.36, 1.0);
    }
    (0.04, 0.04, 0.06, 1.0)
}

fn rounded_box_sdf(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_icon_rgba_has_expected_dimensions_and_visible_mark() {
        let rgba = build_lunatify_tray_rgba(32);
        assert_eq!(rgba.len(), 32 * 32 * 4);
        let white_pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] > 230 && px[1] > 230 && px[2] > 230 && px[3] > 230)
            .count();
        let transparent_corners = rgba[3] == 0;
        assert!(white_pixels >= 60, "expected crisp white mark pixels, got {white_pixels}");
        assert!(transparent_corners, "expected rounded transparent corners");
    }
}
