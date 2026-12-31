use std::io::{Read, Write};
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::core::config::{
    AppConfig, DEFAULT_DISCORD_APP_NAME_MODE, DEFAULT_DISCORD_CLIENT_ID,
    DEFAULT_DISCORD_CUSTOM_APP_NAME, DEFAULT_DISCORD_LOGO_URL, DEFAULT_DISCORD_STATUS_TEXT,
};
use crate::innertube::Track;

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const MAX_IPC_FRAME_BYTES: usize = 64 * 1024;
const CLIENT_PROBE_INTERVAL: Duration = Duration::from_secs(4);
const CLIENT_LIVENESS_INTERVAL: Duration = Duration::from_secs(5);
const SEEK_DRIFT_SECS: i64 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordRpcConfig {
    pub enabled: bool,
    pub show_paused: bool,
    pub hide_details: bool,
    pub show_logo: bool,
    pub logo_url: String,
    pub show_button: bool,
    pub app_name_mode: String,
    pub custom_app_name: String,
    pub status_text: String,
    pub client_id: String,
}

impl DiscordRpcConfig {
    pub fn from_app_config(cfg: &AppConfig) -> Self {
        let client_id = cfg.discord_client_id.trim();
        let custom_app = cfg.discord_custom_app_name.trim();
        let app_mode = cfg.discord_app_name_mode.trim();
        let status_mode = cfg.discord_status_text.trim();
        let logo_url = cfg.discord_logo_url.trim();
        Self {
            enabled: cfg.discord_rpc_enabled,
            show_paused: cfg.discord_show_paused,
            hide_details: cfg.discord_hide_details,
            show_logo: cfg.discord_show_logo,
            logo_url: if logo_url.is_empty() {
                DEFAULT_DISCORD_LOGO_URL.to_string()
            } else {
                logo_url.to_string()
            },
            show_button: cfg.discord_show_button,
            app_name_mode: if app_mode.is_empty() {
                DEFAULT_DISCORD_APP_NAME_MODE.to_string()
            } else {
                app_mode.to_string()
            },
            custom_app_name: if custom_app.is_empty() {
                DEFAULT_DISCORD_CUSTOM_APP_NAME.to_string()
            } else {
                custom_app.to_string()
            },
            status_text: if status_mode.is_empty() {
                DEFAULT_DISCORD_STATUS_TEXT.to_string()
            } else {
                status_mode.to_string()
            },
            client_id: if client_id.is_empty() {
                DEFAULT_DISCORD_CLIENT_ID.to_string()
            } else {
                client_id.to_string()
            },
        }
    }
}

fn joined_artists(track: &Track) -> String {
    if track.artists.is_empty() {
        "YouTube Music".to_string()
    } else {
        track.artists.join(", ")
    }
}

/// Resolves the `Listening to <name>` header displayed on Discord.
/// In `hide_details` privacy mode, song/artist modes fall back to `"Lyra"` so metadata is not leaked.
pub fn resolve_app_name(cfg: &DiscordRpcConfig, track: &Track) -> String {
    if cfg.hide_details {
        return match cfg.app_name_mode.as_str() {
            "ytm" => "YouTube Music".to_string(),
            "custom" => {
                let c = cfg.custom_app_name.trim();
                if c.is_empty() {
                    "Lyra".to_string()
                } else {
                    c.to_string()
                }
            }
            _ => "Lyra".to_string(),
        };
    }

    match cfg.app_name_mode.as_str() {
        "ytm" => "YouTube Music".to_string(),
        "title" => track.title.clone(),
        "artist" => joined_artists(track),
        "custom" => {
            let c = cfg.custom_app_name.trim();
            if c.is_empty() {
                "Lyra".to_string()
            } else {
                c.to_string()
            }
        }
        _ => "Lyra".to_string(),
    }
}

/// Returns `(status_display_type, details_line1, state_line2)` matching the chosen Status text mode:
/// - `title_artist` (default): `status_display_type = 2`, Line 1 = `"Song - Artist"`, Line 2 = `"Artist"`
/// - `title`: `status_display_type = 2`, Line 1 = `"Song"`, Line 2 = `"Artist"`
/// - `artist`: `status_display_type = 1`, Line 1 = `"Song"`, Line 2 = `"Artist"`
/// - `app`: `status_display_type = 0`, Line 1 = `"Song"`, Line 2 = `"Artist"`
pub fn resolve_status_lines(cfg: &DiscordRpcConfig, track: &Track) -> (u8, String, String) {
    let artist = joined_artists(track);
    match cfg.status_text.as_str() {
        "title" => (2, track.title.clone(), artist),
        "artist" => (1, track.title.clone(), artist),
        "app" => (0, track.title.clone(), artist),
        _ => (2, format!("{} - {}", track.title, artist), artist),
    }
}

/// Sanitizes a Discord Rich Presence string field: trims, truncates cleanly on UTF-8
/// character boundaries to `max_chars`, and pads 1-character strings to satisfy Discord's
/// 2-character minimum requirement.
pub fn sanitize_discord_field(raw: &str, max_chars: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || max_chars < 2 {
        return None;
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    if out.chars().count() == 1 {
        out.push(' ');
    }
    Some(out)
}

/// Encodes a Discord local IPC packet: `[opcode: u32 LE][len: u32 LE][json bytes]`.
pub fn encode_ipc_frame(opcode: u32, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(8 + payload.len());
    frame.extend_from_slice(&opcode.to_le_bytes());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);
    frame
}

#[derive(Debug, Clone)]
struct ActivitySnapshot {
    track: Track,
    is_playing: bool,
    elapsed_secs: u32,
    duration_secs: Option<u32>,
    captured_at: Instant,
}

enum RpcMsg {
    UpdateConfig(DiscordRpcConfig),
    SetActivity(ActivitySnapshot),
    ClearActivity,
}

/// Zero-dependency cross-platform Discord Rich Presence client over local IPC
/// (Unix domain sockets on Linux/macOS, named pipes on Windows).
/// The background IPC thread is spawned lazily only while Discord RPC is enabled.
pub struct DiscordRpcBridge {
    tx: Option<SyncSender<RpcMsg>>,
    config: DiscordRpcConfig,
    last_video_id: Option<String>,
    last_playing: Option<bool>,
    last_duration_secs: Option<u32>,
    last_elapsed_secs: u32,
    last_sync_at: Instant,
    last_snapshot: Option<ActivitySnapshot>,
}

impl DiscordRpcBridge {
    fn spawn_worker(cfg: DiscordRpcConfig) -> SyncSender<RpcMsg> {
        let (tx, rx) = mpsc::sync_channel::<RpcMsg>(4);
        let _ = thread::Builder::new()
            .name("lyra-discord".to_string())
            .stack_size(256 * 1024)
            .spawn(move || rpc_worker_loop(rx, cfg));
        tx
    }

    pub fn new(initial_config: DiscordRpcConfig) -> Self {
        // Truly lazy: do not spawn any OS thread until a track is actually published.
        Self {
            tx: None,
            config: initial_config,
            last_video_id: None,
            last_playing: None,
            last_duration_secs: None,
            last_elapsed_secs: 0,
            last_sync_at: Instant::now(),
            last_snapshot: None,
        }
    }

    fn ensure_worker(&mut self) -> &SyncSender<RpcMsg> {
        let cfg = &self.config;
        self.tx.get_or_insert_with(|| Self::spawn_worker(cfg.clone()))
    }

    pub fn update_config(&mut self, cfg: DiscordRpcConfig) {
        if self.config == cfg {
            return;
        }
        self.config = cfg.clone();
        if !self.config.enabled {
            if let Some(tx) = self.tx.take() {
                let _ = tx.try_send(RpcMsg::UpdateConfig(cfg));
                let _ = tx.try_send(RpcMsg::ClearActivity);
            }
            return;
        }
        let hidden_while_paused = self.last_playing == Some(false) && !self.config.show_paused;
        let last_snap = self.last_snapshot.clone();
        if hidden_while_paused || last_snap.is_none() {
            if let Some(tx) = &self.tx {
                let _ = tx.try_send(RpcMsg::UpdateConfig(cfg));
                let _ = tx.try_send(RpcMsg::ClearActivity);
            }
            return;
        }
        let tx = self.ensure_worker();
        let _ = tx.try_send(RpcMsg::UpdateConfig(cfg));
        if let Some(snap) = last_snap {
            let _ = tx.try_send(RpcMsg::SetActivity(snap));
        }
    }

    /// Publishes track state to Discord only when track, play/pause, duration, or seek position
    /// actually changes (zero polling overhead during normal playback).
    pub fn sync(
        &mut self,
        track: Option<&Track>,
        is_playing: bool,
        elapsed_secs: u32,
        duration_secs: Option<u32>,
    ) {
        let Some(track) = track else {
            if self.last_video_id.is_some() {
                self.last_video_id = None;
                self.last_playing = None;
                self.last_duration_secs = None;
                self.last_snapshot = None;
                if self.config.enabled
                    && let Some(tx) = &self.tx
                {
                    let _ = tx.try_send(RpcMsg::ClearActivity);
                }
            }
            return;
        };

        let expected_elapsed = if self.last_playing == Some(true) {
            self.last_elapsed_secs
                .saturating_add(self.last_sync_at.elapsed().as_secs() as u32)
        } else {
            self.last_elapsed_secs
        };
        let seek_drifted =
            (i64::from(elapsed_secs) - i64::from(expected_elapsed)).abs() >= SEEK_DRIFT_SECS;

        let changed = self.last_video_id.as_deref() != Some(track.video_id.as_str())
            || self.last_playing != Some(is_playing)
            || self.last_duration_secs != duration_secs
            || (is_playing && seek_drifted);

        if !changed {
            return;
        }

        let now = Instant::now();
        let snap = ActivitySnapshot {
            track: track.clone(),
            is_playing,
            elapsed_secs,
            duration_secs,
            captured_at: now,
        };
        self.last_video_id = Some(track.video_id.clone());
        self.last_playing = Some(is_playing);
        self.last_duration_secs = duration_secs;
        self.last_elapsed_secs = elapsed_secs;
        self.last_sync_at = now;
        self.last_snapshot = Some(snap.clone());

        if self.config.enabled {
            if !is_playing && !self.config.show_paused {
                if let Some(tx) = &self.tx {
                    let _ = tx.try_send(RpcMsg::ClearActivity);
                }
            } else {
                let tx = self.ensure_worker();
                let _ = tx.try_send(RpcMsg::SetActivity(snap));
            }
        }
    }
}

#[cfg(unix)]
struct IpcSocket {
    stream: std::os::unix::net::UnixStream,
    path: std::path::PathBuf,
}

#[cfg(unix)]
impl IpcSocket {
    fn candidate_dirs() -> Vec<std::path::PathBuf> {
        let mut dirs: Vec<std::path::PathBuf> = Vec::new();
        for env_key in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
            if let Ok(val) = std::env::var(env_key)
                && !val.trim().is_empty()
            {
                let base = std::path::PathBuf::from(val);
                dirs.push(base.clone());
                // Official Discord & Vesktop / Equibop / ArmCord Flatpak & Snap IPC directories
                for sub in [
                    "app/com.discordapp.Discord",
                    "app/com.discordapp.DiscordCanary",
                    "app/com.discordapp.DiscordPTB",
                    "app/dev.vencord.Vesktop",
                    "app/io.github.equicord.equibop",
                    "app/xyz.armcord.ArmCord",
                    "snap.discord",
                    "snap.vesktop",
                ] {
                    dirs.push(base.join(sub));
                }
            }
        }
        dirs.push(std::path::PathBuf::from("/tmp"));
        dirs
    }

    fn any_endpoint_exists() -> bool {
        for dir in Self::candidate_dirs() {
            for idx in 0..10 {
                if dir.join(format!("discord-ipc-{idx}")).exists() {
                    return true;
                }
            }
        }
        false
    }

    fn connect_candidates() -> Vec<Self> {
        let mut out = Vec::new();
        for dir in Self::candidate_dirs() {
            for idx in 0..10 {
                let candidate = dir.join(format!("discord-ipc-{idx}"));
                if !candidate.exists() {
                    continue;
                }
                if let Ok(stream) = std::os::unix::net::UnixStream::connect(&candidate) {
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(1500)));
                    out.push(Self {
                        stream,
                        path: candidate,
                    });
                }
            }
        }
        out
    }

    fn probe_alive(&mut self) -> bool {
        if !self.path.exists() {
            return false;
        }
        if self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let mut header = [0u8; 8];
        let alive = match self.stream.read(&mut header) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => true,
            Ok(0) | Err(_) => false,
            Ok(mut read_n) => {
                let _ = self.stream.set_nonblocking(false);
                let mut ok = true;
                while read_n < 8 {
                    match self.stream.read(&mut header[read_n..]) {
                        Ok(0) | Err(_) => {
                            ok = false;
                            break;
                        }
                        Ok(k) => read_n += k,
                    }
                }
                if ok {
                    let op = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
                    let len =
                        u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
                    if op == OP_CLOSE || len > MAX_IPC_FRAME_BYTES {
                        ok = false;
                    } else if len > 0 {
                        let mut sink = vec![0u8; len];
                        ok = self.stream.read_exact(&mut sink).is_ok();
                    }
                }
                return ok;
            }
        };
        let _ = self.stream.set_nonblocking(false);
        alive
    }

    fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.stream.write_all(data)
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> std::io::Result<()> {
        self.stream.read_exact(buf)
    }
}

#[cfg(windows)]
struct IpcSocket {
    file: std::fs::File,
    pipe_idx: u8,
}

#[cfg(windows)]
impl IpcSocket {
    fn any_endpoint_exists() -> bool {
        for idx in 0..10 {
            let path = format!(r"\\.\pipe\discord-ipc-{idx}");
            if std::fs::metadata(&path).is_ok() {
                return true;
            }
        }
        false
    }

    fn connect_candidates() -> Vec<Self> {
        let mut out = Vec::new();
        for idx in 0..10u8 {
            let path = format!(r"\\.\pipe\discord-ipc-{idx}");
            if let Ok(file) = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
            {
                out.push(Self {
                    file,
                    pipe_idx: idx,
                });
            }
        }
        out
    }

    fn probe_alive(&mut self) -> bool {
        let path = format!(r"\\.\pipe\discord-ipc-{}", self.pipe_idx);
        std::fs::metadata(&path).is_ok()
    }

    fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.file.write_all(data)
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> std::io::Result<()> {
        self.file.read_exact(buf)
    }
}

#[cfg(not(any(unix, windows)))]
struct IpcSocket;

#[cfg(not(any(unix, windows)))]
impl IpcSocket {
    fn any_endpoint_exists() -> bool {
        false
    }
    fn connect_candidates() -> Vec<Self> {
        Vec::new()
    }
    fn probe_alive(&mut self) -> bool {
        false
    }
    fn write_all(&mut self, _data: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "unsupported platform",
        ))
    }
    fn read_exact(&mut self, _buf: &mut [u8]) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "unsupported platform",
        ))
    }
}

struct RpcConn {
    socket: IpcSocket,
    client_id: String,
    nonce: u64,
    legacy_schema: bool,
}

impl RpcConn {
    fn connect(client_id: &str) -> Result<Self, ConnectErr> {
        let sockets = IpcSocket::connect_candidates();
        if sockets.is_empty() {
            return Err(ConnectErr::NotRunning);
        }
        let handshake = json!({
            "v": 1,
            "client_id": client_id,
        });
        let bytes = serde_json::to_vec(&handshake).map_err(|_| ConnectErr::Io)?;
        let frame = encode_ipc_frame(OP_HANDSHAKE, &bytes);

        let mut last_err = ConnectErr::Io;
        for mut socket in sockets {
            if socket.write_all(&frame).is_err() {
                last_err = ConnectErr::Io;
                continue;
            }
            let Ok((op, body)) = read_ipc_frame(&mut socket) else {
                last_err = ConnectErr::Io;
                continue;
            };
            // Only treat an explicit "Invalid Client ID" rejection as permanent; Discord/Vesktop/arRPC
            // frequently send transient `OP_CLOSE` frames while still initializing after launch.
            if body.contains("Invalid Client ID") {
                last_err = ConnectErr::InvalidClientId;
                continue;
            }
            if op == OP_CLOSE {
                last_err = ConnectErr::Io;
                continue;
            }
            return Ok(Self {
                socket,
                client_id: client_id.to_string(),
                nonce: 0,
                legacy_schema: false,
            });
        }
        Err(last_err)
    }

    fn send_raw_activity(&mut self, activity: Option<Value>) -> std::io::Result<String> {
        self.nonce = self.nonce.wrapping_add(1);
        let mut args = serde_json::Map::new();
        args.insert("pid".to_string(), json!(std::process::id()));
        if let Some(act) = activity {
            args.insert("activity".to_string(), act);
        }
        let payload = json!({
            "cmd": "SET_ACTIVITY",
            "args": Value::Object(args),
            "nonce": format!("lyra-{}", self.nonce),
        });
        let bytes = serde_json::to_vec(&payload).map_err(std::io::Error::other)?;
        self.socket.write_all(&encode_ipc_frame(OP_FRAME, &bytes))?;
        let (_, body) = read_ipc_frame(&mut self.socket)?;
        Ok(body)
    }

    fn clear_activity(&mut self) -> std::io::Result<()> {
        let _ = self.send_raw_activity(None)?;
        Ok(())
    }

    fn is_alive(&mut self) -> bool {
        self.socket.probe_alive()
    }

    fn send_snapshot(
        &mut self,
        cfg: &DiscordRpcConfig,
        snap: &ActivitySnapshot,
    ) -> std::io::Result<()> {
        let extended = !self.legacy_schema;
        let body = self.send_raw_activity(Some(build_activity_json(cfg, snap, extended)))?;
        if extended
            && (body.contains("\"evt\":\"ERROR\"")
                || body.contains("\"evt\": \"ERROR\"")
                || body.contains("\"code\":4000")
                || body.contains("\"code\": 4000"))
        {
            // Fallback gracefully on older Discord IPC validators that reject `name` / `status_display_type`.
            self.legacy_schema = true;
            let _ = self.send_raw_activity(Some(build_activity_json(cfg, snap, false)))?;
        }
        Ok(())
    }
}

enum ConnectErr {
    NotRunning,
    InvalidClientId,
    Io,
}

fn read_ipc_frame(socket: &mut IpcSocket) -> std::io::Result<(u32, String)> {
    let mut header = [0u8; 8];
    socket.read_exact(&mut header)?;
    let op = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Discord IPC frame exceeded 64 KB cap",
        ));
    }
    let mut body = vec![0u8; len];
    socket.read_exact(&mut body)?;
    Ok((op, String::from_utf8_lossy(&body).to_string()))
}

fn build_activity_json(
    cfg: &DiscordRpcConfig,
    snap: &ActivitySnapshot,
    include_extended_fields: bool,
) -> Value {
    let mut obj = serde_json::Map::new();
    // type 2 = Listening ("Listening to ...")
    obj.insert("type".to_string(), json!(2));

    if include_extended_fields {
        let app_name = resolve_app_name(cfg, &snap.track);
        if let Some(clean_name) = sanitize_discord_field(&app_name, 120) {
            obj.insert("name".to_string(), Value::String(clean_name));
        }
    }

    let clean_logo = cfg.logo_url.trim();
    if cfg.hide_details {
        if include_extended_fields {
            obj.insert("status_display_type".to_string(), json!(0));
        }
        obj.insert(
            "state".to_string(),
            Value::String("Listening to music".to_string()),
        );
        if cfg.show_logo && !clean_logo.is_empty() {
            obj.insert(
                "assets".to_string(),
                json!({
                    "large_image": clean_logo,
                    "large_text": "Lyra",
                }),
            );
        }
        return Value::Object(obj);
    }

    let (display_type, line1, line2) = resolve_status_lines(cfg, &snap.track);
    if include_extended_fields {
        obj.insert("status_display_type".to_string(), json!(display_type));
    }
    if let Some(details) = sanitize_discord_field(&line1, 120) {
        obj.insert("details".to_string(), Value::String(details));
    }
    if let Some(state) = sanitize_discord_field(&line2, 120) {
        obj.insert("state".to_string(), Value::String(state));
    }

    if snap.is_playing
        && let Some(dur) = snap.duration_secs.filter(|&d| d > 0)
    {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let live_elapsed = snap
            .elapsed_secs
            .saturating_add(snap.captured_at.elapsed().as_secs() as u32)
            .min(dur);
        let start = now_unix.saturating_sub(u64::from(live_elapsed));
        let end = start.saturating_add(u64::from(dur));
        obj.insert(
            "timestamps".to_string(),
            json!({ "start": start, "end": end }),
        );
    }

    let mut assets = serde_json::Map::new();
    let track_cover = snap
        .track
        .thumbnail_url
        .as_deref()
        .map(str::trim)
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"));

    if let Some(url) = track_cover {
        assets.insert("large_image".to_string(), Value::String(url.to_string()));
        if cfg.show_logo && !clean_logo.is_empty() {
            assets.insert(
                "small_image".to_string(),
                Value::String(clean_logo.to_string()),
            );
            let small_text = if snap.is_playing {
                "Lyra"
            } else {
                "Lyra (Paused)"
            };
            assets.insert(
                "small_text".to_string(),
                Value::String(small_text.to_string()),
            );
        }
    } else if cfg.show_logo && !clean_logo.is_empty() {
        assets.insert(
            "large_image".to_string(),
            Value::String(clean_logo.to_string()),
        );
    }
    let large_text_src = snap
        .track
        .album
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Lyra");
    if let Some(large_text) = sanitize_discord_field(large_text_src, 120) {
        assets.insert("large_text".to_string(), Value::String(large_text));
    }
    if !assets.is_empty() {
        obj.insert("assets".to_string(), Value::Object(assets));
    }

    if cfg.show_button && !snap.track.video_id.starts_with("placeholder-") {
        obj.insert(
            "buttons".to_string(),
            json!([{
                "label": "Listen on YouTube Music",
                "url": format!("https://music.youtube.com/watch?v={}", snap.track.video_id),
            }]),
        );
    }

    Value::Object(obj)
}

fn publish_to_client(
    conn: &mut Option<RpcConn>,
    cfg: &DiscordRpcConfig,
    snap: &ActivitySnapshot,
    invalid_client_id: &mut bool,
) {
    if !cfg.enabled || *invalid_client_id {
        return;
    }
    if conn
        .as_mut()
        .is_some_and(|c| c.client_id != cfg.client_id || !c.is_alive())
    {
        *conn = None;
    }
    if conn.is_none() {
        if !IpcSocket::any_endpoint_exists() {
            return;
        }
        match RpcConn::connect(&cfg.client_id) {
            Ok(c) => {
                *conn = Some(c);
            }
            Err(ConnectErr::InvalidClientId) => {
                eprintln!(
                    "[lyra-discord] Discord rejected Client ID '{}'. Check Settings -> Discord.",
                    cfg.client_id
                );
                *invalid_client_id = true;
                return;
            }
            Err(ConnectErr::NotRunning | ConnectErr::Io) => {
                return;
            }
        }
    }
    if let Some(c) = conn.as_mut()
        && c.send_snapshot(cfg, snap).is_err()
    {
        *conn = None;
    }
}

fn clear_and_disconnect(conn: &mut Option<RpcConn>) {
    if let Some(mut c) = conn.take() {
        // Send clear frame (omitting `activity` for both official Discord & Vesktop/arRPC)
        // and immediately close the IPC socket so stale paused presence can never linger.
        let _ = c.clear_activity();
    }
}

fn rpc_worker_loop(rx: mpsc::Receiver<RpcMsg>, mut cfg: DiscordRpcConfig) {
    let mut conn: Option<RpcConn> = None;
    let mut active_snap: Option<ActivitySnapshot> = None;
    let mut invalid_client_id = false;

    loop {
        // When idle/paused/disabled, block indefinitely (0 wakeups, 0% CPU).
        // When a track is actively playing, auto-detect Discord/Vesktop launching or closing.
        let mut msg = if cfg.enabled && !invalid_client_id && active_snap.is_some() {
            let wait = if conn.is_some() {
                CLIENT_LIVENESS_INTERVAL
            } else {
                CLIENT_PROBE_INTERVAL
            };
            match rx.recv_timeout(wait) {
                Ok(m) => m,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(c) = conn.as_mut() {
                        if !c.is_alive() {
                            conn = None;
                            if let Some(snap) = active_snap.as_ref() {
                                publish_to_client(&mut conn, &cfg, snap, &mut invalid_client_id);
                            }
                        }
                    } else if let Some(snap) = active_snap.as_ref() {
                        publish_to_client(&mut conn, &cfg, snap, &mut invalid_client_id);
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(m) => m,
                Err(_) => break,
            }
        };

        // Coalesce burst updates so only the latest state hits Discord IPC.
        while let Ok(newer) = rx.try_recv() {
            if let RpcMsg::UpdateConfig(new_cfg) = &msg {
                if new_cfg.client_id != cfg.client_id {
                    clear_and_disconnect(&mut conn);
                    invalid_client_id = false;
                }
                cfg = new_cfg.clone();
            }
            msg = newer;
        }

        match msg {
            RpcMsg::UpdateConfig(new_cfg) => {
                let id_changed = new_cfg.client_id != cfg.client_id;
                let turned_off = cfg.enabled && !new_cfg.enabled;
                let turned_on = !cfg.enabled && new_cfg.enabled;
                cfg = new_cfg;
                if id_changed || turned_on {
                    clear_and_disconnect(&mut conn);
                    invalid_client_id = false;
                }
                if turned_off {
                    active_snap = None;
                    clear_and_disconnect(&mut conn);
                }
            }
            RpcMsg::ClearActivity => {
                active_snap = None;
                clear_and_disconnect(&mut conn);
            }
            RpcMsg::SetActivity(snap) => {
                if !cfg.enabled || invalid_client_id {
                    active_snap = None;
                    clear_and_disconnect(&mut conn);
                    continue;
                }
                if !snap.is_playing && !cfg.show_paused {
                    active_snap = None;
                    clear_and_disconnect(&mut conn);
                    continue;
                }
                active_snap = Some(snap.clone());
                publish_to_client(&mut conn, &cfg, &snap, &mut invalid_client_id);
            }
        }
    }

    clear_and_disconnect(&mut conn);
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::{
        ActivitySnapshot, DiscordRpcBridge, DiscordRpcConfig, build_activity_json,
        encode_ipc_frame, resolve_app_name, resolve_status_lines, sanitize_discord_field,
    };
    use crate::core::config::{AppConfig, DEFAULT_DISCORD_LOGO_URL};
    use crate::innertube::Track;

    fn sample_track() -> Track {
        Track {
            video_id: "IxxstCcJlsc".to_string(),
            title: "Clarity (feat. Foxes)".to_string(),
            artists: vec!["Zedd".to_string()],
            album: Some("Clarity".to_string()),
            duration_secs: Some(271),
            thumbnail_url: Some("https://lh3.googleusercontent.com/cover=w160-h160".to_string()),
            is_video: false,
        }
    }

    #[test]
    fn defaults_to_listening_to_lyra_with_title_and_artist_status() {
        let cfg = DiscordRpcConfig::from_app_config(&AppConfig::default());
        let track = sample_track();
        assert_eq!(resolve_app_name(&cfg, &track), "Lyra");
        assert_eq!(
            resolve_status_lines(&cfg, &track),
            (
                2,
                "Clarity (feat. Foxes) - Zedd".to_string(),
                "Zedd".to_string()
            )
        );

        let snap = ActivitySnapshot {
            track,
            is_playing: true,
            elapsed_secs: 11,
            duration_secs: Some(271),
            captured_at: Instant::now(),
        };
        let payload = build_activity_json(&cfg, &snap, true);
        assert_eq!(payload["type"], 2);
        assert_eq!(payload["name"], "Lyra");
        assert_eq!(payload["status_display_type"], 2);
        assert_eq!(payload["details"], "Clarity (feat. Foxes) - Zedd");
        assert_eq!(payload["state"], "Zedd");
        assert!(payload["timestamps"]["start"].is_u64());
        assert!(payload["buttons"].is_array());
        assert_eq!(payload["assets"]["small_image"], DEFAULT_DISCORD_LOGO_URL);
        assert_eq!(payload["assets"]["small_text"], "Lyra");
    }

    #[test]
    fn hide_details_omits_track_metadata_artwork_timestamps_and_buttons() {
        let app_cfg = AppConfig {
            discord_hide_details: true,
            discord_app_name_mode: "title".to_string(),
            ..AppConfig::default()
        };
        let cfg = DiscordRpcConfig::from_app_config(&app_cfg);
        let snap = ActivitySnapshot {
            track: sample_track(),
            is_playing: true,
            elapsed_secs: 42,
            duration_secs: Some(271),
            captured_at: Instant::now(),
        };
        let payload = build_activity_json(&cfg, &snap, true);
        assert_eq!(payload["name"], "Lyra");
        assert_eq!(payload["state"], "Listening to music");
        assert!(payload.get("details").is_none());
        assert_eq!(payload["assets"]["large_image"], DEFAULT_DISCORD_LOGO_URL);
        assert!(payload["assets"].get("small_image").is_none());
        assert!(payload.get("timestamps").is_none());
        assert!(payload.get("buttons").is_none());
    }

    #[test]
    fn sanitizes_bounds_and_encodes_little_endian_ipc_frame_header() {
        assert_eq!(sanitize_discord_field("   ", 120), None);
        assert_eq!(sanitize_discord_field("X", 120).as_deref(), Some("X "));
        assert_eq!(sanitize_discord_field("abcdef", 4).as_deref(), Some("abcd"));

        let payload = br#"{"v":1}"#;
        let frame = encode_ipc_frame(0, payload);
        assert_eq!(&frame[0..4], &0u32.to_le_bytes());
        assert_eq!(&frame[4..8], &(payload.len() as u32).to_le_bytes());
        assert_eq!(&frame[8..], payload);
    }

    #[test]
    fn disabled_and_paused_bridge_stays_lazy_until_playing() {
        let mut cfg = DiscordRpcConfig::from_app_config(&AppConfig::default());
        assert!(!cfg.show_paused, "Discord RPC must be off while paused by default");

        // Enabled at startup, but idle / paused -> still no worker thread spawned.
        let mut bridge = DiscordRpcBridge::new(cfg.clone());
        assert!(bridge.tx.is_none());
        bridge.sync(Some(&sample_track()), false, 5, Some(200));
        assert!(bridge.tx.is_none());

        // Actively playing -> spawns worker lazily.
        bridge.sync(Some(&sample_track()), true, 5, Some(200));
        assert!(bridge.tx.is_some());

        // Disabling drops worker cleanly.
        cfg.enabled = false;
        bridge.update_config(cfg);
        assert!(bridge.tx.is_none());
    }
}
