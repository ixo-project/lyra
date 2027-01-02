use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;

use directories::ProjectDirs;

/// Low-end device threshold: <= 4 logical CPU threads or <= 4 GB total RAM.
const LOW_END_MAX_THREADS: usize = 4;
const LOW_END_MAX_RAM_MB: u64 = 4096;

#[cfg(target_os = "linux")]
fn total_system_ram_mb() -> Option<u64> {
    let raw = fs::read_to_string("/proc/meminfo").ok()?;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb / 1024);
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn total_system_ram_mb() -> Option<u64> {
    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut mem = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    // SAFETY: `mem` has `dw_length` initialized to `size_of::<MemoryStatusEx>()` as required by
    // Win32 `GlobalMemoryStatusEx`.
    let ok = unsafe { GlobalMemoryStatusEx(&mut mem) };
    (ok != 0 && mem.ull_total_phys > 0).then_some(mem.ull_total_phys / (1024 * 1024))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn total_system_ram_mb() -> Option<u64> {
    None
}

fn detected_hardware() -> (usize, Option<u64>) {
    static HW: OnceLock<(usize, Option<u64>)> = OnceLock::new();
    *HW.get_or_init(|| {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let ram_mb = total_system_ram_mb();
        (threads, ram_mb)
    })
}

pub fn is_low_end_hardware(cpu_threads: usize, ram_mb: Option<u64>) -> bool {
    cpu_threads <= LOW_END_MAX_THREADS || ram_mb.is_some_and(|mb| mb <= LOW_END_MAX_RAM_MB)
}

/// Returns `true` when running on a modest/low-end device (<= 4 CPU threads or <= 4 GB RAM),
/// used once to pick lighter default visual settings (instant scroll & compact covers).
pub fn is_low_end_device() -> bool {
    let (threads, ram_mb) = detected_hardware();
    is_low_end_hardware(threads, ram_mb)
}

/// Short human-readable summary of auto-detected hardware tier for Settings > Appearance.
pub fn device_profile_summary() -> String {
    let (threads, ram_mb) = detected_hardware();
    let low_end = is_low_end_hardware(threads, ram_mb);
    let tier = if low_end {
        "Low-end mode (smooth scroll & HD covers default OFF)"
    } else {
        "Standard mode (smooth scroll & HD covers default ON)"
    };
    match ram_mb {
        Some(mb) if mb >= 1024 => {
            let gb = ((mb as f64) / 1024.0).round() as u64;
            format!("Auto-detected: {threads} threads, {gb} GB RAM — {tier}")
        }
        Some(mb) => format!("Auto-detected: {threads} threads, {mb} MB RAM — {tier}"),
        None => format!("Auto-detected: {threads} threads — {tier}"),
    }
}
use serde::{Deserialize, Serialize};

pub const DEFAULT_DISCORD_CLIENT_ID: &str = "463151177836658699";
pub const DEFAULT_DISCORD_APP_NAME_MODE: &str = "lyra";
pub const DEFAULT_DISCORD_CUSTOM_APP_NAME: &str = "Lyra";
pub const DEFAULT_DISCORD_STATUS_TEXT: &str = "title_artist";
pub const DEFAULT_DISCORD_LOGO_URL: &str =
    "https://raw.githubusercontent.com/ryhndastra/lyra/main/ui/assets/cat_mascot.png?v=kuro2";

/// Recognizes previous built-in default Discord logo URLs (pre-Kuro ginger mascot / legacy repo)
/// so existing `config.toml` files automatically upgrade to the fresh IXO Kuro icon and bypass
/// Discord's external-asset CDN cache, while preserving custom user URLs untouched.
fn is_legacy_default_discord_logo_url(url: &str) -> bool {
    let base = url.split('?').next().unwrap_or(url).trim_end_matches('/');
    matches!(
        base,
        "https://raw.githubusercontent.com/ixo-project/lyra/main/ui/assets/cat_mascot.png"
            | "https://raw.githubusercontent.com/ryhndastra/lyra/main/ui/assets/cat_mascot.png"
    )
}
pub const DEFAULT_NAV_LAYOUT: &str = "sidebar";
pub const DEFAULT_APP_ICON_PACK: &str = "kuro";
pub const DEFAULT_ISLAND_POSITION: &str = "top_center";
pub const DEFAULT_ISLAND_THEME: &str = "nyanko";
pub const DEFAULT_ISLAND_GLASS_STYLE: &str = "frosted";
pub const DEFAULT_ISLAND_BLUR_MODE: &str = "frosted";
pub const DEFAULT_ISLAND_GAME_MODE: &str = "hide";
pub const DEFAULT_ISLAND_OPACITY: f32 = 0.82;
pub const DEFAULT_ISLAND_SCALE: f32 = 1.0;
pub const DEFAULT_AUTO_DUCK_LEVEL: f32 = 0.25;
pub const DEFAULT_AUTO_DUCK_MODE: &str = "voice_and_media";
pub const DEFAULT_CROSSFADE_SECS: u8 = 0;
pub const DEFAULT_PET_COAT: &str = "kuro";
pub const DEFAULT_PET_MODE: &str = "roam";
pub const DEFAULT_PET_CORNER: &str = "bottom_right";
pub const DEFAULT_PET_SIZE: &str = "medium";

pub fn normalize_crossfade_secs(secs: u8) -> u8 {
    match secs {
        0 => 0,
        1..=3 => 3,
        4 => 4,
        _ => 5,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoVibeRule {
    pub app_match: String,
    pub playlist_id: String,
    pub playlist_title: String,
    pub shuffle: bool,
}

pub fn normalize_auto_duck_mode(raw: &str) -> String {
    match raw.trim() {
        "voice_and_media" | "voice_only" => raw.trim().to_string(),
        _ => DEFAULT_AUTO_DUCK_MODE.to_string(),
    }
}

pub fn clamp_auto_duck_level(val: f32) -> f32 {
    if val.is_finite() {
        val.clamp(0.05, 0.75)
    } else {
        DEFAULT_AUTO_DUCK_LEVEL
    }
}

pub fn normalize_pet_coat(raw: &str) -> String {
    match raw.trim() {
        "kuro" | "ginger" | "mochi" => raw.trim().to_string(),
        _ => DEFAULT_PET_COAT.to_string(),
    }
}

pub fn normalize_pet_mode(raw: &str) -> String {
    match raw.trim() {
        "roam" | "corner" => raw.trim().to_string(),
        _ => DEFAULT_PET_MODE.to_string(),
    }
}

pub fn normalize_pet_corner(raw: &str) -> String {
    match raw.trim() {
        "bottom_right" | "bottom_left" => raw.trim().to_string(),
        _ => DEFAULT_PET_CORNER.to_string(),
    }
}

pub fn normalize_pet_size(raw: &str) -> String {
    match raw.trim() {
        "small" | "medium" | "large" => raw.trim().to_string(),
        _ => DEFAULT_PET_SIZE.to_string(),
    }
}

pub fn normalize_app_icon_pack(raw: &str) -> String {
    match raw.trim() {
        "kuro" | "ginger" | "classic" => raw.trim().to_string(),
        _ => DEFAULT_APP_ICON_PACK.to_string(),
    }
}

pub fn normalize_island_game_mode(raw: &str) -> String {
    match raw.trim() {
        "hide" | "summon" | "always" => raw.trim().to_string(),
        _ => DEFAULT_ISLAND_GAME_MODE.to_string(),
    }
}

pub fn normalize_island_position(raw: &str) -> String {
    match raw.trim() {
        "top_center" | "top_right" | "bottom_center" | "bottom_right" | "bottom_left" => {
            raw.trim().to_string()
        }
        _ => DEFAULT_ISLAND_POSITION.to_string(),
    }
}

pub fn normalize_island_theme(raw: &str) -> String {
    match raw.trim() {
        "nyanko" | "cyber" | "vinyl" | "minimal" => raw.trim().to_string(),
        "kuro" => "cyber".to_string(),
        "sakura" | "aeri" => "vinyl".to_string(),
        _ => DEFAULT_ISLAND_THEME.to_string(),
    }
}

pub fn normalize_island_glass_style(raw: &str) -> String {
    match raw.trim() {
        "solid" | "frosted" | "clear" => raw.trim().to_string(),
        _ => DEFAULT_ISLAND_GLASS_STYLE.to_string(),
    }
}

pub fn normalize_island_blur_mode(raw: &str) -> String {
    match raw.trim() {
        "off" | "soft" | "frosted" => raw.trim().to_string(),
        _ => DEFAULT_ISLAND_BLUR_MODE.to_string(),
    }
}

pub fn clamp_island_opacity(val: f32) -> f32 {
    if val.is_finite() {
        val.clamp(0.40, 1.0)
    } else {
        DEFAULT_ISLAND_OPACITY
    }
}

pub fn clamp_island_scale(val: f32) -> f32 {
    if val.is_finite() {
        (val.clamp(0.70, 1.30) * 100.0).round() / 100.0
    } else {
        DEFAULT_ISLAND_SCALE
    }
}

pub fn normalize_nav_layout(raw: &str) -> String {
    match raw.trim() {
        "sidebar" | "rail" | "topbar" => raw.trim().to_string(),
        _ => DEFAULT_NAV_LAYOUT.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    pub dark_mode: bool,
    pub glass_mode: bool,
    pub sidebar_collapsed: bool,
    pub nav_layout: String,
    pub app_icon_pack: String,
    pub dynamic_color: bool,
    pub cat_icons: bool,
    pub hq_thumbnails: bool,
    pub smooth_scrolling: bool,
    pub yt_dlp_path: String,
    pub cookies_from_browser: String,
    pub cookies_file: String,
    pub account_page_id: String,
    pub volume: f32,
    pub prefer_hls: bool,
    pub autoplay_enabled: bool,
    pub crossfade_secs: u8,
    pub auto_vibe_enabled: bool,
    pub auto_vibe_rules: Vec<AutoVibeRule>,
    pub auto_duck_enabled: bool,
    pub auto_duck_level: f32,
    pub auto_duck_mode: String,
    pub lyrics_autoscroll: bool,
    pub lyrics_show_instrumental: bool,
    pub lyrics_romanize: bool,
    pub close_to_tray: bool,
    pub island_enabled: bool,
    pub island_floating: bool,
    pub island_smart_hide: bool,
    pub island_game_mode: String,
    pub island_hotkey: String,
    pub island_track_peek: bool,
    pub island_game_click_through: bool,
    pub island_auto_hide_paused: bool,
    pub island_position: String,
    pub island_theme: String,
    pub island_glass_style: String,
    pub island_opacity: f32,
    pub island_scale: f32,
    pub island_blur_mode: String,
    pub island_x: Option<i32>,
    pub island_y: Option<i32>,
    pub pet_enabled: bool,
    pub pet_coat: String,
    pub pet_mode: String,
    pub pet_corner: String,
    pub pet_size: String,
    pub pet_hide_in_games: bool,
    pub pet_click_through: bool,
    pub remote_enabled: bool,
    pub remote_port: u16,
    pub remote_token: String,
    pub discord_rpc_enabled: bool,
    pub discord_show_paused: bool,
    pub discord_hide_details: bool,
    pub discord_show_logo: bool,
    pub discord_logo_url: String,
    pub discord_show_button: bool,
    pub discord_app_name_mode: String,
    pub discord_custom_app_name: String,
    pub discord_status_text: String,
    pub discord_client_id: String,
    pub pinned_playlist_ids: Vec<String>,
    pub hidden_sidebar_playlist_ids: Vec<String>,
    pub disliked_track_ids: Vec<String>,
    pub hidden_track_ids: Vec<String>,
    pub hidden_artists: Vec<String>,
    pub auto_check_updates: bool,
    pub update_channel: String,
    pub last_seen_version: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        let low_end = is_low_end_device();
        Self {
            dark_mode: true,
            glass_mode: true,
            sidebar_collapsed: false,
            nav_layout: DEFAULT_NAV_LAYOUT.to_string(),
            app_icon_pack: DEFAULT_APP_ICON_PACK.to_string(),
            dynamic_color: true,
            cat_icons: true,
            hq_thumbnails: !low_end,
            smooth_scrolling: !low_end,
            yt_dlp_path: "yt-dlp".to_string(),
            cookies_from_browser: String::new(),
            cookies_file: String::new(),
            account_page_id: String::new(),
            volume: 0.8,
            prefer_hls: false,
            autoplay_enabled: true,
            crossfade_secs: DEFAULT_CROSSFADE_SECS,
            auto_vibe_enabled: false,
            auto_vibe_rules: Vec::new(),
            auto_duck_enabled: false,
            auto_duck_level: DEFAULT_AUTO_DUCK_LEVEL,
            auto_duck_mode: DEFAULT_AUTO_DUCK_MODE.to_string(),
            lyrics_autoscroll: true,
            lyrics_show_instrumental: true,
            lyrics_romanize: false,
            close_to_tray: true,
            island_enabled: false,
            island_floating: false,
            island_smart_hide: true,
            island_game_mode: DEFAULT_ISLAND_GAME_MODE.to_string(),
            island_hotkey: crate::integrations::hotkey::DEFAULT_ISLAND_HOTKEY.to_string(),
            island_track_peek: true,
            island_game_click_through: false,
            island_auto_hide_paused: false,
            island_position: DEFAULT_ISLAND_POSITION.to_string(),
            island_theme: DEFAULT_ISLAND_THEME.to_string(),
            island_glass_style: DEFAULT_ISLAND_GLASS_STYLE.to_string(),
            island_opacity: DEFAULT_ISLAND_OPACITY,
            island_scale: DEFAULT_ISLAND_SCALE,
            island_blur_mode: DEFAULT_ISLAND_BLUR_MODE.to_string(),
            island_x: None,
            island_y: None,
            pet_enabled: false,
            pet_coat: DEFAULT_PET_COAT.to_string(),
            pet_mode: DEFAULT_PET_MODE.to_string(),
            pet_corner: DEFAULT_PET_CORNER.to_string(),
            pet_size: DEFAULT_PET_SIZE.to_string(),
            pet_hide_in_games: true,
            pet_click_through: false,
            remote_enabled: false,
            remote_port: crate::integrations::remote::DEFAULT_REMOTE_PORT,
            remote_token: String::new(),
            discord_rpc_enabled: true,
            discord_show_paused: false,
            discord_hide_details: false,
            discord_show_logo: true,
            discord_logo_url: DEFAULT_DISCORD_LOGO_URL.to_string(),
            discord_show_button: true,
            discord_app_name_mode: DEFAULT_DISCORD_APP_NAME_MODE.to_string(),
            discord_custom_app_name: DEFAULT_DISCORD_CUSTOM_APP_NAME.to_string(),
            discord_status_text: DEFAULT_DISCORD_STATUS_TEXT.to_string(),
            discord_client_id: DEFAULT_DISCORD_CLIENT_ID.to_string(),
            pinned_playlist_ids: Vec::new(),
            hidden_sidebar_playlist_ids: Vec::new(),
            disliked_track_ids: Vec::new(),
            hidden_track_ids: Vec::new(),
            hidden_artists: Vec::new(),
            auto_check_updates: true,
            update_channel: crate::core::updater::default_update_channel().to_string(),
            last_seen_version: String::new(),
        }
    }
}

fn encode_toml_list(items: &[String]) -> String {
    let joined = items
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('|', " "))
        .collect::<Vec<_>>()
        .join("|");
    escape_toml_str(&joined)
}

fn decode_toml_list(val: &str) -> Vec<String> {
    let raw = unescape_toml_str(val);
    raw.split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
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

fn normalize_app_name_mode(raw: &str) -> String {
    match raw.trim() {
        "lyra" | "title" | "artist" | "ytm" | "custom" => raw.trim().to_string(),
        _ => DEFAULT_DISCORD_APP_NAME_MODE.to_string(),
    }
}

fn normalize_status_text_mode(raw: &str) -> String {
    match raw.trim() {
        "title_artist" | "title" | "artist" | "app" => raw.trim().to_string(),
        _ => DEFAULT_DISCORD_STATUS_TEXT.to_string(),
    }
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

    pub fn reset_discord_defaults(&mut self) {
        self.discord_rpc_enabled = true;
        self.discord_show_paused = false;
        self.discord_hide_details = false;
        self.discord_show_logo = true;
        self.discord_logo_url = DEFAULT_DISCORD_LOGO_URL.to_string();
        self.discord_show_button = true;
        self.discord_app_name_mode = DEFAULT_DISCORD_APP_NAME_MODE.to_string();
        self.discord_custom_app_name = DEFAULT_DISCORD_CUSTOM_APP_NAME.to_string();
        self.discord_status_text = DEFAULT_DISCORD_STATUS_TEXT.to_string();
        self.discord_client_id = DEFAULT_DISCORD_CLIENT_ID.to_string();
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
        let escaped_nav_layout = escape_toml_str(&normalize_nav_layout(&self.nav_layout));
        let escaped_icon_pack = escape_toml_str(&normalize_app_icon_pack(&self.app_icon_pack));
        let escaped_path = escape_toml_str(&self.yt_dlp_path);
        let escaped_browser = escape_toml_str(self.cookies_from_browser.trim());
        let escaped_cookies_file = escape_toml_str(self.cookies_file.trim());
        let escaped_page_id = escape_toml_str(self.account_page_id.trim());
        let escaped_app_mode = escape_toml_str(&normalize_app_name_mode(&self.discord_app_name_mode));
        let escaped_custom_app = escape_toml_str(self.discord_custom_app_name.trim());
        let escaped_status = escape_toml_str(&normalize_status_text_mode(&self.discord_status_text));
        let escaped_logo_url = escape_toml_str(self.discord_logo_url.trim());
        let escaped_client_id = escape_toml_str(self.discord_client_id.trim());
        let pinned_pls = encode_toml_list(&self.pinned_playlist_ids);
        let hidden_pls = encode_toml_list(&self.hidden_sidebar_playlist_ids);
        let disliked_tracks = encode_toml_list(&self.disliked_track_ids);
        let hidden_tracks = encode_toml_list(&self.hidden_track_ids);
        let hidden_arts = encode_toml_list(&self.hidden_artists);
        let escaped_update_channel =
            escape_toml_str(&crate::core::updater::normalize_update_channel(&self.update_channel));
        let escaped_seen_ver = escape_toml_str(self.last_seen_version.trim());
        let escaped_island_pos = escape_toml_str(&normalize_island_position(&self.island_position));
        let escaped_island_theme = escape_toml_str(&normalize_island_theme(&self.island_theme));
        let escaped_island_glass =
            escape_toml_str(&normalize_island_glass_style(&self.island_glass_style));
        let island_opacity = clamp_island_opacity(self.island_opacity);
        let island_scale = clamp_island_scale(self.island_scale);
        let escaped_island_blur =
            escape_toml_str(&normalize_island_blur_mode(&self.island_blur_mode));
        let escaped_island_game_mode =
            escape_toml_str(&normalize_island_game_mode(&self.island_game_mode));
        let escaped_island_hotkey = escape_toml_str(
            &crate::integrations::hotkey::normalize_island_hotkey(&self.island_hotkey),
        );
        let auto_duck_level = clamp_auto_duck_level(self.auto_duck_level);
        let escaped_auto_duck_mode =
            escape_toml_str(&normalize_auto_duck_mode(&self.auto_duck_mode));
        let crossfade_secs = normalize_crossfade_secs(self.crossfade_secs);
        let escaped_auto_vibe_rules = if self.auto_vibe_rules.is_empty() {
            String::new()
        } else {
            escape_toml_str(&serde_json::to_string(&self.auto_vibe_rules).unwrap_or_default())
        };
        let escaped_pet_coat = escape_toml_str(&normalize_pet_coat(&self.pet_coat));
        let escaped_pet_mode = escape_toml_str(&normalize_pet_mode(&self.pet_mode));
        let escaped_pet_corner = escape_toml_str(&normalize_pet_corner(&self.pet_corner));
        let escaped_pet_size = escape_toml_str(&normalize_pet_size(&self.pet_size));
        let remote_port = crate::integrations::remote::normalize_remote_port(self.remote_port);
        let escaped_remote_token = escape_toml_str(self.remote_token.trim());
        let island_coords = match (self.island_x, self.island_y) {
            (Some(x), Some(y)) => format!("island_x = {x}\nisland_y = {y}\n"),
            _ => String::new(),
        };
        let volume = self.volume.clamp(0.0, 1.0);
        format!(
            "# Lyra user configuration\n\
dark_mode = {}\n\
glass_mode = {}\n\
sidebar_collapsed = {}\n\
nav_layout = \"{}\"\n\
app_icon_pack = \"{}\"\n\
dynamic_color = {}\n\
cat_icons = {}\n\
hq_thumbnails = {}\n\
smooth_scrolling = {}\n\
yt_dlp_path = \"{}\"\n\
cookies_from_browser = \"{}\"\n\
cookies_file = \"{}\"\n\
account_page_id = \"{}\"\n\
volume = {:.2}\n\
prefer_hls = {}\n\
autoplay_enabled = {}\n\
crossfade_secs = {}\n\
auto_vibe_enabled = {}\n\
auto_vibe_rules = \"{}\"\n\
auto_duck_enabled = {}\n\
auto_duck_level = {:.2}\n\
auto_duck_mode = \"{}\"\n\
lyrics_autoscroll = {}\n\
lyrics_show_instrumental = {}\n\
lyrics_romanize = {}\n\
close_to_tray = {}\n\
island_enabled = {}\n\
island_floating = {}\n\
island_smart_hide = {}\n\
island_game_mode = \"{}\"\n\
island_hotkey = \"{}\"\n\
island_track_peek = {}\n\
island_game_click_through = {}\n\
island_auto_hide_paused = {}\n\
island_position = \"{}\"\n\
island_theme = \"{}\"\n\
island_glass_style = \"{}\"\n\
island_opacity = {:.2}\n\
island_scale = {:.2}\n\
island_blur_mode = \"{}\"\n\
{}\
pet_enabled = {}\n\
pet_coat = \"{}\"\n\
pet_mode = \"{}\"\n\
pet_corner = \"{}\"\n\
pet_size = \"{}\"\n\
pet_hide_in_games = {}\n\
pet_click_through = {}\n\
remote_enabled = {}\n\
remote_port = {}\n\
remote_token = \"{}\"\n\
discord_rpc_enabled = {}\n\
discord_show_paused = {}\n\
discord_hide_details = {}\n\
discord_show_logo = {}\n\
discord_logo_url = \"{}\"\n\
discord_show_button = {}\n\
discord_app_name_mode = \"{}\"\n\
discord_custom_app_name = \"{}\"\n\
discord_status_text = \"{}\"\n\
discord_client_id = \"{}\"\n\
pinned_playlist_ids = \"{}\"\n\
hidden_sidebar_playlist_ids = \"{}\"\n\
disliked_track_ids = \"{}\"\n\
hidden_track_ids = \"{}\"\n\
hidden_artists = \"{}\"\n\
auto_check_updates = {}\n\
update_channel = \"{}\"\n\
last_seen_version = \"{}\"\n",
            self.dark_mode,
            self.glass_mode,
            self.sidebar_collapsed,
            escaped_nav_layout,
            escaped_icon_pack,
            self.dynamic_color,
            self.cat_icons,
            self.hq_thumbnails,
            self.smooth_scrolling,
            escaped_path,
            escaped_browser,
            escaped_cookies_file,
            escaped_page_id,
            volume,
            self.prefer_hls,
            self.autoplay_enabled,
            crossfade_secs,
            self.auto_vibe_enabled,
            escaped_auto_vibe_rules,
            self.auto_duck_enabled,
            auto_duck_level,
            escaped_auto_duck_mode,
            self.lyrics_autoscroll,
            self.lyrics_show_instrumental,
            self.lyrics_romanize,
            self.close_to_tray,
            self.island_enabled,
            self.island_floating,
            self.island_smart_hide,
            escaped_island_game_mode,
            escaped_island_hotkey,
            self.island_track_peek,
            self.island_game_click_through,
            self.island_auto_hide_paused,
            escaped_island_pos,
            escaped_island_theme,
            escaped_island_glass,
            island_opacity,
            island_scale,
            escaped_island_blur,
            island_coords,
            self.pet_enabled,
            escaped_pet_coat,
            escaped_pet_mode,
            escaped_pet_corner,
            escaped_pet_size,
            self.pet_hide_in_games,
            self.pet_click_through,
            self.remote_enabled,
            remote_port,
            escaped_remote_token,
            self.discord_rpc_enabled,
            self.discord_show_paused,
            self.discord_hide_details,
            self.discord_show_logo,
            escaped_logo_url,
            self.discord_show_button,
            escaped_app_mode,
            escaped_custom_app,
            escaped_status,
            escaped_client_id,
            pinned_pls,
            hidden_pls,
            disliked_tracks,
            hidden_tracks,
            hidden_arts,
            self.auto_check_updates,
            escaped_update_channel,
            escaped_seen_ver,
        )
    }

    pub fn from_toml_str(raw: &str) -> Self {
        let mut cfg = Self::default();
        let mut saw_nav_layout = false;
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
                "nav_layout" => {
                    cfg.nav_layout = normalize_nav_layout(&unescape_toml_str(val));
                    saw_nav_layout = true;
                }
                "app_icon_pack" => {
                    cfg.app_icon_pack = normalize_app_icon_pack(&unescape_toml_str(val));
                }
                "dynamic_color" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.dynamic_color = b;
                    }
                }
                "cat_icons" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.cat_icons = b;
                    }
                }
                "hq_thumbnails" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.hq_thumbnails = b;
                    }
                }
                "smooth_scrolling" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.smooth_scrolling = b;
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
                "account_page_id" => {
                    cfg.account_page_id = unescape_toml_str(val).trim().to_string();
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
                "autoplay_enabled" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.autoplay_enabled = b;
                    }
                }
                "crossfade_secs" => {
                    if let Ok(n) = val.parse::<u8>() {
                        cfg.crossfade_secs = normalize_crossfade_secs(n);
                    }
                }
                "auto_vibe_enabled" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.auto_vibe_enabled = b;
                    }
                }
                "auto_vibe_rules" => {
                    let raw_json = unescape_toml_str(val);
                    if !raw_json.trim().is_empty()
                        && let Ok(parsed) = serde_json::from_str::<Vec<AutoVibeRule>>(&raw_json)
                    {
                        cfg.auto_vibe_rules = parsed
                            .into_iter()
                            .filter(|r| {
                                !r.app_match.trim().is_empty() && !r.playlist_id.trim().is_empty()
                            })
                            .take(24)
                            .collect();
                    }
                }
                "auto_duck_enabled" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.auto_duck_enabled = b;
                    }
                }
                "auto_duck_level" => {
                    if let Ok(v) = val.parse::<f32>() {
                        cfg.auto_duck_level = clamp_auto_duck_level(v);
                    }
                }
                "auto_duck_mode" => {
                    cfg.auto_duck_mode = normalize_auto_duck_mode(&unescape_toml_str(val));
                }
                "lyrics_autoscroll" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.lyrics_autoscroll = b;
                    }
                }
                "lyrics_show_instrumental" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.lyrics_show_instrumental = b;
                    }
                }
                "lyrics_romanize" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.lyrics_romanize = b;
                    }
                }
                "close_to_tray" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.close_to_tray = b;
                    }
                }
                "island_enabled" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.island_enabled = b;
                    }
                }
                "island_floating" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.island_floating = b;
                    }
                }
                "island_smart_hide" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.island_smart_hide = b;
                    }
                }
                "island_game_mode" => {
                    cfg.island_game_mode = normalize_island_game_mode(&unescape_toml_str(val));
                }
                "island_hotkey" => {
                    cfg.island_hotkey = crate::integrations::hotkey::normalize_island_hotkey(
                        &unescape_toml_str(val),
                    );
                }
                "island_track_peek" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.island_track_peek = b;
                    }
                }
                "island_game_click_through" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.island_game_click_through = b;
                    }
                }
                "island_auto_hide_paused" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.island_auto_hide_paused = b;
                    }
                }
                "island_position" => {
                    cfg.island_position = normalize_island_position(&unescape_toml_str(val));
                }
                "island_theme" => {
                    cfg.island_theme = normalize_island_theme(&unescape_toml_str(val));
                }
                "island_glass_style" => {
                    cfg.island_glass_style = normalize_island_glass_style(&unescape_toml_str(val));
                }
                "island_opacity" => {
                    if let Ok(v) = val.parse::<f32>() {
                        cfg.island_opacity = clamp_island_opacity(v);
                    }
                }
                "island_scale" => {
                    if let Ok(v) = val.parse::<f32>() {
                        cfg.island_scale = clamp_island_scale(v);
                    }
                }
                "island_blur_mode" => {
                    cfg.island_blur_mode = normalize_island_blur_mode(&unescape_toml_str(val));
                }
                "island_x" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.island_x = Some(n);
                    }
                }
                "island_y" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.island_y = Some(n);
                    }
                }
                "pet_enabled" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.pet_enabled = b;
                    }
                }
                "pet_coat" => {
                    cfg.pet_coat = normalize_pet_coat(&unescape_toml_str(val));
                }
                "pet_mode" => {
                    cfg.pet_mode = normalize_pet_mode(&unescape_toml_str(val));
                }
                "pet_corner" => {
                    cfg.pet_corner = normalize_pet_corner(&unescape_toml_str(val));
                }
                "pet_size" => {
                    cfg.pet_size = normalize_pet_size(&unescape_toml_str(val));
                }
                "pet_hide_in_games" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.pet_hide_in_games = b;
                    }
                }
                "pet_click_through" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.pet_click_through = b;
                    }
                }
                "remote_enabled" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.remote_enabled = b;
                    }
                }
                "remote_port" => {
                    if let Ok(p) = val.parse::<u16>() {
                        cfg.remote_port = crate::integrations::remote::normalize_remote_port(p);
                    }
                }
                "remote_token" => {
                    cfg.remote_token = unescape_toml_str(val).trim().to_string();
                }
                "discord_rpc_enabled" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.discord_rpc_enabled = b;
                    }
                }
                "discord_show_paused" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.discord_show_paused = b;
                    }
                }
                "discord_hide_details" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.discord_hide_details = b;
                    }
                }
                "discord_show_logo" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.discord_show_logo = b;
                    }
                }
                "discord_logo_url" => {
                    let unquoted = unescape_toml_str(val).trim().to_string();
                    if !unquoted.is_empty() {
                        if is_legacy_default_discord_logo_url(&unquoted) {
                            cfg.discord_logo_url = DEFAULT_DISCORD_LOGO_URL.to_string();
                        } else {
                            cfg.discord_logo_url = unquoted;
                        }
                    }
                }
                "discord_show_button" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.discord_show_button = b;
                    }
                }
                "discord_app_name_mode" => {
                    cfg.discord_app_name_mode = normalize_app_name_mode(&unescape_toml_str(val));
                }
                "discord_custom_app_name" => {
                    let unquoted = unescape_toml_str(val).trim().to_string();
                    if !unquoted.is_empty() {
                        cfg.discord_custom_app_name = unquoted;
                    }
                }
                "discord_status_text" => {
                    cfg.discord_status_text = normalize_status_text_mode(&unescape_toml_str(val));
                }
                "discord_client_id" => {
                    let unquoted = unescape_toml_str(val).trim().to_string();
                    if !unquoted.is_empty() {
                        cfg.discord_client_id = unquoted;
                    }
                }
                "pinned_playlist_ids" => {
                    cfg.pinned_playlist_ids = decode_toml_list(val);
                }
                "hidden_sidebar_playlist_ids" => {
                    cfg.hidden_sidebar_playlist_ids = decode_toml_list(val);
                }
                "disliked_track_ids" => {
                    cfg.disliked_track_ids = decode_toml_list(val);
                }
                "hidden_track_ids" => {
                    cfg.hidden_track_ids = decode_toml_list(val);
                }
                "hidden_artists" => {
                    cfg.hidden_artists = decode_toml_list(val);
                }
                "auto_check_updates" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.auto_check_updates = b;
                    }
                }
                "update_channel" => {
                    cfg.update_channel =
                        crate::core::updater::normalize_update_channel(&unescape_toml_str(val));
                }
                "last_seen_version" => {
                    cfg.last_seen_version = unescape_toml_str(val).trim().to_string();
                }
                _ => {}
            }
        }
        if !saw_nav_layout && cfg.sidebar_collapsed {
            cfg.nav_layout = "rail".to_string();
        } else {
            cfg.sidebar_collapsed = cfg.nav_layout == "rail";
        }
        cfg
    }
}

#[cfg(test)]
mod tests {
    use super::{AppConfig, DEFAULT_DISCORD_CLIENT_ID, DEFAULT_DISCORD_LOGO_URL};

    #[test]
    fn config_toml_roundtrip_preserves_fields() {
        let original = AppConfig {
            dark_mode: false,
            glass_mode: false,
            sidebar_collapsed: false,
            nav_layout: "topbar".to_string(),
            app_icon_pack: "ginger".to_string(),
            dynamic_color: false,
            cat_icons: false,
            hq_thumbnails: false,
            smooth_scrolling: false,
            yt_dlp_path: "/usr/local/bin/yt-dlp".to_string(),
            cookies_from_browser: "firefox".to_string(),
            cookies_file: "/home/user/.config/lyra/cookies.txt".to_string(),
            account_page_id: "110022334455667788990".to_string(),
            volume: 0.65,
            prefer_hls: true,
            autoplay_enabled: false,
            crossfade_secs: 4,
            auto_vibe_enabled: true,
            auto_vibe_rules: vec![super::AutoVibeRule {
                app_match: "valorant".to_string(),
                playlist_id: "VLLM".to_string(),
                playlist_title: "Liked Music".to_string(),
                shuffle: true,
            }],
            auto_duck_enabled: true,
            auto_duck_level: 0.30,
            auto_duck_mode: "voice_only".to_string(),
            lyrics_autoscroll: false,
            lyrics_show_instrumental: false,
            lyrics_romanize: true,
            close_to_tray: false,
            island_enabled: true,
            island_floating: true,
            island_smart_hide: false,
            island_game_mode: "summon".to_string(),
            island_hotkey: "alt+x".to_string(),
            island_track_peek: false,
            island_game_click_through: true,
            island_auto_hide_paused: true,
            island_position: "bottom_center".to_string(),
            island_theme: "cyber".to_string(),
            island_glass_style: "clear".to_string(),
            island_opacity: 0.64,
            island_scale: 0.85,
            island_blur_mode: "soft".to_string(),
            island_x: Some(-120),
            island_y: Some(48),
            pet_enabled: true,
            pet_coat: "ginger".to_string(),
            pet_mode: "corner".to_string(),
            pet_corner: "bottom_left".to_string(),
            pet_size: "large".to_string(),
            pet_hide_in_games: false,
            pet_click_through: true,
            remote_enabled: true,
            remote_port: 40123,
            remote_token: "a1b2c3d4e5".to_string(),
            discord_rpc_enabled: false,
            discord_show_paused: false,
            discord_hide_details: true,
            discord_show_logo: false,
            discord_logo_url: "https://example.com/lyra.png".to_string(),
            discord_show_button: false,
            discord_app_name_mode: "custom".to_string(),
            discord_custom_app_name: "Lyra Cafe".to_string(),
            discord_status_text: "artist".to_string(),
            discord_client_id: "123456789012345678".to_string(),
            pinned_playlist_ids: vec!["VLPL1".to_string()],
            hidden_sidebar_playlist_ids: vec!["VLPL2".to_string()],
            disliked_track_ids: vec!["vid_bad".to_string()],
            hidden_track_ids: vec!["vid_hide".to_string()],
            hidden_artists: vec!["noisy artist".to_string()],
            auto_check_updates: false,
            update_channel: "stable".to_string(),
            last_seen_version: "0.2.0".to_string(),
        };
        let encoded = original.to_toml_string();
        let decoded = AppConfig::from_toml_str(&encoded);
        assert_eq!(decoded.dark_mode, original.dark_mode);
        assert_eq!(decoded.glass_mode, original.glass_mode);
        assert_eq!(decoded.nav_layout, "topbar");
        assert_eq!(decoded.app_icon_pack, "ginger");
        assert!(!decoded.dynamic_color);
        assert!(!decoded.cat_icons);
        assert!(!decoded.hq_thumbnails);
        assert!(!decoded.smooth_scrolling);
        assert_eq!(decoded.sidebar_collapsed, original.sidebar_collapsed);
        assert_eq!(decoded.yt_dlp_path, original.yt_dlp_path);
        assert_eq!(decoded.cookies_from_browser, original.cookies_from_browser);
        assert_eq!(decoded.cookies_file, original.cookies_file);
        assert_eq!(decoded.account_page_id, original.account_page_id);
        assert!((decoded.volume - 0.65).abs() < 0.01);
        assert_eq!(decoded.prefer_hls, original.prefer_hls);
        assert_eq!(decoded.autoplay_enabled, original.autoplay_enabled);
        assert_eq!(decoded.crossfade_secs, 4);
        assert!(decoded.auto_vibe_enabled);
        assert_eq!(decoded.auto_vibe_rules, original.auto_vibe_rules);
        assert!(decoded.auto_duck_enabled);
        assert!((decoded.auto_duck_level - 0.30).abs() < 0.01);
        assert_eq!(decoded.auto_duck_mode, "voice_only");
        assert_eq!(decoded.lyrics_autoscroll, original.lyrics_autoscroll);
        assert_eq!(
            decoded.lyrics_show_instrumental,
            original.lyrics_show_instrumental
        );
        assert!(decoded.lyrics_romanize);
        assert_eq!(decoded.close_to_tray, original.close_to_tray);
        assert!(decoded.island_enabled);
        assert!(decoded.island_floating);
        assert!(!decoded.island_smart_hide);
        assert_eq!(decoded.island_game_mode, "summon");
        assert_eq!(decoded.island_hotkey, "alt+x");
        assert!(!decoded.island_track_peek);
        assert!(decoded.island_game_click_through);
        assert!(decoded.island_auto_hide_paused);
        assert_eq!(decoded.island_position, "bottom_center");
        assert_eq!(decoded.island_theme, "cyber");
        assert_eq!(decoded.island_glass_style, "clear");
        assert!((decoded.island_opacity - 0.64).abs() < 0.01);
        assert!((decoded.island_scale - 0.85).abs() < 0.01);
        assert_eq!(decoded.island_blur_mode, "soft");
        assert_eq!(decoded.island_x, Some(-120));
        assert_eq!(decoded.island_y, Some(48));
        assert!(decoded.pet_enabled);
        assert_eq!(decoded.pet_coat, "ginger");
        assert_eq!(decoded.pet_mode, "corner");
        assert_eq!(decoded.pet_corner, "bottom_left");
        assert_eq!(decoded.pet_size, "large");
        assert!(!decoded.pet_hide_in_games);
        assert!(decoded.pet_click_through);
        assert!(decoded.remote_enabled);
        assert_eq!(decoded.remote_port, 40123);
        assert_eq!(decoded.remote_token, "a1b2c3d4e5");
        assert_eq!(decoded.discord_rpc_enabled, original.discord_rpc_enabled);
        assert_eq!(decoded.discord_show_paused, original.discord_show_paused);
        assert_eq!(decoded.discord_hide_details, original.discord_hide_details);
        assert_eq!(decoded.discord_show_logo, original.discord_show_logo);
        assert_eq!(decoded.discord_logo_url, "https://example.com/lyra.png");
        assert_eq!(decoded.discord_show_button, original.discord_show_button);
        assert_eq!(decoded.discord_app_name_mode, "custom");
        assert_eq!(decoded.discord_custom_app_name, "Lyra Cafe");
        assert_eq!(decoded.discord_status_text, "artist");
        assert_eq!(decoded.discord_client_id, "123456789012345678");
        assert!(!decoded.auto_check_updates);
        assert_eq!(decoded.update_channel, "stable");
        assert_eq!(decoded.last_seen_version, "0.2.0");
    }

    #[test]
    fn config_toml_handles_missing_or_partial_fields_gracefully() {
        let raw = "# comment\ndark_mode = false\nunknown_key = 123\nvolume = 1.8\n";
        let decoded = AppConfig::from_toml_str(raw);
        assert!(!decoded.dark_mode);
        assert!(decoded.glass_mode);
        assert!(!decoded.sidebar_collapsed);
        assert_eq!(decoded.nav_layout, "sidebar");
        assert_eq!(decoded.app_icon_pack, "kuro");
        assert!(decoded.dynamic_color);
        assert!(decoded.cat_icons);
        assert_eq!(decoded.hq_thumbnails, !super::is_low_end_device());
        assert_eq!(decoded.smooth_scrolling, !super::is_low_end_device());
        assert!(super::is_low_end_hardware(2, Some(8192)));
        assert!(super::is_low_end_hardware(4, Some(16384)));
        assert!(super::is_low_end_hardware(8, Some(4096)));
        assert!(!super::is_low_end_hardware(8, Some(16384)));
        assert!(decoded.autoplay_enabled);
        assert_eq!(decoded.crossfade_secs, 0);
        assert!(!decoded.auto_vibe_enabled);
        assert!(decoded.auto_vibe_rules.is_empty());
        assert!(!decoded.auto_duck_enabled);
        assert!((decoded.auto_duck_level - 0.25).abs() < 0.01);
        assert_eq!(decoded.auto_duck_mode, "voice_and_media");
        assert!(decoded.lyrics_autoscroll);
        assert!(decoded.lyrics_show_instrumental);
        assert!(decoded.close_to_tray);
        assert!(!decoded.island_enabled);
        assert!(!decoded.island_floating);
        assert!(decoded.island_smart_hide);
        assert_eq!(decoded.island_game_mode, "hide");
        assert_eq!(decoded.island_hotkey, "alt+grave");
        assert!(decoded.island_track_peek);
        assert!(!decoded.island_game_click_through);
        assert!(!decoded.island_auto_hide_paused);
        assert_eq!(decoded.island_position, "top_center");
        assert_eq!(decoded.island_theme, "nyanko");
        assert_eq!(decoded.island_glass_style, "frosted");
        assert!((decoded.island_opacity - 0.82).abs() < 0.01);
        assert!((decoded.island_scale - 1.0).abs() < 0.01);
        assert_eq!(decoded.island_blur_mode, "frosted");
        assert_eq!(decoded.island_x, None);
        assert_eq!(decoded.island_y, None);
        assert!(!decoded.pet_enabled);
        assert_eq!(decoded.pet_coat, "kuro");
        assert_eq!(decoded.pet_mode, "roam");
        assert_eq!(decoded.pet_corner, "bottom_right");
        assert_eq!(decoded.pet_size, "medium");
        assert!(decoded.pet_hide_in_games);
        assert!(!decoded.pet_click_through);
        assert!(!decoded.remote_enabled);
        assert_eq!(
            decoded.remote_port,
            crate::integrations::remote::DEFAULT_REMOTE_PORT
        );
        assert!(decoded.remote_token.is_empty());
        assert!(decoded.discord_rpc_enabled);
        assert!(!decoded.discord_show_paused);
        assert!(!decoded.discord_hide_details);
        assert!(decoded.discord_show_logo);
        assert_eq!(decoded.discord_logo_url, DEFAULT_DISCORD_LOGO_URL);
        assert!(decoded.discord_show_button);
        assert_eq!(decoded.discord_app_name_mode, "lyra");
        assert_eq!(decoded.discord_custom_app_name, "Lyra");
        assert_eq!(decoded.discord_status_text, "title_artist");
        assert_eq!(decoded.discord_client_id, DEFAULT_DISCORD_CLIENT_ID);
        assert!((decoded.volume - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn migrates_legacy_default_discord_logo_urls_to_kuro_while_preserving_custom_urls() {
        let legacy_repo = AppConfig::from_toml_str(
            r#"discord_logo_url = "https://raw.githubusercontent.com/ixo-project/lyra/main/ui/assets/cat_mascot.png""#,
        );
        assert_eq!(legacy_repo.discord_logo_url, DEFAULT_DISCORD_LOGO_URL);

        let legacy_unversioned = AppConfig::from_toml_str(
            r#"discord_logo_url = "https://raw.githubusercontent.com/ryhndastra/lyra/main/ui/assets/cat_mascot.png""#,
        );
        assert_eq!(legacy_unversioned.discord_logo_url, DEFAULT_DISCORD_LOGO_URL);

        let custom = AppConfig::from_toml_str(
            r#"discord_logo_url = "https://cdn.example.com/my-custom-badge.png""#,
        );
        assert_eq!(
            custom.discord_logo_url,
            "https://cdn.example.com/my-custom-badge.png"
        );
    }
}
