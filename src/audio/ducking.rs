//! Zero-dependency cross-platform Auto-Duck Volume monitor.
//!
//! Automatically detects external voice calls, microphone capture, or media playback
//! (Discord, Zoom, Teams, browser video, OBS, etc.) and smoothly lowers Lyra's volume,
//! restoring it after a short silence hold so brief pauses between sentences never pump.
//!
//! Performance invariants:
//! - Lazy: **no thread is spawned while `enabled == false`** (0 KB RAM, 0.0% CPU).
//! - Idle-free: when enabled but Lyra is paused/stopped, the worker blocks on a `Condvar`
//!   at **0.0% CPU** and restores `duck_factor = 1.0`.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const POLL_INTERVAL_MS: u64 = 1000;
const RELEASE_HOLD_MS: u64 = 1800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuckTriggerMode {
    /// Duck for active microphones, voice calls, AND other apps playing audio/video.
    VoiceAndMedia,
    /// Duck ONLY when a microphone is active or a voice/meeting app (Discord, Zoom, etc.) speaks.
    VoiceOnly,
}

impl DuckTriggerMode {
    pub fn from_config(raw: &str) -> Self {
        match raw.trim() {
            "voice_only" => Self::VoiceOnly,
            _ => Self::VoiceAndMedia,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AutoDuckConfig {
    pub enabled: bool,
    pub duck_level: f32,
    pub mode: DuckTriggerMode,
}

impl Default for AutoDuckConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            duck_level: 0.25,
            mode: DuckTriggerMode::VoiceAndMedia,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalAudioProbe {
    pub active: bool,
    pub source_label: String,
}

impl ExternalAudioProbe {
    pub fn none() -> Self {
        Self {
            active: false,
            source_label: String::new(),
        }
    }

    pub fn active(label: impl Into<String>) -> Self {
        Self {
            active: true,
            source_label: label.into(),
        }
    }
}

/// Pure hysteresis state machine preventing volume pumping during brief speech pauses.
#[derive(Debug, Default)]
pub struct DuckStateMachine {
    ducking: bool,
    last_active_at: Option<Instant>,
    source_label: String,
}

impl DuckStateMachine {
    pub fn update(&mut self, probe: &ExternalAudioProbe, now: Instant) -> (bool, String) {
        if probe.active {
            self.ducking = true;
            self.last_active_at = Some(now);
            if !probe.source_label.is_empty() {
                self.source_label = probe.source_label.clone();
            }
            return (true, self.source_label.clone());
        }

        if self.ducking
            && let Some(last) = self.last_active_at
            && now.duration_since(last) < Duration::from_millis(RELEASE_HOLD_MS)
        {
            return (true, self.source_label.clone());
        }

        self.ducking = false;
        self.last_active_at = None;
        self.source_label.clear();
        (false, String::new())
    }

    pub fn reset(&mut self) {
        self.ducking = false;
        self.last_active_at = None;
        self.source_label.clear();
    }
}

fn is_voice_or_comm_app(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    const COMM_KEYWORDS: &[&str] = &[
        "discord",
        "vesktop",
        "vencord",
        "armcord",
        "legcord",
        "webcord",
        "zoom",
        "teams",
        "slack",
        "skype",
        "mumble",
        "teamspeak",
        "ts3",
        "obs",
        "telegram",
        "whatsapp",
        "signal",
        "element",
        "meet",
        "jitsi",
        "facetime",
        "steam voice",
        "voice",
        "webrtc",
        "phone",
        "call",
    ];
    COMM_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn is_ignored_stream_name(name: &str, binary: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let b = binary.to_ascii_lowercase();
    if n.contains("lyra") || b == "lyra" || b == "lyra.exe" {
        return true;
    }
    const IGNORED: &[&str] = &[
        "peak detect",
        "pavucontrol",
        "pwvucontrol",
        "cava",
        "easyeffects",
        "pulseeffects",
        "helvum",
        "qpwgraph",
        "system sounds",
        "speech-dispatcher",
    ];
    IGNORED
        .iter()
        .any(|kw| n.contains(kw) || b.contains(kw))
}

// ============================================================================
// LINUX: PipeWire-Pulse / PulseAudio (`pactl`) + ALSA capture fallback
// ============================================================================
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Default)]
struct PactlBlock {
    corked: bool,
    state_running: bool,
    pid: Option<u32>,
    app_name: String,
    binary: String,
    media_role: String,
    media_name: String,
}

#[cfg(any(target_os = "linux", test))]
fn parse_pactl_blocks(output: &str) -> Vec<PactlBlock> {
    let mut blocks = Vec::new();
    let mut cur: Option<PactlBlock> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.starts_with("Sink Input #") || line.starts_with("Source Output #") {
            if let Some(prev) = cur.take() {
                blocks.push(prev);
            }
            cur = Some(PactlBlock::default());
            continue;
        }
        let Some(blk) = cur.as_mut() else {
            continue;
        };
        if let Some(val) = line.strip_prefix("Corked:") {
            blk.corked = val.trim().eq_ignore_ascii_case("yes");
        } else if let Some(val) = line.strip_prefix("State:") {
            blk.state_running = val.trim().eq_ignore_ascii_case("RUNNING");
        } else if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim().trim_matches('"');
            match key {
                "application.process.id" => {
                    blk.pid = val.parse::<u32>().ok();
                }
                "application.name" => {
                    blk.app_name = val.to_string();
                }
                "application.process.binary" => {
                    blk.binary = val.to_string();
                }
                "media.role" => {
                    blk.media_role = val.to_string();
                }
                "media.name" => {
                    blk.media_name = val.to_string();
                }
                _ => {}
            }
        }
    }
    if let Some(last) = cur {
        blocks.push(last);
    }
    blocks
}

#[cfg(any(target_os = "linux", test))]
fn evaluate_pactl_outputs(
    sink_inputs_raw: &str,
    source_outputs_raw: &str,
    own_pid: u32,
    mode: DuckTriggerMode,
) -> ExternalAudioProbe {
    // 1. Check active microphone capture streams (highest priority: voice calls / meetings / OBS).
    for blk in parse_pactl_blocks(source_outputs_raw) {
        if blk.corked {
            continue;
        }
        if blk.pid == Some(own_pid) {
            continue;
        }
        if is_ignored_stream_name(&blk.app_name, &blk.binary)
            || blk.media_name.to_ascii_lowercase().contains("peak detect")
        {
            continue;
        }
        let label = if !blk.app_name.is_empty() {
            format!("Mic: {}", blk.app_name)
        } else if !blk.binary.is_empty() {
            format!("Mic: {}", blk.binary)
        } else {
            "Active microphone".to_string()
        };
        return ExternalAudioProbe::active(label);
    }

    // 2. Check active external playback streams (Discord voice output, YouTube, Zoom, VLC, etc.).
    for blk in parse_pactl_blocks(sink_inputs_raw) {
        if blk.corked {
            continue;
        }
        if blk.pid == Some(own_pid) {
            continue;
        }
        if blk.media_role.eq_ignore_ascii_case("event")
            || blk.media_role.eq_ignore_ascii_case("notification")
        {
            continue;
        }
        if is_ignored_stream_name(&blk.app_name, &blk.binary) {
            continue;
        }
        let is_comm = blk.media_role.eq_ignore_ascii_case("phone")
            || blk.media_role.eq_ignore_ascii_case("communication")
            || is_voice_or_comm_app(&blk.app_name)
            || is_voice_or_comm_app(&blk.binary);
        if mode == DuckTriggerMode::VoiceOnly && !is_comm {
            continue;
        }
        let label = if !blk.app_name.is_empty() {
            blk.app_name
        } else if !blk.binary.is_empty() {
            blk.binary
        } else {
            "External audio".to_string()
        };
        return ExternalAudioProbe::active(label);
    }

    ExternalAudioProbe::none()
}

#[cfg(target_os = "linux")]
fn probe_alsa_mic_running() -> bool {
    let Ok(cards) = std::fs::read_dir("/proc/asound") else {
        return false;
    };
    for card in cards.flatten() {
        let name = card.file_name();
        if !name.to_string_lossy().starts_with("card") {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(card.path()) else {
            continue;
        };
        for ent in entries.flatten() {
            let pname = ent.file_name().to_string_lossy().into_owned();
            // `pcm*c` are ALSA capture (microphone) streams.
            if !pname.starts_with("pcm") || !pname.ends_with('c') {
                continue;
            }
            let Ok(subs) = std::fs::read_dir(ent.path()) else {
                continue;
            };
            for sub in subs.flatten() {
                if let Ok(status) = std::fs::read_to_string(sub.path().join("status"))
                    && status.contains("state: RUNNING")
                {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn probe_external_audio(mode: DuckTriggerMode) -> ExternalAudioProbe {
    let run_pactl = |arg: &str| -> Option<String> {
        let out = std::process::Command::new("pactl")
            .args(["list", arg])
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };

    let sinks = run_pactl("sink-inputs");
    let sources = run_pactl("source-outputs");
    if sinks.is_some() || sources.is_some() {
        return evaluate_pactl_outputs(
            sinks.as_deref().unwrap_or(""),
            sources.as_deref().unwrap_or(""),
            std::process::id(),
            mode,
        );
    }

    if probe_alsa_mic_running() {
        return ExternalAudioProbe::active("Active microphone");
    }
    ExternalAudioProbe::none()
}

// ============================================================================
// WINDOWS: Native WASAPI COM (`IAudioSessionManager2` + `IAudioMeterInformation`)
// Zero extra crates, zero polling outside active playback, zero DLL injection!
// ============================================================================
#[cfg(target_os = "windows")]
mod win32_wasapi {
    use std::ffi::c_void;
    use std::ptr;

    use super::{DuckTriggerMode, ExternalAudioProbe, is_ignored_stream_name, is_voice_or_comm_app};

    const COINIT_MULTITHREADED: u32 = 0x0;
    const CLSCTX_ALL: u32 = 0x17;
    const E_RENDER: u32 = 0;
    const E_CAPTURE: u32 = 1;
    const E_CONSOLE: u32 = 0;
    const AUDIO_SESSION_STATE_ACTIVE: i32 = 1;
    const PEAK_THRESHOLD: f32 = 0.004;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const CLSID_MM_DEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xBCDE0395,
        data2: 0xE52F,
        data3: 0x467C,
        data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
    };
    const IID_IMM_DEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xA95664D2,
        data2: 0x9614,
        data3: 0x4F35,
        data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
    };
    const IID_IAUDIO_SESSION_MANAGER2: Guid = Guid {
        data1: 0x77AA99A0,
        data2: 0x1BD6,
        data3: 0x484F,
        data4: [0x8B, 0xC7, 0x2C, 0x65, 0x4C, 0x9A, 0x9B, 0x6F],
    };
    const IID_IAUDIO_SESSION_CONTROL2: Guid = Guid {
        data1: 0xBFB7FF88,
        data2: 0x7239,
        data3: 0x4FC9,
        data4: [0x8F, 0xA2, 0x07, 0xC9, 0x50, 0xBE, 0x9C, 0x6D],
    };
    const IID_IAUDIO_METER_INFORMATION: Guid = Guid {
        data1: 0xC02216F6,
        data2: 0x8C67,
        data3: 0x4B5B,
        data4: [0x9D, 0x00, 0xD0, 0x08, 0xE7, 0x3E, 0x00, 0x64],
    };

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unk_outer: *mut c_void,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32)
            -> *mut c_void;
        fn QueryFullProcessImageNameW(
            h_process: *mut c_void,
            dw_flags: u32,
            lp_exe_name: *mut u16,
            lpdw_size: *mut u32,
        ) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    #[inline]
    unsafe fn vtable(obj: *mut c_void) -> *const *const c_void {
        // SAFETY: Valid COM interface pointer whose first field is a vtable pointer.
        unsafe { *(obj as *const *const *const c_void) }
    }

    #[inline]
    unsafe fn com_release(obj: *mut c_void) {
        if obj.is_null() {
            return;
        }
        // SAFETY: IUnknown::Release is vtable slot 2 on every COM interface.
        unsafe {
            let f: extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(*vtable(obj).add(2));
            let _ = f(obj);
        }
    }

    #[inline]
    unsafe fn com_query_interface(obj: *mut c_void, iid: &Guid) -> *mut c_void {
        let mut out: *mut c_void = ptr::null_mut();
        // SAFETY: IUnknown::QueryInterface is vtable slot 0.
        unsafe {
            let f: extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 =
                std::mem::transmute(*vtable(obj));
            if f(obj, iid, &mut out) >= 0 {
                out
            } else {
                ptr::null_mut()
            }
        }
    }

    fn process_exe_basename(pid: u32) -> String {
        if pid == 0 {
            return String::new();
        }
        // SAFETY: Opens process with minimal query permission solely to read its executable basename.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return String::new();
            }
            let mut buf = [0u16; 260];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0;
            let _ = CloseHandle(h);
            if !ok || len == 0 {
                return String::new();
            }
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            full.rsplit(['\\', '/'])
                .next()
                .unwrap_or("")
                .trim_end_matches(".exe")
                .trim_end_matches(".EXE")
                .to_string()
        }
    }

    pub struct ComScope {
        need_uninit: bool,
    }

    impl ComScope {
        pub fn enter() -> Self {
            // SAFETY: Initializes COM MTA on the dedicated auto-duck worker thread.
            let hr = unsafe { CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED) };
            Self { need_uninit: hr >= 0 }
        }
    }

    impl Drop for ComScope {
        fn drop(&mut self) {
            if self.need_uninit {
                // SAFETY: Paired with `CoInitializeEx` on the same thread.
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    fn inspect_endpoint(
        enumerator: *mut c_void,
        data_flow: u32,
        own_pid: u32,
        mode: DuckTriggerMode,
    ) -> Option<ExternalAudioProbe> {
        let mut device: *mut c_void = ptr::null_mut();
        // SAFETY: IMMDeviceEnumerator::GetDefaultAudioEndpoint is vtable slot 4.
        let hr = unsafe {
            let f: extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32 =
                std::mem::transmute(*vtable(enumerator).add(4));
            f(enumerator, data_flow, E_CONSOLE, &mut device)
        };
        if hr < 0 || device.is_null() {
            return None;
        }

        let mut mgr: *mut c_void = ptr::null_mut();
        // SAFETY: IMMDevice::Activate is vtable slot 3.
        let hr_act = unsafe {
            let f: extern "system" fn(
                *mut c_void,
                *const Guid,
                u32,
                *mut c_void,
                *mut *mut c_void,
            ) -> i32 = std::mem::transmute(*vtable(device).add(3));
            f(
                device,
                &IID_IAUDIO_SESSION_MANAGER2,
                CLSCTX_ALL,
                ptr::null_mut(),
                &mut mgr,
            )
        };
        unsafe { com_release(device) };
        if hr_act < 0 || mgr.is_null() {
            return None;
        }

        let mut session_enum: *mut c_void = ptr::null_mut();
        // SAFETY: IAudioSessionManager2::GetSessionEnumerator is vtable slot 5.
        let hr_enum = unsafe {
            let f: extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 =
                std::mem::transmute(*vtable(mgr).add(5));
            f(mgr, &mut session_enum)
        };
        unsafe { com_release(mgr) };
        if hr_enum < 0 || session_enum.is_null() {
            return None;
        }

        let mut count: i32 = 0;
        // SAFETY: IAudioSessionEnumerator::GetCount is vtable slot 3.
        let hr_cnt = unsafe {
            let f: extern "system" fn(*mut c_void, *mut i32) -> i32 =
                std::mem::transmute(*vtable(session_enum).add(3));
            f(session_enum, &mut count)
        };
        if hr_cnt < 0 || count <= 0 {
            unsafe { com_release(session_enum) };
            return None;
        }

        let mut found: Option<ExternalAudioProbe> = None;
        for idx in 0..count {
            let mut ctrl: *mut c_void = ptr::null_mut();
            // SAFETY: IAudioSessionEnumerator::GetSession is vtable slot 4.
            let hr_s = unsafe {
                let f: extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> i32 =
                    std::mem::transmute(*vtable(session_enum).add(4));
                f(session_enum, idx, &mut ctrl)
            };
            if hr_s < 0 || ctrl.is_null() {
                continue;
            }

            let mut state: i32 = 0;
            // SAFETY: IAudioSessionControl::GetState is vtable slot 3.
            let hr_st = unsafe {
                let f: extern "system" fn(*mut c_void, *mut i32) -> i32 =
                    std::mem::transmute(*vtable(ctrl).add(3));
                f(ctrl, &mut state)
            };
            if hr_st < 0 || state != AUDIO_SESSION_STATE_ACTIVE {
                unsafe { com_release(ctrl) };
                continue;
            }

            let ctrl2 = unsafe { com_query_interface(ctrl, &IID_IAUDIO_SESSION_CONTROL2) };
            if ctrl2.is_null() {
                unsafe { com_release(ctrl) };
                continue;
            }

            // SAFETY: IAudioSessionControl2::IsSystemSoundsSession is slot 15, GetProcessId is slot 14.
            let (is_sys, pid) = unsafe {
                let get_pid: extern "system" fn(*mut c_void, *mut u32) -> i32 =
                    std::mem::transmute(*vtable(ctrl2).add(14));
                let is_sys_fn: extern "system" fn(*mut c_void) -> i32 =
                    std::mem::transmute(*vtable(ctrl2).add(15));
                let mut pid_val = 0u32;
                let _ = get_pid(ctrl2, &mut pid_val);
                (is_sys_fn(ctrl2) == 0, pid_val)
            };
            unsafe { com_release(ctrl2) };

            if is_sys || pid == 0 || pid == own_pid {
                unsafe { com_release(ctrl) };
                continue;
            }

            let app_name = process_exe_basename(pid);
            if is_ignored_stream_name(&app_name, &app_name) {
                unsafe { com_release(ctrl) };
                continue;
            }

            // For capture endpoints (microphone), active session alone means mic is live!
            if data_flow == E_CAPTURE {
                unsafe { com_release(ctrl) };
                let label = if app_name.is_empty() {
                    "Active microphone".to_string()
                } else {
                    format!("Mic: {app_name}")
                };
                found = Some(ExternalAudioProbe::active(label));
                break;
            }

            // For render endpoints, check `IAudioMeterInformation::GetPeakValue` so silent/paused
            // browser tabs with open audio sessions do not falsely duck Lyra.
            if mode == DuckTriggerMode::VoiceOnly && !is_voice_or_comm_app(&app_name) {
                unsafe { com_release(ctrl) };
                continue;
            }

            let meter = unsafe { com_query_interface(ctrl, &IID_IAUDIO_METER_INFORMATION) };
            let peak = if !meter.is_null() {
                let mut val = 0.0f32;
                // SAFETY: IAudioMeterInformation::GetPeakValue is vtable slot 3.
                unsafe {
                    let f: extern "system" fn(*mut c_void, *mut f32) -> i32 =
                        std::mem::transmute(*vtable(meter).add(3));
                    let _ = f(meter, &mut val);
                    com_release(meter);
                }
                val
            } else {
                0.0
            };
            unsafe { com_release(ctrl) };

            if peak >= PEAK_THRESHOLD {
                let label = if app_name.is_empty() {
                    "External audio".to_string()
                } else {
                    app_name
                };
                found = Some(ExternalAudioProbe::active(label));
                break;
            }
        }

        unsafe { com_release(session_enum) };
        found
    }

    pub fn probe(mode: DuckTriggerMode) -> ExternalAudioProbe {
        let mut enumerator: *mut c_void = ptr::null_mut();
        // SAFETY: Instantiates standard system `MMDeviceEnumerator` COM class.
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_MM_DEVICE_ENUMERATOR,
                ptr::null_mut(),
                CLSCTX_ALL,
                &IID_IMM_DEVICE_ENUMERATOR,
                &mut enumerator,
            )
        };
        if hr < 0 || enumerator.is_null() {
            return ExternalAudioProbe::none();
        }
        let own_pid = std::process::id();
        let res = inspect_endpoint(enumerator, E_CAPTURE, own_pid, mode)
            .or_else(|| inspect_endpoint(enumerator, E_RENDER, own_pid, mode))
            .unwrap_or_else(ExternalAudioProbe::none);
        unsafe { com_release(enumerator) };
        res
    }
}

#[cfg(target_os = "macos")]
fn probe_external_audio(mode: DuckTriggerMode) -> ExternalAudioProbe {
    let Ok(out) = std::process::Command::new("pmset")
        .args(["-g", "assertions"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return ExternalAudioProbe::none();
    };
    if !out.status.success() {
        return ExternalAudioProbe::none();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let own_pid_tag = format!("pid {}(", std::process::id());
    for line in text.lines() {
        if !line.contains("audio") && !line.contains("Audio") && !line.contains("CoreAudio") {
            continue;
        }
        if line.contains(&own_pid_tag) || line.to_ascii_lowercase().contains("lyra") {
            continue;
        }
        if mode == DuckTriggerMode::VoiceOnly && !is_voice_or_comm_app(line) {
            continue;
        }
        return ExternalAudioProbe::active("External audio");
    }
    ExternalAudioProbe::none()
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
fn probe_external_audio(_mode: DuckTriggerMode) -> ExternalAudioProbe {
    ExternalAudioProbe::none()
}

// ============================================================================
// LAZY AUTO-DUCK CONTROLLER (0 threads / 0% CPU when disabled or paused!)
// ============================================================================
struct SharedDuckState {
    config: AutoDuckConfig,
    playing: bool,
    shutdown: bool,
}

type DuckCallback = Arc<dyn Fn(f32, bool, String) + Send + Sync>;

pub struct AutoDuckController {
    shared: Arc<(Mutex<SharedDuckState>, Condvar)>,
    on_change: DuckCallback,
    worker: Option<JoinHandle<()>>,
}

impl AutoDuckController {
    pub fn new<F>(initial: AutoDuckConfig, on_change: F) -> Self
    where
        F: Fn(f32, bool, String) + Send + Sync + 'static,
    {
        let shared = Arc::new((
            Mutex::new(SharedDuckState {
                config: initial.clone(),
                playing: false,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let mut ctrl = Self {
            shared,
            on_change: Arc::new(on_change),
            worker: None,
        };
        if initial.enabled {
            ctrl.ensure_worker();
        }
        ctrl
    }

    pub fn update_config(&mut self, cfg: AutoDuckConfig) {
        let should_spawn = cfg.enabled;
        if let Ok(mut guard) = self.shared.0.lock() {
            guard.config = cfg;
        }
        if should_spawn {
            self.ensure_worker();
        }
        self.shared.1.notify_all();
    }

    pub fn set_playing(&mut self, playing: bool) {
        if let Ok(mut guard) = self.shared.0.lock() {
            if guard.playing == playing {
                return;
            }
            guard.playing = playing;
        }
        self.shared.1.notify_all();
    }

    fn ensure_worker(&mut self) {
        if self.worker.is_some() {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let on_change = Arc::clone(&self.on_change);
        self.worker = thread::Builder::new()
            .name("lyra-autoduck".to_string())
            .stack_size(256 * 1024)
            .spawn(move || {
                #[cfg(target_os = "windows")]
                let _com = win32_wasapi::ComScope::enter();

                let mut fsm = DuckStateMachine::default();
                let mut last_factor = 1.0f32;
                let mut last_active = false;
                let mut last_label = String::new();

                let mut emit_if_changed = |factor: f32, active: bool, label: String| {
                    if (factor - last_factor).abs() > 0.005
                        || active != last_active
                        || label != last_label
                    {
                        last_factor = factor;
                        last_active = active;
                        last_label = label.clone();
                        on_change(factor, active, label);
                    }
                };

                loop {
                    let (cfg, playing) = {
                        let Ok(mut guard) = shared.0.lock() else {
                            return;
                        };
                        while !guard.shutdown && (!guard.config.enabled || !guard.playing) {
                            fsm.reset();
                            emit_if_changed(1.0, false, String::new());
                            let Ok(next) = shared.1.wait(guard) else {
                                return;
                            };
                            guard = next;
                        }
                        if guard.shutdown {
                            return;
                        }
                        (guard.config.clone(), guard.playing)
                    };

                    if playing && cfg.enabled {
                        #[cfg(target_os = "windows")]
                        let probe = win32_wasapi::probe(cfg.mode);
                        #[cfg(not(target_os = "windows"))]
                        let probe = probe_external_audio(cfg.mode);

                        let (ducking, label) = fsm.update(&probe, Instant::now());
                        let factor = if ducking {
                            cfg.duck_level.clamp(0.05, 0.75)
                        } else {
                            1.0
                        };
                        emit_if_changed(factor, ducking, label);
                    }

                    let Ok(guard) = shared.0.lock() else {
                        return;
                    };
                    if guard.shutdown {
                        return;
                    }
                    let _ = shared
                        .1
                        .wait_timeout(guard, Duration::from_millis(POLL_INTERVAL_MS));
                }
            })
            .ok();
    }
}

impl Drop for AutoDuckController {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared.0.lock() {
            guard.shutdown = true;
        }
        self.shared.1.notify_all();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        DuckStateMachine, DuckTriggerMode, ExternalAudioProbe, RELEASE_HOLD_MS,
        evaluate_pactl_outputs,
    };

    #[test]
    fn duck_state_machine_attacks_immediately_and_holds_before_release() {
        let mut fsm = DuckStateMachine::default();
        let t0 = Instant::now();

        assert_eq!(
            fsm.update(&ExternalAudioProbe::none(), t0),
            (false, String::new())
        );

        let (active, src) = fsm.update(&ExternalAudioProbe::active("Discord"), t0);
        assert!(active);
        assert_eq!(src, "Discord");

        // Brief pause in speech (700 ms < RELEASE_HOLD_MS) keeps volume smoothly ducked.
        let (still_active, _) =
            fsm.update(&ExternalAudioProbe::none(), t0 + Duration::from_millis(700));
        assert!(still_active);

        // Once silence outlasts the hold window, restore full volume cleanly.
        let (released, released_src) = fsm.update(
            &ExternalAudioProbe::none(),
            t0 + Duration::from_millis(RELEASE_HOLD_MS + 100),
        );
        assert!(!released);
        assert!(released_src.is_empty());
    }

    #[test]
    fn parses_pipewire_pactl_streams_ignoring_lyra_and_respecting_voice_only_mode() {
        let sink_inputs = r#"
Sink Input #41
    State: RUNNING
    Corked: no
    Properties:
        application.name = "lyra"
        application.process.id = "9999"
        application.process.binary = "lyra"
Sink Input #42
    State: RUNNING
    Corked: no
    Properties:
        application.name = "Chromium"
        application.process.id = "1234"
        application.process.binary = "chromium"
        media.role = "video"
Sink Input #43
    State: RUNNING
    Corked: yes
    Properties:
        application.name = "Vesktop"
        application.process.id = "5555"
"#;
        let empty_sources = "";

        // VoiceAndMedia ducks for Chromium video while ignoring Lyra (PID 9999) & corked Vesktop.
        let media_probe = evaluate_pactl_outputs(
            sink_inputs,
            empty_sources,
            9999,
            DuckTriggerMode::VoiceAndMedia,
        );
        assert!(media_probe.active);
        assert_eq!(media_probe.source_label, "Chromium");

        // VoiceOnly ignores Chromium video when no mic or comm stream is active!
        let voice_probe = evaluate_pactl_outputs(
            sink_inputs,
            empty_sources,
            9999,
            DuckTriggerMode::VoiceOnly,
        );
        assert!(!voice_probe.active);

        // Active microphone capture (e.g. Discord voice) triggers ducking even in VoiceOnly mode,
        // while pavucontrol peak monitors are ignored.
        let source_outputs = r#"
Source Output #10
    Corked: no
    Properties:
        application.name = "PulseAudio Volume Control"
        media.name = "Peak detect"
Source Output #11
    Corked: no
    Properties:
        application.name = "Vesktop"
        application.process.id = "5555"
"#;
        let mic_probe = evaluate_pactl_outputs(
            sink_inputs,
            source_outputs,
            9999,
            DuckTriggerMode::VoiceOnly,
        );
        assert!(mic_probe.active);
        assert_eq!(mic_probe.source_label, "Mic: Vesktop");
    }
}
