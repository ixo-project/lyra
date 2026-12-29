pub mod sha1;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use directories::ProjectDirs;
use tokio::process::Command;

use crate::auth::sha1::compute_sapisidhash;
use crate::innertube::AccountProfile;

pub const YOUTUBE_MUSIC_ORIGIN: &str = "https://music.youtube.com";
const DEFAULT_CONSENT_COOKIE: (&str, &str) = ("SOCS", "CAISAiAD");

/// Parsed YouTube Music session cookies and SAPISID tokens for InnerTube authentication.
/// Never stores or requests Google passwords.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthCookies {
    pub cookie_header: String,
    pub sapisid: Option<String>,
    pub secure_1papisid: Option<String>,
    pub secure_3papisid: Option<String>,
    pub has_session: bool,
}

impl AuthCookies {
    pub fn is_authenticated(&self) -> bool {
        self.has_session
    }

    /// Computes YouTube Music's `Authorization` header (`SAPISIDHASH` + 1P/3P variants)
    /// when an authenticated session is active.
    pub fn authorization_header(&self, unix_secs: u64, origin: &str) -> Option<String> {
        if !self.has_session {
            return None;
        }
        let mut parts = Vec::with_capacity(3);
        if let Some(primary) = self
            .sapisid
            .as_deref()
            .or(self.secure_3papisid.as_deref())
            .or(self.secure_1papisid.as_deref())
        {
            parts.push(format!(
                "SAPISIDHASH {}",
                compute_sapisidhash(unix_secs, primary, origin)
            ));
        }
        if let Some(p1) = self.secure_1papisid.as_deref() {
            parts.push(format!(
                "SAPISID1PHASH {}",
                compute_sapisidhash(unix_secs, p1, origin)
            ));
        }
        if let Some(p3) = self.secure_3papisid.as_deref() {
            parts.push(format!(
                "SAPISID3PHASH {}",
                compute_sapisidhash(unix_secs, p3, origin)
            ));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    }

    /// Parses a Netscape HTTP Cookie File (`cookies.txt`), keeping only active YouTube domains
    /// (`.youtube.com`, `youtube.com`, `music.youtube.com`) and stripping `#HttpOnly_` prefixes.
    pub fn from_netscape_str(raw: &str, now_unix_secs: u64) -> Self {
        // Track (priority, value) so `music.youtube.com` overrides `.youtube.com` cleanly.
        let mut cookies: BTreeMap<String, (u8, String)> = BTreeMap::new();

        for raw_line in raw.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            // Strip `#HttpOnly_` BEFORE filtering comments so HttpOnly auth cookies survive.
            let line = trimmed.strip_prefix("#HttpOnly_").unwrap_or(trimmed);
            if line.starts_with('#') {
                continue;
            }
            let mut cols = line.split('\t');
            let Some(domain) = cols.next() else {
                continue;
            };
            let _flag = cols.next();
            let _path = cols.next();
            let _secure = cols.next();
            let Some(expiry_str) = cols.next() else {
                continue;
            };
            let Some(name) = cols.next() else {
                continue;
            };
            let Some(value) = cols.next() else {
                continue;
            };

            let Some(priority) = youtube_domain_priority(domain) else {
                continue;
            };

            if let Ok(expiry) = expiry_str.trim().parse::<i64>()
                && expiry > 0
                && (expiry as u64) <= now_unix_secs
            {
                continue;
            }

            let name = name.trim();
            let value = value.trim();
            if name.is_empty() || value.is_empty() {
                continue;
            }

            let replace = cookies
                .get(name)
                .is_none_or(|(existing_prio, _)| priority >= *existing_prio);
            if replace {
                cookies.insert(name.to_string(), (priority, value.to_string()));
            }
        }

        cookies
            .entry(DEFAULT_CONSENT_COOKIE.0.to_string())
            .or_insert_with(|| (0, DEFAULT_CONSENT_COOKIE.1.to_string()));

        let sapisid = cookies.get("SAPISID").map(|(_, v)| v.clone());
        let secure_1papisid = cookies.get("__Secure-1PAPISID").map(|(_, v)| v.clone());
        let secure_3papisid = cookies.get("__Secure-3PAPISID").map(|(_, v)| v.clone());

        let has_api_sid =
            sapisid.is_some() || secure_1papisid.is_some() || secure_3papisid.is_some();
        let has_sid = ["SID", "__Secure-1PSID", "__Secure-3PSID", "LOGIN_INFO"]
            .iter()
            .any(|k| cookies.contains_key(*k));
        let has_session = has_api_sid && has_sid;

        let cookie_header = cookies
            .iter()
            .map(|(k, (_, v))| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");

        Self {
            cookie_header,
            sapisid,
            secure_1papisid,
            secure_3papisid,
            has_session,
        }
    }

    /// Parses either a Netscape `cookies.txt` payload or a raw `Cookie:` header string
    /// (e.g. `SAPISID=...; __Secure-3PAPISID=...; SID=...`) copied from browser DevTools.
    pub fn from_cookie_input(raw: &str, now_unix_secs: u64) -> Self {
        let has_netscape_tabs = raw
            .lines()
            .any(|line| !line.trim().is_empty() && line.split('\t').count() >= 7);
        if has_netscape_tabs {
            return Self::from_netscape_str(raw, now_unix_secs);
        }

        let mut cookies: BTreeMap<String, String> = BTreeMap::new();
        for raw_line in raw.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let cleaned = trimmed
                .strip_prefix("Cookie:")
                .or_else(|| trimmed.strip_prefix("cookie:"))
                .unwrap_or(trimmed)
                .trim();
            for pair in cleaned.split(';') {
                let Some((name, value)) = pair.split_once('=') else {
                    continue;
                };
                let name = name.trim();
                let value = value.trim();
                if !name.is_empty() && !value.is_empty() {
                    cookies.insert(name.to_string(), value.to_string());
                }
            }
        }

        cookies
            .entry(DEFAULT_CONSENT_COOKIE.0.to_string())
            .or_insert_with(|| DEFAULT_CONSENT_COOKIE.1.to_string());

        let sapisid = cookies.get("SAPISID").cloned();
        let secure_1papisid = cookies.get("__Secure-1PAPISID").cloned();
        let secure_3papisid = cookies.get("__Secure-3PAPISID").cloned();
        let has_api_sid =
            sapisid.is_some() || secure_1papisid.is_some() || secure_3papisid.is_some();
        let has_sid = ["SID", "__Secure-1PSID", "__Secure-3PSID", "LOGIN_INFO"]
            .iter()
            .any(|k| cookies.contains_key(*k));
        let has_session = has_api_sid && has_sid;
        let cookie_header = cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");

        Self {
            cookie_header,
            sapisid,
            secure_1papisid,
            secure_3papisid,
            has_session,
        }
    }

    /// Serializes parsed cookies into a standard Netscape `cookies.txt` document for `yt-dlp` reuse.
    pub fn to_netscape_string(&self, now_unix_secs: u64) -> String {
        let expiry = now_unix_secs.saturating_add(60 * 60 * 24 * 180);
        let mut out = String::from("# Netscape HTTP Cookie File\n");
        for pair in self.cookie_header.split(';') {
            let Some((name, value)) = pair.trim().split_once('=') else {
                continue;
            };
            let name = name.trim();
            let value = value.trim();
            if name.is_empty() || value.is_empty() {
                continue;
            }
            out.push_str(&format!(
                ".youtube.com\tTRUE\t/\tTRUE\t{expiry}\t{name}\t{value}\n"
            ));
        }
        out
    }
}

fn youtube_domain_priority(raw_domain: &str) -> Option<u8> {
    let d = raw_domain.trim().trim_start_matches('.').to_ascii_lowercase();
    if d == "music.youtube.com" {
        Some(2)
    } else if d == "youtube.com" || d.ends_with(".youtube.com") {
        Some(1)
    } else {
        None
    }
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn config_dir() -> Option<PathBuf> {
    ProjectDirs::from("org", "ixo", "lyra").map(|d| d.config_dir().to_path_buf())
}

pub fn browser_cookies_cache_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("browser_cookies.txt"))
}

pub fn google_cookies_cache_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("google_cookies.txt"))
}

pub fn manual_cookies_cache_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("manual_cookies.txt"))
}

pub fn account_profile_cache_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("account_profile.json"))
}

pub fn account_avatar_cache_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("account_avatar.img"))
}

pub fn save_cached_account_profile(profile: &AccountProfile) {
    let Some(path) = account_profile_cache_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string_pretty(profile)
        && fs::write(&path, raw).is_ok()
    {
        enforce_private_file_mode(&path);
    }
}

pub fn load_cached_account_profile() -> Option<AccountProfile> {
    let path = account_profile_cache_path()?;
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_cached_account_avatar(bytes: &[u8]) {
    if bytes.is_empty() || bytes.len() > 512 * 1024 {
        return;
    }
    let Some(path) = account_avatar_cache_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::write(&path, bytes).is_ok() {
        enforce_private_file_mode(&path);
    }
}

pub fn load_cached_account_avatar_bytes() -> Option<Vec<u8>> {
    let path = account_avatar_cache_path()?;
    fs::read(path).ok().filter(|b| !b.is_empty())
}

/// Synchronous local cookie check for startup (reads small `cookies_file` or `google_cookies.txt`
/// directly before the first `LoadHome` request so Home is never fetched twice).
pub fn load_local_cookies_sync(cookies_file: &str) -> Option<AuthCookies> {
    let cf = cookies_file.trim();
    if !cf.is_empty() {
        let raw = fs::read_to_string(cf).ok()?;
        let parsed = AuthCookies::from_cookie_input(&raw, now_unix_secs());
        return parsed.is_authenticated().then_some(parsed);
    }
    let google_path = google_cookies_cache_path()?;
    if google_path.is_file() {
        let raw = fs::read_to_string(google_path).ok()?;
        let parsed = AuthCookies::from_cookie_input(&raw, now_unix_secs());
        return parsed.is_authenticated().then_some(parsed);
    }
    None
}

pub fn clear_saved_auth_files() {
    for path in [
        google_cookies_cache_path(),
        manual_cookies_cache_path(),
        browser_cookies_cache_path(),
        account_profile_cache_path(),
        account_avatar_cache_path(),
    ]
    .into_iter()
    .flatten()
    {
        if path.exists() {
            let _ = fs::remove_file(path);
        }
    }
    if let Some(dir) = config_dir().map(|d| d.join("login_webview_tmp"))
        && dir.exists()
    {
        let _ = fs::remove_dir_all(dir);
    }
}

/// Validates a pasted raw `Cookie:` header or Netscape text and saves it as a `0600` Netscape file.
pub fn save_pasted_cookie_input(raw: &str) -> Result<(PathBuf, AuthCookies), String> {
    let now = now_unix_secs();
    let parsed = AuthCookies::from_cookie_input(raw, now);
    if !parsed.is_authenticated() {
        return Err(
            "No active YouTube Music session found in pasted cookies. Include SAPISID / __Secure-3PAPISID and SID / LOGIN_INFO."
                .to_string(),
        );
    }
    let path = manual_cookies_cache_path()
        .ok_or_else(|| "Could not resolve Lyra config directory for cookies.".to_string())?;
    precreate_private_file(&path)?;
    let content = if raw.lines().any(|line| line.split('\t').count() >= 7) {
        raw.to_string()
    } else {
        parsed.to_netscape_string(now)
    };
    fs::write(&path, content).map_err(|e| format!("Could not write cookies cache: {e}"))?;
    enforce_private_file_mode(&path);
    Ok((path, parsed))
}

fn is_binary_up_to_date(bin_path: &Path, manifest_dir: &Path) -> bool {
    let Ok(bin_meta) = fs::metadata(bin_path) else {
        return false;
    };
    let Ok(bin_mtime) = bin_meta.modified() else {
        return true;
    };
    for rel in ["crates/lyra-login/src/main.rs", "crates/lyra-login/Cargo.toml"] {
        let src_path = manifest_dir.join(rel);
        if let Ok(src_meta) = fs::metadata(src_path)
            && let Ok(src_mtime) = src_meta.modified()
            && src_mtime > bin_mtime
        {
            return false;
        }
    }
    true
}

pub(crate) async fn resolve_lyra_login_binary() -> Result<PathBuf, String> {
    let bin_name = if cfg!(windows) {
        "lyra-login.exe"
    } else {
        "lyra-login"
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let in_workspace = manifest_dir.join("crates/lyra-login/Cargo.toml").is_file();

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(bin_name);
        if sibling.is_file() && (!in_workspace || is_binary_up_to_date(&sibling, &manifest_dir)) {
            return Ok(sibling);
        }
    }

    // When running from a local Cargo checkout (e.g. `cargo run --release`), automatically
    // build or rebuild `lyra-login` whenever its source is newer than the sibling binary.
    if in_workspace {
        let mut cmd = Command::new("cargo");
        cmd.current_dir(&manifest_dir)
            .args(["build", "-p", "lyra-login"]);
        if !cfg!(debug_assertions) {
            cmd.arg("--release");
        }
        let status = cmd
            .kill_on_drop(true)
            .status()
            .await
            .map_err(|e| format!("Could not build lyra-login helper: {e}"))?;
        if status.success() {
            let profile = if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            };
            let built = manifest_dir.join("target").join(profile).join(bin_name);
            if built.is_file() {
                return Ok(built);
            }
        }
    }

    Ok(PathBuf::from(bin_name))
}

/// Launches the isolated `lyra-login` OS WebView popup so the user can sign in directly
/// on Google's page. Once finished, `lyra-login` exits immediately (0 MB permanent RAM).
pub async fn login_with_google_webview() -> Result<(PathBuf, AuthCookies), String> {
    let helper = resolve_lyra_login_binary().await?;
    let output_path = google_cookies_cache_path()
        .ok_or_else(|| "Could not resolve Lyra config directory for cookies.".to_string())?;
    precreate_private_file(&output_path)?;

    let tmp_dir = config_dir()
        .ok_or_else(|| "Could not resolve Lyra config directory.".to_string())?
        .join("login_webview_tmp");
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
        "--output",
        &output_path.to_string_lossy(),
        "--data-dir",
        &tmp_dir.to_string_lossy(),
    ])
    .kill_on_drop(true);

    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        cmd.env("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    let output = cmd.output().await.map_err(|err| {
        let _ = fs::remove_dir_all(&tmp_dir);
        if err.kind() == std::io::ErrorKind::NotFound {
            "lyra-login helper binary not found. Build with `cargo build --workspace --release`."
                .to_string()
        } else {
            format!("Could not open Google sign-in window: {err}")
        }
    })?;

    if tmp_dir.exists() {
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    match output.status.code() {
        Some(0) => {
            enforce_private_file_mode(&output_path);
            let raw = tokio::fs::read_to_string(&output_path)
                .await
                .map_err(|e| format!("Could not read saved Google cookies: {e}"))?;
            let parsed = AuthCookies::from_cookie_input(&raw, now_unix_secs());
            if !parsed.is_authenticated() {
                let _ = fs::remove_file(&output_path);
                return Err("Google sign-in finished without active YouTube cookies.".to_string());
            }
            Ok((output_path, parsed))
        }
        Some(2) => {
            let _ = fs::remove_file(&output_path);
            Err("Google sign-in was canceled.".to_string())
        }
        _ => {
            let _ = fs::remove_file(&output_path);
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let detail = stderr
                .lines()
                .next()
                .unwrap_or("sign-in window exited unexpectedly");
            Err(format!("Google sign-in failed: {detail}"))
        }
    }
}

#[cfg(unix)]
fn enforce_private_file_mode(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn enforce_private_file_mode(_path: &Path) {}

fn precreate_private_file(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Could not create config dir: {e}"))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("Could not create private cookie cache: {e}"))?;
        enforce_private_file_mode(path);
    }
    #[cfg(not(unix))]
    {
        fs::write(path, "").map_err(|e| format!("Could not create cookie cache: {e}"))?;
    }
    Ok(())
}

/// Loads authenticated YouTube Music cookies from a user-provided Netscape `cookies.txt`
/// or imports local browser cookies via `yt-dlp --cookies-from-browser` into a `0600` cache file.
pub async fn load_auth_cookies(
    yt_dlp_path: &str,
    cookies_from_browser: &str,
    cookies_file: &str,
) -> Result<AuthCookies, String> {
    let cookies_file = cookies_file.trim();
    let browser = cookies_from_browser.trim();
    let yt_dlp = {
        let p = yt_dlp_path.trim();
        if p.is_empty() { "yt-dlp" } else { p }
    };

    if !cookies_file.is_empty() {
        let path = PathBuf::from(cookies_file);
        if let Some(cfg_dir) = config_dir()
            && path.starts_with(&cfg_dir)
        {
            enforce_private_file_mode(&path);
        }
        let raw = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| format!("Could not read cookies.txt ({cookies_file}): {e}"))?;
        let parsed = AuthCookies::from_cookie_input(&raw, now_unix_secs());
        if !parsed.is_authenticated() {
            return Err(
                "No active YouTube Music session found in cookies.txt. Make sure you are signed in on music.youtube.com before exporting."
                    .to_string(),
            );
        }
        return Ok(parsed);
    }

    if let Some(google_path) = google_cookies_cache_path()
        && google_path.is_file()
        && let Ok(raw) = tokio::fs::read_to_string(&google_path).await
    {
        let parsed = AuthCookies::from_cookie_input(&raw, now_unix_secs());
        if parsed.is_authenticated() {
            return Ok(parsed);
        }
    }

    if !browser.is_empty() {
        let cache_path = browser_cookies_cache_path()
            .ok_or_else(|| "Could not resolve Lyra config directory for cookies.".to_string())?;
        precreate_private_file(&cache_path)?;
        let cache_str = cache_path.to_string_lossy().to_string();

        let mut cmd = Command::new(yt_dlp);
        cmd.args([
            "--ignore-config",
            "--no-warnings",
            "--cookies-from-browser",
            browser,
            "--cookies",
            &cache_str,
            "--skip-download",
            "--flat-playlist",
            "--playlist-items",
            "0",
            YOUTUBE_MUSIC_ORIGIN,
        ])
        .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let output = cmd
            .output()
            .await
            .map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    "yt-dlp not found. Install it or set its path in Settings.".to_string()
                } else {
                    format!("Browser cookie import failed: {err}")
                }
            })?;

        enforce_private_file_mode(&cache_path);

        if let Ok(raw) = tokio::fs::read_to_string(&cache_path).await {
            let parsed = AuthCookies::from_netscape_str(&raw, now_unix_secs());
            if parsed.is_authenticated() {
                return Ok(parsed);
            }
        }

        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if !output.status.success() && !stderr.is_empty() {
            let first = stderr.lines().next().unwrap_or("cookie import failed");
            return Err(format!("Could not import cookies from {browser}: {first}"));
        }
        return Err(format!(
            "No signed-in YouTube Music session found in {browser}. Sign in on music.youtube.com in that browser, then click Refresh Account."
        ));
    }

    // No cookies configured: remove cached browser cookie file for clean logout.
    if let Some(cache_path) = browser_cookies_cache_path()
        && cache_path.exists()
    {
        let _ = tokio::fs::remove_file(cache_path).await;
    }
    Ok(AuthCookies::default())
}

#[cfg(test)]
mod tests {
    use super::{AuthCookies, YOUTUBE_MUSIC_ORIGIN};

    #[test]
    fn parses_netscape_cookies_stripping_httponly_and_filtering_domains_and_expiry() {
        let sample = "\
# Netscape HTTP Cookie File
# Comment line
.google.com\tTRUE\t/\tTRUE\t2000000000\tSAPISID\twrong_google_sapisid
.youtube.com\tTRUE\t/\tTRUE\t2000000000\tSAPISID\tyt_sapisid_abc
.youtube.com\tTRUE\t/\tTRUE\t2000000000\t__Secure-3PAPISID\tyt_3papisid_xyz
#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t2000000000\tSID\tyt_sid_secret
#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1000\tHSID\texpired_value
music.youtube.com\tFALSE\t/\tTRUE\t0\tPREF\ttheme=dark
";
        let parsed = AuthCookies::from_netscape_str(sample, 1_700_000_000);
        assert!(parsed.is_authenticated());
        assert_eq!(parsed.sapisid.as_deref(), Some("yt_sapisid_abc"));
        assert_eq!(parsed.secure_3papisid.as_deref(), Some("yt_3papisid_xyz"));
        assert!(parsed.cookie_header.contains("SID=yt_sid_secret"));
        assert!(parsed.cookie_header.contains("SOCS=CAISAiAD"));
        assert!(parsed.cookie_header.contains("PREF=theme=dark"));
        assert!(!parsed.cookie_header.contains("wrong_google_sapisid"));
        assert!(!parsed.cookie_header.contains("expired_value"));

        let auth = parsed
            .authorization_header(1_700_000_000, YOUTUBE_MUSIC_ORIGIN)
            .expect("auth header expected");
        assert!(auth.contains("SAPISIDHASH 1700000000_"));
        assert!(auth.contains("SAPISID3PHASH 1700000000_"));
    }

    #[test]
    fn unauthenticated_when_sapisid_or_sid_missing() {
        let sample = ".youtube.com\tTRUE\t/\tTRUE\t0\tPREF\tf6=400\n";
        let parsed = AuthCookies::from_netscape_str(sample, 1_700_000_000);
        assert!(!parsed.is_authenticated());
        assert!(
            parsed
                .authorization_header(1_700_000_000, YOUTUBE_MUSIC_ORIGIN)
                .is_none()
        );
    }

    #[test]
    fn parses_raw_cookie_header_and_roundtrips_to_netscape() {
        let header = "Cookie: SAPISID=sapi123; __Secure-3PAPISID=sapi3p; LOGIN_INFO=login99; PREF=tz=Asia.Jakarta";
        let parsed = AuthCookies::from_cookie_input(header, 1_700_000_000);
        assert!(parsed.is_authenticated());
        assert_eq!(parsed.sapisid.as_deref(), Some("sapi123"));
        assert_eq!(parsed.secure_3papisid.as_deref(), Some("sapi3p"));
        let netscape = parsed.to_netscape_string(1_700_000_000);
        let reparsed = AuthCookies::from_cookie_input(&netscape, 1_700_000_000);
        assert!(reparsed.is_authenticated());
        assert_eq!(reparsed.sapisid.as_deref(), Some("sapi123"));
    }
}
