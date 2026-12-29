pub mod cache;
pub mod innertube_player;

use std::fmt;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use tokio::process::Command;

use crate::innertube::InnertubeClient;
pub use cache::{DEFAULT_STREAM_TTL, ResolvedStream, StreamCache};

/// Prioritize direct progressive HTTPS AAC-LC (mp4a.40.2) / M4A / Vorbis / MP3 streams
/// so symphonia decodes in pure safe Rust and never receives HLS .m3u8 text manifests.
const FORMAT_SELECTOR: &str = "bestaudio[protocol=https][acodec=mp4a.40.2]/bestaudio[protocol=https][ext=m4a][abr>=96]/bestaudio[protocol=https][acodec=vorbis]/bestaudio[protocol=https][acodec=mp3]/bestaudio[protocol=https][ext=m4a]/bestaudio[protocol=http][ext=m4a]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolverError {
    BinaryNotFound,
    ExecutionFailed(String),
    EmptyOutput,
    DirectUnavailable,
}

impl fmt::Display for ResolverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BinaryNotFound => {
                write!(f, "yt-dlp not found. Install it or set its path in Settings.")
            }
            Self::ExecutionFailed(msg) => write!(f, "yt-dlp failed: {msg}"),
            Self::EmptyOutput => write!(f, "yt-dlp returned no playable direct audio stream URL."),
            Self::DirectUnavailable => write!(f, "Direct stream unavailable; falling back to yt-dlp."),
        }
    }
}

impl std::error::Error for ResolverError {}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolverConfig {
    yt_dlp_path: String,
    cookies_from_browser: String,
    cookies_file: String,
}

impl ResolverConfig {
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

pub struct StreamResolver {
    http: reqwest::Client,
    innertube: Option<Arc<InnertubeClient>>,
    cache: Arc<StreamCache<ResolverError>>,
    config: Arc<RwLock<ResolverConfig>>,
    /// Latched to `true` after the first progressive HTTP 403 (e.g. YouTube's 1 MiB cutoff)
    /// so subsequent tracks go straight to VISIONOS HLS `itag=234` with zero 403s.
    prefer_hls: Arc<AtomicBool>,
}

impl StreamResolver {
    pub fn new(
        http: reqwest::Client,
        innertube: Option<Arc<InnertubeClient>>,
        yt_dlp_path: String,
        cookies_from_browser: String,
        cookies_file: String,
        initial_prefer_hls: bool,
    ) -> Self {
        Self {
            http,
            innertube,
            cache: Arc::new(StreamCache::new()),
            config: Arc::new(RwLock::new(ResolverConfig::normalize(
                yt_dlp_path,
                cookies_from_browser,
                cookies_file,
            ))),
            prefer_hls: Arc::new(AtomicBool::new(initial_prefer_hls)),
        }
    }

    pub fn prefer_hls(&self) -> bool {
        self.prefer_hls.load(Ordering::Relaxed)
    }

    pub fn set_prefer_hls(&self, prefer: bool) {
        let prev = self.prefer_hls.swap(prefer, Ordering::Relaxed);
        if prev != prefer {
            self.cache.clear();
        }
    }

    pub fn update_settings(
        &self,
        yt_dlp_path: String,
        cookies_from_browser: String,
        cookies_file: String,
    ) {
        let next = ResolverConfig::normalize(yt_dlp_path, cookies_from_browser, cookies_file);
        let changed = if let Ok(mut guard) = self.config.write() {
            if *guard != next {
                *guard = next;
                true
            } else {
                false
            }
        } else {
            false
        };
        if changed {
            self.cache.clear();
        }
    }

    fn current_config(&self) -> ResolverConfig {
        self.config
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| ResolverConfig::normalize(String::new(), String::new(), String::new()))
    }

    fn current_visitor_data(&self) -> String {
        self.innertube
            .as_deref()
            .map(InnertubeClient::visitor_data)
            .unwrap_or_default()
    }

    /// Fast-path direct InnerTube `/player` resolution using the shared HTTP client
    /// (progressive or VISIONOS HLS `itag=234` once a 1 MiB 403 is observed),
    /// falling back automatically to `yt-dlp` if the track requires cipher/auth.
    pub async fn resolve(&self, video_id: &str) -> Result<ResolvedStream, ResolverError> {
        let http = self.http.clone();
        let visitor_data = self.current_visitor_data();
        let prefer_hls = self.prefer_hls.load(Ordering::Relaxed);
        let cfg = self.current_config();
        let cfg_fallback = cfg.clone();
        let vid = video_id.to_string();
        let watch_url = format!("https://music.youtube.com/watch?v={video_id}");
        let watch_url_fallback = watch_url.clone();
        let first = self
            .cache
            .resolve_single_flight(video_id, || async move {
                let fast = if prefer_hls {
                    match innertube_player::resolve_hls_direct(&http, &vid, &visitor_data).await {
                        Ok(s) => Ok(s),
                        Err(_) => innertube_player::resolve_direct(&http, &vid, &visitor_data).await,
                    }
                } else {
                    match innertube_player::resolve_direct(&http, &vid, &visitor_data).await {
                        Ok(s) => Ok(s),
                        Err(_) => {
                            innertube_player::resolve_hls_direct(&http, &vid, &visitor_data).await
                        }
                    }
                };
                match fast {
                    Ok(stream) => Ok(stream),
                    Err(reason) => {
                        eprintln!(
                            "[lyra-resolver] direct player fallback to yt-dlp for {vid}: {reason}"
                        );
                        spawn_yt_dlp(&cfg, &watch_url, false).await
                    }
                }
            })
            .await;

        // If we joined an in-flight hover prefetch that found no direct format, fall back to yt-dlp.
        if matches!(first, Err(ResolverError::DirectUnavailable)) {
            return self
                .cache
                .resolve_single_flight(video_id, || async move {
                    spawn_yt_dlp(&cfg_fallback, &watch_url_fallback, false).await
                })
                .await;
        }
        first
    }

    /// Lightweight hover/browse prefetch using only the Rust InnerTube `/player` fast-path
    /// (never spawns `yt-dlp`). Joins the same single-flight cache if clicked immediately,
    /// and pre-warms HLS segment 0 (~80 KB) so playback starts with zero network wait.
    pub async fn prefetch_fast(&self, video_id: &str) {
        let http = self.http.clone();
        let visitor_data = self.current_visitor_data();
        let prefer_hls = self.prefer_hls.load(Ordering::Relaxed);
        let vid = video_id.to_string();
        let resolved = self
            .cache
            .resolve_single_flight(video_id, || async move {
                let fast = if prefer_hls {
                    innertube_player::resolve_hls_direct(&http, &vid, &visitor_data).await
                } else {
                    innertube_player::resolve_direct(&http, &vid, &visitor_data).await
                };
                fast.map_err(|_| ResolverError::DirectUnavailable)
            })
            .await;

        if let Ok(stream) = resolved
            && stream.first_segment.is_none()
            && let Some(first_url) = stream
                .hls_segments
                .as_deref()
                .and_then(|segs| segs.first())
                .map(|seg| seg.url.as_str())
            && let Some(bytes) = innertube_player::prefetch_first_hls_segment(
                &self.http,
                first_url,
                &stream.headers,
            )
            .await
        {
            self.cache.attach_first_segment(video_id, bytes);
        }
    }

    /// Evicts a stale cached URL after HTTP 403, latches `prefer_hls = true` to bypass
    /// YouTube's 1 MiB progressive cutoff via VISIONOS HLS `itag=234`, and falls back to
    /// `yt-dlp --check-formats` only if HLS is unavailable.
    pub async fn refresh_after_403(&self, video_id: &str) -> Result<ResolvedStream, ResolverError> {
        self.cache.invalidate(video_id);
        self.prefer_hls.store(true, Ordering::Relaxed);
        let http = self.http.clone();
        let visitor_data = self.current_visitor_data();
        let cfg = self.current_config();
        let vid = video_id.to_string();
        let watch_url = format!("https://music.youtube.com/watch?v={video_id}");
        self.cache
            .resolve_single_flight(video_id, || async move {
                match innertube_player::resolve_hls_direct(&http, &vid, &visitor_data).await {
                    Ok(stream) => {
                        eprintln!("[lyra-resolver] switched to VISIONOS HLS itag=234 for {vid}");
                        Ok(stream)
                    }
                    Err(reason) => {
                        eprintln!(
                            "[lyra-resolver] HLS recovery failed for {vid} ({reason}); using yt-dlp --check-formats"
                        );
                        spawn_yt_dlp(&cfg, &watch_url, true).await
                    }
                }
            })
            .await
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedYtDlp {
    pub url: String,
    pub ext: Option<String>,
    pub headers: Vec<(String, String)>,
}

pub fn parse_yt_dlp_output(stdout: &str) -> Result<ParsedYtDlp, ResolverError> {
    let lines: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    let url_idx = lines
        .iter()
        .position(|line| line.starts_with("http://") || line.starts_with("https://"))
        .ok_or(ResolverError::EmptyOutput)?;

    let url = lines[url_idx].to_string();
    if url.contains(".m3u8") || url.contains("/hls_playlist/") {
        return Err(ResolverError::ExecutionFailed(
            "yt-dlp returned an HLS playlist instead of a direct audio stream.".to_string(),
        ));
    }

    let ext = lines
        .get(url_idx + 1)
        .copied()
        .filter(|s| !s.is_empty() && *s != "NA" && !s.starts_with('{'))
        .map(ToString::to_string);

    let mut headers = Vec::new();
    if let Some(json_line) = lines.iter().skip(url_idx + 1).find(|l| l.starts_with('{'))
        && let Ok(map) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(json_line)
    {
        for (k, v) in map {
            if let Some(val) = v.as_str() {
                headers.push((k, val.to_string()));
            }
        }
    }

    Ok(ParsedYtDlp { url, ext, headers })
}

pub fn humanize_yt_dlp_error(stderr: &str, cookies_configured: bool) -> String {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("not a bot") || lower.contains("use --cookies-from-browser") {
        if cookies_configured {
            return "YouTube still asked for verification with the configured cookies. Try another signed-in browser or refresh cookies.txt in Settings."
                .to_string();
        }
        return "YouTube asked for bot verification on this track. Open Settings -> YouTube Cookies and select your browser (firefox, brave, chromium, etc.) or set a cookies.txt file."
            .to_string();
    }

    let first_error = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Unknown yt-dlp error");

    // Strip verbose GitHub wiki URLs so the notice banner stays concise and readable.
    let cleaned = first_error
        .split("See  https://github.com/yt-dlp")
        .next()
        .unwrap_or(first_error)
        .split("See https://github.com/yt-dlp")
        .next()
        .unwrap_or(first_error)
        .trim()
        .trim_end_matches('.');

    if cleaned.is_empty() {
        "Unable to resolve audio stream for this track.".to_string()
    } else {
        format!("{cleaned}.")
    }
}

fn build_yt_dlp_args<'a>(
    cfg: &'a ResolverConfig,
    watch_url: &'a str,
    check_formats: bool,
) -> Vec<&'a str> {
    let mut args: Vec<&str> = vec!["--ignore-config", "--no-playlist", "--no-warnings"];

    if check_formats {
        args.push("--check-formats");
    }

    if !cfg.cookies_file.is_empty() {
        args.push("--cookies");
        args.push(&cfg.cookies_file);
    } else if !cfg.cookies_from_browser.is_empty() {
        args.push("--cookies-from-browser");
        args.push(&cfg.cookies_from_browser);
    }

    args.extend([
        "-f",
        FORMAT_SELECTOR,
        "--print",
        "%(url)s\n%(ext)s\n%(http_headers)j",
        watch_url,
    ]);
    args
}

async fn spawn_yt_dlp(
    cfg: &ResolverConfig,
    watch_url: &str,
    check_formats: bool,
) -> Result<ResolvedStream, ResolverError> {
    let args = build_yt_dlp_args(cfg, watch_url, check_formats);

    let mut cmd = Command::new(&cfg.yt_dlp_path);
    cmd.args(&args).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let output = cmd
        .output()
        .await
        .map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                ResolverError::BinaryNotFound
            } else {
                ResolverError::ExecutionFailed(err.to_string())
            }
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let msg = if stderr.is_empty() {
            format!("exit status {}", output.status)
        } else {
            humanize_yt_dlp_error(&stderr, cfg.has_cookies())
        };
        return Err(ResolverError::ExecutionFailed(msg));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = parse_yt_dlp_output(&stdout)?;

    Ok(ResolvedStream {
        url: parsed.url,
        ext: parsed.ext,
        headers: parsed.headers,
        mime_type: None,
        bitrate_kbps: None,
        content_length: None,
        duration_secs: None,
        hls_segments: None,
        first_segment: None,
        expires_at: Instant::now() + DEFAULT_STREAM_TTL,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        ResolverConfig, build_yt_dlp_args, humanize_yt_dlp_error, parse_yt_dlp_output,
    };

    #[test]
    fn builds_yt_dlp_args_with_optional_check_formats() {
        let cfg = ResolverConfig::normalize("yt-dlp".into(), "firefox".into(), String::new());
        let fast = build_yt_dlp_args(&cfg, "https://music.youtube.com/watch?v=abc", false);
        assert!(!fast.contains(&"--check-formats"));
        assert!(fast.contains(&"--cookies-from-browser"));

        let retry = build_yt_dlp_args(&cfg, "https://music.youtube.com/watch?v=abc", true);
        assert!(retry.contains(&"--check-formats"));
    }

    #[test]
    fn parses_yt_dlp_url_ext_and_headers() {
        let sample = "https://rr1.googlevideo.com/videoplayback?itag=140\nm4a\n{\"User-Agent\":\"Mozilla/5.0\",\"Accept\":\"*/*\"}\n";
        let parsed = parse_yt_dlp_output(sample).expect("should parse");
        assert_eq!(parsed.url, "https://rr1.googlevideo.com/videoplayback?itag=140");
        assert_eq!(parsed.ext.as_deref(), Some("m4a"));
        assert!(
            parsed
                .headers
                .iter()
                .any(|(k, v)| k == "User-Agent" && v == "Mozilla/5.0")
        );
    }

    #[test]
    fn rejects_hls_m3u8_playlist_urls() {
        let hls = "https://manifest.googlevideo.com/api/manifest/hls_playlist/index.m3u8\nm4a\n{}\n";
        assert!(parse_yt_dlp_output(hls).is_err());
    }

    #[test]
    fn humanizes_bot_check_error_without_raw_wiki_urls() {
        let raw = "ERROR: [youtube] a_1tA0bpDQs: Sign in to confirm you\u{2019}re not a bot. Use --cookies-from-browser or --cookies for the authentication. See https://github.com/yt-dlp/yt-dlp/wiki/FAQ";
        let msg = humanize_yt_dlp_error(raw, false);
        assert!(msg.contains("Settings"));
        assert!(!msg.contains("github.com"));

        let msg_with_cookies = humanize_yt_dlp_error(raw, true);
        assert!(msg_with_cookies.contains("Settings"));
        assert!(!msg_with_cookies.contains("github.com"));
    }
}
