#[cfg(target_os = "windows")]
mod imp {
    use core::ffi::c_void;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null;
    use std::thread::{self, JoinHandle};

    use crate::desktop::{DesktopAction, DesktopActionQueue};

    const DEFAULT_MUTEX_NAME: &str = "Local\\Lunatify.SingleInstance.Mutex.v1";
    const DEFAULT_WAKE_EVENT_NAME: &str = "Local\\Lunatify.SingleInstance.WakeEvent.v1";

    const ERROR_ALREADY_EXISTS: u32 = 183;
    const EVENT_MODIFY_STATE: u32 = 0x0002;
    const WAIT_OBJECT_0: u32 = 0x0000_0000;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const ASFW_ANY: u32 = 0xFFFF_FFFF;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn CreateEventW(
            lp_event_attributes: *const c_void,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn CreateMutexW(
            lp_mutex_attributes: *const c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn GetLastError() -> u32;
        fn OpenEventW(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn SetEvent(h_event: *mut c_void) -> i32;
        fn WaitForMultipleObjects(
            n_count: u32,
            lp_handles: *const *mut c_void,
            b_wait_all: i32,
            dw_milliseconds: u32,
        ) -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn AllowSetForegroundWindow(dw_process_id: u32) -> i32;
    }

    #[derive(Clone, Copy)]
    struct SendHandle(*mut c_void);

    impl SendHandle {
        #[must_use]
        fn raw(self) -> *mut c_void {
            self.0
        }
    }

    // SAFETY: Win32 kernel mutex and event handles are process-wide kernel objects safe to
    // wait on, signal, and close across threads while owned by `SingleInstanceGuard`.
    unsafe impl Send for SendHandle {}

    fn encode_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain([0]).collect()
    }

    pub enum SingleInstanceAcquire {
        Primary(SingleInstanceGuard),
        AlreadyRunning,
    }

    pub struct SingleInstanceGuard {
        mutex_handle: Option<SendHandle>,
        wake_event: Option<SendHandle>,
        shutdown_event: Option<SendHandle>,
        listener: Option<JoinHandle<()>>,
    }

    impl SingleInstanceGuard {
        fn empty() -> Self {
            Self {
                mutex_handle: None,
                wake_event: None,
                shutdown_event: None,
                listener: None,
            }
        }

        /// Acquire the process-wide Lunatify instance mutex, or signal the running instance to wake.
        pub fn try_acquire() -> SingleInstanceAcquire {
            Self::try_acquire_named(DEFAULT_MUTEX_NAME, DEFAULT_WAKE_EVENT_NAME)
        }

        pub(crate) fn try_acquire_named(
            mutex_name: &str,
            wake_event_name: &str,
        ) -> SingleInstanceAcquire {
            let mutex_wide = encode_wide(mutex_name);
            let event_wide = encode_wide(wake_event_name);

            // SAFETY: `mutex_wide` is a valid NUL-terminated UTF-16 string and `GetLastError`
            // immediately inspects the result of `CreateMutexW`.
            let (mutex, last_err) = unsafe {
                let handle = CreateMutexW(null(), 0, mutex_wide.as_ptr());
                let err = GetLastError();
                (handle, err)
            };

            if mutex.is_null() {
                tracing::warn!(
                    error = last_err,
                    "CreateMutexW failed; continuing without single-instance lock"
                );
                return SingleInstanceAcquire::Primary(Self::empty());
            }

            if last_err == ERROR_ALREADY_EXISTS {
                // SAFETY: `mutex` is non-null; `event_wide` is NUL-terminated UTF-16.
                unsafe {
                    let _ = CloseHandle(mutex);
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                    let ev = OpenEventW(EVENT_MODIFY_STATE, 0, event_wide.as_ptr());
                    if !ev.is_null() {
                        let _ = SetEvent(ev);
                        let _ = CloseHandle(ev);
                    }
                }
                return SingleInstanceAcquire::AlreadyRunning;
            }

            // Create the wake and shutdown events before UI init so a rapid second launch is queued.
            // SAFETY: `event_wide` is NUL-terminated UTF-16; null is valid for unnamed events.
            let (wake_event, shutdown_event) = unsafe {
                let wake = CreateEventW(null(), 0, 0, event_wide.as_ptr());
                let shutdown = CreateEventW(null(), 1, 0, null());
                (wake, shutdown)
            };

            if wake_event.is_null() {
                tracing::warn!("CreateEventW failed for single-instance wake event");
            }
            if shutdown_event.is_null() {
                tracing::warn!("CreateEventW failed for single-instance shutdown event");
            }

            SingleInstanceAcquire::Primary(Self {
                mutex_handle: Some(SendHandle(mutex)),
                wake_event: (!wake_event.is_null()).then_some(SendHandle(wake_event)),
                shutdown_event: (!shutdown_event.is_null()).then_some(SendHandle(shutdown_event)),
                listener: None,
            })
        }

        /// Spawn the background listener that forwards wake signals onto `DesktopActionQueue`.
        pub fn start_listener(&mut self, actions: DesktopActionQueue) {
            if self.listener.is_some() {
                return;
            }
            let (Some(wake), Some(shutdown)) = (self.wake_event, self.shutdown_event) else {
                return;
            };

            match thread::Builder::new()
                .name("lunatify-instance-wake".to_owned())
                .spawn(move || {
                    let handles = [wake.raw(), shutdown.raw()];
                    loop {
                        // SAFETY: Both handles remain open until `Drop` joins this thread after
                        // signaling `shutdown`.
                        let wait_res =
                            unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                        if wait_res == WAIT_OBJECT_0 {
                            actions.push(DesktopAction::ShowWindow);
                        } else {
                            break;
                        }
                    }
                }) {
                Ok(handle) => {
                    self.listener = Some(handle);
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to spawn single-instance wake listener");
                }
            }
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            if let Some(shutdown) = self.shutdown_event {
                // SAFETY: `shutdown.0` is an open Win32 manual-reset event handle.
                unsafe {
                    let _ = SetEvent(shutdown.0);
                }
            }
            if let Some(handle) = self.listener.take() {
                let _ = handle.join();
            }
            // SAFETY: The listener thread has exited, so none of these handles are still in use.
            unsafe {
                if let Some(shutdown) = self.shutdown_event.take() {
                    let _ = CloseHandle(shutdown.0);
                }
                if let Some(wake) = self.wake_event.take() {
                    let _ = CloseHandle(wake.0);
                }
                if let Some(mutex) = self.mutex_handle.take() {
                    let _ = CloseHandle(mutex.0);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::{SystemTime, UNIX_EPOCH};

        const WAIT_TIMEOUT: u32 = 0x0000_0102;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
        }

        fn unique_names(label: &str) -> (String, String) {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let pid = std::process::id();
            (
                format!("Local\\Lunatify.Test.{label}.Mutex.{pid}.{nanos}"),
                format!("Local\\Lunatify.Test.{label}.Wake.{pid}.{nanos}"),
            )
        }

        #[test]
        fn primary_blocks_duplicate_signals_wake_and_releases_on_drop() {
            let (mutex_name, event_name) = unique_names("single");

            let guard = match SingleInstanceGuard::try_acquire_named(&mutex_name, &event_name) {
                SingleInstanceAcquire::Primary(g) => g,
                SingleInstanceAcquire::AlreadyRunning => {
                    panic!("expected primary acquisition for unique test mutex");
                }
            };

            let wake = guard.wake_event.expect("wake event should be created");

            assert!(matches!(
                SingleInstanceGuard::try_acquire_named(&mutex_name, &event_name),
                SingleInstanceAcquire::AlreadyRunning
            ));

            // The duplicate acquire should have signaled the primary's wake event.
            let wait_res = unsafe { WaitForSingleObject(wake.0, 200) };
            assert_eq!(wait_res, WAIT_OBJECT_0);
            // Auto-reset event should now be non-signaled.
            let wait_again = unsafe { WaitForSingleObject(wake.0, 0) };
            assert_eq!(wait_again, WAIT_TIMEOUT);

            drop(guard);

            // After dropping the primary guard, a new instance can acquire the mutex again.
            match SingleInstanceGuard::try_acquire_named(&mutex_name, &event_name) {
                SingleInstanceAcquire::Primary(_) => {}
                SingleInstanceAcquire::AlreadyRunning => {
                    panic!("expected mutex to be released after primary guard drop");
                }
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use crate::desktop::DesktopActionQueue;

    pub enum SingleInstanceAcquire {
        Primary(SingleInstanceGuard),
        AlreadyRunning,
    }

    pub struct SingleInstanceGuard;

    impl SingleInstanceGuard {
        pub fn try_acquire() -> SingleInstanceAcquire {
            SingleInstanceAcquire::Primary(Self)
        }

        pub fn start_listener(&mut self, _actions: DesktopActionQueue) {}
    }
}

pub use imp::{SingleInstanceAcquire, SingleInstanceGuard};
