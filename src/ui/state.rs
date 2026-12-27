use std::collections::HashSet;

use crate::core::config::AppConfig;
use crate::core::queue::PlaybackQueue;
use crate::innertube::{MoodChipModel, ShelfCard, Track};
use crate::lyrics::{LyricLine, LyricsState};

pub const MIXES_COLS: usize = 3;
pub const MIXES_ROWS: usize = 4;
pub const MIXES_PAGE_SIZE: usize = MIXES_COLS * MIXES_ROWS; // 12 tracks per shelf page
pub const LISTEN_PAGE_SIZE: usize = 6; // max 6 visible square cards
pub const SIDEBAR_PLAYLIST_LIMIT: usize = 5;
pub const THUMBNAIL_LRU_CAP: usize = 32;

// Compile-time guard: visible thumbnails per screen stay strictly below the 32-entry LRU cap.
const _: () =
    assert!(MIXES_PAGE_SIZE + LISTEN_PAGE_SIZE + 1 + SIDEBAR_PLAYLIST_LIMIT < THUMBNAIL_LRU_CAP);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavHistory {
    current: String,
    back_stack: Vec<String>,
    forward_stack: Vec<String>,
}

impl NavHistory {
    pub fn new(initial: &str) -> Self {
        Self {
            current: initial.to_string(),
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
        }
    }

    pub fn current(&self) -> &str {
        &self.current
    }

    pub fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }

    pub fn navigate(&mut self, target: &str) -> &str {
        if self.current != target {
            self.back_stack.push(self.current.clone());
            self.current = target.to_string();
            self.forward_stack.clear();
        }
        &self.current
    }

    pub fn go_back(&mut self) -> &str {
        if let Some(prev) = self.back_stack.pop() {
            self.forward_stack.push(self.current.clone());
            self.current = prev;
        }
        &self.current
    }

    pub fn go_forward(&mut self) -> &str {
        if let Some(next) = self.forward_stack.pop() {
            self.back_stack.push(self.current.clone());
            self.current = next;
        }
        &self.current
    }
}

/// Paginate items into a 3-column x 4-row grid (max 12 items per page).
pub fn paginate_shelf_3x4<T: Clone>(
    items: &[T],
    requested_page: usize,
) -> ([Vec<T>; 3], usize, usize) {
    let total_pages = items.len().div_ceil(MIXES_PAGE_SIZE).max(1);
    let page = requested_page.clamp(1, total_pages);
    let start = (page - 1) * MIXES_PAGE_SIZE;
    let end = (start + MIXES_PAGE_SIZE).min(items.len());
    let slice = if start < items.len() {
        &items[start..end]
    } else {
        &[]
    };

    let mut cols: [Vec<T>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (idx, item) in slice.iter().enumerate() {
        let col_idx = idx / MIXES_ROWS;
        if col_idx < MIXES_COLS {
            cols[col_idx].push(item.clone());
        }
    }
    (cols, page, total_pages)
}

/// Paginate a flat slice for horizontal card shelves (max 6 visible cards).
pub fn paginate_flat<T: Clone>(
    items: &[T],
    page_size: usize,
    requested_page: usize,
) -> (Vec<T>, usize, usize) {
    let size = page_size.max(1);
    let total_pages = items.len().div_ceil(size).max(1);
    let page = requested_page.clamp(1, total_pages);
    let start = (page - 1) * size;
    let end = (start + size).min(items.len());
    let out = if start < items.len() {
        items[start..end].to_vec()
    } else {
        Vec::new()
    };
    (out, page, total_pages)
}

pub fn format_secs(total_secs: u32) -> String {
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins}:{secs:02}")
}

#[derive(Debug, Clone)]
pub struct PreviewPlaylist {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub mood: String,
}

pub struct PlaceholderCatalog {
    pub tracks: Vec<(Track, String)>, // (track, mood)
    pub cards: Vec<(ShelfCard, String)>,
    pub playlists: Vec<PreviewPlaylist>,
}

pub fn build_placeholder_catalog() -> PlaceholderCatalog {
    let specs: &[(&str, &str, &str, &str, u32)] = &[
        ("Midnight Transit", "Placeholder Artist 01", "Night Session", "Focus", 204),
        ("Morning Static", "Placeholder Artist 02", "Warm Tape", "Feel good", 192),
        ("Low Tide Study", "Placeholder Artist 03", "Quiet Room", "Relax", 238),
        ("Pulse Runner", "Placeholder Artist 04", "Tempo Kit", "Workout", 176),
        ("City Rain Walk", "Placeholder Artist 05", "Evening Lines", "Commute", 215),
        ("Soft Horizon", "Placeholder Artist 06", "Drift Suite", "Sleep", 264),
        ("Copper Skyline", "Placeholder Artist 07", "Studio Draft", "Energize", 188),
        ("Paper Lanterns", "Placeholder Artist 08", "Acoustic Set", "Sad", 229),
        ("Glass Elevator", "Placeholder Artist 09", "Daylight Loop", "Feel good", 198),
        ("Analog Drift", "Placeholder Artist 10", "Tape Echo", "Focus", 242),
        ("Harbor Lights", "Placeholder Artist 11", "Late Ferry", "Relax", 211),
        ("Sprint Interval", "Placeholder Artist 12", "Cadence Vol. 1", "Workout", 169),
        ("Subway Window", "Placeholder Artist 13", "Line 4", "Commute", 205),
        ("Starlight Hum", "Placeholder Artist 14", "Deep Rest", "Sleep", 275),
        ("Voltage Rise", "Placeholder Artist 15", "Peak Hour", "Energize", 184),
        ("Grey Sunday", "Placeholder Artist 16", "Solo Piano", "Sad", 233),
        ("Sunlit Desk", "Placeholder Artist 17", "Clear Notes", "Focus", 201),
        ("Open Road", "Placeholder Artist 18", "Weekend Mix", "Feel good", 195),
    ];

    let tracks = specs
        .iter()
        .enumerate()
        .map(|(i, (title, artist, album, mood, secs))| {
            (
                Track {
                    video_id: format!("placeholder-track-{:02}", i + 1),
                    title: format!("[Placeholder] {title}"),
                    artists: vec![(*artist).to_string()],
                    album: Some((*album).to_string()),
                    duration_secs: Some(*secs),
                    thumbnail_url: None,
                },
                (*mood).to_string(),
            )
        })
        .collect();

    let card_specs: &[(&str, &str, &str)] = &[
        ("[Placeholder] Focus Mix", "Sample Shelf Card", "Focus"),
        ("[Placeholder] Evening Chill", "Sample Shelf Card", "Relax"),
        ("[Placeholder] Commute Loop", "Sample Shelf Card", "Commute"),
        ("[Placeholder] Feel Good Set", "Sample Shelf Card", "Feel good"),
        ("[Placeholder] Workout Pace", "Sample Shelf Card", "Workout"),
        ("[Placeholder] Night Rest", "Sample Shelf Card", "Sleep"),
        ("[Placeholder] Acoustic Draft", "Sample Shelf Card", "Sad"),
        ("[Placeholder] Energy Boost", "Sample Shelf Card", "Energize"),
    ];

    let cards = card_specs
        .iter()
        .enumerate()
        .map(|(i, (title, subtitle, mood))| {
            (
                ShelfCard {
                    id: format!("placeholder-card-{:02}", i + 1),
                    is_video: false,
                    title: (*title).to_string(),
                    subtitle: (*subtitle).to_string(),
                    thumbnail_url: None,
                },
                (*mood).to_string(),
            )
        })
        .collect();

    let playlists = vec![
        PreviewPlaylist {
            id: "placeholder-pl-01".to_string(),
            title: "[Placeholder] Focus Desk".to_string(),
            subtitle: "Sample playlist".to_string(),
            mood: "Focus".to_string(),
        },
        PreviewPlaylist {
            id: "placeholder-pl-02".to_string(),
            title: "[Placeholder] Night Walk".to_string(),
            subtitle: "Sample playlist".to_string(),
            mood: "Relax".to_string(),
        },
        PreviewPlaylist {
            id: "placeholder-pl-03".to_string(),
            title: "[Placeholder] High Tempo".to_string(),
            subtitle: "Sample playlist".to_string(),
            mood: "Energize".to_string(),
        },
    ];

    PlaceholderCatalog {
        tracks,
        cards,
        playlists,
    }
}

pub fn build_placeholder_lyrics(track_title: &str) -> Vec<LyricLine> {
    vec![
        LyricLine {
            timestamp_ms: Some(0),
            text: format!("[Placeholder] Intro for {track_title}"),
            is_instrumental: false,
        },
        LyricLine {
            timestamp_ms: Some(28_000),
            text: "[Placeholder] First synced line - click any line to seek".to_string(),
            is_instrumental: false,
        },
        LyricLine {
            timestamp_ms: Some(64_000),
            text: "[Placeholder] Synced lyrics highlight automatically during playback".to_string(),
            is_instrumental: false,
        },
        LyricLine {
            timestamp_ms: Some(108_000),
            text: "[Placeholder] Fallback order: LRCLIB synced -> YouTube Music -> plain".to_string(),
            is_instrumental: false,
        },
        LyricLine {
            timestamp_ms: Some(152_000),
            text: "[Placeholder] Outro fade".to_string(),
            is_instrumental: false,
        },
    ]
}

pub fn filter_placeholder_by_mood<'a>(
    tracks: &'a [(Track, String)],
    mood: &str,
) -> Vec<&'a Track> {
    let trimmed = mood.trim();
    if trimmed.is_empty() {
        tracks.iter().map(|(t, _)| t).collect()
    } else {
        tracks
            .iter()
            .filter(|(_, m)| m.eq_ignore_ascii_case(trimmed))
            .map(|(t, _)| t)
            .collect()
    }
}

pub fn filter_placeholder_by_query<'a>(
    tracks: &'a [(Track, String)],
    query: &str,
) -> Vec<&'a Track> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    tracks
        .iter()
        .filter(|(t, m)| {
            t.title.to_lowercase().contains(&q)
                || t.subtitle().to_lowercase().contains(&q)
                || m.to_lowercase().contains(&q)
        })
        .map(|(t, _)| t)
        .collect()
}

pub struct ShellState {
    pub config: AppConfig,
    pub history: NavHistory,
    pub preview_enabled: bool,
    pub placeholder: PlaceholderCatalog,

    // Live InnerTube state
    pub content_state: String,
    pub error_message: String,
    pub status_notice: String,
    pub live_moods: Vec<MoodChipModel>,
    pub live_home_tracks: Vec<Track>,
    pub live_home_cards: Vec<ShelfCard>,
    pub live_explore_cards: Vec<ShelfCard>,
    pub live_search_tracks: Vec<Track>,
    pub live_search_cards: Vec<ShelfCard>,

    pub active_mood: String,
    pub submitted_query: String,
    pub search_filter: String,
    pub mixes_page: usize,
    pub listen_page: usize,

    // Playback & Queue state
    pub liked_ids: HashSet<String>,
    pub queue: PlaybackQueue,
    pub now_track: Option<Track>,
    pub lyrics_state: LyricsState,
    pub last_active_lyric_idx: Option<usize>,
    pub autoplay_inflight_seed: Option<String>,
    pub is_playing: bool,
    pub is_buffering: bool,
    pub buffering_since: Option<std::time::Instant>,
    pub stream_active: bool,
    pub progress_ratio: f32,
    pub elapsed_ms: u64,
    pub elapsed_secs: u32,
    pub live_duration_secs: Option<u32>,
    pub muted: bool,
    /// After a user seek, ignore stale position events until the engine catches up.
    pub seek_hold_until: Option<std::time::Instant>,
}

impl ShellState {
    pub fn new(config: AppConfig) -> Self {
        Self {
            config,
            history: NavHistory::new("home"),
            preview_enabled: false,
            placeholder: build_placeholder_catalog(),
            content_state: "loading".to_string(),
            error_message: String::new(),
            status_notice: String::new(),
            live_moods: Vec::new(),
            live_home_tracks: Vec::new(),
            live_home_cards: Vec::new(),
            live_explore_cards: Vec::new(),
            live_search_tracks: Vec::new(),
            live_search_cards: Vec::new(),
            active_mood: String::new(),
            submitted_query: String::new(),
            search_filter: "Songs".to_string(),
            mixes_page: 1,
            listen_page: 1,
            liked_ids: HashSet::new(),
            queue: PlaybackQueue::new(),
            now_track: None,
            lyrics_state: LyricsState::Idle,
            last_active_lyric_idx: None,
            autoplay_inflight_seed: None,
            is_playing: false,
            is_buffering: false,
            buffering_since: None,
            stream_active: false,
            progress_ratio: 0.0,
            elapsed_ms: 0,
            elapsed_secs: 0,
            live_duration_secs: None,
            muted: false,
            seek_hold_until: None,
        }
    }

    pub fn find_track(&self, id: &str) -> Option<Track> {
        if let Some(t) = self.queue.items().iter().find(|t| t.video_id == id) {
            return Some(t.clone());
        }
        if let Some(t) = self.live_home_tracks.iter().find(|t| t.video_id == id) {
            return Some(t.clone());
        }
        if let Some(t) = self.live_search_tracks.iter().find(|t| t.video_id == id) {
            return Some(t.clone());
        }
        self.placeholder
            .tracks
            .iter()
            .find(|(t, _)| t.video_id == id)
            .map(|(t, _)| t.clone())
    }

    pub fn set_buffering(&mut self, buffering: bool) {
        self.is_buffering = buffering;
        self.buffering_since = if buffering {
            Some(std::time::Instant::now())
        } else {
            None
        };
    }

    /// Delays showing "Loading audio stream..." for 400 ms so fast/prefetched starts
    /// never flash over the artist subtitle.
    pub fn show_buffering_indicator(&self) -> bool {
        self.is_buffering
            && self
                .buffering_since
                .is_some_and(|t| t.elapsed() >= std::time::Duration::from_millis(400))
    }

    fn activate_track_state(&mut self, track: Track) {
        if self.preview_enabled {
            self.lyrics_state = LyricsState::Synced {
                lines: build_placeholder_lyrics(&track.title),
                source: "Placeholder",
            };
        } else {
            self.lyrics_state = LyricsState::Loading;
        }
        self.last_active_lyric_idx = None;
        self.live_duration_secs = track.duration_secs;
        self.now_track = Some(track);
        self.progress_ratio = 0.0;
        self.elapsed_ms = 0;
        self.elapsed_secs = 0;
        self.is_playing = true;
        self.set_buffering(!self.preview_enabled);
        self.stream_active = true;
        self.seek_hold_until = None;
        self.status_notice.clear();
    }

    /// Plays a clicked track: jumps within the queue if already queued, otherwise starts
    /// a fresh single-track queue so Up Next radio fills automatically.
    pub fn select_track(&mut self, track: Track) {
        let replaced = self.queue.play_or_replace(track.clone());
        if replaced {
            self.autoplay_inflight_seed = None;
        }
        self.activate_track_state(track);
    }

    /// Plays a full collection/album/mix tracklist starting at `start_idx`.
    pub fn play_track_list(&mut self, tracks: Vec<Track>, start_idx: usize) -> Option<Track> {
        self.autoplay_inflight_seed = None;
        let first = self.queue.play_list(tracks, start_idx)?;
        self.activate_track_state(first.clone());
        Some(first)
    }

    pub fn next_queue_video_id(&self) -> Option<String> {
        self.queue.next_video_id()
    }

    /// Returns a radio seed when Up Next has <= 2 remaining tracks and no identical fetch is in flight.
    pub fn take_autoplay_seed_if_needed(&mut self) -> Option<String> {
        if self.preview_enabled {
            return None;
        }
        let seed = self.queue.autoplay_seed()?;
        if self.autoplay_inflight_seed.as_deref() == Some(seed.as_str()) {
            return None;
        }
        self.autoplay_inflight_seed = Some(seed.clone());
        Some(seed)
    }

    pub fn advance_after_end(&mut self) -> Option<Track> {
        if let Some(next) = self.queue.advance_after_end() {
            self.activate_track_state(next.clone());
            Some(next)
        } else {
            self.is_playing = false;
            self.set_buffering(false);
            self.stream_active = false;
            self.progress_ratio = 0.0;
            self.elapsed_ms = 0;
            self.elapsed_secs = 0;
            None
        }
    }

    pub fn step_queue(&mut self, delta: isize) -> Option<Track> {
        let next = self.queue.step(delta)?;
        self.activate_track_state(next.clone());
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_history_back_and_forward_works() {
        let mut h = NavHistory::new("home");
        assert_eq!(h.current(), "home");
        assert!(!h.can_go_back());
        assert!(!h.can_go_forward());

        h.navigate("home");
        assert!(!h.can_go_back());

        h.navigate("explore");
        h.navigate("search");
        assert_eq!(h.go_back(), "explore");
        assert!(h.can_go_forward());
        assert_eq!(h.go_back(), "home");
        assert!(!h.can_go_back());

        assert_eq!(h.go_forward(), "explore");
        h.navigate("settings");
        assert!(!h.can_go_forward());
        assert_eq!(h.current(), "settings");
    }

    #[test]
    fn shelf_pagination_caps_at_12_items_in_3x4_columns() {
        let catalog = build_placeholder_catalog();
        assert_eq!(catalog.tracks.len(), 18);

        let (cols_p1, page1, total_pages) = paginate_shelf_3x4(&catalog.tracks, 1);
        assert_eq!(page1, 1);
        assert_eq!(total_pages, 2);
        assert_eq!(cols_p1[0].len(), 4);
        assert_eq!(cols_p1[1].len(), 4);
        assert_eq!(cols_p1[2].len(), 4);

        let (cols_p2, page2, _) = paginate_shelf_3x4(&catalog.tracks, 2);
        assert_eq!(page2, 2);
        assert_eq!(cols_p2[0].len(), 4);
        assert_eq!(cols_p2[1].len(), 2);
        assert_eq!(cols_p2[2].len(), 0);

        let max_visible_thumbs = MIXES_PAGE_SIZE + LISTEN_PAGE_SIZE + 1 + SIDEBAR_PLAYLIST_LIMIT;
        assert!(max_visible_thumbs <= 24);
        assert!(max_visible_thumbs < THUMBNAIL_LRU_CAP);
    }

    #[test]
    fn placeholder_search_and_mood_filtering_works() {
        let catalog = build_placeholder_catalog();
        let focus_tracks = filter_placeholder_by_mood(&catalog.tracks, "Focus");
        assert!(!focus_tracks.is_empty());

        let query_matches = filter_placeholder_by_query(&catalog.tracks, "midnight");
        assert_eq!(query_matches.len(), 1);
        assert!(query_matches[0].title.starts_with("[Placeholder]"));
        assert!(filter_placeholder_by_query(&catalog.tracks, "   ").is_empty());
    }
}
