use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::innertube::{HomeFeed, ShelfCard, Track};

/// Serializes read-modify-write updates to `startup_cache.json` so concurrent
/// `HomeLoaded` and `SidebarPlaylistsLoaded` completions never clobber each other.
static STARTUP_CACHE_LOCK: Mutex<()> = Mutex::new(());

/// Cap saved queue tracks around the active song so `session.json` stays tiny (~3-5 KB).
pub const MAX_SAVED_QUEUE_TRACKS: usize = 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSession {
    pub queue: Vec<Track>,
    pub current_index: usize,
    pub elapsed_secs: u32,
    pub duration_secs: Option<u32>,
    pub shuffle: bool,
    pub repeat_mode: String,
}

impl SavedSession {
    pub fn session_path() -> Option<PathBuf> {
        ProjectDirs::from("org", "ixo", "lyra").map(|dirs| dirs.config_dir().join("session.json"))
    }

    /// Builds a compact, real-track-only playback snapshot centered on `current_index`.
    pub fn from_playback(
        queue: &[Track],
        current_index: Option<usize>,
        now_track: Option<&Track>,
        elapsed_secs: u32,
        duration_secs: Option<u32>,
        shuffle: bool,
        repeat_mode: &str,
    ) -> Option<Self> {
        let active_track = current_index
            .and_then(|i| queue.get(i))
            .or(now_track)?;
        if active_track.video_id.trim().is_empty()
            || active_track.video_id.starts_with("placeholder-")
        {
            return None;
        }

        // Filter out any placeholder items while tracking the active song's new index.
        let mut real_tracks: Vec<Track> = Vec::new();
        let mut active_pos: Option<usize> = None;
        for (idx, t) in queue.iter().enumerate() {
            if t.video_id.trim().is_empty() || t.video_id.starts_with("placeholder-") {
                continue;
            }
            if current_index == Some(idx) {
                active_pos = Some(real_tracks.len());
            }
            real_tracks.push(t.clone());
        }

        let pos = match active_pos {
            Some(p) => p,
            None => {
                real_tracks.push(active_track.clone());
                real_tracks.len() - 1
            }
        };

        // Keep a bounded window around `pos` (up to 30 tracks, favoring upcoming tracks).
        let (window, new_idx) = if real_tracks.len() <= MAX_SAVED_QUEUE_TRACKS {
            (real_tracks, pos)
        } else {
            let before = 6usize.min(pos);
            let max_start = real_tracks.len() - MAX_SAVED_QUEUE_TRACKS;
            let start = pos.saturating_sub(before).min(max_start);
            let end = (start + MAX_SAVED_QUEUE_TRACKS).min(real_tracks.len());
            (real_tracks[start..end].to_vec(), pos - start)
        };

        let clamped_elapsed = match duration_secs.or(active_track.duration_secs) {
            Some(dur) if dur > 0 => elapsed_secs.min(dur),
            _ => elapsed_secs,
        };

        Some(Self {
            queue: window,
            current_index: new_idx,
            elapsed_secs: clamped_elapsed,
            duration_secs: duration_secs.or(active_track.duration_secs),
            shuffle,
            repeat_mode: repeat_mode.to_string(),
        })
    }

    pub fn load() -> Option<Self> {
        let path = Self::session_path()?;
        let raw = fs::read_to_string(path).ok()?;
        let mut session: Self = serde_json::from_str(&raw).ok()?;
        session
            .queue
            .retain(|t| !t.video_id.trim().is_empty() && !t.video_id.starts_with("placeholder-"));
        if session.queue.is_empty() {
            return None;
        }
        if session.current_index >= session.queue.len() {
            session.current_index = 0;
        }
        Some(session)
    }

    pub fn save_or_clear(session: Option<&Self>) {
        let Some(path) = Self::session_path() else {
            return;
        };
        let Some(sess) = session else {
            let _ = fs::remove_file(path);
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let Ok(json) = serde_json::to_string(sess) else {
            return;
        };
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, json.as_bytes()).is_ok() && fs::rename(&tmp, &path).is_err() {
            let _ = fs::write(&path, json.as_bytes());
            let _ = fs::remove_file(&tmp);
        }
    }
}

/// Compact local startup cache (~15 KB, 0600) so Lyra opens immediately with real
/// Home songs, shelves, and Sidebar playlists instead of flashing skeleton loaders.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartupCache {
    pub home: Option<HomeFeed>,
    pub playlists: Vec<ShelfCard>,
}

impl StartupCache {
    pub fn cache_path() -> Option<PathBuf> {
        ProjectDirs::from("org", "ixo", "lyra")
            .map(|dirs| dirs.config_dir().join("startup_cache.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::cache_path() else {
            return Self::default();
        };
        let _guard = STARTUP_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Self::load_from_path(&path)
    }

    fn load_from_path(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default()
    }

    fn compact_home_feed(feed: &HomeFeed) -> HomeFeed {
        let track_shelves: Vec<crate::innertube::HomeTrackShelf> = feed
            .track_shelves
            .iter()
            .take(2)
            .map(|sh| crate::innertube::HomeTrackShelf {
                title: sh.title.clone(),
                tracks: sh.tracks.iter().take(12).cloned().collect(),
            })
            .collect();
        let card_shelves: Vec<crate::innertube::HomeCardShelf> = feed
            .card_shelves
            .iter()
            .take(3)
            .map(|sh| crate::innertube::HomeCardShelf {
                title: sh.title.clone(),
                cards: sh.cards.iter().take(9).cloned().collect(),
            })
            .collect();
        // Avoid duplicating tracks/cards when structured shelves already hold them.
        let tracks = if track_shelves.is_empty() {
            feed.tracks.iter().take(20).cloned().collect()
        } else {
            Vec::new()
        };
        let cards = if card_shelves.is_empty() {
            feed.cards.iter().take(12).cloned().collect()
        } else {
            Vec::new()
        };
        HomeFeed {
            moods: feed.moods.iter().take(12).cloned().collect(),
            tracks,
            track_shelves,
            cards,
            card_shelves,
            continuation: None,
        }
    }

    pub fn save_home(feed: &HomeFeed) {
        let Some(path) = Self::cache_path() else {
            return;
        };
        Self::save_home_to_path(&path, feed);
    }

    fn save_home_to_path(path: &Path, feed: &HomeFeed) {
        let compact = Self::compact_home_feed(feed);
        if compact.tracks.is_empty()
            && compact.track_shelves.is_empty()
            && compact.cards.is_empty()
            && compact.card_shelves.is_empty()
        {
            return;
        }
        let _guard = STARTUP_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut cache = Self::load_from_path(path);
        cache.home = Some(compact);
        Self::write_to_path(path, &cache);
    }

    pub fn save_playlists(playlists: &[ShelfCard]) {
        let Some(path) = Self::cache_path() else {
            return;
        };
        Self::save_playlists_to_path(&path, playlists);
    }

    fn save_playlists_to_path(path: &Path, playlists: &[ShelfCard]) {
        let _guard = STARTUP_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut cache = Self::load_from_path(path);
        cache.playlists = playlists.iter().take(24).cloned().collect();
        Self::write_to_path(path, &cache);
    }

    pub fn clear_playlists() {
        let Some(path) = Self::cache_path() else {
            return;
        };
        let _guard = STARTUP_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut cache = Self::load_from_path(&path);
        cache.playlists.clear();
        Self::write_to_path(&path, &cache);
    }

    fn write_to_path(path: &Path, cache: &Self) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string(cache) {
            let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
            if fs::write(&tmp, json.as_bytes()).is_ok() && fs::rename(&tmp, path).is_err() {
                let _ = fs::write(path, json.as_bytes());
                let _ = fs::remove_file(&tmp);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_track(id: &str, dur: u32) -> Track {
        Track {
            video_id: id.to_string(),
            title: format!("Title {id}"),
            artists: vec!["Artist".to_string()],
            album: Some("Album".to_string()),
            duration_secs: Some(dur),
            thumbnail_url: Some("https://img.example/t.jpg".to_string()),
            is_video: false,
        }
    }

    #[test]
    fn trims_large_queue_around_current_index_and_roundtrips_json() {
        let tracks: Vec<Track> = (0..50).map(|i| mk_track(&format!("vid_{i}"), 200)).collect();
        let saved = SavedSession::from_playback(
            &tracks,
            Some(25),
            tracks.get(25),
            84,
            Some(200),
            true,
            "all",
        )
        .expect("saved session");

        assert_eq!(saved.queue.len(), MAX_SAVED_QUEUE_TRACKS);
        assert_eq!(saved.queue[saved.current_index].video_id, "vid_25");
        assert_eq!(saved.elapsed_secs, 84);
        assert!(saved.shuffle);
        assert_eq!(saved.repeat_mode, "all");

        let json = serde_json::to_string(&saved).expect("serialize");
        let parsed: SavedSession = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, saved);
    }

    #[test]
    fn skips_placeholder_tracks_from_saved_session() {
        let placeholder = mk_track("placeholder-track-01", 180);
        let saved = SavedSession::from_playback(
            std::slice::from_ref(&placeholder),
            Some(0),
            Some(&placeholder),
            30,
            Some(180),
            false,
            "off",
        );
        assert!(saved.is_none());
    }

    #[test]
    fn startup_cache_concurrent_home_and_playlist_saves_never_clobber() {
        let tmp_path = std::env::temp_dir().join(format!(
            "lyra_startup_cache_test_{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&tmp_path);

        let feed = HomeFeed {
            moods: Vec::new(),
            tracks: Vec::new(),
            track_shelves: vec![crate::innertube::HomeTrackShelf {
                title: "Song mixes".to_string(),
                tracks: vec![mk_track("abc123", 180)],
            }],
            cards: Vec::new(),
            card_shelves: Vec::new(),
            continuation: None,
        };
        let playlists = vec![ShelfCard {
            id: "VLPL123".to_string(),
            is_video: false,
            title: "My Mix".to_string(),
            subtitle: "Playlist".to_string(),
            thumbnail_url: None,
        }];

        let p1 = tmp_path.clone();
        let p2 = tmp_path.clone();
        let f1 = feed.clone();
        let pl1 = playlists.clone();
        let t1 = std::thread::spawn(move || {
            for _ in 0..8 {
                StartupCache::save_home_to_path(&p1, &f1);
            }
        });
        let t2 = std::thread::spawn(move || {
            for _ in 0..8 {
                StartupCache::save_playlists_to_path(&p2, &pl1);
            }
        });
        t1.join().expect("home thread");
        t2.join().expect("playlist thread");

        let loaded = StartupCache::load_from_path(&tmp_path);
        let _ = fs::remove_file(&tmp_path);
        assert!(loaded.home.is_some(), "home feed must not be wiped by playlist save");
        assert_eq!(loaded.playlists.len(), 1);
    }
}
