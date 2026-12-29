use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, ORIGIN, REFERER, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::auth;
use crate::transfer::sources::{SourcePlaylist, SourceTrack};

const BROWSER_UA: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:134.0) Gecko/20100101 Firefox/134.0";
const DEFAULT_PATHFINDER_V2_URL: &str = "https://api-partner.spotify.com/pathfinder/v2/query";
const DEFAULT_APP_VERSION: &str = "1.2.58.492.g04d34b61";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpotifySession {
    #[serde(default)]
    pub sp_dc: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub expires_unix_ms: u64,
    #[serde(default)]
    pub client_token: String,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub pathfinder_url: String,
    #[serde(default)]
    pub query_hashes: BTreeMap<String, String>,
    #[serde(default)]
    pub cached_library: Vec<SpotifyPlaylistSummary>,
}

impl SpotifySession {
    pub fn is_connected(&self) -> bool {
        !self.sp_dc.trim().is_empty() || !self.access_token.trim().is_empty()
    }

    pub fn has_valid_token(&self) -> bool {
        if self.access_token.trim().is_empty() {
            return false;
        }
        if self.expires_unix_ms == 0 {
            return true;
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        now_ms + 30_000 < self.expires_unix_ms
    }

    pub fn effective_display_name(&self) -> String {
        if !self.display_name.trim().is_empty() {
            self.display_name.trim().to_string()
        } else if !self.username.trim().is_empty() {
            self.username.trim().to_string()
        } else {
            "Spotify Account".to_string()
        }
    }

    fn effective_pathfinder_url(&self) -> &str {
        let trimmed = self.pathfinder_url.trim();
        if trimmed.starts_with("https://api-partner.spotify.com/pathfinder/") {
            trimmed
        } else {
            DEFAULT_PATHFINDER_V2_URL
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpotifyPlaylistSummary {
    pub id: String,
    pub name: String,
    pub subtitle: String,
    pub track_count: u32,
    pub image_url: Option<String>,
    pub is_liked_songs: bool,
}

pub fn spotify_auth_path() -> Option<PathBuf> {
    auth::config_dir().map(|d| d.join("spotify_auth.json"))
}

pub fn load_spotify_session() -> Option<SpotifySession> {
    let path = spotify_auth_path()?;
    let raw = fs::read_to_string(path).ok()?;
    let sess: SpotifySession = serde_json::from_str(&raw).ok()?;
    if !sess.is_connected() {
        return None;
    }
    Some(sess)
}

pub fn save_spotify_session(session: &SpotifySession) -> Result<(), String> {
    let path = spotify_auth_path()
        .ok_or_else(|| "Could not resolve Lyra config directory for Spotify.".to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Could not create config dir: {e}"))?;
    }
    let raw = serde_json::to_string_pretty(session)
        .map_err(|e| format!("Failed serializing Spotify session: {e}"))?;
    fs::write(&path, raw).map_err(|e| format!("Failed saving Spotify session: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn clear_spotify_session() {
    if let Some(path) = spotify_auth_path()
        && path.exists()
    {
        let _ = fs::remove_file(path);
    }
    if let Some(dir) = auth::config_dir().map(|d| d.join("spotify_webview_tmp"))
        && dir.exists()
    {
        let _ = fs::remove_dir_all(dir);
    }
}

/// Opens the isolated `lyra-login --provider spotify` popup window so the user can sign in
/// to Spotify and capture their Web Player session, display name, and playlist library directly
/// without hitting Spotify's rate-limited `/v1/` REST endpoints.
pub async fn login_with_spotify_webview(http: &reqwest::Client) -> Result<SpotifySession, String> {
    run_spotify_login_helper(http, None).await
}

/// Connects or refreshes Spotify using a saved/pasted `sp_dc` cookie from `open.spotify.com`,
/// capturing a fresh Web Player Bearer token, `client-token`, persisted query hashes, and
/// live library snapshot via the short-lived `lyra-login` helper.
pub async fn connect_spotify_with_sp_dc(
    http: &reqwest::Client,
    raw_sp_dc: &str,
) -> Result<SpotifySession, String> {
    let cleaned = raw_sp_dc
        .trim()
        .strip_prefix("sp_dc=")
        .unwrap_or(raw_sp_dc.trim())
        .trim_matches(|c| c == ';' || c == '"' || c == '\'')
        .trim();
    if cleaned.len() < 16 {
        return Err("Paste a valid sp_dc cookie value from open.spotify.com.".to_string());
    }
    run_spotify_login_helper(http, Some(cleaned)).await
}

async fn run_spotify_login_helper(
    http: &reqwest::Client,
    sp_dc: Option<&str>,
) -> Result<SpotifySession, String> {
    let helper = auth::resolve_lyra_login_binary().await?;
    let output_path = spotify_auth_path()
        .ok_or_else(|| "Could not resolve Lyra config directory for Spotify.".to_string())?;
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Could not create config dir: {e}"))?;
    }

    let tmp_dir = auth::config_dir()
        .ok_or_else(|| "Could not resolve Lyra config directory for Spotify.".to_string())?
        .join("spotify_webview_tmp");
    if tmp_dir.exists() {
        let _ = fs::remove_dir_all(&tmp_dir);
    }
    fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("Could not create temp WebView directory: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_dir, fs::Permissions::from_mode(0o700));
    }

    let mut cmd = Command::new(&helper);
    cmd.args([
        "--provider",
        "spotify",
        "--output",
        &output_path.to_string_lossy(),
        "--data-dir",
        &tmp_dir.to_string_lossy(),
    ])
    .kill_on_drop(true);
    if let Some(cookie_val) = sp_dc {
        cmd.args(["--sp-dc", cookie_val]);
    }

    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        cmd.env("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    let output = cmd.output().await.map_err(|err| {
        let _ = fs::remove_dir_all(&tmp_dir);
        format!("Could not open Spotify sign-in window: {err}")
    })?;

    if tmp_dir.exists() {
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    match output.status.code() {
        Some(0) => {
            let mut session = load_spotify_session().ok_or_else(|| {
                "Spotify sign-in finished without a session token.".to_string()
            })?;
            if !session.has_valid_token() {
                return Err(
                    "Spotify sign-in did not capture a valid session token. Try Sign in to Spotify again."
                        .to_string(),
                );
            }
            // Only query profileAttributes over Pathfinder if open.spotify.com did not already
            // populate display_name during page load (never hit rate-limited /v1/me here).
            if session.display_name.trim().is_empty()
                && let Ok(name) = fetch_pathfinder_profile_name(http, &session).await
            {
                session.display_name = name;
            }
            if session.cached_library.is_empty()
                && let Ok(list) = fetch_spotify_library_live(http, &session).await
            {
                session.cached_library = list;
            }
            if session.display_name.trim().is_empty() {
                session.display_name = session.effective_display_name();
            }
            let _ = save_spotify_session(&session);
            Ok(session)
        }
        Some(2) => Err("Spotify sign-in was canceled.".to_string()),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let detail = stderr
                .lines()
                .next()
                .unwrap_or("sign-in window exited unexpectedly");
            Err(format!("Spotify sign-in failed: {detail}"))
        }
    }
}

fn default_pathfinder_hash(operation_name: &str) -> Option<&'static str> {
    match operation_name {
        "libraryV3" => Some("2de10199b2441d6e4ae875f27d2db361ab20c399fb10b0395117b220f010b920"),
        "profileAttributes" => Some("53bcb064f6cd18c23f752bc324a791194d20df612d8e1239c735144ab0399ced"),
        "fetchPlaylist" => Some("b39f62e9b566aa849b1780927de1450f47e02c54cbf1e66e513f92cbd84f55a2"),
        "fetchLibraryTracks" => Some("087278b20b743578a6262c2b0b4bcd20d879c503cc359a2285baf083ef944240"),
        _ => None,
    }
}

async fn pathfinder_post(
    http: &reqwest::Client,
    session: &SpotifySession,
    operation_name: &str,
    variables: Value,
) -> Result<Value, String> {
    let hash = session
        .query_hashes
        .get(operation_name)
        .map(String::as_str)
        .filter(|h| h.len() == 64)
        .or_else(|| default_pathfinder_hash(operation_name))
        .ok_or_else(|| format!("Missing Spotify Web Player query hash for {operation_name}."))?;

    let app_ver = if session.app_version.trim().is_empty() {
        DEFAULT_APP_VERSION
    } else {
        session.app_version.trim()
    };

    let body = json!({
        "variables": variables,
        "operationName": operation_name,
        "extensions": {
            "persistedQuery": {
                "version": 1,
                "sha256Hash": hash
            }
        }
    });

    let mut req = http
        .post(session.effective_pathfinder_url())
        .header(USER_AGENT, BROWSER_UA)
        .header(ACCEPT, "application/json")
        .header(AUTHORIZATION, format!("Bearer {}", session.access_token))
        .header(CONTENT_TYPE, "application/json;charset=UTF-8")
        .header(ORIGIN, "https://open.spotify.com")
        .header(REFERER, "https://open.spotify.com/")
        .header("app-platform", "WebPlayer")
        .header("spotify-app-version", app_ver)
        .json(&body)
        .timeout(Duration::from_secs(14));

    if !session.client_token.trim().is_empty() {
        req = req.header("client-token", session.client_token.trim());
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("Could not reach Spotify Web Player API: {e}"))?;

    if resp.status().as_u16() == 401 {
        return Err("Spotify session expired. Click Refresh or Sign in to Spotify.".to_string());
    }
    if resp.status().as_u16() == 429 {
        return Err("Spotify is temporarily throttling requests. Wait a moment and click Refresh.".to_string());
    }
    if !resp.status().is_success() {
        return Err(format!("Spotify Web Player returned HTTP {}.", resp.status()));
    }

    resp.json::<Value>()
        .await
        .map_err(|e| format!("Invalid Spotify Web Player JSON: {e}"))
}

async fn fetch_pathfinder_profile_name(
    http: &reqwest::Client,
    session: &SpotifySession,
) -> Result<String, String> {
    let root = pathfinder_post(http, session, "profileAttributes", json!({})).await?;
    let name = root
        .pointer("/data/me/profile/name")
        .or_else(|| root.pointer("/data/me/profile/username"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "No profile name in response.".to_string())?;
    Ok(name.to_string())
}

/// Parses Spotify Web Player `libraryV3` GraphQL responses into Lyra playlist cards.
pub fn parse_pathfinder_library_v3(root: &Value) -> Vec<SpotifyPlaylistSummary> {
    let Some(items) = root
        .pointer("/data/me/libraryV3/items")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for entry in items {
        let wrap = entry.get("item");
        let Some(node) = wrap.and_then(|w| w.get("data")).filter(|v| v.is_object()) else {
            continue;
        };
        let uri = node
            .get("uri")
            .or_else(|| wrap.and_then(|w| w.get("_uri")))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let typename = node
            .get("__typename")
            .and_then(Value::as_str)
            .unwrap_or("");

        if typename == "PseudoPlaylist" || uri.ends_with(":collection") {
            let count = node
                .get("count")
                .or_else(|| node.get("countOfTracks"))
                .or_else(|| node.pointer("/tracks/totalCount"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            if seen.insert("spotify:liked".to_string()) {
                let subtitle = if count > 0 {
                    format!("Spotify Liked Songs - {count} tracks")
                } else {
                    "Spotify Liked Songs".to_string()
                };
                out.insert(
                    0,
                    SpotifyPlaylistSummary {
                        id: "spotify:liked".to_string(),
                        name: "Liked Songs".to_string(),
                        subtitle,
                        track_count: count,
                        image_url: None,
                        is_liked_songs: true,
                    },
                );
            }
            continue;
        }

        if typename == "Playlist" || uri.starts_with("spotify:playlist:") {
            let Some(pid) = uri.split(':').nth(2).map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let url_id = format!("https://open.spotify.com/playlist/{pid}");
            if !seen.insert(url_id.clone()) {
                continue;
            }
            let name = node
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Untitled Playlist")
                .to_string();
            let owner = node
                .pointer("/ownerV2/data/name")
                .or_else(|| node.pointer("/owner/name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let count = node
                .get("count")
                .or_else(|| node.pointer("/tracks/totalCount"))
                .or_else(|| node.pointer("/content/totalCount"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let image_url = node
                .pointer("/images/items/0/sources")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|s| s.get("url"))
                .and_then(Value::as_str)
                .map(ToString::to_string);

            let subtitle = match (!owner.is_empty(), count > 0) {
                (true, true) => format!("Playlist - {owner} - {count} tracks"),
                (true, false) => format!("Playlist - {owner}"),
                (false, true) => format!("Playlist - {count} tracks"),
                (false, false) => "Playlist".to_string(),
            };

            out.push(SpotifyPlaylistSummary {
                id: url_id,
                name,
                subtitle,
                track_count: count,
                image_url,
                is_liked_songs: false,
            });
        }
    }

    out
}

fn parse_pathfinder_track_node(node: &Value) -> Option<SourceTrack> {
    let typename = node
        .get("__typename")
        .and_then(Value::as_str)
        .unwrap_or("Track");
    if typename == "LocalTrack" || typename == "Episode" || typename == "NotFound" {
        return None;
    }
    let title = node
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let artists: Vec<String> = node
        .pointer("/artists/items")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    a.pointer("/profile/name")
                        .or_else(|| a.get("name"))
                        .and_then(Value::as_str)
                })
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let album = node
        .pointer("/albumOfTrack/name")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let duration_secs = node
        .pointer("/trackDuration/totalMilliseconds")
        .or_else(|| node.pointer("/duration/totalMilliseconds"))
        .and_then(Value::as_u64)
        .map(|ms| (ms / 1000) as u32)
        .filter(|&s| s > 0);
    let cover_url = node
        .pointer("/albumOfTrack/coverArt/sources")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|s| s.get("url"))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    Some(SourceTrack {
        title,
        artists,
        album,
        duration_secs,
        cover_url,
    })
}

/// Parses Spotify Web Player `fetchPlaylist` / `fetchPlaylistContents` GraphQL responses.
pub fn parse_pathfinder_playlist(root: &Value) -> Option<(String, Vec<SourceTrack>, u64)> {
    let pl = root.pointer("/data/playlistV2")?;
    let name = pl
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Spotify Playlist")
        .to_string();
    let content = pl.get("content")?;
    let total_count = content
        .get("totalCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let items = content.get("items").and_then(Value::as_array)?;
    let mut tracks = Vec::new();
    for entry in items {
        let Some(node) = entry
            .pointer("/itemV2/data")
            .or_else(|| entry.pointer("/item/data"))
        else {
            continue;
        };
        if let Some(track) = parse_pathfinder_track_node(node) {
            tracks.push(track);
        }
    }
    Some((name, tracks, total_count))
}

/// Parses Spotify Web Player `fetchLibraryTracks` GraphQL responses (`Liked Songs`).
pub fn parse_pathfinder_library_tracks(root: &Value) -> Option<(Vec<SourceTrack>, u64)> {
    let container = root.pointer("/data/me/library/tracks")?;
    let total_count = container
        .get("totalCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let items = container.get("items").and_then(Value::as_array)?;
    let mut tracks = Vec::new();
    for entry in items {
        let Some(node) = entry.pointer("/track/data") else {
            continue;
        };
        if let Some(track) = parse_pathfinder_track_node(node) {
            tracks.push(track);
        }
    }
    Some((tracks, total_count))
}

/// Returns the user's Spotify Liked Songs and playlists using the live Web Player snapshot
/// or Pathfinder `libraryV3` (avoiding Spotify's rate-limited `/v1/` REST API).
pub async fn fetch_spotify_library(
    http: &reqwest::Client,
    session: &SpotifySession,
) -> Result<Vec<SpotifyPlaylistSummary>, String> {
    if !session.cached_library.is_empty() {
        return Ok(session.cached_library.clone());
    }
    fetch_spotify_library_live(http, session).await
}

/// Refreshes the signed-in user's Spotify playlist checklist purely in the background
/// via Rust HTTP (Pathfinder JSON + spclient fallback). Never opens a popup WebView window.
pub async fn refresh_spotify_library(
    http: &reqwest::Client,
) -> Result<(SpotifySession, Vec<SpotifyPlaylistSummary>), String> {
    let mut session = load_spotify_session().ok_or_else(|| {
        "Not connected to Spotify. Click Sign in to Spotify first.".to_string()
    })?;

    if !session.has_valid_token() {
        return Err(
            "Spotify session expired. Click Disconnect, then Sign in to Spotify to reconnect."
                .to_string(),
        );
    }

    if session.display_name.trim().is_empty()
        && let Ok(name) = fetch_pathfinder_profile_name(http, &session).await
    {
        session.display_name = name;
    }

    let list = fetch_spotify_library_live(http, &session).await?;
    session.cached_library = list.clone();
    let _ = save_spotify_session(&session);
    Ok((session, list))
}

async fn fetch_spclient_library_fallback(
    http: &reqwest::Client,
    session: &SpotifySession,
) -> Result<Vec<SpotifyPlaylistSummary>, String> {
    let mut username = session.username.trim().to_string();
    if username.is_empty() {
        // Ask profileAttributes over Pathfinder for the canonical Spotify username first.
        if let Ok(root) = pathfinder_post(http, session, "profileAttributes", json!({})).await
            && let Some(u) = root
                .pointer("/data/me/profile/username")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            username = u.to_string();
        }
    }
    if username.is_empty() {
        return Err("Spotify username unavailable for spclient fallback.".to_string());
    }

    let url = format!(
        "https://spclient.wg.spotify.com/user-profile-view/v3/profile/{username}?playlist_limit=50&artist_limit=1&episode_limit=1"
    );
    let mut req = http
        .get(&url)
        .header(USER_AGENT, BROWSER_UA)
        .header(ACCEPT, "application/json")
        .header(AUTHORIZATION, format!("Bearer {}", session.access_token))
        .header(ORIGIN, "https://open.spotify.com")
        .header(REFERER, "https://open.spotify.com/")
        .header("app-platform", "WebPlayer")
        .timeout(Duration::from_secs(12));
    if !session.client_token.trim().is_empty() {
        req = req.header("client-token", session.client_token.trim());
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("spclient request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("spclient returned HTTP {}", resp.status()));
    }
    let root: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid spclient JSON: {e}"))?;

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(items) = root.get("public_playlists").and_then(Value::as_array) {
        for item in items {
            let uri = item.get("uri").and_then(Value::as_str).unwrap_or("");
            let Some(pid) = uri.split(':').nth(2).map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let url_id = format!("https://open.spotify.com/playlist/{pid}");
            if !seen.insert(url_id.clone()) {
                continue;
            }
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Untitled Playlist")
                .to_string();
            let owner = item
                .get("owner_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let image_url = item
                .get("image_url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| s.starts_with("http"))
                .map(ToString::to_string);
            let subtitle = if owner.is_empty() {
                "Playlist".to_string()
            } else {
                format!("Playlist - {owner}")
            };
            out.push(SpotifyPlaylistSummary {
                id: url_id,
                name,
                subtitle,
                track_count: 0,
                image_url,
                is_liked_songs: false,
            });
        }
    }

    if out.is_empty() {
        Err("No playlists returned from Spotify profile view.".to_string())
    } else {
        Ok(out)
    }
}

async fn fetch_spotify_library_live(
    http: &reqwest::Client,
    session: &SpotifySession,
) -> Result<Vec<SpotifyPlaylistSummary>, String> {
    if !session.has_valid_token() {
        return Err(
            "Spotify session expired. Click Disconnect, then Sign in to Spotify to reconnect."
                .to_string(),
        );
    }

    let vars = json!({
        "filters": ["Playlists"],
        "order": null,
        "textFilter": "",
        "features": ["LIKED_SONGS", "YOUR_EPISODES_V2", "PRERELEASES", "EVENTS"],
        "limit": 50,
        "offset": 0,
        "flatten": false,
        "expandedFolders": [],
        "folderUri": null,
        "includeFoldersWhenFlattening": true
    });
    if let Ok(root) = pathfinder_post(http, session, "libraryV3", vars).await {
        let parsed = parse_pathfinder_library_v3(&root);
        if !parsed.is_empty() {
            return Ok(parsed);
        }
    }

    if let Ok(fallback) = fetch_spclient_library_fallback(http, session).await
        && !fallback.is_empty()
    {
        return Ok(fallback);
    }

    Err(
        "Could not load Spotify playlists right now. Click Disconnect and Sign in to Spotify again, or paste any Spotify playlist link directly."
            .to_string(),
    )
}

/// Fetches up to 500 tracks from Spotify Liked Songs (`spotify:liked`) or any playlist ID
/// (including private and 100+ track playlists) using Spotify Web Player Pathfinder GraphQL.
/// Never spawns a GUI login popup during Start Transfer; falls back cleanly to embed/caller.
pub async fn fetch_spotify_authenticated_tracks(
    http: &reqwest::Client,
    session: &SpotifySession,
    id_or_liked: &str,
) -> Result<SourcePlaylist, String> {
    let is_liked = id_or_liked == "spotify:liked";

    if !session.has_valid_token() {
        return Err("Spotify session expired. Click Refresh in Spotify Account.".to_string());
    }

    if is_liked {
        let mut tracks = Vec::new();
        let mut offset: u64 = 0;
        let page_size: u64 = 100;
        for _ in 0..5 {
            let vars = json!({
                "offset": offset,
                "limit": page_size
            });
            let root = pathfinder_post(http, session, "fetchLibraryTracks", vars).await?;
            let Some((batch, total)) = parse_pathfinder_library_tracks(&root) else {
                break;
            };
            let batch_len = batch.len() as u64;
            tracks.extend(batch);
            offset += page_size;
            if batch_len == 0 || tracks.len() >= 500 || (total > 0 && offset >= total) {
                break;
            }
        }
        if tracks.is_empty() {
            return Err("No Liked Songs found on your Spotify account.".to_string());
        }
        return Ok(SourcePlaylist {
            source_name: "Spotify",
            title: "Spotify Liked Songs".to_string(),
            tracks,
        });
    }

    let uri = format!("spotify:playlist:{id_or_liked}");
    let mut title = "Spotify Playlist".to_string();
    let mut tracks = Vec::new();
    let mut offset: u64 = 0;
    let page_size: u64 = 100;

    for page_idx in 0..5 {
        let op = if page_idx > 0 && session.query_hashes.contains_key("fetchPlaylistContents") {
            "fetchPlaylistContents"
        } else {
            "fetchPlaylist"
        };
        let vars = json!({
            "uri": uri,
            "offset": offset,
            "limit": page_size,
            "enableWatchFeedEntrypoint": false
        });
        let root = pathfinder_post(http, session, op, vars).await?;
        let Some((pl_name, batch, total)) = parse_pathfinder_playlist(&root) else {
            break;
        };
        if page_idx == 0 && !pl_name.is_empty() {
            title = pl_name;
        }
        let batch_len = batch.len() as u64;
        tracks.extend(batch);
        offset += page_size;
        if batch_len == 0 || tracks.len() >= 500 || (total > 0 && offset >= total) {
            break;
        }
    }

    if tracks.is_empty() {
        return Err("No playable songs found in that Spotify playlist.".to_string());
    }

    Ok(SourcePlaylist {
        source_name: "Spotify",
        title,
        tracks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pathfinder_library_v3_liked_and_playlists() {
        let fixture = json!({
            "data": {
                "me": {
                    "libraryV3": {
                        "items": [
                            {
                                "item": {
                                    "__typename": "PseudoPlaylistResponseWrapper",
                                    "_uri": "spotify:user:alice:collection",
                                    "data": {
                                        "__typename": "PseudoPlaylist",
                                        "uri": "spotify:user:alice:collection",
                                        "name": "Liked Songs",
                                        "count": 87
                                    }
                                }
                            },
                            {
                                "item": {
                                    "__typename": "PlaylistResponseWrapper",
                                    "_uri": "spotify:playlist:37i9dQZF1DXcBWIGoYBM5M",
                                    "data": {
                                        "__typename": "Playlist",
                                        "uri": "spotify:playlist:37i9dQZF1DXcBWIGoYBM5M",
                                        "name": "Late Night J-Pop",
                                        "ownerV2": { "data": { "name": "reyhand" } },
                                        "count": 46,
                                        "images": {
                                            "items": [{
                                                "sources": [{ "url": "https://i.scdn.co/image/cover1" }]
                                            }]
                                        }
                                    }
                                }
                            }
                        ]
                    }
                }
            }
        });

        let list = parse_pathfinder_library_v3(&fixture);
        assert_eq!(list.len(), 2);
        assert!(list[0].is_liked_songs);
        assert_eq!(list[0].id, "spotify:liked");
        assert_eq!(list[0].track_count, 87);
        assert_eq!(list[1].id, "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M");
        assert_eq!(list[1].name, "Late Night J-Pop");
        assert_eq!(list[1].subtitle, "Playlist - reyhand - 46 tracks");
        assert_eq!(
            list[1].image_url.as_deref(),
            Some("https://i.scdn.co/image/cover1")
        );
    }

    #[test]
    fn parses_pathfinder_playlist_and_liked_tracks_fixtures() {
        let pl_fixture = json!({
            "data": {
                "playlistV2": {
                    "name": "Night Coding",
                    "content": {
                        "totalCount": 1,
                        "items": [{
                            "itemV2": {
                                "data": {
                                    "__typename": "Track",
                                    "name": "ただ君に晴れ",
                                    "artists": { "items": [{ "profile": { "name": "Yorushika" } }] },
                                    "albumOfTrack": {
                                        "name": "負け犬にアンコールはいらない",
                                        "coverArt": { "sources": [{ "url": "https://i.scdn.co/image/y1" }] }
                                    },
                                    "trackDuration": { "totalMilliseconds": 198000 }
                                }
                            }
                        }]
                    }
                }
            }
        });
        let (title, tracks, total) =
            parse_pathfinder_playlist(&pl_fixture).expect("playlist parsed");
        assert_eq!(title, "Night Coding");
        assert_eq!(total, 1);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "ただ君に晴れ");
        assert_eq!(tracks[0].artists, vec!["Yorushika"]);
        assert_eq!(tracks[0].duration_secs, Some(198));

        let liked_fixture = json!({
            "data": {
                "me": {
                    "library": {
                        "tracks": {
                            "totalCount": 1,
                            "items": [{
                                "track": {
                                    "data": {
                                        "__typename": "Track",
                                        "name": "Say Yes To Heaven",
                                        "artists": { "items": [{ "profile": { "name": "Lana Del Rey" } }] },
                                        "duration": { "totalMilliseconds": 209000 }
                                    }
                                }
                            }]
                        }
                    }
                }
            }
        });
        let (liked_tracks, liked_total) =
            parse_pathfinder_library_tracks(&liked_fixture).expect("liked parsed");
        assert_eq!(liked_total, 1);
        assert_eq!(liked_tracks.len(), 1);
        assert_eq!(liked_tracks[0].title, "Say Yes To Heaven");
        assert_eq!(liked_tracks[0].duration_secs, Some(209));
    }
}
