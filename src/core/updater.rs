//! Cross-platform silent auto-updater and in-app "What's New" release notes.
//!
//! - Uses the existing shared `reqwest` client (0 extra crates, 0 KB idle RAM).
//! - Windows: downloads `lyra-setup-x86_64.exe` (or portable zip) and installs 100% silently
//!   with `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS /SP-`
//!   so no setup wizard ever appears.
//! - Linux: atomic self-replace for AppImage and `~/.local/bin` installs; detects system packages
//!   (AUR `lyra-bin`, `.deb`, `.rpm` under `/usr/bin`) and provides the exact package-manager command.
//! - macOS: downloads `.dmg` to Downloads and opens it.

use std::path::Path;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_SLUG: &str = "ryhndastra/lyra";
pub const LATEST_MANIFEST_URL: &str =
    "https://github.com/ryhndastra/lyra/releases/latest/download/latest.json";
pub const GITHUB_RELEASES_API_URL: &str =
    "https://api.github.com/repos/ryhndastra/lyra/releases?per_page=8";
pub const RELEASES_PAGE_URL: &str = "https://github.com/ryhndastra/lyra/releases";

/// Curated built-in highlights for the current build so "What's New" always renders
/// cleanly even offline or immediately after an update.
pub const BUNDLED_WHATS_NEW: &[&str] = &[
    "Interactive Nyanko Floating Island (\"Lyra Island\"): always-on-top Dynamic Island when minimized to tray (0 KB RAM when main window is open) with interactive Kuro cat, live synced lyrics, and hover-to-expand controls.",
    "4 radically different living Island themes in Settings > Lyra Island: Nyanko Cozy, Vinyl Turntable (real 33 1/3 RPM spinning platter & pivoting tonearm), Pulse Deck (living 14-bar audio wave spectrum), and Lyric Cinema (2-line editorial hero lyrics).",
    "Docked Notch vs Floating Mode + Island Glass Studio: fuse flush to the screen edge (with concave S-curve flare ears on Windows) or detach as a floating pill, with Live Interactive Preview, Solid/Frosted/Clear glass, 40%-100% transparency, and native blur (Windows 11 Mica/Acrylic & Hyprland).",
    "Smart Auto-Hide & Edge-Slide Spawn: auto-shows on empty desktop, hides behind regular apps with screen-edge hover peek, and 100% suppresses during fullscreen games/videos — always sliding cleanly from the snapped edge.",
    "Zero-clutter app restore directly from Lyra Island: hover cover art / vinyl center label for a frosted Open overlay, or click the track title to restore Lyra without visiting the tray.",
    "Larger full-bleed IXO Kuro app icon (~92% fill) with automatic Windows shell icon cache refresh, buttery smooth non-bleeding Settings scrolling, and cleaner Update channel layout in Settings > About.",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    pub tag: String,
    pub release_url: String,
    #[serde(default)]
    pub notes: String,
    pub platforms: ManifestPlatforms,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ManifestPlatforms {
    #[serde(rename = "windows-x86_64")]
    pub windows_x86_64: Option<WindowsPlatformAsset>,
    #[serde(rename = "linux-x86_64")]
    pub linux_x86_64: Option<LinuxPlatformAsset>,
    #[serde(rename = "macos-arm64")]
    pub macos_arm64: Option<MacosPlatformAsset>,
    #[serde(rename = "macos-x86_64")]
    pub macos_x86_64: Option<MacosPlatformAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsPlatformAsset {
    pub installer_url: String,
    #[serde(default)]
    pub silent_args: Vec<String>,
    #[serde(default)]
    pub portable_url: String,
    #[serde(default)]
    pub installer_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinuxPlatformAsset {
    #[serde(default)]
    pub appimage_url: String,
    #[serde(default)]
    pub deb_url: String,
    #[serde(default)]
    pub tarball_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MacosPlatformAsset {
    #[serde(default)]
    pub dmg_url: String,
}

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: String,
    pub release_url: String,
    pub notes_lines: Vec<String>,
    pub manifest: UpdateManifest,
}

#[derive(Debug, Clone)]
pub enum UpdateCheckResult {
    UpToDate { current: String },
    Available(Box<UpdateInfo>),
}

#[derive(Debug, Clone)]
pub enum InstallOutcome {
    /// Installer or replacement binary was launched; Lyra should save session & quit now.
    Restarting(String),
    /// Installed via a read-only system package manager (AUR/pacman/apt/dnf).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    SystemPackage { command: String, notice: String },
    /// Downloaded artifact opened/revealed for manual completion (e.g. macOS DMG).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    OpenedExternal(String),
}

pub fn default_update_channel() -> &'static str {
    if CURRENT_VERSION.contains('-') {
        "dev"
    } else {
        "stable"
    }
}

pub fn normalize_update_channel(raw: &str) -> String {
    match raw.trim() {
        "stable" | "dev" => raw.trim().to_string(),
        _ => default_update_channel().to_string(),
    }
}

/// Cleans raw GitHub Release markdown into compact, user-friendly bullet lines.
pub fn parse_release_notes(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("<!--")
            || trimmed.starts_with("**Full Changelog**")
            || trimmed.starts_with("Full Changelog:")
            || trimmed.starts_with('|')
            || trimmed.starts_with("```")
        {
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches("- ")
            .trim_start_matches("* ")
            .trim_start_matches("• ")
            .trim();
        if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("what's changed") {
            continue;
        }
        // Strip trailing markdown PR links like " by @user in https://..."
        let concise = cleaned
            .split(" in https://github.com/")
            .next()
            .unwrap_or(cleaned)
            .replace("**", "")
            .replace('`', "");
        let concise = concise.trim();
        if !concise.is_empty() {
            out.push(concise.to_string());
        }
        if out.len() >= 10 {
            break;
        }
    }
    if out.is_empty() {
        BUNDLED_WHATS_NEW.iter().map(|s| (*s).to_string()).collect()
    } else {
        out
    }
}

pub fn bundled_whats_new_lines() -> Vec<String> {
    BUNDLED_WHATS_NEW.iter().map(|s| (*s).to_string()).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedVersion {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<String>,
}

fn parse_version(raw: &str) -> Option<ParsedVersion> {
    let clean = raw.trim().trim_start_matches('v').trim_start_matches('V');
    if clean.is_empty() {
        return None;
    }
    let (core, pre) = match clean.split_once('-') {
        Some((c, p)) => (c, Some(p.to_string())),
        None => (clean, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().and_then(|p| p.parse::<u64>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|p| p.parse::<u64>().ok()).unwrap_or(0);
    Some(ParsedVersion {
        major,
        minor,
        patch,
        pre,
    })
}

fn cmp_prerelease(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ia = a.split(['.', '-', '_']);
    let mut ib = b.split(['.', '-', '_']);
    loop {
        match (ia.next(), ib.next()) {
            (Some(sa), Some(sb)) => {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    _ => sa.cmp(sb),
                };
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (None, None) => return std::cmp::Ordering::Equal,
        }
    }
}

/// Returns `true` when `candidate` is strictly newer than `current`.
/// Stable releases always rank higher than prereleases of the same `major.minor.patch`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_version(current), parse_version(candidate)) else {
        let c1 = current.trim().trim_start_matches('v');
        let c2 = candidate.trim().trim_start_matches('v');
        return !c2.is_empty() && c1 != c2;
    };
    let core_ord = (cand.major, cand.minor, cand.patch).cmp(&(cur.major, cur.minor, cur.patch));
    if core_ord != std::cmp::Ordering::Equal {
        return core_ord == std::cmp::Ordering::Greater;
    }
    match (cur.pre.as_deref(), cand.pre.as_deref()) {
        (None, None) => false,
        (Some(_), None) => true,  // Stable beats prerelease of same version
        (None, Some(_)) => false, // Prerelease does not downgrade stable
        (Some(a), Some(b)) => cmp_prerelease(b, a) == std::cmp::Ordering::Greater,
    }
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// Checks GitHub Releases for a newer version of Lyra using the shared HTTP client.
/// - `"stable"` channel fetches `releases/latest/download/latest.json` directly (zero API rate limit).
/// - `"dev"` channel inspects recent GitHub releases (including prereleases) and downloads its `latest.json`.
pub async fn check_for_update(
    http: &reqwest::Client,
    channel: &str,
) -> Result<UpdateCheckResult, String> {
    let include_prereleases = channel.eq_ignore_ascii_case("dev");

    if !include_prereleases {
        // Fast, rate-limit-free stable manifest check.
        let resp = http
            .get(LATEST_MANIFEST_URL)
            .header(reqwest::header::USER_AGENT, format!("Lyra/{CURRENT_VERSION}"))
            .timeout(std::time::Duration::from_secs(12))
            .send()
            .await;

        if let Ok(r) = resp
            && r.status().is_success()
            && let Ok(manifest) = r.json::<UpdateManifest>().await
        {
            let latest_ver = manifest.version.clone();
            if is_newer_version(CURRENT_VERSION, &latest_ver) {
                let notes_lines = if manifest.notes.trim().is_empty() {
                    fetch_release_body_by_tag(http, &manifest.tag)
                        .await
                        .map(|b| parse_release_notes(&b))
                        .unwrap_or_else(bundled_whats_new_lines)
                } else {
                    parse_release_notes(&manifest.notes)
                };
                return Ok(UpdateCheckResult::Available(Box::new(UpdateInfo {
                    version: latest_ver,
                    release_url: manifest.release_url.clone(),
                    notes_lines,
                    manifest,
                })));
            }
            return Ok(UpdateCheckResult::UpToDate {
                current: CURRENT_VERSION.to_string(),
            });
        }
    }

    // Dev channel (or fallback if no stable release exists yet): query GitHub Releases API.
    let resp = http
        .get(GITHUB_RELEASES_API_URL)
        .header(reqwest::header::USER_AGENT, format!("Lyra/{CURRENT_VERSION}"))
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| format!("Could not reach GitHub Releases: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub Releases returned HTTP {}", resp.status()));
    }

    let releases: Vec<GhRelease> = resp
        .json()
        .await
        .map_err(|e| format!("Could not parse GitHub Releases: {e}"))?;

    let chosen = releases
        .into_iter()
        .find(|r| !r.draft && (include_prereleases || !r.prerelease))
        .ok_or_else(|| "No published releases found yet.".to_string())?;

    let latest_ver = chosen
        .tag_name
        .trim_start_matches('v')
        .trim_start_matches('V')
        .to_string();

    if !is_newer_version(CURRENT_VERSION, &latest_ver) {
        return Ok(UpdateCheckResult::UpToDate {
            current: CURRENT_VERSION.to_string(),
        });
    }

    let manifest = if let Some(asset) = chosen.assets.iter().find(|a| a.name == "latest.json") {
        let fetched = http
            .get(&asset.browser_download_url)
            .header(reqwest::header::USER_AGENT, format!("Lyra/{CURRENT_VERSION}"))
            .timeout(std::time::Duration::from_secs(12))
            .send()
            .await
            .ok()
            .filter(|r| r.status().is_success());
        match fetched {
            Some(r) => r
                .json::<UpdateManifest>()
                .await
                .unwrap_or_else(|_| synthesize_manifest(&chosen, &latest_ver)),
            None => synthesize_manifest(&chosen, &latest_ver),
        }
    } else {
        synthesize_manifest(&chosen, &latest_ver)
    };

    let notes_source = if !chosen.body.trim().is_empty() {
        chosen.body.as_str()
    } else {
        manifest.notes.as_str()
    };
    let notes_lines = parse_release_notes(notes_source);

    Ok(UpdateCheckResult::Available(Box::new(UpdateInfo {
        version: latest_ver,
        release_url: if chosen.html_url.is_empty() {
            manifest.release_url.clone()
        } else {
            chosen.html_url
        },
        notes_lines,
        manifest,
    })))
}

async fn fetch_release_body_by_tag(http: &reqwest::Client, tag: &str) -> Option<String> {
    let url = format!("https://api.github.com/repos/{REPO_SLUG}/releases/tags/{tag}");
    let resp = http
        .get(url)
        .header(reqwest::header::USER_AGENT, format!("Lyra/{CURRENT_VERSION}"))
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let rel: GhRelease = resp.json().await.ok()?;
    (!rel.body.trim().is_empty()).then_some(rel.body)
}

fn synthesize_manifest(rel: &GhRelease, ver: &str) -> UpdateManifest {
    let find_asset = |suffix: &str| -> String {
        rel.assets
            .iter()
            .find(|a| a.name.ends_with(suffix))
            .map(|a| a.browser_download_url.clone())
            .unwrap_or_default()
    };
    let win_installer = find_asset("lyra-setup-x86_64.exe");
    let win_portable = find_asset("-windows-x86_64.zip");
    let linux_appimage = find_asset(".AppImage");
    let linux_deb = find_asset(".deb");
    let linux_tarball = find_asset("-linux-x86_64.tar.gz");
    let mac_arm = find_asset("-macos-arm64.dmg");
    let mac_x64 = find_asset("-macos-x86_64.dmg");

    UpdateManifest {
        version: ver.to_string(),
        tag: rel.tag_name.clone(),
        release_url: if rel.html_url.is_empty() {
            format!("{RELEASES_PAGE_URL}/tag/{}", rel.tag_name)
        } else {
            rel.html_url.clone()
        },
        notes: rel.body.clone(),
        platforms: ManifestPlatforms {
            windows_x86_64: (!win_installer.is_empty() || !win_portable.is_empty()).then(|| {
                WindowsPlatformAsset {
                    installer_url: win_installer,
                    silent_args: vec![
                        "/VERYSILENT".to_string(),
                        "/SUPPRESSMSGBOXES".to_string(),
                        "/NORESTART".to_string(),
                        "/CLOSEAPPLICATIONS".to_string(),
                        "/RESTARTAPPLICATIONS".to_string(),
                        "/SP-".to_string(),
                    ],
                    portable_url: win_portable,
                    installer_sha256: String::new(),
                }
            }),
            linux_x86_64: (!linux_appimage.is_empty()
                || !linux_tarball.is_empty()
                || !linux_deb.is_empty())
            .then_some(LinuxPlatformAsset {
                appimage_url: linux_appimage,
                deb_url: linux_deb,
                tarball_url: linux_tarball,
            }),
            macos_arm64: (!mac_arm.is_empty()).then_some(MacosPlatformAsset { dmg_url: mac_arm }),
            macos_x86_64: (!mac_x64.is_empty()).then_some(MacosPlatformAsset { dmg_url: mac_x64 }),
        },
    }
}

/// Streams a release artifact directly to disk (never buffers the full binary in RAM)
/// and reports normalized `0.0..1.0` progress.
async fn download_to_file<F>(
    http: &reqwest::Client,
    url: &str,
    dest: &Path,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(f32),
{
    let mut resp = http
        .get(url)
        .header(reqwest::header::USER_AGENT, format!("Lyra/{CURRENT_VERSION}"))
        .timeout(std::time::Duration::from_secs(180))
        .send()
        .await
        .map_err(|e| format!("Download failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Download returned HTTP {}", resp.status()));
    }
    let total = resp.content_length().unwrap_or(0);
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("Could not prepare update folder: {e}"))?;
    }
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| format!("Could not create update file: {e}"))?;

    let mut written: u64 = 0;
    let mut last_pct: i32 = -1;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Download interrupted: {e}"))?
    {
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("Write failed: {e}"))?;
        written += chunk.len() as u64;
        if total > 0 {
            let ratio = (written as f32 / total as f32).clamp(0.0, 1.0);
            let pct = (ratio * 100.0) as i32;
            if pct != last_pct {
                last_pct = pct;
                on_progress(ratio);
            }
        }
    }
    file.flush()
        .await
        .map_err(|e| format!("Flush failed: {e}"))?;
    if written < 64 * 1024 {
        let _ = tokio::fs::remove_file(dest).await;
        return Err("Downloaded update file was unexpectedly small.".to_string());
    }
    on_progress(1.0);
    Ok(())
}

/// Downloads and applies the update silently for the current OS.
pub async fn install_update<F>(
    http: &reqwest::Client,
    info: &UpdateInfo,
    on_progress: F,
) -> Result<InstallOutcome, String>
where
    F: FnMut(f32) + Send,
{
    #[cfg(target_os = "windows")]
    {
        install_windows_silent(http, info, on_progress).await
    }
    #[cfg(target_os = "linux")]
    {
        install_linux(http, info, on_progress).await
    }
    #[cfg(target_os = "macos")]
    {
        install_macos(http, info, on_progress).await
    }
}

#[cfg(target_os = "windows")]
async fn install_windows_silent<F>(
    http: &reqwest::Client,
    info: &UpdateInfo,
    on_progress: F,
) -> Result<InstallOutcome, String>
where
    F: FnMut(f32) + Send,
{
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    let win = info
        .manifest
        .platforms
        .windows_x86_64
        .as_ref()
        .ok_or_else(|| "No Windows package found in this release.".to_string())?;

    let exe_path =
        std::env::current_exe().map_err(|e| format!("Could not resolve executable path: {e}"))?;
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| "Invalid executable directory".to_string())?;
    let is_inno_install = exe_dir.join("unins000.exe").is_file();

    // Prefer 100% silent Inno Setup installer when installed via Setup (or if no portable zip).
    if (is_inno_install || win.portable_url.is_empty()) && !win.installer_url.is_empty() {
        let safe_ver: String = info
            .version
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
            .collect();
        let installer_path = std::env::temp_dir().join(format!("lyra-setup-{safe_ver}.exe"));
        download_to_file(http, &win.installer_url, &installer_path, on_progress).await?;

        let args: Vec<String> = if win.silent_args.is_empty() {
            vec![
                "/VERYSILENT".to_string(),
                "/SUPPRESSMSGBOXES".to_string(),
                "/NORESTART".to_string(),
                "/CLOSEAPPLICATIONS".to_string(),
                "/RESTARTAPPLICATIONS".to_string(),
                "/SP-".to_string(),
            ]
        } else {
            win.silent_args.clone()
        };

        std::process::Command::new(&installer_path)
            .args(&args)
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
            .map_err(|e| format!("Could not launch silent updater: {e}"))?;

        return Ok(InstallOutcome::Restarting(format!(
            "Installing Lyra {} silently in the background...",
            info.version
        )));
    }

    // Portable zip silent in-place self-swap (waits for current PID exit, replaces exe, relaunches).
    if !win.portable_url.is_empty() {
        let safe_ver: String = info
            .version
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
            .collect();
        let zip_path = std::env::temp_dir().join(format!("lyra-portable-{safe_ver}.zip"));
        let extract_dir = std::env::temp_dir().join(format!("lyra-extract-{safe_ver}"));
        download_to_file(http, &win.portable_url, &zip_path, on_progress).await?;

        let pid = std::process::id();
        let script = format!(
            "Wait-Process -Id {pid} -ErrorAction SilentlyContinue; \
             Start-Sleep -Milliseconds 300; \
             if (Test-Path '{ext}') {{ Remove-Item -Recurse -Force '{ext}' }}; \
             Expand-Archive -Force -Path '{zip}' -DestinationPath '{ext}'; \
             Copy-Item -Force -Path '{ext}\\*.exe' -Destination '{dst}\\'; \
             Remove-Item -Recurse -Force '{ext}','{zip}' -ErrorAction SilentlyContinue; \
             Start-Process -FilePath '{exe}'",
            pid = pid,
            ext = extract_dir.display().to_string().replace('\'', "''"),
            zip = zip_path.display().to_string().replace('\'', "''"),
            dst = exe_dir.display().to_string().replace('\'', "''"),
            exe = exe_path.display().to_string().replace('\'', "''"),
        );

        std::process::Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
            .map_err(|e| format!("Could not launch silent portable updater: {e}"))?;

        return Ok(InstallOutcome::Restarting(format!(
            "Updating portable Lyra {} silently...",
            info.version
        )));
    }

    Err("No compatible Windows update asset found.".to_string())
}

#[cfg(target_os = "linux")]
fn detect_linux_system_update_command() -> String {
    let has = |bin: &str| {
        std::process::Command::new("which")
            .arg(bin)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    if Path::new("/etc/arch-release").exists() {
        if has("paru") {
            return "paru -Syu lyra-bin".to_string();
        }
        if has("yay") {
            return "yay -Syu lyra-bin".to_string();
        }
        return "yay -Syu lyra-bin".to_string();
    }
    if has("apt") {
        return "sudo apt update && sudo apt install --only-upgrade lyra".to_string();
    }
    if has("dnf") {
        return "sudo dnf upgrade lyra".to_string();
    }
    format!("Visit {}", RELEASES_PAGE_URL)
}

#[cfg(target_os = "linux")]
fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".lyra-write-probe-{}", std::process::id()));
    if std::fs::write(&probe, b"").is_ok() {
        let _ = std::fs::remove_file(&probe);
        true
    } else {
        false
    }
}

#[cfg(target_os = "linux")]
async fn install_linux<F>(
    http: &reqwest::Client,
    info: &UpdateInfo,
    on_progress: F,
) -> Result<InstallOutcome, String>
where
    F: FnMut(f32) + Send,
{
    use std::os::unix::fs::PermissionsExt;

    let linux = info
        .manifest
        .platforms
        .linux_x86_64
        .as_ref()
        .ok_or_else(|| "No Linux package found in this release.".to_string())?;

    // 1) AppImage atomic self-replacement.
    if let Ok(appimage_env) = std::env::var("APPIMAGE")
        && !appimage_env.trim().is_empty()
        && !linux.appimage_url.is_empty()
    {
        let target = std::path::PathBuf::from(appimage_env);
        if target.parent().is_some_and(is_dir_writable) {
            let tmp = target.with_extension("AppImage.new");
            download_to_file(http, &linux.appimage_url, &tmp, on_progress).await?;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("chmod failed: {e}"))?;
            std::fs::rename(&tmp, &target).map_err(|e| format!("Replace AppImage failed: {e}"))?;
            let _ = std::process::Command::new(&target)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            return Ok(InstallOutcome::Restarting(format!(
                "Updated AppImage to Lyra {} — restarting...",
                info.version
            )));
        }
    }

    let exe_path =
        std::env::current_exe().map_err(|e| format!("Could not resolve executable path: {e}"))?;
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| "Invalid executable directory".to_string())?;

    // 2) System-managed package (/usr/bin/lyra from AUR / .deb / .rpm): never fight pacman/apt!
    if exe_path.starts_with("/usr/") || !is_dir_writable(exe_dir) {
        let cmd = detect_linux_system_update_command();
        return Ok(InstallOutcome::SystemPackage {
            command: cmd.clone(),
            notice: format!(
                "Lyra {} is available! Managed by your OS package manager — run: {cmd}",
                info.version
            ),
        });
    }

    // 3) User-local install (`~/.local/bin` or extracted tarball): atomic binary swap + restart.
    if !linux.tarball_url.is_empty() {
        let stage = std::env::temp_dir().join(format!("lyra-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&stage);
        std::fs::create_dir_all(&stage).map_err(|e| format!("Temp dir error: {e}"))?;
        let tarball = stage.join("lyra.tar.gz");
        download_to_file(http, &linux.tarball_url, &tarball, on_progress).await?;

        let status = std::process::Command::new("tar")
            .args([
                "-xzf",
                &tarball.to_string_lossy(),
                "-C",
                &stage.to_string_lossy(),
            ])
            .status()
            .map_err(|e| format!("Could not run tar: {e}"))?;
        if !status.success() {
            let _ = std::fs::remove_dir_all(&stage);
            return Err("Failed to extract Linux update archive.".to_string());
        }

        let extracted_dir = stage.join("lyra-linux-x86_64");
        let new_lyra = extracted_dir.join("lyra");
        if !new_lyra.is_file() {
            let _ = std::fs::remove_dir_all(&stage);
            return Err("Update archive did not contain lyra binary.".to_string());
        }
        let staged_lyra = exe_dir.join(".lyra.new");
        std::fs::copy(&new_lyra, &staged_lyra).map_err(|e| format!("Copy failed: {e}"))?;
        std::fs::set_permissions(&staged_lyra, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod failed: {e}"))?;
        std::fs::rename(&staged_lyra, &exe_path).map_err(|e| format!("Swap failed: {e}"))?;

        let new_login = extracted_dir.join("lyra-login");
        if new_login.is_file() {
            let staged_login = exe_dir.join(".lyra-login.new");
            if std::fs::copy(&new_login, &staged_login).is_ok() {
                let _ = std::fs::set_permissions(
                    &staged_login,
                    std::fs::Permissions::from_mode(0o755),
                );
                let _ = std::fs::rename(&staged_login, exe_dir.join("lyra-login"));
            }
        }
        let _ = std::fs::remove_dir_all(&stage);

        let _ = std::process::Command::new(&exe_path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();

        return Ok(InstallOutcome::Restarting(format!(
            "Updated to Lyra {} — restarting...",
            info.version
        )));
    }

    let cmd = detect_linux_system_update_command();
    Ok(InstallOutcome::SystemPackage {
        command: cmd.clone(),
        notice: format!("Update available: {cmd}"),
    })
}

#[cfg(target_os = "macos")]
async fn install_macos<F>(
    http: &reqwest::Client,
    info: &UpdateInfo,
    on_progress: F,
) -> Result<InstallOutcome, String>
where
    F: FnMut(f32) + Send,
{
    let dmg_url = if cfg!(target_arch = "aarch64") {
        info.manifest
            .platforms
            .macos_arm64
            .as_ref()
            .map(|m| m.dmg_url.as_str())
    } else {
        info.manifest
            .platforms
            .macos_x86_64
            .as_ref()
            .map(|m| m.dmg_url.as_str())
    }
    .filter(|u| !u.is_empty());

    if let Some(url) = dmg_url {
        let dl_dir = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(Path::to_path_buf))
            .unwrap_or_else(std::env::temp_dir);
        let safe_ver: String = info
            .version
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
            .collect();
        let dmg_path = dl_dir.join(format!("Lyra-{safe_ver}.dmg"));
        download_to_file(http, url, &dmg_path, on_progress).await?;
        let _ = std::process::Command::new("open").arg(&dmg_path).spawn();
        return Ok(InstallOutcome::OpenedExternal(format!(
            "Downloaded {} — drag Lyra to Applications to finish updating.",
            dmg_path.display()
        )));
    }

    let _ = std::process::Command::new("open")
        .arg(&info.release_url)
        .spawn();
    Ok(InstallOutcome::OpenedExternal(format!(
        "Opened release page for Lyra {}.",
        info.version
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_stable_and_prerelease_versions_accurately() {
        assert!(is_newer_version("0.1.0", "0.1.1"));
        assert!(is_newer_version("0.1.0", "0.2.0"));
        assert!(is_newer_version("0.1.0-nyanko.20261229", "0.1.0-nyanko.20261230"));
        assert!(is_newer_version("0.1.0-nyanko.20261230", "0.1.0"));
        assert!(is_newer_version("0.1.1", "0.2.0-nyanko.20270101"));
        assert!(is_newer_version(
            "0.2.0-nyanko.20270101",
            "0.2.0-nyanko.20270101.2"
        ));
        assert!(is_newer_version(
            "0.2.0-nyanko.20270101.2",
            "0.2.0-nyanko.20270102"
        ));
        assert!(is_newer_version("0.2.0-nyanko.20270102", "0.2.0"));
        assert!(!is_newer_version("0.1.0", "0.1.0-nyanko.20261230"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0", "v0.1.0"));
    }

    #[test]
    fn parses_markdown_release_notes_into_clean_bullets() {
        let md = "## What's Changed\n- **Silent updates** on Windows in https://github.com/ryhndastra/lyra/pull/12\n* Added `Suggested songs` to playlists\n**Full Changelog**: https://github.com/ryhndastra/lyra/compare/v0.1.0...v0.2.0\n";
        let lines = parse_release_notes(md);
        assert_eq!(
            lines,
            vec![
                "Silent updates on Windows".to_string(),
                "Added Suggested songs to playlists".to_string(),
            ]
        );
    }
}
