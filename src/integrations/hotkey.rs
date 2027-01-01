//! Zero-dependency cross-platform Quick Peek / Lyra Island global hotkey support.
//!
//! - **Windows:** native Win32 `RegisterHotKey` on a tiny 128 KB stack thread blocked on
//!   `GetMessageW` (0.0% idle CPU, zero polling, 100% anti-cheat safe).
//! - **Linux / macOS:** Wayland compositors intentionally block arbitrary background key
//!   interception; Lyra provides instant `< 1 ms` single-instance IPC (`lyra --toggle-island`)
//!   and generates ready-to-paste Hyprland/compositor binds matching the selected shortcut.

use std::sync::Arc;

pub const DEFAULT_ISLAND_HOTKEY: &str = "alt+grave";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeySpec {
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub meta: bool,
    /// Canonical key token: `"grave"`, `"a"`..=`"z"`, `"0"`..=`"9"`, `"f1"`..=`"f12"`,
    /// `"space"`, `"insert"`, `"home"`, `"end"`, `"pageup"`, `"pagedown"`, `"minus"`, `"equal"`.
    pub key: String,
}

impl HotkeySpec {
    pub fn canonical(&self) -> String {
        let mut parts = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("ctrl");
        }
        if self.alt {
            parts.push("alt");
        }
        if self.shift {
            parts.push("shift");
        }
        if self.meta {
            parts.push("super");
        }
        parts.push(self.key.as_str());
        parts.join("+")
    }

    pub fn display_label(&self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.alt {
            parts.push("Alt".to_string());
        }
        if self.shift {
            parts.push("Shift".to_string());
        }
        if self.meta {
            parts.push("Super".to_string());
        }
        parts.push(key_display_label(&self.key).to_string());
        parts.join(" + ")
    }

    pub fn hyprland_bind(&self) -> String {
        let mut mods = Vec::with_capacity(4);
        if self.ctrl {
            mods.push("CTRL");
        }
        if self.alt {
            mods.push("ALT");
        }
        if self.shift {
            mods.push("SHIFT");
        }
        if self.meta {
            mods.push("SUPER");
        }
        let mod_str = mods.join(" ");
        let key_str = key_hyprland_name(&self.key);
        format!("bind = {mod_str}, {key_str}, exec, lyra --toggle-island")
    }

    #[cfg(any(target_os = "windows", test))]
    pub fn win32_mods_and_vk(&self) -> Option<(u32, u32)> {
        const MOD_ALT: u32 = 0x0001;
        const MOD_CONTROL: u32 = 0x0002;
        const MOD_SHIFT: u32 = 0x0004;
        const MOD_WIN: u32 = 0x0008;
        const MOD_NOREPEAT: u32 = 0x4000;

        let mut mods = MOD_NOREPEAT;
        if self.alt {
            mods |= MOD_ALT;
        }
        if self.ctrl {
            mods |= MOD_CONTROL;
        }
        if self.shift {
            mods |= MOD_SHIFT;
        }
        if self.meta {
            mods |= MOD_WIN;
        }
        let vk = key_win32_vk(&self.key)?;
        Some((mods, vk))
    }
}

fn canonical_key_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "`" | "~" | "grave" | "tilde" | "backtick" | "oem_3" => Some("grave".to_string()),
        " " | "space" => Some("space".to_string()),
        "-" | "minus" => Some("minus".to_string()),
        "=" | "equal" | "plus" => Some("equal".to_string()),
        "[" | "bracketleft" => Some("bracketleft".to_string()),
        "]" | "bracketright" => Some("bracketright".to_string()),
        ";" | "semicolon" => Some("semicolon".to_string()),
        "'" | "apostrophe" => Some("apostrophe".to_string()),
        "," | "comma" => Some("comma".to_string()),
        "." | "period" => Some("period".to_string()),
        "/" | "slash" => Some("slash".to_string()),
        "\\" | "backslash" => Some("backslash".to_string()),
        "insert" | "ins" => Some("insert".to_string()),
        "home" => Some("home".to_string()),
        "end" => Some("end".to_string()),
        "pageup" | "pgup" => Some("pageup".to_string()),
        "pagedown" | "pgdn" => Some("pagedown".to_string()),
        "tab" => Some("tab".to_string()),
        _ => {
            if lower.len() == 1 {
                let ch = lower.as_bytes()[0];
                if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
                    return Some(lower);
                }
            }
            if let Some(rest) = lower.strip_prefix('f')
                && let Ok(num) = rest.parse::<u8>()
                && (1..=12).contains(&num)
            {
                return Some(format!("f{num}"));
            }
            None
        }
    }
}

fn is_standalone_function_key(key: &str) -> bool {
    key == "insert"
        || key
            .strip_prefix('f')
            .and_then(|s| s.parse::<u8>().ok())
            .is_some_and(|n| (1..=12).contains(&n))
}

/// Parses a shortcut spec such as `"alt+grave"`, `"Alt + ~"`, `"alt+x"`, or `"ctrl+shift+f8"`.
/// Rejects bare typing keys (requires a modifier unless `F1`-`F12` or `Insert`) and dangerous
/// OS combos (`Alt+F4`, `Alt+Tab`, `Alt+Space`).
pub fn parse_hotkey_spec(raw: &str) -> Option<HotkeySpec> {
    let mut alt = false;
    let mut ctrl = false;
    let mut shift = false;
    let mut meta = false;
    let mut key: Option<String> = None;

    for token in raw.split('+') {
        let t = token.trim().to_ascii_lowercase();
        if t.is_empty() {
            continue;
        }
        match t.as_str() {
            "alt" | "option" => alt = true,
            "ctrl" | "control" => ctrl = true,
            "shift" => shift = true,
            "super" | "meta" | "win" | "cmd" => meta = true,
            _ => {
                if key.is_some() {
                    return None;
                }
                key = canonical_key_token(&t);
                key.as_ref()?;
            }
        }
    }

    let key = key?;
    let has_mod = alt || ctrl || shift || meta;
    if !has_mod && !is_standalone_function_key(&key) {
        return None;
    }
    // Block combos that would close games, hijack Alt+Tab, or open the Win32 system menu.
    if alt && !ctrl && !meta && matches!(key.as_str(), "f4" | "tab" | "space") {
        return None;
    }
    if ctrl && !alt && !shift && !meta && key == "space" {
        return None;
    }

    Some(HotkeySpec {
        alt,
        ctrl,
        shift,
        meta,
        key,
    })
}

/// Converts a Slint `KeyEvent` (`text`, modifier flags) captured by the Settings recorder into a
/// validated canonical shortcut string, returning `None` if the key is a modifier-only or
/// disallowed combo.
pub fn capture_slint_key_combo(
    key_text: &str,
    alt: bool,
    ctrl: bool,
    shift: bool,
    meta: bool,
) -> Option<String> {
    let key_token = match key_text {
        "\u{f704}" => "f1",
        "\u{f705}" => "f2",
        "\u{f706}" => "f3",
        "\u{f707}" => "f4",
        "\u{f708}" => "f5",
        "\u{f709}" => "f6",
        "\u{f70a}" => "f7",
        "\u{f70b}" => "f8",
        "\u{f70c}" => "f9",
        "\u{f70d}" => "f10",
        "\u{f70e}" => "f11",
        "\u{f70f}" => "f12",
        "\u{f727}" => "insert",
        "\u{f729}" => "home",
        "\u{f72b}" => "end",
        "\u{f72c}" => "pageup",
        "\u{f72d}" => "pagedown",
        " " => "space",
        "\t" => "tab",
        other => other,
    };
    let canonical_key = canonical_key_token(key_token)?;
    let mut parts = Vec::with_capacity(5);
    if ctrl {
        parts.push("ctrl".to_string());
    }
    if alt {
        parts.push("alt".to_string());
    }
    if shift {
        parts.push("shift".to_string());
    }
    if meta {
        parts.push("super".to_string());
    }
    parts.push(canonical_key);
    let joined = parts.join("+");
    parse_hotkey_spec(&joined).map(|s| s.canonical())
}

pub fn normalize_island_hotkey(raw: &str) -> String {
    parse_hotkey_spec(raw)
        .map(|s| s.canonical())
        .unwrap_or_else(|| DEFAULT_ISLAND_HOTKEY.to_string())
}

pub fn format_hotkey_label(raw: &str) -> String {
    parse_hotkey_spec(raw)
        .unwrap_or_else(|| parse_hotkey_spec(DEFAULT_ISLAND_HOTKEY).expect("valid default hotkey"))
        .display_label()
}

pub fn format_hyprland_bind(raw: &str) -> String {
    parse_hotkey_spec(raw)
        .unwrap_or_else(|| parse_hotkey_spec(DEFAULT_ISLAND_HOTKEY).expect("valid default hotkey"))
        .hyprland_bind()
}

fn key_display_label(key: &str) -> &str {
    match key {
        "grave" => "~",
        "space" => "Space",
        "minus" => "-",
        "equal" => "=",
        "bracketleft" => "[",
        "bracketright" => "]",
        "semicolon" => ";",
        "apostrophe" => "'",
        "comma" => ",",
        "period" => ".",
        "slash" => "/",
        "backslash" => "\\",
        "insert" => "Ins",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PgUp",
        "pagedown" => "PgDn",
        "tab" => "Tab",
        "f1" => "F1",
        "f2" => "F2",
        "f3" => "F3",
        "f4" => "F4",
        "f5" => "F5",
        "f6" => "F6",
        "f7" => "F7",
        "f8" => "F8",
        "f9" => "F9",
        "f10" => "F10",
        "f11" => "F11",
        "f12" => "F12",
        "a" => "A",
        "b" => "B",
        "c" => "C",
        "d" => "D",
        "e" => "E",
        "f" => "F",
        "g" => "G",
        "h" => "H",
        "i" => "I",
        "j" => "J",
        "k" => "K",
        "l" => "L",
        "m" => "M",
        "n" => "N",
        "o" => "O",
        "p" => "P",
        "q" => "Q",
        "r" => "R",
        "s" => "S",
        "t" => "T",
        "u" => "U",
        "v" => "V",
        "w" => "W",
        "x" => "X",
        "y" => "Y",
        "z" => "Z",
        other => other,
    }
}

fn key_hyprland_name(key: &str) -> &str {
    match key {
        "grave" => "grave",
        "space" => "space",
        "minus" => "minus",
        "equal" => "equal",
        "bracketleft" => "bracketleft",
        "bracketright" => "bracketright",
        "semicolon" => "semicolon",
        "apostrophe" => "apostrophe",
        "comma" => "comma",
        "period" => "period",
        "slash" => "slash",
        "backslash" => "backslash",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" => "Prior",
        "pagedown" => "Next",
        "tab" => "Tab",
        other => key_display_label(other),
    }
}

#[cfg(any(target_os = "windows", test))]
fn key_win32_vk(key: &str) -> Option<u32> {
    match key {
        "grave" => Some(0xC0), // VK_OEM_3 (`~)
        "space" => Some(0x20),
        "minus" => Some(0xBD),
        "equal" => Some(0xBB),
        "bracketleft" => Some(0xDB),
        "bracketright" => Some(0xDD),
        "semicolon" => Some(0xBA),
        "apostrophe" => Some(0xDE),
        "comma" => Some(0xBC),
        "period" => Some(0xBE),
        "slash" => Some(0xBF),
        "backslash" => Some(0xDC),
        "insert" => Some(0x2D),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" => Some(0x21),
        "pagedown" => Some(0x22),
        "tab" => Some(0x09),
        _ => {
            if key.len() == 1 {
                let b = key.as_bytes()[0];
                if b.is_ascii_lowercase() {
                    return Some((b - b'a' + 0x41) as u32);
                }
                if b.is_ascii_digit() {
                    return Some(b as u32);
                }
            }
            if let Some(rest) = key.strip_prefix('f')
                && let Ok(n) = rest.parse::<u32>()
                && (1..=12).contains(&n)
            {
                return Some(0x6F + n);
            }
            None
        }
    }
}

pub type HotkeyCallback = Arc<dyn Fn() + Send + Sync>;

#[cfg(target_os = "windows")]
mod platform {
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::thread::{self, JoinHandle};

    use super::{HotkeyCallback, parse_hotkey_spec};

    const WM_HOTKEY: u32 = 0x0312;
    const WM_QUIT: u32 = 0x0012;
    const HOTKEY_ID: i32 = 0x4C59; // "LY"

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: isize,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: Point,
        lprivate: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterHotKey(hwnd: isize, id: i32, fs_modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: isize, id: i32) -> i32;
        fn GetMessageW(lp_msg: *mut Msg, hwnd: isize, w_min: u32, w_max: u32) -> i32;
        fn PostThreadMessageW(id_thread: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
    }

    pub struct PlatformHotkey {
        active_spec: String,
        thread_id: Arc<AtomicU32>,
        registered: Arc<AtomicBool>,
        on_trigger: HotkeyCallback,
        thread: Option<JoinHandle<()>>,
    }

    impl PlatformHotkey {
        pub fn new(spec: &str, enabled: bool, on_trigger: HotkeyCallback) -> Self {
            let mut this = Self {
                active_spec: String::new(),
                thread_id: Arc::new(AtomicU32::new(0)),
                registered: Arc::new(AtomicBool::new(false)),
                on_trigger,
                thread: None,
            };
            this.sync(spec, enabled);
            this
        }

        pub fn sync(&mut self, spec: &str, enabled: bool) {
            let target = if enabled {
                parse_hotkey_spec(spec)
                    .map(|s| s.canonical())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            if target == self.active_spec && (target.is_empty() || self.thread.is_some()) {
                return;
            }
            self.stop();
            self.active_spec = target.clone();
            let Some(parsed) = (!target.is_empty())
                .then(|| parse_hotkey_spec(&target))
                .flatten()
            else {
                return;
            };
            let Some((mods, vk)) = parsed.win32_mods_and_vk() else {
                return;
            };

            let tid_slot = Arc::clone(&self.thread_id);
            let reg_flag = Arc::clone(&self.registered);
            let cb = Arc::clone(&self.on_trigger);
            self.thread = thread::Builder::new()
                .name("lyra-hotkey".to_string())
                .stack_size(128 * 1024)
                .spawn(move || {
                    // SAFETY: Registers thread-bound Win32 global hotkey and blocks at 0% CPU
                    // in `GetMessageW` until `WM_HOTKEY` or `WM_QUIT` arrives.
                    unsafe {
                        let tid = GetCurrentThreadId();
                        tid_slot.store(tid, Ordering::Release);
                        let ok = RegisterHotKey(0, HOTKEY_ID, mods, vk) != 0;
                        reg_flag.store(ok, Ordering::Release);
                        if !ok {
                            tid_slot.store(0, Ordering::Release);
                            return;
                        }
                        let mut msg: Msg = std::mem::zeroed();
                        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                            if msg.message == WM_HOTKEY && msg.wparam == HOTKEY_ID as usize {
                                cb();
                            }
                        }
                        let _ = UnregisterHotKey(0, HOTKEY_ID);
                        reg_flag.store(false, Ordering::Release);
                        tid_slot.store(0, Ordering::Release);
                    }
                })
                .ok();
        }

        fn stop(&mut self) {
            let tid = self.thread_id.load(Ordering::Acquire);
            if tid != 0 {
                // SAFETY: Posts `WM_QUIT` to our own hotkey listener thread so `GetMessageW` exits.
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_QUIT, 0, 0);
                }
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            self.registered.store(false, Ordering::Release);
            self.thread_id.store(0, Ordering::Release);
        }
    }

    impl Drop for PlatformHotkey {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod platform {
    use super::HotkeyCallback;

    pub struct PlatformHotkey;

    impl PlatformHotkey {
        pub fn new(_spec: &str, _enabled: bool, _on_trigger: HotkeyCallback) -> Self {
            Self
        }

        pub fn sync(&mut self, _spec: &str, _enabled: bool) {}
    }
}

pub struct GlobalHotkeyBridge {
    inner: platform::PlatformHotkey,
}

impl GlobalHotkeyBridge {
    pub fn new<F>(spec: &str, enabled: bool, on_trigger: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        Self {
            inner: platform::PlatformHotkey::new(spec, enabled, Arc::new(on_trigger)),
        }
    }

    pub fn sync(&mut self, spec: &str, enabled: bool) {
        self.inner.sync(spec, enabled);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_ISLAND_HOTKEY, capture_slint_key_combo, format_hotkey_label, format_hyprland_bind,
        normalize_island_hotkey, parse_hotkey_spec,
    };

    #[test]
    fn parses_left_hand_presets_and_custom_combos() {
        let tilde = parse_hotkey_spec("Alt + ~").expect("Alt + ~ should parse");
        assert_eq!(tilde.canonical(), "alt+grave");
        assert_eq!(tilde.display_label(), "Alt + ~");
        assert_eq!(
            tilde.hyprland_bind(),
            "bind = ALT, grave, exec, lyra --toggle-island"
        );
        assert_eq!(tilde.win32_mods_and_vk(), Some((0x4001, 0xC0)));

        let alt_x = parse_hotkey_spec("alt+x").expect("alt+x should parse");
        assert_eq!(alt_x.canonical(), "alt+x");
        assert_eq!(alt_x.display_label(), "Alt + X");
        assert_eq!(
            alt_x.hyprland_bind(),
            "bind = ALT, X, exec, lyra --toggle-island"
        );
        assert_eq!(alt_x.win32_mods_and_vk(), Some((0x4001, 0x58)));

        let fn_key = parse_hotkey_spec("F8").expect("standalone F8 should parse");
        assert_eq!(fn_key.canonical(), "f8");
        assert_eq!(fn_key.win32_mods_and_vk(), Some((0x4000, 0x77)));
    }

    #[test]
    fn rejects_dangerous_or_bare_typing_shortcuts() {
        assert!(parse_hotkey_spec("x").is_none());
        assert!(parse_hotkey_spec("alt+f4").is_none());
        assert!(parse_hotkey_spec("alt+tab").is_none());
        assert!(parse_hotkey_spec("alt+space").is_none());
        assert_eq!(normalize_island_hotkey("alt+f4"), DEFAULT_ISLAND_HOTKEY);
        assert_eq!(format_hotkey_label("invalid"), "Alt + ~");
        assert_eq!(
            format_hyprland_bind("ctrl+shift+f8"),
            "bind = CTRL SHIFT, F8, exec, lyra --toggle-island"
        );
    }

    #[test]
    fn captures_slint_key_events_into_canonical_specs() {
        assert_eq!(
            capture_slint_key_combo("`", true, false, false, false).as_deref(),
            Some("alt+grave")
        );
        assert_eq!(
            capture_slint_key_combo("X", true, false, false, false).as_deref(),
            Some("alt+x")
        );
        assert_eq!(
            capture_slint_key_combo("\u{f70b}", false, false, false, false).as_deref(),
            Some("f8")
        );
        assert_eq!(
            capture_slint_key_combo("a", false, false, false, false),
            None
        );
    }
}
