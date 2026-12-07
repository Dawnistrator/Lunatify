use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::desktop::{DesktopAction, DesktopActionQueue};

static HOTKEY_DISPATCH_TABLE: OnceLock<Arc<Mutex<HashMap<u32, DesktopAction>>>> = OnceLock::new();

/// System-wide keyboard hotkey bridge running on the Win32/Slint main thread.
pub struct HotkeyBridge {
    manager: Option<GlobalHotKeyManager>,
    registered: Vec<HotKey>,
    enabled: bool,
    hw_media_keys: bool,
}

impl HotkeyBridge {
    /// Initialize global hotkey management on the event-loop thread.
    pub fn new(
        actions: DesktopActionQueue,
        enabled: bool,
        register_hardware_media_keys: bool,
    ) -> Self {
        install_handler_once(actions);

        let manager = match GlobalHotKeyManager::new() {
            Ok(mgr) => Some(mgr),
            Err(err) => {
                tracing::warn!(error = %err, "failed to initialize GlobalHotKeyManager");
                None
            }
        };

        let mut bridge = Self {
            manager,
            registered: Vec::new(),
            enabled: false,
            hw_media_keys: false,
        };
        bridge.apply_settings(enabled, register_hardware_media_keys);
        bridge
    }

    /// Update active hotkey registrations when Settings toggles change.
    pub fn apply_settings(&mut self, enabled: bool, register_hardware_media_keys: bool) {
        if self.enabled == enabled && self.hw_media_keys == register_hardware_media_keys {
            return;
        }
        self.unregister_all();
        self.enabled = enabled;
        self.hw_media_keys = register_hardware_media_keys;

        if !enabled {
            return;
        }
        let Some(manager) = self.manager.as_ref() else {
            return;
        };

        let mut specs = base_global_hotkeys();
        if register_hardware_media_keys {
            specs.extend(hardware_media_hotkeys());
        }

        let mut table_updates = Vec::with_capacity(specs.len());
        for (hotkey, action) in specs {
            match manager.register(hotkey) {
                Ok(()) => {
                    self.registered.push(hotkey);
                    table_updates.push((hotkey.id(), action));
                }
                Err(err) => {
                    tracing::debug!(
                        hotkey = %hotkey,
                        error = %err,
                        "skipping unavailable global hotkey registration"
                    );
                }
            }
        }

        if let Some(table) = HOTKEY_DISPATCH_TABLE.get()
            && let Ok(mut guard) = table.lock()
        {
            guard.clear();
            for (id, action) in table_updates {
                guard.insert(id, action);
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.unregister_all();
        self.enabled = false;
    }

    fn unregister_all(&mut self) {
        if let Some(manager) = self.manager.as_ref() {
            for hk in self.registered.drain(..) {
                let _ = manager.unregister(hk);
            }
        } else {
            self.registered.clear();
        }
        if let Some(table) = HOTKEY_DISPATCH_TABLE.get()
            && let Ok(mut guard) = table.lock()
        {
            guard.clear();
        }
    }
}

impl Drop for HotkeyBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn base_global_hotkeys() -> Vec<(HotKey, DesktopAction)> {
    let ctrl_alt = Some(Modifiers::CONTROL | Modifiers::ALT);
    vec![
        (HotKey::new(ctrl_alt, Code::Space), DesktopAction::TogglePlay),
        (HotKey::new(ctrl_alt, Code::ArrowRight), DesktopAction::Next),
        (HotKey::new(ctrl_alt, Code::ArrowLeft), DesktopAction::Prev),
        (HotKey::new(ctrl_alt, Code::KeyM), DesktopAction::ToggleMiniPlayer),
    ]
}

fn hardware_media_hotkeys() -> Vec<(HotKey, DesktopAction)> {
    vec![
        (HotKey::new(None, Code::MediaPlayPause), DesktopAction::TogglePlay),
        (HotKey::new(None, Code::MediaTrackNext), DesktopAction::Next),
        (HotKey::new(None, Code::MediaTrackPrevious), DesktopAction::Prev),
    ]
}

fn install_handler_once(actions: DesktopActionQueue) {
    let table = HOTKEY_DISPATCH_TABLE
        .get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
        .clone();

    // `GlobalHotKeyEvent::set_event_handler` stores its handler in a OnceCell internally.
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        if event.state != HotKeyState::Pressed {
            return;
        }
        let action = table
            .lock()
            .ok()
            .and_then(|guard| guard.get(&event.id).copied());
        if let Some(act) = action {
            actions.push(act);
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn global_hotkey_ids_are_distinct() {
        let mut all = base_global_hotkeys();
        all.extend(hardware_media_hotkeys());
        let ids: HashSet<u32> = all.iter().map(|(hk, _)| hk.id()).collect();
        assert_eq!(ids.len(), all.len());
    }
}
