use std::fs;
use std::io;
use std::path::PathBuf;

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    pub dark_mode: bool,
    pub glass_mode: bool,
    pub sidebar_collapsed: bool,
    pub yt_dlp_path: String,
    pub cookies_from_browser: String,
    pub cookies_file: String,
    pub volume: f32,
    pub prefer_hls: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            dark_mode: true,
            glass_mode: true,
            sidebar_collapsed: false,
            yt_dlp_path: "yt-dlp".to_string(),
            cookies_from_browser: String::new(),
            cookies_file: String::new(),
            volume: 0.8,
            prefer_hls: false,
        }
    }
}

fn escape_toml_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn unescape_toml_str(val: &str) -> String {
    val.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(val)
        .replace("\\\"", "\"")
        .replace("\\\\", "\\")
}

impl AppConfig {
    pub fn config_path() -> Option<PathBuf> {
        ProjectDirs::from("org", "ixo", "lyra").map(|dirs| dirs.config_dir().join("config.toml"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        match fs::read_to_string(path) {
            Ok(raw) => Self::from_toml_str(&raw),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        let path = Self::config_path().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "Could not resolve config directory")
        })?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, self.to_toml_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn to_toml_string(&self) -> String {
        let escaped_path = escape_toml_str(&self.yt_dlp_path);
        let escaped_browser = escape_toml_str(self.cookies_from_browser.trim());
        let escaped_cookies_file = escape_toml_str(self.cookies_file.trim());
        let volume = self.volume.clamp(0.0, 1.0);
        format!(
            "# Lyra user configuration\ndark_mode = {}\nglass_mode = {}\nsidebar_collapsed = {}\nyt_dlp_path = \"{}\"\ncookies_from_browser = \"{}\"\ncookies_file = \"{}\"\nvolume = {:.2}\nprefer_hls = {}\n",
            self.dark_mode,
            self.glass_mode,
            self.sidebar_collapsed,
            escaped_path,
            escaped_browser,
            escaped_cookies_file,
            volume,
            self.prefer_hls
        )
    }

    pub fn from_toml_str(raw: &str) -> Self {
        let mut cfg = Self::default();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((key, val)) = trimmed.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let val = val.trim();
            match key {
                "dark_mode" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.dark_mode = b;
                    }
                }
                "glass_mode" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.glass_mode = b;
                    }
                }
                "sidebar_collapsed" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.sidebar_collapsed = b;
                    }
                }
                "yt_dlp_path" => {
                    let unquoted = unescape_toml_str(val);
                    if !unquoted.trim().is_empty() {
                        cfg.yt_dlp_path = unquoted;
                    }
                }
                "cookies_from_browser" => {
                    cfg.cookies_from_browser = unescape_toml_str(val).trim().to_string();
                }
                "cookies_file" => {
                    cfg.cookies_file = unescape_toml_str(val).trim().to_string();
                }
                "volume" => {
                    if let Ok(v) = val.parse::<f32>() {
                        cfg.volume = v.clamp(0.0, 1.0);
                    }
                }
                "prefer_hls" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.prefer_hls = b;
                    }
                }
                _ => {}
            }
        }
        cfg
    }
}

#[cfg(test)]
mod tests {
    use super::AppConfig;

    #[test]
    fn config_toml_roundtrip_preserves_fields() {
        let original = AppConfig {
            dark_mode: false,
            glass_mode: false,
            sidebar_collapsed: true,
            yt_dlp_path: "/usr/local/bin/yt-dlp".to_string(),
            cookies_from_browser: "firefox".to_string(),
            cookies_file: "/home/user/.config/lyra/cookies.txt".to_string(),
            volume: 0.65,
            prefer_hls: true,
        };
        let encoded = original.to_toml_string();
        let decoded = AppConfig::from_toml_str(&encoded);
        assert!(!decoded.dark_mode);
        assert!(!decoded.glass_mode);
        assert!(decoded.sidebar_collapsed);
        assert_eq!(decoded.yt_dlp_path, "/usr/local/bin/yt-dlp");
        assert_eq!(decoded.cookies_from_browser, "firefox");
        assert_eq!(decoded.cookies_file, "/home/user/.config/lyra/cookies.txt");
        assert!((decoded.volume - 0.65).abs() < 0.01);
        assert!(decoded.prefer_hls);
    }

    #[test]
    fn config_toml_handles_missing_or_partial_fields_gracefully() {
        let raw = "# comment\ndark_mode = false\nunknown_key = 123\nvolume = 1.8\n";
        let decoded = AppConfig::from_toml_str(raw);
        assert!(!decoded.dark_mode);
        assert!(decoded.glass_mode);
        assert!(!decoded.sidebar_collapsed);
        assert_eq!(decoded.yt_dlp_path, "yt-dlp");
        assert_eq!(decoded.cookies_from_browser, "");
        assert_eq!(decoded.cookies_file, "");
        assert!((decoded.volume - 1.0).abs() < f32::EPSILON);
    }
}
