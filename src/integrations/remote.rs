//! Lazy-started zero-dependency Local Wi-Fi Phone Remote HTTP/JSON server.
//!
//! Efficiency & security invariants:
//! - Disabled (`remote_enabled == false`): 0 threads, 0 sockets, 0 KB heap RAM, 0.0% CPU.
//! - Enabled: spawns 1 lightweight `std::net::TcpListener` thread (256 KB stack) on `0.0.0.0:<port>`.
//! - Every `/api/*` endpoint requires the pairing token from the QR URL (`?t=...` or `X-Lyra-Token`).
//! - Serves a self-contained mobile-first web remote (`remote_ui.html`) with 0 external CDN requests.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::innertube::Track;

pub const DEFAULT_REMOTE_PORT: u16 = 39472;
const MAX_HTTP_REQ_BYTES: usize = 16 * 1024;
const MAX_CONCURRENT_CONNS: usize = 12;
const CLIENT_ACTIVE_TTL: Duration = Duration::from_secs(12);
const REMOTE_UI_HTML: &str = include_str!("remote_ui.html");
const FALLBACK_MASCOT_PNG: &[u8] = include_bytes!("../../ui/assets/cat_mascot.png");

#[derive(Debug, Clone)]
pub enum RemoteAction {
    TogglePlay,
    Next,
    Previous,
    Seek(f32),
    SetVolume(f32),
    ToggleMute,
    ToggleLike,
    ToggleShuffle,
    CycleRepeat,
    ToggleAutoplay,
    JumpQueue(usize),
    RemoveQueue(usize),
    ClearUpNext,
    RequestLyrics,
    Search { request_id: u64, query: String },
    PlayTrack(Track),
    QueueTrack(Track),
    ToggleIsland,
    TogglePet,
    PatPet,
    TreatPet,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteTrackItem {
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_secs: Option<u32>,
    pub duration_label: String,
    pub thumbnail_url: Option<String>,
    pub liked: bool,
    pub cover_rev: u64,
}

impl RemoteTrackItem {
    pub fn into_track(self) -> Track {
        let artists = self
            .artist
            .split(',')
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(ToString::to_string)
            .collect();
        Track {
            video_id: self.video_id,
            title: self.title,
            artists,
            album: self.album,
            duration_secs: self.duration_secs,
            thumbnail_url: self.thumbnail_url,
            is_video: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoteQueueEntry {
    pub index: usize,
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub duration_label: String,
    pub is_current: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoteLyricLine {
    pub time_ms: Option<u64>,
    pub text: String,
    pub romaji: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RemoteLyricsSnapshot {
    pub status: String,
    pub video_id: String,
    pub active_index: i32,
    pub lines: Vec<RemoteLyricLine>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RemoteSearchSnapshot {
    pub request_id: u64,
    pub query: String,
    pub loading: bool,
    pub error: Option<String>,
    pub tracks: Vec<RemoteTrackItem>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RemoteSnapshot {
    pub is_playing: bool,
    pub is_buffering: bool,
    pub volume: f32,
    pub muted: bool,
    pub shuffle: bool,
    pub repeat_mode: String,
    pub autoplay_enabled: bool,
    pub dark_mode: bool,
    pub auto_duck_active: bool,
    pub auto_duck_source: String,
    pub island_enabled: bool,
    pub pet_enabled: bool,
    pub elapsed_secs: u32,
    pub duration_secs: u32,
    pub progress_ratio: f32,
    pub now_track: Option<RemoteTrackItem>,
    pub queue: Vec<RemoteQueueEntry>,
    pub lyrics: RemoteLyricsSnapshot,
    pub search: RemoteSearchSnapshot,
}

struct SharedRemoteData {
    token: String,
    snapshot: RemoteSnapshot,
    cover_video_id: String,
    cover_bytes: Vec<u8>,
    cover_mime: &'static str,
    cover_rev: u64,
    clients: HashMap<String, Instant>,
}

impl Default for SharedRemoteData {
    fn default() -> Self {
        Self {
            token: String::new(),
            snapshot: RemoteSnapshot::default(),
            cover_video_id: String::new(),
            cover_bytes: Vec::new(),
            cover_mime: "image/png",
            cover_rev: 0,
            clients: HashMap::new(),
        }
    }
}

pub fn generate_pairing_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0x5EED_1234_ABCD_9876);
    let pid = std::process::id() as u128;
    let mixed = nanos
        .wrapping_mul(6364136223846793005)
        .wrapping_add(pid << 32)
        ^ (nanos >> 27);
    let short = ((mixed ^ (mixed >> 64)) as u64) & 0xFF_FFFF_FFFF; // 10 hex chars (40 bits)
    format!("{short:010x}")
}

pub fn normalize_remote_port(port: u16) -> u16 {
    if port >= 1024 {
        port
    } else {
        DEFAULT_REMOTE_PORT
    }
}

/// Detects whether a local firewall is actively blocking `port` on LAN and returns
/// `(hint_message, optional_copyable_command)` with zero subprocess spawns.
pub fn detect_firewall_hint(port: u16) -> (String, String) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(conf) = std::fs::read_to_string("/etc/ufw/ufw.conf") {
            let enabled = conf
                .lines()
                .any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes"));
            if enabled {
                let port_token = format!("--dport {port}");
                let already_allowed = std::fs::read_to_string("/etc/ufw/user.rules")
                    .map(|r| r.contains(&port_token))
                    .unwrap_or(false);
                if !already_allowed {
                    return (
                        format!(
                            "UFW firewall is active and likely blocking port {port} from your phone. Run once in terminal:"
                        ),
                        format!("sudo ufw allow {port}/tcp"),
                    );
                }
            }
        }
        if std::path::Path::new("/run/firewalld/firewalld.pid").exists() {
            return (
                format!(
                    "firewalld is active. If your phone keeps loading, allow port {port} on LAN:"
                ),
                format!(
                    "sudo firewall-cmd --add-port={port}/tcp --permanent && sudo firewall-cmd --reload"
                ),
            );
        }
        (String::new(), String::new())
    }
    #[cfg(target_os = "windows")]
    {
        (
            format!(
                "If your phone keeps loading, allow Lyra on Private networks in Windows Defender Firewall (TCP port {port})."
            ),
            String::new(),
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = port;
        (String::new(), String::new())
    }
}

/// Detects the machine's active LAN IPv4 address via the kernel routing table (sends 0 packets).
pub fn detect_lan_ipv4() -> Ipv4Addr {
    for probe in ["8.8.8.8:80", "1.1.1.1:80", "192.168.1.1:80", "10.0.0.1:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
            && sock.connect(probe).is_ok()
            && let Ok(local) = sock.local_addr()
            && let IpAddr::V4(v4) = local.ip()
            && !v4.is_loopback()
            && !v4.is_unspecified()
        {
            return v4;
        }
    }
    Ipv4Addr::LOCALHOST
}

pub struct RemoteBridge {
    shared: Arc<RwLock<SharedRemoteData>>,
    on_action: Arc<dyn Fn(RemoteAction) + Send + Sync>,
    stop_flag: Option<Arc<AtomicBool>>,
    worker: Option<JoinHandle<()>>,
    bound_port: Option<u16>,
    configured_port: u16,
    last_error: Option<String>,
}

impl RemoteBridge {
    pub fn new(on_action: impl Fn(RemoteAction) + Send + Sync + 'static) -> Self {
        Self {
            shared: Arc::new(RwLock::new(SharedRemoteData::default())),
            on_action: Arc::new(on_action),
            stop_flag: None,
            worker: None,
            bound_port: None,
            configured_port: 0,
            last_error: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.worker.is_some() && self.bound_port.is_some()
    }

    pub fn bound_port(&self) -> Option<u16> {
        self.bound_port
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn connected_clients_count(&self) -> usize {
        if !self.is_running() {
            return 0;
        }
        let now = Instant::now();
        self.shared
            .read()
            .map(|d| {
                d.clients
                    .values()
                    .filter(|&&ts| now.duration_since(ts) <= CLIENT_ACTIVE_TTL)
                    .count()
            })
            .unwrap_or(0)
    }

    pub fn pairing_url(&self, token: &str) -> Option<String> {
        let port = self.bound_port?;
        let ip = detect_lan_ipv4();
        Some(format!("http://{ip}:{port}/?t={token}"))
    }

    pub fn display_address(&self) -> Option<String> {
        let port = self.bound_port?;
        let ip = detect_lan_ipv4();
        Some(format!("http://{ip}:{port}"))
    }

    pub fn sync(&mut self, enabled: bool, preferred_port: u16, token: &str) {
        let port = normalize_remote_port(preferred_port);
        if let Ok(mut data) = self.shared.write() {
            data.token = token.to_string();
        }
        if !enabled {
            self.stop();
            self.last_error = None;
            return;
        }
        if self.is_running() && self.configured_port == port {
            return;
        }
        self.stop();
        self.start(port);
    }

    fn start(&mut self, preferred_port: u16) {
        let mut listener = None;
        let mut chosen_port = preferred_port;
        for offset in 0u16..10 {
            let candidate = preferred_port.saturating_add(offset);
            if let Ok(l) = TcpListener::bind(("0.0.0.0", candidate)) {
                chosen_port = candidate;
                listener = Some(l);
                break;
            }
        }
        let Some(listener) = listener else {
            self.last_error = Some(format!(
                "Port {preferred_port} is already in use. Choose another port."
            ));
            return;
        };

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let shared = Arc::clone(&self.shared);
        let on_action = Arc::clone(&self.on_action);
        let active_conns = Arc::new(AtomicUsize::new(0));

        let spawned = thread::Builder::new()
            .name("lyra-remote".to_string())
            .stack_size(256 * 1024)
            .spawn(move || {
                for incoming in listener.incoming() {
                    if stop_bg.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        continue;
                    };
                    // Handle each connection concurrently so iOS Safari speculative preconnect
                    // sockets can never stall real GET /api/* requests!
                    if active_conns.load(Ordering::Acquire) >= MAX_CONCURRENT_CONNS {
                        handle_connection(stream, &shared, &on_action);
                        continue;
                    }
                    active_conns.fetch_add(1, Ordering::AcqRel);
                    let sh = Arc::clone(&shared);
                    let act = Arc::clone(&on_action);
                    let cnt = Arc::clone(&active_conns);
                    let spawned_conn = thread::Builder::new()
                        .name("lyra-rem-conn".to_string())
                        .stack_size(128 * 1024)
                        .spawn(move || {
                            handle_connection(stream, &sh, &act);
                            cnt.fetch_sub(1, Ordering::AcqRel);
                        });
                    if spawned_conn.is_err() {
                        active_conns.fetch_sub(1, Ordering::AcqRel);
                    }
                }
            });

        match spawned {
            Ok(handle) => {
                self.stop_flag = Some(stop);
                self.worker = Some(handle);
                self.bound_port = Some(chosen_port);
                self.configured_port = preferred_port;
                self.last_error = None;
            }
            Err(err) => {
                self.last_error = Some(format!("Failed to start remote server: {err}"));
            }
        }
    }

    pub fn stop(&mut self) {
        if let Some(flag) = self.stop_flag.take() {
            flag.store(true, Ordering::Release);
        }
        if let Some(port) = self.bound_port.take() {
            let _ = TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                Duration::from_millis(120),
            );
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        self.configured_port = 0;
        if let Ok(mut data) = self.shared.write() {
            data.clients.clear();
            data.cover_bytes.clear();
            data.cover_video_id.clear();
            data.snapshot = RemoteSnapshot::default();
        }
    }

    pub fn update_snapshot(&self, mut snap: RemoteSnapshot) {
        if !self.is_running() {
            return;
        }
        if let Ok(mut data) = self.shared.write() {
            // Preserve phone-initiated search results and current cover revision across UI syncs.
            snap.search = data.snapshot.search.clone();
            if let Some(tr) = snap.now_track.as_mut() {
                tr.cover_rev = data.cover_rev;
            }
            data.snapshot = snap;
        }
    }

    pub fn update_cover_if_changed(&self, video_id: &str, png_bytes: Option<Vec<u8>>) {
        if !self.is_running() {
            return;
        }
        if let Ok(mut data) = self.shared.write() {
            if video_id.is_empty() {
                if !data.cover_video_id.is_empty() {
                    data.cover_video_id.clear();
                    data.cover_bytes.clear();
                    data.cover_rev = data.cover_rev.wrapping_add(1);
                }
                return;
            }
            if data.cover_video_id == video_id && !data.cover_bytes.is_empty() {
                return;
            }
            if let Some(bytes) = png_bytes {
                data.cover_video_id = video_id.to_string();
                data.cover_bytes = bytes;
                data.cover_mime = "image/png";
                data.cover_rev = data.cover_rev.wrapping_add(1);
                let rev = data.cover_rev;
                if let Some(tr) = data.snapshot.now_track.as_mut()
                    && tr.video_id == video_id
                {
                    tr.cover_rev = rev;
                }
            }
        }
    }

    pub fn set_search_loading(&self, request_id: u64, query: String) {
        if !self.is_running() {
            return;
        }
        if let Ok(mut data) = self.shared.write() {
            data.snapshot.search = RemoteSearchSnapshot {
                request_id,
                query,
                loading: true,
                error: None,
                tracks: Vec::new(),
            };
        }
    }

    pub fn set_search_results(
        &self,
        request_id: u64,
        query: String,
        result: Result<Vec<RemoteTrackItem>, String>,
    ) {
        if !self.is_running() {
            return;
        }
        if let Ok(mut data) = self.shared.write() {
            if data.snapshot.search.request_id > request_id {
                return;
            }
            data.snapshot.search = match result {
                Ok(tracks) => RemoteSearchSnapshot {
                    request_id,
                    query,
                    loading: false,
                    error: None,
                    tracks,
                },
                Err(err) => RemoteSearchSnapshot {
                    request_id,
                    query,
                    loading: false,
                    error: Some(err),
                    tracks: Vec::new(),
                },
            };
        }
    }
}

impl Drop for RemoteBridge {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Deserialize)]
struct ActionPayload {
    action: String,
    #[serde(default)]
    value: Option<f32>,
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    request_id: Option<u64>,
    #[serde(default)]
    track: Option<RemoteTrackItem>,
}

fn handle_connection(
    mut stream: TcpStream,
    shared: &Arc<RwLock<SharedRemoteData>>,
    on_action: &Arc<dyn Fn(RemoteAction) + Send + Sync>,
) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1800)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let peer_ip = stream
        .peer_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_default();

    let Some(req) = read_http_request(&mut stream) else {
        return;
    };

    let (path, query) = match req.target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (req.target.as_str(), ""),
    };

    if req.method == "OPTIONS" {
        write_response(&mut stream, "204 No Content", "text/plain", b"");
        return;
    }

    if (req.method == "GET" || req.method == "HEAD") && (path == "/" || path == "/index.html") {
        let body = if req.method == "HEAD" {
            &[][..]
        } else {
            REMOTE_UI_HTML.as_bytes()
        };
        write_response_with_len(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            body,
            REMOTE_UI_HTML.len(),
        );
        return;
    }

    if req.method == "GET"
        && (path == "/favicon.ico" || path.starts_with("/apple-touch-icon"))
    {
        write_response(&mut stream, "200 OK", "image/png", FALLBACK_MASCOT_PNG);
        return;
    }

    if !path.starts_with("/api/") {
        write_response(&mut stream, "404 Not Found", "text/plain", b"Not found");
        return;
    }

    let provided_token = req
        .token_header
        .as_deref()
        .or_else(|| query_param(query, "t"))
        .unwrap_or("");
    let authorized = shared
        .read()
        .map(|d| !d.token.is_empty() && constant_time_eq(d.token.as_bytes(), provided_token.as_bytes()))
        .unwrap_or(false);
    if !authorized {
        write_response(
            &mut stream,
            "401 Unauthorized",
            "application/json",
            br#"{"error":"unauthorized"}"#,
        );
        return;
    }

    if !peer_ip.is_empty()
        && let Ok(mut d) = shared.write()
    {
        let now = Instant::now();
        d.clients.insert(peer_ip, now);
        d.clients
            .retain(|_, ts| now.duration_since(*ts) <= CLIENT_ACTIVE_TTL);
    }

    match (req.method.as_str(), path) {
        ("GET", "/api/state") => {
            let body = shared
                .read()
                .ok()
                .and_then(|d| serde_json::to_vec(&d.snapshot).ok())
                .unwrap_or_else(|| b"{}".to_vec());
            write_response(&mut stream, "200 OK", "application/json", &body);
        }
        ("GET", "/api/cover") => {
            let (mime, bytes) = shared
                .read()
                .map(|d| {
                    if !d.cover_bytes.is_empty() {
                        (d.cover_mime, d.cover_bytes.clone())
                    } else {
                        ("image/png", FALLBACK_MASCOT_PNG.to_vec())
                    }
                })
                .unwrap_or_else(|_| ("image/png", FALLBACK_MASCOT_PNG.to_vec()));
            write_response(&mut stream, "200 OK", mime, &bytes);
        }
        ("POST", "/api/action") => {
            let Ok(payload) = serde_json::from_slice::<ActionPayload>(&req.body) else {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    br#"{"error":"invalid_json"}"#,
                );
                return;
            };
            if let Some(action) = parse_remote_action(payload) {
                on_action(action);
                write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
            } else {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    br#"{"error":"unknown_action"}"#,
                );
            }
        }
        _ => {
            write_response(
                &mut stream,
                "404 Not Found",
                "application/json",
                br#"{"error":"not_found"}"#,
            );
        }
    }
}

fn parse_remote_action(p: ActionPayload) -> Option<RemoteAction> {
    match p.action.as_str() {
        "toggle_play" => Some(RemoteAction::TogglePlay),
        "next" => Some(RemoteAction::Next),
        "previous" => Some(RemoteAction::Previous),
        "seek" => Some(RemoteAction::Seek(p.value?.max(0.0))),
        "set_volume" => Some(RemoteAction::SetVolume(p.value?.clamp(0.0, 1.0))),
        "toggle_mute" => Some(RemoteAction::ToggleMute),
        "toggle_like" => Some(RemoteAction::ToggleLike),
        "toggle_shuffle" => Some(RemoteAction::ToggleShuffle),
        "cycle_repeat" => Some(RemoteAction::CycleRepeat),
        "toggle_autoplay" => Some(RemoteAction::ToggleAutoplay),
        "jump_queue" => Some(RemoteAction::JumpQueue(p.index?)),
        "remove_queue" => Some(RemoteAction::RemoveQueue(p.index?)),
        "clear_up_next" => Some(RemoteAction::ClearUpNext),
        "request_lyrics" => Some(RemoteAction::RequestLyrics),
        "search" => {
            let query = p.query?.trim().to_string();
            if query.is_empty() {
                return None;
            }
            Some(RemoteAction::Search {
                request_id: p.request_id.unwrap_or(1),
                query,
            })
        }
        "play_track" => Some(RemoteAction::PlayTrack(p.track?.into_track())),
        "queue_track" => Some(RemoteAction::QueueTrack(p.track?.into_track())),
        "toggle_island" => Some(RemoteAction::ToggleIsland),
        "toggle_pet" => Some(RemoteAction::TogglePet),
        "pat_pet" => Some(RemoteAction::PatPet),
        "treat_pet" => Some(RemoteAction::TreatPet),
        _ => None,
    }
}

struct ParsedRequest {
    method: String,
    target: String,
    token_header: Option<String>,
    body: Vec<u8>,
}

fn read_http_request(stream: &mut TcpStream) -> Option<ParsedRequest> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    let mut header_end = None;
    let mut content_length = 0usize;

    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        if buf.len() + n > MAX_HTTP_REQ_BYTES {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);

        if header_end.is_none()
            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            header_end = Some(pos + 4);
            let head_str = std::str::from_utf8(&buf[..pos]).ok()?;
            for line in head_str.lines().skip(1) {
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    content_length = v.trim().parse::<usize>().unwrap_or(0).min(MAX_HTTP_REQ_BYTES);
                }
            }
        }
        if let Some(end) = header_end
            && buf.len() >= end + content_length
        {
            break;
        }
    }

    let end = header_end?;
    let head = std::str::from_utf8(&buf[..end - 4]).ok()?;
    let mut lines = head.lines();
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();

    let mut token_header = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("x-lyra-token")
        {
            token_header = Some(v.trim().to_string());
        }
    }

    let body_end = (end + content_length).min(buf.len());
    let body = buf[end..body_end].to_vec();

    Some(ParsedRequest {
        method,
        target,
        token_header,
        body,
    })
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v);
        }
    }
    None
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    write_response_with_len(stream, status, content_type, body, body.len());
}

fn write_response_with_len(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    content_length: usize,
) {
    let header = format!(
        "HTTP/1.1 {status}\r\n\
Content-Type: {content_type}\r\n\
Content-Length: {content_length}\r\n\
Cache-Control: no-store\r\n\
X-Content-Type-Options: nosniff\r\n\
Connection: close\r\n\r\n"
    );
    let _ = stream.write_all(header.as_bytes());
    if !body.is_empty() {
        let _ = stream.write_all(body);
    }
    let _ = stream.flush();
}

/// Encodes a Slint RGBA cover image to compact PNG bytes for `/api/cover` (called once per track change).
pub fn encode_slint_cover_to_png(img: &slint::Image) -> Option<Vec<u8>> {
    let buf = img.to_rgba8()?;
    let w = buf.width();
    let h = buf.height();
    if w == 0 || h == 0 {
        return None;
    }
    let rgba = image::RgbaImage::from_raw(w, h, buf.as_bytes().to_vec())?;
    let mut out = std::io::Cursor::new(Vec::with_capacity(16 * 1024));
    rgba.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::{RemoteAction, RemoteBridge, RemoteSnapshot, generate_pairing_token};

    #[test]
    fn remote_server_serves_ui_enforces_token_and_dispatches_actions() {
        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let rec_cb = Arc::clone(&received);
        let mut bridge = RemoteBridge::new(move |act| {
            rec_cb.lock().unwrap().push(format!("{act:?}"));
        });
        assert!(!bridge.is_running());

        let token = generate_pairing_token();
        assert_eq!(token.len(), 10);
        bridge.sync(true, 41890, &token);
        assert!(bridge.is_running());
        let port = bridge.bound_port().expect("bound port");

        bridge.update_snapshot(RemoteSnapshot {
            is_playing: true,
            volume: 0.72,
            repeat_mode: "all".to_string(),
            ..RemoteSnapshot::default()
        });

        // 1. Unauthorized /api/state -> 401
        let mut s1 = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s1.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        s1.write_all(b"GET /api/state HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut resp1 = String::new();
        s1.read_to_string(&mut resp1).unwrap();
        assert!(resp1.starts_with("HTTP/1.1 401"));

        // 2. Authorized /api/state -> 200 JSON
        let mut s2 = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s2.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let req2 = format!("GET /api/state?t={token} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        s2.write_all(req2.as_bytes()).unwrap();
        let mut resp2 = String::new();
        s2.read_to_string(&mut resp2).unwrap();
        assert!(resp2.starts_with("HTTP/1.1 200"));
        assert!(resp2.contains("\"is_playing\":true"));
        assert_eq!(bridge.connected_clients_count(), 1);

        // 3. Authorized POST /api/action -> dispatches RemoteAction::TogglePlay
        let mut s3 = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s3.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let body = r#"{"action":"toggle_play"}"#;
        let req3 = format!(
            "POST /api/action HTTP/1.1\r\nHost: localhost\r\nX-Lyra-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        s3.write_all(req3.as_bytes()).unwrap();
        let mut resp3 = String::new();
        s3.read_to_string(&mut resp3).unwrap();
        assert!(resp3.starts_with("HTTP/1.1 200"));
        assert_eq!(
            received.lock().unwrap().as_slice(),
            &[format!("{:?}", RemoteAction::TogglePlay)]
        );

        // 4. Disable shuts down cleanly
        bridge.sync(false, 41890, &token);
        assert!(!bridge.is_running());
    }
}
