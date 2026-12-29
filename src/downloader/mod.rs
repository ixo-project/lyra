use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::innertube::Track;
use crate::resolver::humanize_yt_dlp_error;

const INDEX_FILENAME: &str = "index.json";
const MAX_SAFE_ID_LEN: usize = 32;

/// Metadata record persisted in `<downloads_dir>/index.json` for offline playback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadEntry {
    pub video_id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_secs: Option<u32>,
    pub thumbnail_url: Option<String>,
    pub file_path: String,
    pub file_size_bytes: u64,
    pub added_unix_secs: u64,
}

impl DownloadEntry {
    pub fn to_track(&self) -> Track {
        Track {
            video_id: self.video_id.clone(),
            title: self.title.clone(),
            artists: self.artists.clone(),
            album: self.album.clone(),
            duration_secs: self.duration_secs,
            thumbnail_url: self.thumbnail_url.clone(),
            is_video: false,
        }
    }

    pub fn size_label(&self) -> String {
        format_bytes(self.file_size_bytes)
    }
}

#[derive(Debug, Clone)]
pub enum DownloadEvent {
    Status(String),
    Updated(Vec<DownloadEntry>),
}

#[derive(Debug, Clone)]
struct DownloadConfig {
    yt_dlp_path: String,
    cookies_from_browser: String,
    cookies_file: String,
}

impl DownloadConfig {
    fn normalize(yt_dlp_path: String, cookies_from_browser: String, cookies_file: String) -> Self {
        let path = yt_dlp_path.trim();
        Self {
            yt_dlp_path: if path.is_empty() {
                "yt-dlp".to_string()
            } else {
                path.to_string()
            },
            cookies_from_browser: cookies_from_browser.trim().to_string(),
            cookies_file: cookies_file.trim().to_string(),
        }
    }

    fn has_cookies(&self) -> bool {
        !self.cookies_file.is_empty() || !self.cookies_from_browser.is_empty()
    }
}

/// Validates and sanitizes a YouTube `video_id` into a portable filename stem.
pub fn sanitize_video_id(id: &str) -> Option<String> {
    let cleaned: String = id
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if cleaned.is_empty() || cleaned.len() > MAX_SAFE_ID_LEN {
        None
    } else {
        Some(cleaned)
    }
}

/// Formats byte counts cleanly for the Downloads view summary and rows.
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn humanize_download_error(stderr: &str, cookies_configured: bool) -> String {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("ffmpeg") && (lower.contains("not found") || lower.contains("install"))
        || lower.contains("ffprobe")
    {
        return "ffmpeg not found. Needed for saving offline metadata & cover art.".to_string();
    }
    humanize_yt_dlp_error(stderr, cookies_configured)
}

pub fn default_downloads_dir() -> PathBuf {
    ProjectDirs::from("org", "ixo", "lyra")
        .map(|d| d.data_local_dir().join("downloads"))
        .unwrap_or_else(|| PathBuf::from("downloads"))
}

fn load_index_from_dir(dir: &Path) -> Vec<DownloadEntry> {
    let path = dir.join(INDEX_FILENAME);
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let parsed: Vec<DownloadEntry> = serde_json::from_str(&raw).unwrap_or_default();
    parsed
        .into_iter()
        .filter(|entry| Path::new(&entry.file_path).is_file())
        .collect()
}

fn save_index_to_dir(dir: &Path, entries: &[DownloadEntry]) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("Could not create downloads folder: {e}"))?;
    let json = serde_json::to_string_pretty(entries)
        .map_err(|e| format!("Could not serialize downloads index: {e}"))?;
    let tmp = dir.join("index.json.tmp");
    let final_path = dir.join(INDEX_FILENAME);
    fs::write(&tmp, json).map_err(|e| format!("Could not write downloads index: {e}"))?;
    fs::rename(&tmp, &final_path).map_err(|e| format!("Could not finalize downloads index: {e}"))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Manages a sequential background `yt-dlp` + `ffmpeg` offline download queue and local
/// `index.json` so offline playback works with zero network and minimal peak RAM.
pub struct DownloadManager {
    dir: PathBuf,
    entries: Arc<RwLock<Vec<DownloadEntry>>>,
    queued_ids: Arc<Mutex<HashSet<String>>>,
    config: Arc<RwLock<DownloadConfig>>,
    job_tx: mpsc::UnboundedSender<Track>,
}

impl DownloadManager {
    pub fn spawn<F>(
        rt: &Handle,
        yt_dlp_path: String,
        cookies_from_browser: String,
        cookies_file: String,
        on_event: F,
    ) -> Self
    where
        F: Fn(DownloadEvent) + Send + Sync + 'static,
    {
        let dir = default_downloads_dir();
        let initial_entries = load_index_from_dir(&dir);
        let entries = Arc::new(RwLock::new(initial_entries));
        let queued_ids = Arc::new(Mutex::new(HashSet::new()));
        let config = Arc::new(RwLock::new(DownloadConfig::normalize(
            yt_dlp_path,
            cookies_from_browser,
            cookies_file,
        )));

        let (job_tx, mut job_rx) = mpsc::unbounded_channel::<Track>();
        let worker_dir = dir.clone();
        let worker_entries = Arc::clone(&entries);
        let worker_queued = Arc::clone(&queued_ids);
        let worker_cfg = Arc::clone(&config);
        let emit = Arc::new(on_event);

        rt.spawn(async move {
            while let Some(track) = job_rx.recv().await {
                let remaining = worker_queued
                    .lock()
                    .map(|g| g.len().saturating_sub(1))
                    .unwrap_or(0);
                let queue_suffix = if remaining > 0 {
                    format!(" ({remaining} more queued)")
                } else {
                    String::new()
                };
                emit(DownloadEvent::Status(format!(
                    "Saving offline: {}{queue_suffix}...",
                    track.title
                )));

                let cfg = worker_cfg
                    .read()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| {
                        DownloadConfig::normalize(String::new(), String::new(), String::new())
                    });

                match run_offline_download(&worker_dir, &cfg, &track).await {
                    Ok(entry) => {
                        let snapshot = {
                            let mut list = worker_entries
                                .write()
                                .unwrap_or_else(|e| e.into_inner());
                            list.retain(|e| e.video_id != entry.video_id);
                            list.insert(0, entry);
                            list.clone()
                        };
                        let _ = save_index_to_dir(&worker_dir, &snapshot);
                        emit(DownloadEvent::Updated(snapshot));
                        emit(DownloadEvent::Status(String::new()));
                    }
                    Err(err) => {
                        emit(DownloadEvent::Status(err));
                    }
                }

                if let Ok(mut q) = worker_queued.lock() {
                    q.remove(&track.video_id);
                }
                crate::core::mem::trim_heap();
            }
        });

        Self {
            dir,
            entries,
            queued_ids,
            config,
            job_tx,
        }
    }

    pub fn update_settings(
        &self,
        yt_dlp_path: String,
        cookies_from_browser: String,
        cookies_file: String,
    ) {
        if let Ok(mut guard) = self.config.write() {
            *guard = DownloadConfig::normalize(yt_dlp_path, cookies_from_browser, cookies_file);
        }
    }

    pub fn list_entries(&self) -> Vec<DownloadEntry> {
        self.entries
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn local_file_for(&self, video_id: &str) -> Option<PathBuf> {
        let guard = self.entries.read().ok()?;
        let entry = guard.iter().find(|e| e.video_id == video_id)?;
        let path = PathBuf::from(&entry.file_path);
        path.is_file().then_some(path)
    }

    pub fn is_queued_or_saved(&self, video_id: &str) -> bool {
        if self.local_file_for(video_id).is_some() {
            return true;
        }
        self.queued_ids
            .lock()
            .map(|g| g.contains(video_id))
            .unwrap_or(false)
    }

    pub fn enqueue(&self, track: Track) -> bool {
        if self.is_queued_or_saved(&track.video_id) {
            return false;
        }
        if sanitize_video_id(&track.video_id).is_none() {
            return false;
        }
        if let Ok(mut q) = self.queued_ids.lock()
            && !q.insert(track.video_id.clone())
        {
            return false;
        }
        self.job_tx.send(track).is_ok()
    }

    pub fn remove(&self, video_id: &str) -> Result<Vec<DownloadEntry>, String> {
        let (removed_path, snapshot) = {
            let mut list = self.entries.write().unwrap_or_else(|e| e.into_inner());
            let path = list
                .iter()
                .find(|e| e.video_id == video_id)
                .map(|e| PathBuf::from(&e.file_path));
            list.retain(|e| e.video_id != video_id);
            (path, list.clone())
        };
        if let Some(path) = removed_path
            && path.exists()
        {
            let _ = fs::remove_file(path);
        }
        save_index_to_dir(&self.dir, &snapshot)?;
        Ok(snapshot)
    }
}

async fn check_ffmpeg_installed() -> Result<(), String> {
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-version").kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    match cmd.output().await
    {
        Ok(out) if out.status.success() => Ok(()),
        Ok(_) => Err("ffmpeg not found. Needed for saving offline metadata & cover art.".to_string()),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            Err("ffmpeg not found. Needed for saving offline metadata & cover art.".to_string())
        }
        Err(err) => Err(format!("Could not invoke ffmpeg: {err}")),
    }
}

async fn run_offline_download(
    dir: &Path,
    cfg: &DownloadConfig,
    track: &Track,
) -> Result<DownloadEntry, String> {
    let safe_id = sanitize_video_id(&track.video_id)
        .ok_or_else(|| "Invalid track ID for offline download.".to_string())?;
    check_ffmpeg_installed().await?;
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| format!("Could not create downloads folder: {e}"))?;

    let out_template = dir.join(format!("{safe_id}.%(ext)s"));
    let out_template_str = out_template.to_string_lossy().to_string();
    let watch_url = format!("https://music.youtube.com/watch?v={safe_id}");

    // Target M4A (AAC-LC) so symphonia decodes locally in pure Rust with instant seeking
    // and embedded metadata + square cover art.
    let mut args: Vec<&str> = vec!["--ignore-config", "--no-playlist", "--no-warnings"];
    if !cfg.cookies_file.is_empty() {
        args.push("--cookies");
        args.push(&cfg.cookies_file);
    } else if !cfg.cookies_from_browser.is_empty() {
        args.push("--cookies-from-browser");
        args.push(&cfg.cookies_from_browser);
    }
    args.extend([
        "-f",
        "bestaudio[ext=m4a]/bestaudio[acodec^=mp4a]/bestaudio",
        "--extract-audio",
        "--audio-format",
        "m4a",
        "--embed-metadata",
        "--embed-thumbnail",
        "--convert-thumbnails",
        "jpg",
        "-o",
        &out_template_str,
        &watch_url,
    ]);

    let mut cmd = Command::new(&cfg.yt_dlp_path);
    cmd.args(&args).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let output = cmd
        .output()
        .await
        .map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                "yt-dlp not found. Install it or set its path in Settings.".to_string()
            } else {
                format!("Download failed: {err}")
            }
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(humanize_download_error(&stderr, cfg.has_cookies()));
    }

    let final_path = ["m4a", "mp3", "ogg"]
        .into_iter()
        .map(|ext| dir.join(format!("{safe_id}.{ext}")))
        .find(|p| p.is_file())
        .ok_or_else(|| "Download completed but output audio file was not found.".to_string())?;

    let meta = tokio::fs::metadata(&final_path)
        .await
        .map_err(|e| format!("Could not read saved file size: {e}"))?;
    if meta.len() == 0 {
        let _ = tokio::fs::remove_file(&final_path).await;
        return Err("Downloaded file was empty.".to_string());
    }

    Ok(DownloadEntry {
        video_id: track.video_id.clone(),
        title: track.title.clone(),
        artists: track.artists.clone(),
        album: track.album.clone(),
        duration_secs: track.duration_secs,
        thumbnail_url: track.thumbnail_url.clone(),
        file_path: final_path.to_string_lossy().to_string(),
        file_size_bytes: meta.len(),
        added_unix_secs: now_unix_secs(),
    })
}

#[cfg(test)]
mod tests {
    use super::{DownloadEntry, format_bytes, humanize_download_error, sanitize_video_id};

    #[test]
    fn sanitizes_video_ids_and_formats_sizes() {
        assert_eq!(sanitize_video_id("dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(sanitize_video_id("../evil/id").as_deref(), Some("evilid"));
        assert_eq!(sanitize_video_id("///"), None);

        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(4096), "4 KB");
        assert_eq!(format_bytes(3 * 1024 * 1024 + 512 * 1024), "3.5 MB");
    }

    #[test]
    fn roundtrips_download_index_json_and_humanizes_ffmpeg_error() {
        let entry = DownloadEntry {
            video_id: "vid_123".to_string(),
            title: "Midnight Cafe".to_string(),
            artists: vec!["Lo-Fi Cat".to_string()],
            album: Some("Warm Tape".to_string()),
            duration_secs: Some(198),
            thumbnail_url: Some("https://img.example/cover.jpg".to_string()),
            file_path: "/tmp/vid_123.m4a".to_string(),
            file_size_bytes: 3_400_000,
            added_unix_secs: 1_700_000_000,
        };
        let encoded = serde_json::to_string(&vec![entry.clone()]).expect("serialize");
        let decoded: Vec<DownloadEntry> = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, vec![entry.clone()]);
        assert_eq!(entry.to_track().video_id, "vid_123");

        let msg = humanize_download_error("ERROR: ffprobe and ffmpeg not found.", false);
        assert_eq!(
            msg,
            "ffmpeg not found. Needed for saving offline metadata & cover art."
        );
    }
}
