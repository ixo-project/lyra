//! Cross-platform single-instance lock & activation bridge with zero external dependencies.
//!
//! - **Unix (Linux / macOS):** per-user Unix domain socket (`0600`) in `runtime_dir` (or config dir).
//! - **Windows:** Win32 per-session Named Mutex + Auto-Reset Named Events (`Local\...`), zero
//!   network sockets (no Windows Firewall prompts), zero idle CPU (`WaitForMultipleObjects`), and
//!   automatic kernel cleanup if the primary process terminates unexpectedly.

use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceCommand {
    ShowWindow,
    ToggleIsland,
}

pub type InstanceCallback = Arc<dyn Fn(InstanceCommand) + Send + Sync>;

#[cfg(unix)]
mod platform {
    use std::fs;
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use directories::ProjectDirs;

    use super::{InstanceCallback, InstanceCommand};

    fn socket_path_for(instance_id: &str) -> PathBuf {
        if instance_id == "lyra" {
            if let Some(proj) = ProjectDirs::from("org", "ixo", "lyra")
                && let Some(rt) = proj.runtime_dir()
            {
                return rt.join("lyra.sock");
            }
            if let Some(cfg) = crate::auth::config_dir() {
                return cfg.join("lyra.sock");
            }
        }
        std::env::temp_dir().join(format!("{instance_id}-instance.sock"))
    }

    fn send_command_to_path(path: &Path, payload: &[u8]) -> bool {
        let Ok(mut stream) = UnixStream::connect(path) else {
            return false;
        };
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        if stream.write_all(payload).is_err() {
            return false;
        }
        let _ = stream.flush();
        let mut ack = [0u8; 8];
        let _ = stream.read(&mut ack);
        true
    }

    pub fn send_toggle_island(instance_id: &str) -> bool {
        let path = socket_path_for(instance_id);
        send_command_to_path(&path, b"TOGGLE_ISLAND\n")
    }

    pub struct PlatformGuard {
        path: Option<PathBuf>,
        listener: Option<UnixListener>,
        shutting_down: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl PlatformGuard {
        pub fn acquire_or_notify(instance_id: &str) -> Option<Self> {
            let path = socket_path_for(instance_id);
            if send_command_to_path(&path, b"SHOW\n") {
                return None;
            }

            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::remove_file(&path);

            let listener = match UnixListener::bind(&path) {
                Ok(l) => l,
                Err(err) if err.kind() == ErrorKind::AddrInUse => {
                    if send_command_to_path(&path, b"SHOW\n") {
                        return None;
                    }
                    return Some(Self::noop());
                }
                Err(_) => return Some(Self::noop()),
            };

            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));

            Some(Self {
                path: Some(path),
                listener: Some(listener),
                shutting_down: Arc::new(AtomicBool::new(false)),
                thread: None,
            })
        }

        fn noop() -> Self {
            Self {
                path: None,
                listener: None,
                shutting_down: Arc::new(AtomicBool::new(false)),
                thread: None,
            }
        }

        pub fn start_listener(&mut self, on_command: InstanceCallback) {
            let Some(listener) = self.listener.take() else {
                return;
            };
            let shutting_down = Arc::clone(&self.shutting_down);
            self.thread = thread::Builder::new()
                .name("lyra-instance".to_string())
                .stack_size(256 * 1024)
                .spawn(move || {
                    for incoming in listener.incoming() {
                        if shutting_down.load(Ordering::Acquire) {
                            break;
                        }
                        if let Ok(mut stream) = incoming {
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                            let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
                            let mut buf = [0u8; 32];
                            let n = stream.read(&mut buf).unwrap_or(0);
                            if n > 0 {
                                if buf[..n].starts_with(b"TOGGLE_ISLAND") {
                                    let _ = stream.write_all(b"OK\n");
                                    on_command(InstanceCommand::ToggleIsland);
                                } else if buf[..n].starts_with(b"SHOW") {
                                    let _ = stream.write_all(b"OK\n");
                                    on_command(InstanceCommand::ShowWindow);
                                }
                            }
                        }
                    }
                })
                .ok();
        }
    }

    impl Drop for PlatformGuard {
        fn drop(&mut self) {
            self.shutting_down.store(true, Ordering::Release);
            if let Some(handle) = self.thread.take() {
                if let Some(path) = &self.path {
                    let _ = UnixStream::connect(path);
                }
                let _ = handle.join();
            }
            drop(self.listener.take());
            if let Some(path) = self.path.take() {
                let _ = fs::remove_file(path);
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::{self, JoinHandle};

    use super::{InstanceCallback, InstanceCommand};

    const ERROR_ALREADY_EXISTS: u32 = 183;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WAIT_OBJECT_0: u32 = 0;
    const EVENT_MODIFY_STATE: u32 = 0x0002;
    const ASFW_ANY: u32 = 0xFFFF_FFFF;
    const SW_RESTORE: i32 = 9;
    const SW_SHOW: i32 = 5;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(
            lp_mutex_attributes: *const c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn CreateEventW(
            lp_event_attributes: *const c_void,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> *mut c_void;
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
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn AllowSetForegroundWindow(dw_process_id: u32) -> i32;
        fn IsIconic(h_wnd: *mut c_void) -> i32;
        fn ShowWindow(h_wnd: *mut c_void, n_cmd_show: i32) -> i32;
        fn SetForegroundWindow(h_wnd: *mut c_void) -> i32;
    }

    fn wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn focus_hwnd(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        let hwnd_ptr = hwnd as *mut c_void;
        // SAFETY: `hwnd` is a live Win32 window handle obtained from Slint's `WindowHandle`
        // on the UI thread; these User32 calls restore and focus the window.
        unsafe {
            let cmd = if IsIconic(hwnd_ptr) != 0 {
                SW_RESTORE
            } else {
                SW_SHOW
            };
            ShowWindow(hwnd_ptr, cmd);
            SetForegroundWindow(hwnd_ptr);
        }
    }

    pub fn send_toggle_island(instance_id: &str) -> bool {
        let island_event_name =
            wide_null(&format!("Local\\ixo-{instance_id}-single-instance-island"));
        // SAFETY: Opens existing named auto-reset event created by the primary process and signals it.
        unsafe {
            let h = OpenEventW(EVENT_MODIFY_STATE, 0, island_event_name.as_ptr());
            if h.is_null() {
                return false;
            }
            let ok = SetEvent(h) != 0;
            CloseHandle(h);
            ok
        }
    }

    pub struct PlatformGuard {
        mutex: usize,
        event: usize,
        island_event: usize,
        shutting_down: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl PlatformGuard {
        pub fn acquire_or_notify(instance_id: &str) -> Option<Self> {
            let mutex_name = wide_null(&format!("Local\\ixo-{instance_id}-single-instance-mutex"));
            let event_name = wide_null(&format!("Local\\ixo-{instance_id}-single-instance-wake"));
            let island_event_name =
                wide_null(&format!("Local\\ixo-{instance_id}-single-instance-island"));

            // SAFETY: `mutex_name` is NUL-terminated UTF-16; returns a valid kernel handle or null.
            let mutex = unsafe { CreateMutexW(ptr::null(), 0, mutex_name.as_ptr()) };
            if mutex.is_null() {
                return Some(Self::noop());
            }
            // SAFETY: `GetLastError` is thread-local and called immediately after `CreateMutexW`.
            let last_err = unsafe { GetLastError() };

            // SAFETY: NUL-terminated UTF-16 names for per-session auto-reset events.
            let event = unsafe { CreateEventW(ptr::null(), 0, 0, event_name.as_ptr()) };
            let island_event =
                unsafe { CreateEventW(ptr::null(), 0, 0, island_event_name.as_ptr()) };

            if last_err == ERROR_ALREADY_EXISTS {
                // SAFETY: Grant foreground activation permission to the running primary process,
                // signal its wake event, and release our duplicate handles before exiting.
                unsafe {
                    AllowSetForegroundWindow(ASFW_ANY);
                    if !event.is_null() {
                        SetEvent(event);
                        CloseHandle(event);
                    }
                    if !island_event.is_null() {
                        CloseHandle(island_event);
                    }
                    CloseHandle(mutex);
                }
                return None;
            }

            Some(Self {
                mutex: mutex as usize,
                event: event as usize,
                island_event: island_event as usize,
                shutting_down: Arc::new(AtomicBool::new(false)),
                thread: None,
            })
        }

        fn noop() -> Self {
            Self {
                mutex: 0,
                event: 0,
                island_event: 0,
                shutting_down: Arc::new(AtomicBool::new(false)),
                thread: None,
            }
        }

        pub fn start_listener(&mut self, on_command: InstanceCallback) {
            if self.event == 0 {
                return;
            }
            let event_raw = self.event;
            let island_raw = self.island_event;
            let shutting_down = Arc::clone(&self.shutting_down);
            self.thread = thread::Builder::new()
                .name("lyra-instance".to_string())
                .stack_size(256 * 1024)
                .spawn(move || {
                    let handles = [event_raw as *mut c_void, island_raw as *mut c_void];
                    let count = if island_raw != 0 { 2 } else { 1 };
                    while !shutting_down.load(Ordering::Acquire) {
                        // SAFETY: Valid Win32 event handles owned by `PlatformGuard` until joined in `Drop`.
                        let wait = unsafe {
                            WaitForMultipleObjects(count, handles.as_ptr(), 0, INFINITE)
                        };
                        if shutting_down.load(Ordering::Acquire) {
                            break;
                        }
                        if wait == WAIT_OBJECT_0 {
                            on_command(InstanceCommand::ShowWindow);
                        } else if count == 2 && wait == WAIT_OBJECT_0 + 1 {
                            on_command(InstanceCommand::ToggleIsland);
                        } else {
                            break;
                        }
                    }
                })
                .ok();
        }
    }

    impl Drop for PlatformGuard {
        fn drop(&mut self) {
            self.shutting_down.store(true, Ordering::Release);
            if self.event != 0 {
                // SAFETY: Signaling the event wakes the waiter thread so `join()` finishes
                // immediately before the kernel handles are closed.
                unsafe {
                    SetEvent(self.event as *mut c_void);
                }
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            if self.island_event != 0 {
                // SAFETY: Waiter thread has exited; closing owned event handle once.
                unsafe {
                    CloseHandle(self.island_event as *mut c_void);
                }
                self.island_event = 0;
            }
            if self.event != 0 {
                // SAFETY: Waiter thread has exited; closing owned event handle once.
                unsafe {
                    CloseHandle(self.event as *mut c_void);
                }
                self.event = 0;
            }
            if self.mutex != 0 {
                // SAFETY: Closing owned mutex handle once on exit.
                unsafe {
                    CloseHandle(self.mutex as *mut c_void);
                }
                self.mutex = 0;
            }
        }
    }
}

#[cfg(not(any(unix, target_os = "windows")))]
mod platform {
    use super::InstanceCallback;

    pub fn send_toggle_island(_instance_id: &str) -> bool {
        false
    }

    pub struct PlatformGuard;

    impl PlatformGuard {
        pub fn acquire_or_notify(_instance_id: &str) -> Option<Self> {
            Some(Self)
        }

        pub fn start_listener(&mut self, _on_command: InstanceCallback) {}
    }
}

/// Holds the process-wide single-instance lock until dropped at shutdown.
pub struct SingleInstanceGuard {
    inner: platform::PlatformGuard,
}

impl SingleInstanceGuard {
    /// Attempts to claim the single-instance lock for `lyra`.
    /// Returns `None` if an existing instance is already running (after signaling it to show).
    pub fn acquire_or_notify() -> Option<Self> {
        Self::acquire_or_notify_with_id("lyra")
    }

    pub(crate) fn acquire_or_notify_with_id(instance_id: &str) -> Option<Self> {
        platform::PlatformGuard::acquire_or_notify(instance_id).map(|inner| Self { inner })
    }

    /// Sends a fast `< 1 ms` Quick Peek / Toggle Island signal to a running `lyra` instance
    /// without starting a second GUI process.
    pub fn send_toggle_island() -> bool {
        Self::send_toggle_island_with_id("lyra")
    }

    pub(crate) fn send_toggle_island_with_id(instance_id: &str) -> bool {
        platform::send_toggle_island(instance_id)
    }

    /// Starts listening for activation & IPC commands from secondary launches.
    pub fn start_listener<F>(&mut self, on_command: F)
    where
        F: Fn(InstanceCommand) + Send + Sync + 'static,
    {
        self.inner.start_listener(Arc::new(on_command));
    }
}

#[cfg(target_os = "windows")]
pub fn focus_hwnd(hwnd: isize) {
    platform::focus_hwnd(hwnd);
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::{InstanceCommand, SingleInstanceGuard};

    #[test]
    fn secondary_launch_notifies_primary_and_releases_on_drop() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let id = format!("lyra-test-{}-{nonce}", std::process::id());

        let mut primary = SingleInstanceGuard::acquire_or_notify_with_id(&id)
            .expect("primary instance should acquire lock");

        let (tx, rx) = mpsc::channel();
        primary.start_listener(move |cmd| {
            let _ = tx.send(cmd);
        });

        assert!(
            SingleInstanceGuard::send_toggle_island_with_id(&id),
            "toggle-island CLI command should reach running primary"
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2))
                .expect("primary should receive ToggleIsland command"),
            InstanceCommand::ToggleIsland
        );

        let secondary = SingleInstanceGuard::acquire_or_notify_with_id(&id);
        assert!(
            secondary.is_none(),
            "secondary launch must detect running primary and exit"
        );

        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2))
                .expect("primary should receive ShowWindow activation signal"),
            InstanceCommand::ShowWindow
        );

        drop(primary);

        let relaunched = SingleInstanceGuard::acquire_or_notify_with_id(&id);
        assert!(
            relaunched.is_some(),
            "new instance should acquire lock cleanly after primary exits"
        );
    }
}
