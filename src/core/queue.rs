use std::collections::{HashSet, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::innertube::Track;

/// Trigger autoplay radio refill when upcoming tracks + reserve fall to or below this count.
pub const AUTOPLAY_THRESHOLD: usize = 12;
/// Maximum scrollable Up Next window shown in the Queue drawer (active track + 29 upcoming).
pub const QUEUE_VISIBLE_WINDOW: usize = 30;
/// Target number of upcoming tracks kept queued after the currently playing song.
pub const QUEUE_UPCOMING_TARGET: usize = QUEUE_VISIBLE_WINDOW - 1;
const RADIO_RESERVE_CAP: usize = 20;
const MAX_PLAYED_HISTORY_KEPT: usize = 10;
const RECENT_HISTORY_CAP: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RadioVibe {
    #[default]
    Normal,
    Chill,
    Hype,
}

impl RadioVibe {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "",
            Self::Chill => "chill",
            Self::Hype => "hype",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "chill" => Self::Chill,
            "hype" => Self::Hype,
            _ => Self::Normal,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Balanced",
            Self::Chill => "More Chill",
            Self::Hype => "More Hype",
        }
    }
}

impl RepeatMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::All => "all",
            Self::One => "one",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim() {
            "all" => Self::All,
            "one" => Self::One,
            _ => Self::Off,
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

/// Manages active playback order, shuffle state (preserving original order), repeat mode,
/// recent history deduplication, and autoplay radio trigger checks.
#[derive(Debug, Clone, Default)]
pub struct PlaybackQueue {
    items: Vec<Track>,
    original_order: Vec<Track>,
    radio_reserve: VecDeque<Track>,
    current_idx: Option<usize>,
    shuffle: bool,
    repeat: RepeatMode,
    recent_ids: Vec<String>,
    rng_state: u64,
}

impl PlaybackQueue {
    pub fn new() -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Self::with_seed(seed.max(1))
    }

    pub fn with_seed(seed: u64) -> Self {
        Self {
            items: Vec::new(),
            original_order: Vec::new(),
            radio_reserve: VecDeque::new(),
            current_idx: None,
            shuffle: false,
            repeat: RepeatMode::Off,
            recent_ids: Vec::new(),
            rng_state: seed.max(1),
        }
    }

    pub fn items(&self) -> &[Track] {
        &self.items
    }

    /// Returns the scrollable Up Next sliding window: current track plus up to 29 upcoming tracks
    /// (max `QUEUE_VISIBLE_WINDOW = 30` tracks).
    pub fn visible_window(&self) -> &[Track] {
        if self.items.is_empty() {
            return &[];
        }
        let start = self
            .current_idx
            .unwrap_or(0)
            .min(self.items.len().saturating_sub(1));
        let end = (start + QUEUE_VISIBLE_WINDOW).min(self.items.len());
        &self.items[start..end]
    }

    pub fn current(&self) -> Option<&Track> {
        self.current_idx.and_then(|i| self.items.get(i))
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current_idx
    }

    pub fn is_shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn repeat_mode(&self) -> RepeatMode {
        self.repeat
    }

    pub fn cycle_repeat(&mut self) -> RepeatMode {
        self.repeat = self.repeat.cycle();
        self.repeat
    }

    pub fn remaining_after_current(&self) -> usize {
        match self.current_idx {
            Some(idx) if idx < self.items.len() => self.items.len() - idx - 1,
            _ => 0,
        }
    }

    /// Returns a seed video ID when autoplay radio should fetch more recommendations so the
    /// rolling 30-track Up Next window stays topped up without back-to-back double fetches.
    pub fn autoplay_seed(&self) -> Option<String> {
        if self.items.is_empty() {
            return None;
        }
        let upcoming = self.remaining_after_current();
        let reserve = self.radio_reserve.len();
        if upcoming + reserve > AUTOPLAY_THRESHOLD {
            return None;
        }
        self.radio_reserve
            .back()
            .or_else(|| self.items.last())
            .or_else(|| self.current())
            .map(|t| t.video_id.clone())
    }

    fn prune_old_played_history(&mut self) {
        if self.repeat != RepeatMode::Off || self.shuffle {
            return;
        }
        let Some(cur) = self.current_idx else {
            return;
        };
        if cur > MAX_PLAYED_HISTORY_KEPT {
            let drop_count = cur - MAX_PLAYED_HISTORY_KEPT;
            self.items.drain(..drop_count);
            self.original_order = self.items.clone();
            self.current_idx = Some(MAX_PLAYED_HISTORY_KEPT);
        }
    }

    fn top_up_from_reserve(&mut self) {
        while self.remaining_after_current() < QUEUE_UPCOMING_TARGET {
            let Some(track) = self.radio_reserve.pop_front() else {
                break;
            };
            if self.items.iter().any(|t| t.video_id == track.video_id) {
                continue;
            }
            self.items.push(track.clone());
            self.original_order.push(track);
        }
        self.prune_old_played_history();
    }

    pub fn next_video_id(&self) -> Option<String> {
        let idx = self.current_idx?;
        self.items.get(idx + 1).map(|t| t.video_id.clone())
    }

    /// Starts a fresh queue from a single clicked track (triggers radio autoplay for Up Next).
    pub fn play_single(&mut self, track: Track) {
        self.record_recent(&track.video_id);
        self.items = vec![track.clone()];
        self.original_order = vec![track];
        self.radio_reserve.clear();
        self.current_idx = Some(0);
    }

    /// Restores a previously persisted playback queue, index, shuffle, and repeat mode
    /// without re-shuffling the saved order.
    pub fn restore_session(
        &mut self,
        tracks: Vec<Track>,
        current_idx: usize,
        shuffle: bool,
        repeat: RepeatMode,
    ) -> Option<Track> {
        if tracks.is_empty() {
            self.clear_all();
            return None;
        }
        let idx = current_idx.min(tracks.len() - 1);
        let chosen = tracks[idx].clone();
        self.original_order = tracks.clone();
        self.items = tracks;
        self.current_idx = Some(idx);
        self.shuffle = shuffle;
        self.repeat = repeat;
        self.record_recent(&chosen.video_id);
        Some(chosen)
    }

    /// Replaces the queue with a full list (e.g. album, playlist, or Play All).
    pub fn play_list(&mut self, tracks: Vec<Track>, start_idx: usize) -> Option<Track> {
        if tracks.is_empty() {
            self.clear_all();
            return None;
        }
        let idx = start_idx.min(tracks.len() - 1);
        let chosen = tracks[idx].clone();
        self.record_recent(&chosen.video_id);
        self.original_order = tracks.clone();
        self.items = tracks;
        self.radio_reserve.clear();
        self.current_idx = Some(idx);
        if self.shuffle {
            self.apply_shuffle_keeping_current();
        }
        Some(chosen)
    }

    /// Jumps to a track already in the queue, or starts a fresh single-track queue if absent.
    pub fn play_or_replace(&mut self, track: Track) -> bool {
        if let Some(pos) = self.items.iter().position(|t| t.video_id == track.video_id) {
            self.current_idx = Some(pos);
            self.record_recent(&track.video_id);
            self.top_up_from_reserve();
            false
        } else {
            self.play_single(track);
            true
        }
    }

    #[allow(dead_code)]
    pub fn play_next(&mut self, track: Track) {
        if self.items.is_empty() {
            self.play_single(track);
            return;
        }
        let insert_at = self
            .current_idx
            .map(|i| (i + 1).min(self.items.len()))
            .unwrap_or(self.items.len());
        self.items.insert(insert_at, track.clone());
        self.original_order.push(track);
    }

    #[allow(dead_code)]
    pub fn add_to_end(&mut self, track: Track) {
        if self.items.iter().any(|t| t.video_id == track.video_id) {
            return;
        }
        self.items.push(track.clone());
        self.original_order.push(track);
        if self.current_idx.is_none() {
            self.current_idx = Some(0);
        }
    }

    pub fn remove_by_id(&mut self, video_id: &str) -> bool {
        let Some(pos) = self.items.iter().position(|t| t.video_id == video_id) else {
            return false;
        };
        // Do not remove the actively playing track via the upcoming queue remove button.
        if self.current_idx == Some(pos) {
            return false;
        }
        self.items.remove(pos);
        self.original_order.retain(|t| t.video_id != video_id);
        if let Some(cur) = self.current_idx
            && pos < cur
        {
            self.current_idx = Some(cur - 1);
        }
        self.top_up_from_reserve();
        true
    }

    pub fn clear_upcoming(&mut self) {
        let Some(cur) = self.current_idx else {
            self.clear_all();
            return;
        };
        if let Some(track) = self.items.get(cur).cloned() {
            self.items = vec![track.clone()];
            self.original_order = vec![track];
            self.radio_reserve.clear();
            self.current_idx = Some(0);
        }
    }

    pub fn clear_all(&mut self) {
        self.items.clear();
        self.original_order.clear();
        self.radio_reserve.clear();
        self.current_idx = None;
    }

    /// Appends radio/autoplay tracks up to the 30-track visible Up Next window, storing extra
    /// unique tracks in `radio_reserve` so each advance immediately tops up `+1` track.
    pub fn append_radio_tracks(&mut self, candidates: Vec<Track>, max_add: usize) -> usize {
        let mut seen: HashSet<String> = self.items.iter().map(|t| t.video_id.clone()).collect();
        for t in &self.radio_reserve {
            seen.insert(t.video_id.clone());
        }
        for id in &self.recent_ids {
            seen.insert(id.clone());
        }

        let mut added = 0;
        for track in candidates {
            if added >= max_add {
                break;
            }
            if !seen.insert(track.video_id.clone()) {
                continue;
            }
            if self.remaining_after_current() < QUEUE_UPCOMING_TARGET {
                self.items.push(track.clone());
                self.original_order.push(track);
                added += 1;
            } else if self.radio_reserve.len() < RADIO_RESERVE_CAP {
                self.radio_reserve.push_back(track);
                added += 1;
            }
        }
        added
    }

    /// Replaces all upcoming tracks after the currently playing song with freshly steered
    /// vibe-radio candidates (keeping the current track playing uninterrupted).
    pub fn replace_upcoming_with_vibe(&mut self, candidates: Vec<Track>, max_add: usize) -> usize {
        let Some(cur) = self.current_idx else {
            return 0;
        };
        if cur >= self.items.len() {
            return 0;
        }
        self.items.truncate(cur + 1);
        self.original_order = self.items.clone();
        self.radio_reserve.clear();
        self.append_radio_tracks(candidates, max_add)
    }

    pub fn toggle_shuffle(&mut self) -> bool {
        self.shuffle = !self.shuffle;
        if self.items.len() <= 1 {
            return self.shuffle;
        }
        if self.shuffle {
            self.original_order = self.items.clone();
            self.apply_shuffle_keeping_current();
        } else if !self.original_order.is_empty() {
            let cur_id = self.current().map(|t| t.video_id.clone());
            self.items = self.original_order.clone();
            self.current_idx = cur_id.and_then(|id| {
                self.items
                    .iter()
                    .position(|t| t.video_id == id)
            });
        }
        self.shuffle
    }

    pub fn step(&mut self, delta: isize) -> Option<Track> {
        if self.items.is_empty() {
            return None;
        }
        let len = self.items.len() as isize;
        let cur = self.current_idx.unwrap_or(0) as isize;
        let next_idx = (cur + delta).rem_euclid(len) as usize;
        self.current_idx = Some(next_idx);
        let next = self.items[next_idx].clone();
        self.record_recent(&next.video_id);
        if delta > 0 {
            self.top_up_from_reserve();
        }
        Some(next)
    }

    pub fn advance_after_end(&mut self) -> Option<Track> {
        if self.repeat == RepeatMode::One
            && let Some(cur) = self.current().cloned()
        {
            return Some(cur);
        }
        if self.items.is_empty() {
            return None;
        }
        let cur = self.current_idx.unwrap_or(0);
        if cur + 1 < self.items.len() {
            self.current_idx = Some(cur + 1);
            let next = self.items[cur + 1].clone();
            self.record_recent(&next.video_id);
            self.top_up_from_reserve();
            Some(next)
        } else if self.repeat == RepeatMode::All {
            self.current_idx = Some(0);
            let first = self.items[0].clone();
            self.record_recent(&first.video_id);
            Some(first)
        } else {
            None
        }
    }

    fn apply_shuffle_keeping_current(&mut self) {
        if self.items.len() <= 1 {
            return;
        }
        if let Some(cur) = self.current_idx
            && cur < self.items.len()
        {
            self.items.swap(0, cur);
            self.current_idx = Some(0);
        }
        // Fisher-Yates shuffle over indices 1..len
        for i in (2..self.items.len()).rev() {
            let j = 1 + (self.next_rand() as usize % i);
            self.items.swap(i, j);
        }
    }

    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = x.max(1);
        x
    }

    fn record_recent(&mut self, video_id: &str) {
        if let Some(pos) = self.recent_ids.iter().position(|id| id == video_id) {
            self.recent_ids.remove(pos);
        }
        self.recent_ids.push(video_id.to_string());
        if self.recent_ids.len() > RECENT_HISTORY_CAP {
            self.recent_ids.remove(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AUTOPLAY_THRESHOLD, PlaybackQueue, RepeatMode};
    use crate::innertube::Track;

    fn mk_track(id: &str) -> Track {
        Track {
            video_id: id.to_string(),
            title: format!("Title {id}"),
            artists: vec!["Artist".to_string()],
            album: None,
            duration_secs: Some(180),
            thumbnail_url: None,
            is_video: false,
        }
    }

    #[test]
    fn shuffle_preserves_current_track_and_restores_original_order() {
        let mut q = PlaybackQueue::with_seed(42);
        let tracks: Vec<Track> = (1..=8).map(|i| mk_track(&format!("v{i}"))).collect();
        q.play_list(tracks, 2); // v3 active
        assert_eq!(q.current().unwrap().video_id, "v3");

        assert!(q.toggle_shuffle());
        assert_eq!(q.current().unwrap().video_id, "v3");
        assert_eq!(q.items()[0].video_id, "v3");
        assert_eq!(q.items().len(), 8);

        assert!(!q.toggle_shuffle());
        let ids: Vec<&str> = q.items().iter().map(|t| t.video_id.as_str()).collect();
        assert_eq!(ids, vec!["v1", "v2", "v3", "v4", "v5", "v6", "v7", "v8"]);
        assert_eq!(q.current().unwrap().video_id, "v3");
    }

    #[test]
    fn repeat_modes_and_queue_edits_behave_cleanly() {
        let mut q = PlaybackQueue::with_seed(7);
        q.play_list(vec![mk_track("a"), mk_track("b")], 0);

        q.play_next(mk_track("x"));
        q.add_to_end(mk_track("z"));
        let ids: Vec<&str> = q.items().iter().map(|t| t.video_id.as_str()).collect();
        assert_eq!(ids, vec!["a", "x", "b", "z"]);

        assert!(q.remove_by_id("x"));
        assert!(!q.remove_by_id("a")); // active track not removed

        assert_eq!(q.cycle_repeat(), RepeatMode::All);
        assert_eq!(q.advance_after_end().unwrap().video_id, "b");
        assert_eq!(q.advance_after_end().unwrap().video_id, "z");
        assert_eq!(q.advance_after_end().unwrap().video_id, "a");

        assert_eq!(q.cycle_repeat(), RepeatMode::One);
        assert_eq!(q.advance_after_end().unwrap().video_id, "a");
    }

    #[test]
    fn replace_upcoming_with_vibe_preserves_current_and_swaps_tail() {
        let mut q = PlaybackQueue::with_seed(9);
        q.play_list(vec![mk_track("a"), mk_track("b"), mk_track("c")], 0);
        let added = q.replace_upcoming_with_vibe(
            vec![mk_track("a"), mk_track("chill1"), mk_track("chill2")],
            10,
        );
        assert_eq!(added, 2);
        let ids: Vec<&str> = q.items().iter().map(|t| t.video_id.as_str()).collect();
        assert_eq!(ids, vec!["a", "chill1", "chill2"]);
        assert_eq!(q.current().unwrap().video_id, "a");
    }

    #[test]
    fn autoplay_triggers_at_threshold_and_deduplicates_radio_tracks() {
        let mut q = PlaybackQueue::with_seed(9);
        q.play_single(mk_track("seed1"));
        assert!(q.remaining_after_current() <= AUTOPLAY_THRESHOLD);
        assert_eq!(q.autoplay_seed().as_deref(), Some("seed1"));

        // Feed 34 unique radio tracks: fills visible window to 30 (1 current + 29 upcoming)
        // and stores the extra 5 in radio_reserve so advancing immediately tops up +1!
        let mut batch = vec![mk_track("seed1"), mk_track("r1"), mk_track("r1")];
        for i in 2..=34 {
            batch.push(mk_track(&format!("r{i}")));
        }
        let added = q.append_radio_tracks(batch, 40);
        assert_eq!(added, 34);
        assert_eq!(q.visible_window().len(), super::QUEUE_VISIBLE_WINDOW);
        assert_eq!(q.remaining_after_current(), super::QUEUE_UPCOMING_TARGET);
        assert_eq!(q.autoplay_seed(), None);

        // Advancing 1 track (-1 from top) immediately pulls +1 from radio_reserve!
        assert_eq!(q.advance_after_end().unwrap().video_id, "r1");
        assert_eq!(q.visible_window().len(), super::QUEUE_VISIBLE_WINDOW);
        assert_eq!(q.remaining_after_current(), super::QUEUE_UPCOMING_TARGET);
        assert_eq!(q.visible_window().last().unwrap().video_id, "r30");

        // Advance until total remaining + reserve hits AUTOPLAY_THRESHOLD -> triggers fresh refill!
        for _ in 0..22 {
            q.advance_after_end();
        }
        assert_eq!(q.autoplay_seed().as_deref(), Some("r34"));
    }
}
