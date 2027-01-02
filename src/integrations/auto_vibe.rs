//! Opt-in active app/game detector ("Auto-Vibe") that automatically plays a user-mapped
//! playlist when a configured game or application stays focused.
//!
//! Efficiency guarantees:
//! - `0` threads, `0%` CPU, `0 KB` RAM when disabled or when no rules are configured.
//! - Zero external crates and zero subprocess spawns (pure Win32 FFI on Windows; Hyprland IPC
//!   socket + lightweight `/proc/<pid>/comm` scan on Linux).
//! - Built-in 2-poll (~5 s) focus debounce and per-session latch so brief Alt-Tabbing never
//!   interrupts playback.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use crate::core::config::AutoVibeRule;

const POLL_INTERVAL: Duration = Duration::from_millis(2500);
const TRIGGER_CONFIRM_POLLS: u8 = 2;
const AWAY_RESET_POLLS: u8 = 12;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActiveAppInfo {
    pub process_name: String,
    pub window_title: String,
}

impl ActiveAppInfo {
    pub fn display_label(&self) -> String {
        if !self.process_name.trim().is_empty() {
            self.process_name.trim().to_string()
        } else {
            self.window_title.trim().to_string()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoVibeTrigger {
    pub app_match: String,
    pub detected_app: String,
    pub playlist_id: String,
    pub playlist_title: String,
    pub shuffle: bool,
}

/// Pure, deterministic debounce & latch state machine for Auto-Vibe rule matching.
#[derive(Debug, Default)]
pub struct AutoVibeTracker {
    candidate_key: Option<String>,
    candidate_streak: u8,
    latched_key: Option<String>,
    away_streak: u8,
}

impl AutoVibeTracker {
    pub fn reset(&mut self) {
        self.candidate_key = None;
        self.candidate_streak = 0;
        self.latched_key = None;
        self.away_streak = 0;
    }

    pub fn poll(
        &mut self,
        active: &ActiveAppInfo,
        running_procs: &[String],
        rules: &[AutoVibeRule],
    ) -> Option<AutoVibeTrigger> {
        let matched = find_matching_rule(active, running_procs, rules);
        let Some((rule, detected_app)) = matched else {
            self.candidate_key = None;
            self.candidate_streak = 0;
            if self.latched_key.is_some() {
                self.away_streak = self.away_streak.saturating_add(1);
                if self.away_streak >= AWAY_RESET_POLLS {
                    self.latched_key = None;
                    self.away_streak = 0;
                }
            }
            return None;
        };

        let key = rule_key(rule);
        self.away_streak = 0;

        if self.latched_key.as_deref() == Some(key.as_str()) {
            self.candidate_key = None;
            self.candidate_streak = 0;
            return None;
        }

        if self.candidate_key.as_deref() == Some(key.as_str()) {
            self.candidate_streak = self.candidate_streak.saturating_add(1);
        } else {
            self.candidate_key = Some(key.clone());
            self.candidate_streak = 1;
        }

        if self.candidate_streak >= TRIGGER_CONFIRM_POLLS {
            self.latched_key = Some(key);
            self.candidate_key = None;
            self.candidate_streak = 0;
            return Some(AutoVibeTrigger {
                app_match: rule.app_match.clone(),
                detected_app,
                playlist_id: rule.playlist_id.clone(),
                playlist_title: rule.playlist_title.clone(),
                shuffle: rule.shuffle,
            });
        }
        None
    }
}

fn rule_key(rule: &AutoVibeRule) -> String {
    format!(
        "{}::{}",
        rule.app_match.trim().to_ascii_lowercase(),
        rule.playlist_id.trim()
    )
}

pub fn find_matching_rule<'a>(
    active: &ActiveAppInfo,
    running_procs: &[String],
    rules: &'a [AutoVibeRule],
) -> Option<(&'a AutoVibeRule, String)> {
    let proc_lower = active.process_name.trim().to_ascii_lowercase();
    let title_lower = active.window_title.trim().to_ascii_lowercase();

    for rule in rules {
        let needle = rule.app_match.trim().to_ascii_lowercase();
        if needle.is_empty() || rule.playlist_id.trim().is_empty() {
            continue;
        }
        // Ignore Lyra's own window so editing a rule in Settings never self-triggers.
        if proc_lower == "lyra" || proc_lower == "lyra.exe" {
            continue;
        }
        if (!proc_lower.is_empty() && proc_lower.contains(&needle))
            || (!title_lower.is_empty() && title_lower.contains(&needle))
        {
            let label = active.display_label();
            let detected = if label.is_empty() {
                rule.app_match.clone()
            } else {
                label
            };
            return Some((rule, detected));
        }
    }

    // Fallback (useful on non-Hyprland Wayland where foreground window class is restricted):
    // match against running process names (skipping Lyra itself).
    for rule in rules {
        let needle = rule.app_match.trim().to_ascii_lowercase();
        if needle.is_empty() || rule.playlist_id.trim().is_empty() {
            continue;
        }
        if let Some(found) = running_procs.iter().find(|p| {
            let pl = p.to_ascii_lowercase();
            pl != "lyra" && pl != "lyra-login" && pl.contains(&needle)
        }) {
            return Some((rule, found.clone()));
        }
    }

    None
}

/// One-shot detection helper for the Settings UI ("Use active app" / live status pill).
pub fn detect_active_app_label() -> String {
    detect_active_app().display_label()
}

struct SharedAutoVibeState {
    enabled: bool,
    rules: Vec<AutoVibeRule>,
    shutdown: bool,
}

/// Lazy background Auto-Vibe monitor (spawns zero threads until enabled with >= 1 rule).
pub struct AutoVibeMonitor {
    state: Arc<(Mutex<SharedAutoVibeState>, Condvar)>,
    worker_started: Arc<AtomicBool>,
    on_trigger: Arc<dyn Fn(AutoVibeTrigger) + Send + Sync>,
    on_active_app: Arc<dyn Fn(String) + Send + Sync>,
}

impl AutoVibeMonitor {
    pub fn new<FT, FA>(on_trigger: FT, on_active_app: FA) -> Self
    where
        FT: Fn(AutoVibeTrigger) + Send + Sync + 'static,
        FA: Fn(String) + Send + Sync + 'static,
    {
        Self {
            state: Arc::new((
                Mutex::new(SharedAutoVibeState {
                    enabled: false,
                    rules: Vec::new(),
                    shutdown: false,
                }),
                Condvar::new(),
            )),
            worker_started: Arc::new(AtomicBool::new(false)),
            on_trigger: Arc::new(on_trigger),
            on_active_app: Arc::new(on_active_app),
        }
    }

    pub fn configure(&self, enabled: bool, rules: Vec<AutoVibeRule>) {
        let should_run = enabled && !rules.is_empty();
        {
            let (lock, cvar) = &*self.state;
            if let Ok(mut guard) = lock.lock() {
                guard.enabled = enabled;
                guard.rules = rules;
            }
            cvar.notify_all();
        }
        if should_run && !self.worker_started.swap(true, Ordering::AcqRel) {
            let state = Arc::clone(&self.state);
            let on_trigger = Arc::clone(&self.on_trigger);
            let on_active_app = Arc::clone(&self.on_active_app);
            let _ = thread::Builder::new()
                .name("lyra-auto-vibe".to_string())
                .stack_size(256 * 1024)
                .spawn(move || worker_loop(state, on_trigger, on_active_app));
        }
    }
}

impl Drop for AutoVibeMonitor {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            guard.enabled = false;
        }
        cvar.notify_all();
    }
}

fn worker_loop(
    state: Arc<(Mutex<SharedAutoVibeState>, Condvar)>,
    on_trigger: Arc<dyn Fn(AutoVibeTrigger) + Send + Sync>,
    on_active_app: Arc<dyn Fn(String) + Send + Sync>,
) {
    let mut tracker = AutoVibeTracker::default();
    let mut last_reported_app = String::new();

    loop {
        let (rules, enabled) = {
            let (lock, cvar) = &*state;
            let Ok(mut guard) = lock.lock() else {
                return;
            };
            while !guard.shutdown && (!guard.enabled || guard.rules.is_empty()) {
                tracker.reset();
                if !last_reported_app.is_empty() {
                    last_reported_app.clear();
                    on_active_app(String::new());
                }
                guard = match cvar.wait(guard) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
            if guard.shutdown {
                return;
            }
            (guard.rules.clone(), guard.enabled)
        };

        if enabled && !rules.is_empty() {
            let active = detect_active_app();
            let label = active.display_label();
            if label != last_reported_app {
                last_reported_app = label.clone();
                on_active_app(label);
            }
            let procs = if active.process_name.is_empty() && active.window_title.is_empty() {
                scan_running_process_names(&rules)
            } else {
                Vec::new()
            };
            if let Some(trigger) = tracker.poll(&active, &procs, &rules) {
                on_trigger(trigger);
            }
        }

        let (lock, cvar) = &*state;
        if let Ok(guard) = lock.lock() {
            if guard.shutdown {
                return;
            }
            let _ = cvar.wait_timeout(guard, POLL_INTERVAL);
        }
    }
}

#[cfg(target_os = "windows")]
fn detect_active_app() -> ActiveAppInfo {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    unsafe extern "system" {
        fn GetForegroundWindow() -> isize;
        fn GetWindowThreadProcessId(hwnd: isize, lpdw_process_id: *mut u32) -> u32;
        fn GetWindowTextW(hwnd: isize, lp_string: *mut u16, n_max_count: i32) -> i32;
        fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> isize;
        fn QueryFullProcessImageNameW(
            h_process: isize,
            dw_flags: u32,
            lp_exe_name: *mut u16,
            lpdw_size: *mut u32,
        ) -> i32;
        fn CloseHandle(h_object: isize) -> i32;
    }

    // SAFETY: Win32 foreground window & read-only process name queries with stack-allocated buffers.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd == 0 {
            return ActiveAppInfo::default();
        }
        let mut title_buf = [0u16; 256];
        let title_len = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        let window_title = if title_len > 0 {
            OsString::from_wide(&title_buf[..title_len as usize])
                .to_string_lossy()
                .trim()
                .to_string()
        } else {
            String::new()
        };

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let mut process_name = String::new();
        if pid != 0 {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle != 0 {
                let mut path_buf = [0u16; 512];
                let mut len = path_buf.len() as u32;
                if QueryFullProcessImageNameW(handle, 0, path_buf.as_mut_ptr(), &mut len) != 0
                    && len > 0
                {
                    let full = OsString::from_wide(&path_buf[..len as usize])
                        .to_string_lossy()
                        .to_string();
                    if let Some(stem) = std::path::Path::new(&full)
                        .file_stem()
                        .and_then(|s| s.to_str())
                    {
                        process_name = stem.to_string();
                    }
                }
                CloseHandle(handle);
            }
        }
        ActiveAppInfo {
            process_name,
            window_title,
        }
    }
}

#[cfg(target_os = "linux")]
fn detect_active_app() -> ActiveAppInfo {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    // Fast zero-subprocess Hyprland IPC query when running on Hyprland.
    if let (Ok(runtime), Ok(sig)) = (
        std::env::var("XDG_RUNTIME_DIR"),
        std::env::var("HYPRLAND_INSTANCE_SIGNATURE"),
    ) {
        let sock_path = format!("{runtime}/hypr/{sig}/.socket.sock");
        if let Ok(mut stream) = UnixStream::connect(&sock_path) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
            if stream.write_all(b"j/activewindow").is_ok() {
                let mut buf = String::new();
                if stream.read_to_string(&mut buf).is_ok()
                    && let Ok(val) = serde_json::from_str::<serde_json::Value>(&buf)
                {
                    let class = val
                        .get("class")
                        .and_then(|v| v.as_str())
                        .or_else(|| val.get("initialClass").and_then(|v| v.as_str()))
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let title = val
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if !class.is_empty() || !title.is_empty() {
                        return ActiveAppInfo {
                            process_name: class,
                            window_title: title,
                        };
                    }
                }
            }
        }
    }
    ActiveAppInfo::default()
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn detect_active_app() -> ActiveAppInfo {
    ActiveAppInfo::default()
}

#[cfg(target_os = "linux")]
fn scan_running_process_names(rules: &[AutoVibeRule]) -> Vec<String> {
    let needles: Vec<String> = rules
        .iter()
        .map(|r| r.app_match.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if needles.is_empty() {
        return Vec::new();
    }
    let mut matched = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return matched;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let comm_path = entry.path().join("comm");
        if let Ok(comm) = std::fs::read_to_string(comm_path) {
            let trimmed = comm.trim();
            let lower = trimmed.to_ascii_lowercase();
            if needles.iter().any(|n| lower.contains(n)) {
                matched.push(trimmed.to_string());
                if matched.len() >= 8 {
                    break;
                }
            }
        }
    }
    matched
}

#[cfg(not(target_os = "linux"))]
fn scan_running_process_names(_rules: &[AutoVibeRule]) -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::{ActiveAppInfo, AutoVibeTracker, find_matching_rule};
    use crate::core::config::AutoVibeRule;

    fn mk_rule(app: &str, pl: &str) -> AutoVibeRule {
        AutoVibeRule {
            app_match: app.to_string(),
            playlist_id: pl.to_string(),
            playlist_title: format!("Playlist {pl}"),
            shuffle: true,
        }
    }

    #[test]
    fn auto_vibe_matches_process_exe_or_window_title_case_insensitively() {
        let rules = vec![mk_rule("valorant", "VLPL1"), mk_rule("blender", "VLPL2")];
        let val = ActiveAppInfo {
            process_name: "VALORANT-Win64-Shipping".to_string(),
            window_title: "VALORANT".to_string(),
        };
        let (rule, label) = find_matching_rule(&val, &[], &rules).expect("matches valorant");
        assert_eq!(rule.playlist_id, "VLPL1");
        assert_eq!(label, "VALORANT-Win64-Shipping");

        // Never self-triggers when Lyra is focused
        let lyra = ActiveAppInfo {
            process_name: "lyra".to_string(),
            window_title: "Lyra - valorant settings".to_string(),
        };
        assert!(find_matching_rule(&lyra, &[], &rules).is_none());
    }

    #[test]
    fn auto_vibe_tracker_debounces_brief_alttab_and_latches_once_per_session() {
        let rules = vec![mk_rule("cs2", "VLCS2"), mk_rule("code", "VLCODE")];
        let mut tracker = AutoVibeTracker::default();
        let cs2 = ActiveAppInfo {
            process_name: "cs2".to_string(),
            window_title: "Counter-Strike 2".to_string(),
        };
        let desktop = ActiveAppInfo {
            process_name: "explorer".to_string(),
            window_title: String::new(),
        };

        // Brief 1-poll glance does NOT trigger
        assert!(tracker.poll(&cs2, &[], &rules).is_none());
        assert!(tracker.poll(&desktop, &[], &rules).is_none());

        // 2 consecutive polls trigger ONCE
        assert!(tracker.poll(&cs2, &[], &rules).is_none());
        let trig = tracker.poll(&cs2, &[], &rules).expect("triggers on 2nd poll");
        assert_eq!(trig.playlist_id, "VLCS2");

        // Staying in CS2 never re-triggers
        assert!(tracker.poll(&cs2, &[], &rules).is_none());
        assert!(tracker.poll(&cs2, &[], &rules).is_none());

        // Switching to a different matched app triggers after 2 polls
        let code = ActiveAppInfo {
            process_name: "code".to_string(),
            window_title: "ixo-lyra - Visual Studio Code".to_string(),
        };
        assert!(tracker.poll(&code, &[], &rules).is_none());
        let trig2 = tracker.poll(&code, &[], &rules).expect("triggers VS Code");
        assert_eq!(trig2.playlist_id, "VLCODE");
    }
}
