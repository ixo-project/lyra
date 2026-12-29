#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use wry::{PageLoadEvent, WebContext, WebView, WebViewBuilder};

const GOOGLE_LOGIN_URL: &str =
    "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fmusic.youtube.com%2F";
const SPOTIFY_LOGIN_URL: &str =
    "https://accounts.spotify.com/en/login?continue=https%3A%2F%2Fopen.spotify.com%2F";

#[cfg(target_os = "macos")]
const DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:134.0) Gecko/20100101 Firefox/134.0";

#[cfg(target_os = "windows")]
const DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:134.0) Gecko/20100101 Firefox/134.0";

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const DESKTOP_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:134.0) Gecko/20100101 Firefox/134.0";

const SPOTIFY_TOKEN_HOOK_JS: &str = r#"
(function() {
  if (window.__lyraSpotifyHooked) return;
  window.__lyraSpotifyHooked = true;

  const WANTED_OPS = new Set([
    'libraryV3',
    'profileAttributes',
    'fetchPlaylist',
    'fetchPlaylistContents',
    'fetchLibraryTracks'
  ]);

  const state = {
    access_token: '',
    expires_unix_ms: 0,
    client_token: '',
    app_version: '',
    username: '',
    display_name: '',
    pathfinder_url: '',
    query_hashes: {},
    cached_library: []
  };
  const replayedOps = new Set();
  let bundlesScanned = false;
  let manualLibTriggered = false;
  let domScraped = false;

  function emitState() {
    if (!state.access_token || state.access_token.length < 40) return;
    try {
      if (window.ipc && window.ipc.postMessage) {
        window.ipc.postMessage(JSON.stringify(state));
      }
    } catch (_) {}
  }

  function setToken(tok, expMs) {
    if (!tok || typeof tok !== 'string' || tok.length < 40) return;
    state.access_token = tok;
    if (typeof expMs === 'number' && expMs > 0) {
      state.expires_unix_ms = expMs;
    } else if (!state.expires_unix_ms) {
      state.expires_unix_ms = Date.now() + 3300000;
    }
    emitState();
    scanBundlesOnce();
  }

  function inspectHeader(name, val) {
    if (typeof name !== 'string' || typeof val !== 'string') return;
    const low = name.toLowerCase();
    const v = val.trim();
    if (!v) return;
    if (low === 'authorization' && v.startsWith('Bearer ')) {
      setToken(v.slice(7).trim(), 0);
    } else if (low === 'client-token' && v.length > 20) {
      state.client_token = v;
      emitState();
    } else if (low === 'spotify-app-version') {
      state.app_version = v;
      emitState();
    }
  }

  function inspectHeadersObj(h) {
    if (!h) return;
    try {
      if (typeof h.forEach === 'function') {
        h.forEach((v, k) => inspectHeader(k, v));
      } else if (Array.isArray(h)) {
        for (const pair of h) {
          if (pair && pair.length >= 2) inspectHeader(String(pair[0]), String(pair[1]));
        }
      } else if (typeof h === 'object') {
        for (const k of Object.keys(h)) inspectHeader(k, String(h[k]));
      }
    } catch (_) {}
  }

  function captureOpHash(opName, hash) {
    if (typeof opName === 'string' && typeof hash === 'string' && /^[0-9a-f]{64}$/.test(hash)) {
      if (WANTED_OPS.has(opName)) {
        state.query_hashes[opName] = hash;
      }
    }
  }

  function replayPathfinderAsJson(endpoint, opName, rawBody) {
    if (!endpoint || !opName || !rawBody || replayedOps.has(opName)) return;
    if (opName !== 'libraryV3' && opName !== 'profileAttributes') return;
    if (!state.access_token) return;
    replayedOps.add(opName);
    try {
      const headers = {
        'accept': 'application/json',
        'content-type': 'application/json;charset=UTF-8',
        'authorization': 'Bearer ' + state.access_token,
        'app-platform': 'WebPlayer'
      };
      if (state.client_token) headers['client-token'] = state.client_token;
      if (state.app_version) headers['spotify-app-version'] = state.app_version;
      origFetch(endpoint, {
        method: 'POST',
        headers: headers,
        body: rawBody
      })
        .then(r => (r.ok ? r.json() : null))
        .then(json => {
          if (json) inspectPathfinderJson(json);
        })
        .catch(() => {});
    } catch (_) {}
  }

  function inspectPathfinderBodyText(endpoint, rawBody) {
    if (typeof rawBody !== 'string' || !rawBody.startsWith('{')) return;
    try {
      const body = JSON.parse(rawBody);
      const op = body && body.operationName;
      const hash =
        body &&
        body.extensions &&
        body.extensions.persistedQuery &&
        body.extensions.persistedQuery.sha256Hash;
      captureOpHash(op, hash);
      if (op) {
        emitState();
        replayPathfinderAsJson(endpoint, op, rawBody);
      }
    } catch (_) {}
  }

  function inspectPathfinderRequest(url, firstArg, init) {
    if (typeof url !== 'string' || !url.includes('api-partner.spotify.com/pathfinder/')) return;
    const base = url.split('?')[0];
    if (base) state.pathfinder_url = base;
    try {
      const u = new URL(url);
      const op = u.searchParams.get('operationName');
      const extRaw = u.searchParams.get('extensions');
      if (op && extRaw) {
        const ext = JSON.parse(extRaw);
        captureOpHash(op, ext && ext.persistedQuery && ext.persistedQuery.sha256Hash);
      }
    } catch (_) {}
    if (init && typeof init.body === 'string') {
      inspectPathfinderBodyText(base, init.body);
    } else if (firstArg && typeof firstArg === 'object' && typeof firstArg.clone === 'function') {
      try {
        firstArg
          .clone()
          .text()
          .then(txt => inspectPathfinderBodyText(base, txt))
          .catch(() => {});
      } catch (_) {}
    }
  }

  function parseLibraryV3(data) {
    const lib = data && data.me && data.me.libraryV3;
    if (!lib || !Array.isArray(lib.items)) return;
    const out = [];
    const seen = new Set();
    for (const entry of lib.items) {
      const wrap = entry && entry.item;
      const node = wrap && wrap.data;
      if (!node || typeof node !== 'object') continue;
      const uri = String(node.uri || (wrap && wrap._uri) || '').trim();
      const tname = String(node.__typename || '');
      if (tname === 'PseudoPlaylist' || uri.endsWith(':collection')) {
        const cnt = Number(node.count || node.countOfTracks || (node.tracks && node.tracks.totalCount) || 0) || 0;
        if (!seen.has('spotify:liked')) {
          seen.add('spotify:liked');
          out.unshift({
            id: 'spotify:liked',
            name: 'Liked Songs',
            subtitle: cnt > 0 ? ('Spotify Liked Songs - ' + cnt + ' tracks') : 'Spotify Liked Songs',
            track_count: cnt,
            image_url: null,
            is_liked_songs: true
          });
        }
        continue;
      }
      if (tname === 'Playlist' || uri.startsWith('spotify:playlist:')) {
        const parts = uri.split(':');
        const pid = parts.length >= 3 ? parts[2] : '';
        if (!pid) continue;
        const urlId = 'https://open.spotify.com/playlist/' + pid;
        if (seen.has(urlId)) continue;
        seen.add(urlId);
        const name = String(node.name || 'Untitled Playlist').trim() || 'Untitled Playlist';
        const owner = String((node.ownerV2 && node.ownerV2.data && node.ownerV2.data.name) || '').trim();
        const cnt = Number(node.count || (node.tracks && node.tracks.totalCount) || (node.content && node.content.totalCount) || 0) || 0;
        let img = null;
        const imgItems = node.images && node.images.items;
        if (Array.isArray(imgItems) && imgItems.length > 0) {
          const sources = imgItems[0] && imgItems[0].sources;
          if (Array.isArray(sources) && sources.length > 0) {
            img = (sources[0] && sources[0].url) || null;
          }
        }
        let subtitle = 'Playlist';
        if (owner && cnt > 0) subtitle = 'Playlist - ' + owner + ' - ' + cnt + ' tracks';
        else if (owner) subtitle = 'Playlist - ' + owner;
        else if (cnt > 0) subtitle = 'Playlist - ' + cnt + ' tracks';
        out.push({
          id: urlId,
          name: name,
          subtitle: subtitle,
          track_count: cnt,
          image_url: img,
          is_liked_songs: false
        });
      }
    }
    if (out.length > 0) {
      state.cached_library = out;
      emitState();
    }
  }

  function inspectPathfinderJson(json) {
    if (!json || !json.data) return;
    const d = json.data;
    if (d.me && d.me.profile) {
      const p = d.me.profile;
      if (p.username) state.username = String(p.username).trim();
      if (p.name) state.display_name = String(p.name).trim();
      else if (p.username && !state.display_name) state.display_name = String(p.username).trim();
      emitState();
    }
    if (d.me && d.me.libraryV3) {
      parseLibraryV3(d);
    }
  }

  async function scanBundlesOnce() {
    if (bundlesScanned) return;
    bundlesScanned = true;
    try {
      const scripts = Array.from(document.querySelectorAll('script[src]'))
        .map(s => s.src)
        .filter(src => src && (src.includes('spotifycdn.com') || src.includes('open.spotify.com')))
        .slice(0, 12);
      const re = /["']([A-Za-z0-9_]+)["']\s*,\s*["']query["']\s*,\s*["']([0-9a-f]{64})["']/g;
      const reObj = /operationName\s*:\s*["']([A-Za-z0-9_]+)["'][\s\S]{0,180}?sha256Hash\s*:\s*["']([0-9a-f]{64})["']/g;
      for (const src of scripts) {
        if (Object.keys(state.query_hashes).length >= WANTED_OPS.size) break;
        try {
          const r = await origFetch(src);
          if (!r.ok) continue;
          const txt = await r.text();
          let m;
          while ((m = re.exec(txt)) !== null) {
            captureOpHash(m[1], m[2]);
          }
          while ((m = reObj.exec(txt)) !== null) {
            captureOpHash(m[1], m[2]);
          }
        } catch (_) {}
      }
      emitState();
    } catch (_) {}
    setTimeout(triggerLibraryIfMissing, 1500);
  }

  async function triggerLibraryIfMissing() {
    if (manualLibTriggered || state.cached_library.length > 0) return;
    if (!state.access_token || !state.query_hashes.libraryV3) return;
    manualLibTriggered = true;
    try {
      const endpoint = state.pathfinder_url || 'https://api-partner.spotify.com/pathfinder/v2/query';
      const headers = {
        'accept': 'application/json',
        'authorization': 'Bearer ' + state.access_token,
        'content-type': 'application/json;charset=UTF-8',
        'app-platform': 'WebPlayer'
      };
      if (state.client_token) headers['client-token'] = state.client_token;
      if (state.app_version) headers['spotify-app-version'] = state.app_version;
      const payload = {
        variables: {
          filters: ['Playlists'],
          order: null,
          textFilter: '',
          features: ['LIKED_SONGS', 'YOUR_EPISODES_V2', 'PRERELEASES', 'EVENTS'],
          limit: 50,
          offset: 0,
          flatten: false,
          expandedFolders: [],
          folderUri: null,
          includeFoldersWhenFlattening: true
        },
        operationName: 'libraryV3',
        extensions: {
          persistedQuery: {
            version: 1,
            sha256Hash: state.query_hashes.libraryV3
          }
        }
      };
      const res = await origFetch(endpoint, {
        method: 'POST',
        headers: headers,
        body: JSON.stringify(payload)
      });
      if (res.ok) {
        const json = await res.json();
        inspectPathfinderJson(json);
      }
    } catch (_) {}
  }

  function scrapeSidebarDomFallback() {
    if (domScraped || state.cached_library.length > 0) return;
    domScraped = true;
    try {
      const out = [];
      const seen = new Set();
      const likedEl = document.querySelector('a[href="/collection/tracks"], a[href*="/collection/tracks"]');
      if (likedEl) {
        seen.add('spotify:liked');
        out.push({
          id: 'spotify:liked',
          name: 'Liked Songs',
          subtitle: 'Spotify Liked Songs',
          track_count: 0,
          image_url: null,
          is_liked_songs: true
        });
      }
      const links = document.querySelectorAll('a[href*="/playlist/"]');
      for (const a of links) {
        const href = a.getAttribute('href') || '';
        const m = href.match(/\/playlist\/([A-Za-z0-9]+)/);
        if (!m) continue;
        const urlId = 'https://open.spotify.com/playlist/' + m[1];
        if (seen.has(urlId)) continue;
        const label = (a.textContent || a.getAttribute('aria-label') || '').trim();
        if (!label) continue;
        seen.add(urlId);
        const imgEl = a.querySelector('img');
        out.push({
          id: urlId,
          name: label.split('\n')[0].trim(),
          subtitle: 'Playlist',
          track_count: 0,
          image_url: imgEl && imgEl.src ? imgEl.src : null,
          is_liked_songs: false
        });
      }
      if (out.length > 0) {
        state.cached_library = out;
        emitState();
      }
    } catch (_) {}
  }

  const origFetch = window.fetch;
  if (typeof origFetch === 'function') {
    window.fetch = async function(...args) {
      const url = typeof args[0] === 'string' ? args[0] : (args[0] && args[0].url) || '';
      const init = args[1];
      try {
        if (init && init.headers) inspectHeadersObj(init.headers);
        if (args[0] && args[0].headers) inspectHeadersObj(args[0].headers);
        inspectPathfinderRequest(url, args[0], init);
      } catch (_) {}
      const res = await origFetch.apply(this, args);
      try {
        if (url.includes('/api/token') || url.includes('get_access_token')) {
          const data = await res.clone().json();
          if (data && data.accessToken && !data.isAnonymous) {
            setToken(data.accessToken, data.accessTokenExpirationTimestampMs || 0);
          }
        } else if (url.includes('api-partner.spotify.com/pathfinder/')) {
          const ct = (res.headers && res.headers.get && res.headers.get('content-type')) || '';
          if (ct.includes('json')) {
            const data = await res.clone().json();
            inspectPathfinderJson(data);
          }
        }
      } catch (_) {}
      return res;
    };
  }

  const origSetHeader = XMLHttpRequest.prototype.setRequestHeader;
  XMLHttpRequest.prototype.setRequestHeader = function(name, value) {
    try {
      inspectHeader(name, value);
    } catch (_) {}
    return origSetHeader.apply(this, arguments);
  };

  function scanSessionScript() {
    try {
      const el = document.getElementById('session');
      if (el && el.textContent) {
        const data = JSON.parse(el.textContent);
        if (data && data.accessToken && !data.isAnonymous) {
          setToken(data.accessToken, data.accessTokenExpirationTimestampMs || 0);
        }
      }
    } catch (_) {}
    try {
      const initEl = document.getElementById('initialState');
      if (initEl && initEl.textContent) {
        const decoded = atob(initEl.textContent.trim());
        const data = JSON.parse(decoded);
        const sess = data && data.session;
        if (sess && sess.accessToken && !sess.isAnonymous) {
          setToken(sess.accessToken, sess.accessTokenExpirationTimestampMs || 0);
        }
      }
    } catch (_) {}
    setTimeout(scrapeSidebarDomFallback, 2800);
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', scanSessionScript);
  } else {
    scanSessionScript();
  }
})();
"#;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Google,
    Spotify,
}

struct Args {
    provider: Provider,
    output: PathBuf,
    data_dir: Option<PathBuf>,
    sp_dc: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut provider = Provider::Google;
    let mut output: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut sp_dc: Option<String> = None;
    let mut iter = env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--provider" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "Missing value after --provider".to_string())?;
                provider = match val.trim().to_ascii_lowercase().as_str() {
                    "spotify" => Provider::Spotify,
                    _ => Provider::Google,
                };
            }
            "--output" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "Missing path after --output".to_string())?;
                output = Some(PathBuf::from(val));
            }
            "--data-dir" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "Missing path after --data-dir".to_string())?;
                data_dir = Some(PathBuf::from(val));
            }
            "--sp-dc" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "Missing value after --sp-dc".to_string())?;
                if !val.trim().is_empty() {
                    sp_dc = Some(val.trim().to_string());
                }
            }
            _ => {}
        }
    }
    let output = output.ok_or_else(|| {
        "Usage: lyra-login [--provider google|spotify] --output <file> [--data-dir <dir>] [--sp-dc <val>]"
            .to_string()
    })?;
    Ok(Args {
        provider,
        output,
        data_dir,
        sp_dc,
    })
}

fn is_youtube_music_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://music.youtube.com") || lower.starts_with("http://music.youtube.com")
}

fn is_spotify_web_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://open.spotify.com")
}

fn is_youtube_domain(raw_domain: &str) -> bool {
    let d = raw_domain.trim().trim_start_matches('.').to_ascii_lowercase();
    d == "youtube.com" || d.ends_with(".youtube.com")
}

fn is_spotify_domain(raw_domain: &str) -> bool {
    let d = raw_domain.trim().trim_start_matches('.').to_ascii_lowercase();
    d == "spotify.com" || d.ends_with(".spotify.com")
}

struct CookieEntry {
    path: String,
    secure: bool,
    http_only: bool,
    expiry: u64,
    value: String,
}

fn collect_youtube_cookies(webview: &WebView) -> Option<String> {
    let mut raw_cookies = Vec::new();
    if let Ok(list) = webview.cookies() {
        raw_cookies.extend(list);
    }
    if let Ok(list) = webview.cookies_for_url("https://music.youtube.com/") {
        raw_cookies.extend(list);
    }
    if let Ok(list) = webview.cookies_for_url("https://www.youtube.com/") {
        raw_cookies.extend(list);
    }

    let default_expiry = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() + 60 * 60 * 24 * 180)
        .unwrap_or(2_000_000_000);

    let mut dedup: BTreeMap<(String, String), CookieEntry> = BTreeMap::new();
    let mut has_api_sid = false;
    let mut has_session_sid = false;

    for c in raw_cookies {
        let name = c.name().trim();
        let value = c.value().trim();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        let domain = c
            .domain()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or(".youtube.com");
        if !is_youtube_domain(domain) {
            continue;
        }

        if matches!(name, "SAPISID" | "__Secure-1PAPISID" | "__Secure-3PAPISID") {
            has_api_sid = true;
        }
        if matches!(name, "SID" | "__Secure-1PSID" | "__Secure-3PSID" | "LOGIN_INFO") {
            has_session_sid = true;
        }

        let normalized_domain =
            if domain.starts_with('.') || domain.eq_ignore_ascii_case("music.youtube.com") {
                domain.to_string()
            } else {
                format!(".{domain}")
            };
        let path = c
            .path()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or("/")
            .to_string();
        let secure = c.secure().unwrap_or(true);
        let http_only = c.http_only().unwrap_or(false);
        let expiry = c
            .expires_datetime()
            .map(|dt| dt.unix_timestamp().max(0) as u64)
            .unwrap_or(default_expiry);

        dedup.insert(
            (normalized_domain, name.to_string()),
            CookieEntry {
                path,
                secure,
                http_only,
                expiry,
                value: value.to_string(),
            },
        );
    }

    if !has_api_sid || !has_session_sid {
        return None;
    }

    let mut out = String::from("# Netscape HTTP Cookie File\n");
    for ((domain, name), entry) in dedup {
        let prefix = if entry.http_only { "#HttpOnly_" } else { "" };
        let include_sub = if domain.starts_with('.') { "TRUE" } else { "FALSE" };
        let sec_flag = if entry.secure { "TRUE" } else { "FALSE" };
        out.push_str(&format!(
            "{prefix}{domain}\t{include_sub}\t{}\t{sec_flag}\t{}\t{name}\t{}\n",
            entry.path, entry.expiry, entry.value
        ));
    }
    Some(out)
}

fn collect_spotify_sp_dc(webview: &WebView) -> Option<String> {
    let mut raw_cookies = Vec::new();
    if let Ok(list) = webview.cookies() {
        raw_cookies.extend(list);
    }
    if let Ok(list) = webview.cookies_for_url("https://open.spotify.com/") {
        raw_cookies.extend(list);
    }
    for c in raw_cookies {
        let domain = c.domain().unwrap_or(".spotify.com");
        if is_spotify_domain(domain) && c.name().trim() == "sp_dc" {
            let val = c.value().trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn json_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[derive(Clone, Default)]
struct CapturedSpotifyState {
    raw_json: String,
    has_token: bool,
    has_library: bool,
    has_hashes: bool,
}

fn parse_ipc_spotify_state(raw: &str) -> Option<CapturedSpotifyState> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    let token_key = "\"access_token\":\"";
    let start = trimmed.find(token_key)? + token_key.len();
    let rest = &trimmed[start..];
    let end = rest.find('"')?;
    let has_token = end >= 40;
    let has_library = trimmed.contains("\"cached_library\":[{");
    let has_hashes = trimmed.contains("\"fetchPlaylist\":") || trimmed.contains("\"libraryV3\":");
    Some(CapturedSpotifyState {
        raw_json: trimmed.to_string(),
        has_token,
        has_library,
        has_hashes,
    })
}

fn inject_sp_dc_into_json(raw_json: &str, sp_dc: &str) -> String {
    let escaped = json_escape(sp_dc);
    if let Some(rest) = raw_json.trim().strip_prefix('{') {
        format!("{{\"sp_dc\":\"{escaped}\",{rest}")
    } else {
        format!(
            "{{\"sp_dc\":\"{escaped}\",\"access_token\":\"\",\"expires_unix_ms\":0,\"display_name\":\"\"}}"
        )
    }
}

fn write_private_file(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating parent dir: {e}"))?;
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("Failed opening output file: {e}"))?;
        f.write_all(content.as_bytes())
            .map_err(|e| format!("Failed writing auth file: {e}"))?;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        fs::write(path, content).map_err(|e| format!("Failed writing auth file: {e}"))?;
    }
    Ok(())
}

fn cleanup_dir(dir: &Option<PathBuf>) {
    if let Some(path) = dir {
        let _ = fs::remove_dir_all(path);
    }
}

fn run() -> Result<i32, String> {
    let args = parse_args()?;
    if let Some(dir) = &args.data_dir {
        fs::create_dir_all(dir).map_err(|e| format!("Failed creating webview data dir: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }

    let (title, start_url, height) = match args.provider {
        Provider::Google => ("Sign in with Google - Lyra", GOOGLE_LOGIN_URL, 660.0),
        Provider::Spotify => {
            if args.sp_dc.is_some() {
                // Start on about:blank so sp_dc is injected cleanly once WebKitGTK is mapped
                // before loading open.spotify.com a single time (avoids double-load black screen).
                ("Connecting Spotify - Lyra", "about:blank", 540.0)
            } else {
                ("Sign in to Spotify - Lyra", SPOTIFY_LOGIN_URL, 680.0)
            }
        }
    };

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title(title)
        .with_inner_size(LogicalSize::new(480.0, height))
        .build(&event_loop)
        .map_err(|e| format!("Failed creating sign-in window: {e}"))?;

    let mut web_context = WebContext::new(args.data_dir.clone());
    let reached_target = Arc::new(AtomicBool::new(false));
    let nav_flag = Arc::clone(&reached_target);
    let load_flag = Arc::clone(&reached_target);
    let provider = args.provider;
    let captured_state: Arc<Mutex<Option<CapturedSpotifyState>>> = Arc::new(Mutex::new(None));

    let mut builder = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(start_url)
        .with_user_agent(DESKTOP_USER_AGENT)
        .with_navigation_handler(move |url| {
            let hit = match provider {
                Provider::Google => is_youtube_music_url(&url),
                Provider::Spotify => is_spotify_web_url(&url),
            };
            if hit {
                nav_flag.store(true, Ordering::Relaxed);
            }
            true
        })
        .with_on_page_load_handler(move |event, url| {
            let hit = match provider {
                Provider::Google => is_youtube_music_url(&url),
                Provider::Spotify => is_spotify_web_url(&url),
            };
            if matches!(event, PageLoadEvent::Finished) && hit {
                load_flag.store(true, Ordering::Relaxed);
            }
        });

    if provider == Provider::Spotify {
        let state_slot = Arc::clone(&captured_state);
        builder = builder
            .with_initialization_script(SPOTIFY_TOKEN_HOOK_JS)
            .with_ipc_handler(move |req| {
                if let Some(parsed) = parse_ipc_spotify_state(req.body())
                    && let Ok(mut guard) = state_slot.lock()
                {
                    *guard = Some(parsed);
                }
            });
    }

    #[cfg(target_os = "linux")]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window
            .default_vbox()
            .ok_or_else(|| "GTK window missing default_vbox".to_string())?;
        builder
            .build_gtk(vbox)
            .map_err(|e| format!("Failed creating Linux WebKitGTK view: {e}"))?
    };

    #[cfg(not(target_os = "linux"))]
    let webview = builder
        .build(&window)
        .map_err(|e| format!("Failed creating OS WebView: {e}"))?;

    let output_path = args.output;
    let cleanup_path = args.data_dir;
    let pending_sp_dc = args.sp_dc;
    let mut sp_dc_injected = false;
    let mut last_poll = Instant::now();
    let mut sp_dc_ticks: u32 = 0;

    event_loop.run(move |event, _, control_flow| {
        let _ = (&window, &web_context);
        let next_tick = Instant::now() + Duration::from_millis(600);
        *control_flow = ControlFlow::WaitUntil(next_tick);

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                cleanup_dir(&cleanup_path);
                std::process::exit(2);
            }
            Event::NewEvents(StartCause::ResumeTimeReached { .. })
            | Event::MainEventsCleared => {
                if !sp_dc_injected
                    && provider == Provider::Spotify
                    && let Some(ref sp_dc_val) = pending_sp_dc
                {
                    sp_dc_injected = true;
                    let cookie = wry::cookie::Cookie::build(("sp_dc", sp_dc_val.clone()))
                        .domain(".spotify.com")
                        .path("/")
                        .secure(true)
                        .http_only(true)
                        .build();
                    let _ = webview.set_cookie(&cookie);
                    let _ = webview.load_url("https://open.spotify.com/");
                    return;
                }

                if last_poll.elapsed() < Duration::from_millis(550) {
                    return;
                }
                last_poll = Instant::now();

                let current_hit = webview.url().ok().is_some_and(|u| match provider {
                    Provider::Google => is_youtube_music_url(&u),
                    Provider::Spotify => is_spotify_web_url(&u),
                });
                if current_hit {
                    reached_target.store(true, Ordering::Relaxed);
                }

                if !reached_target.load(Ordering::Relaxed) {
                    return;
                }

                match provider {
                    Provider::Google => {
                        if let Some(netscape) = collect_youtube_cookies(&webview) {
                            if let Err(err) = write_private_file(&output_path, &netscape) {
                                eprintln!("[lyra-login] {err}");
                                cleanup_dir(&cleanup_path);
                                std::process::exit(1);
                            }
                            cleanup_dir(&cleanup_path);
                            std::process::exit(0);
                        }
                    }
                    Provider::Spotify => {
                        if let Some(sp_dc) = collect_spotify_sp_dc(&webview) {
                            sp_dc_ticks += 1;
                            let snap = captured_state
                                .lock()
                                .ok()
                                .and_then(|g| g.clone());

                            let has_token = snap.as_ref().is_some_and(|s| s.has_token);
                            let has_library = snap.as_ref().is_some_and(|s| s.has_library);
                            let has_hashes = snap.as_ref().is_some_and(|s| s.has_hashes);

                            // Exit immediately once we have token + live library + query hashes,
                            // or after a short grace window (~6s) once token is captured.
                            let ready_complete = has_token && has_library && has_hashes;
                            let ready_partial = has_token && has_library && sp_dc_ticks >= 6;
                            let ready_token_only = has_token && sp_dc_ticks >= 12;
                            let timed_out_no_token = !has_token && sp_dc_ticks >= 18;

                            if timed_out_no_token {
                                eprintln!("[lyra-login] Timed out waiting for Spotify Web Player session.");
                                cleanup_dir(&cleanup_path);
                                std::process::exit(1);
                            }

                            if ready_complete || ready_partial || ready_token_only {
                                let json = match snap {
                                    Some(s) => inject_sp_dc_into_json(&s.raw_json, &sp_dc),
                                    None => inject_sp_dc_into_json("", &sp_dc),
                                };
                                if let Err(err) = write_private_file(&output_path, &json) {
                                    eprintln!("[lyra-login] {err}");
                                    cleanup_dir(&cleanup_path);
                                    std::process::exit(1);
                                }
                                cleanup_dir(&cleanup_path);
                                std::process::exit(0);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    });
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("[lyra-login] {err}");
            std::process::exit(1);
        }
    }
}
