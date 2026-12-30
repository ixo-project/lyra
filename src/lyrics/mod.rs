pub mod lrc;
pub mod normalize;
pub mod romanize;

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use lru::LruCache;
use reqwest::header::USER_AGENT;
use serde::Deserialize;

use crate::innertube::{InnertubeClient, InnertubeLyrics, Track};
pub use lrc::{
    LYRIC_TIMING_LEAD_MS, LyricLine, active_line_index, active_line_progress, parse_lrc,
    with_instrumental_gaps,
};
use normalize::{
    DURATION_TOLERANCE_SECS, duration_delta, duration_matches, normalize_artist, normalize_title,
};

const LRCLIB_BASE_URL: &str = "https://lrclib.net/api";
const LRCLIB_USER_AGENT: &str = "lyra/0.1.0 (https://github.com/ryhndastra/lyra)";
const LYRICS_CACHE_CAP: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LyricsState {
    Idle,
    Loading,
    Synced {
        lines: Vec<LyricLine>,
        source: &'static str,
    },
    Plain {
        lines: Vec<String>,
        source: &'static str,
    },
    NotFound,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LrclibRecord {
    pub duration: Option<f64>,
    pub instrumental: Option<bool>,
    #[serde(rename = "syncedLyrics")]
    pub synced_lyrics: Option<String>,
    #[serde(rename = "plainLyrics")]
    pub plain_lyrics: Option<String>,
}

fn split_plain_lines(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Picks the best LRCLIB result within +/-3 s duration tolerance:
/// 1) closest duration match with valid synced LRC lines
/// 2) closest duration match with non-empty plain lyrics
pub fn select_lrclib_result(
    records: &[LrclibRecord],
    target_duration_secs: Option<u32>,
) -> Option<LyricsState> {
    let mut best_synced: Option<(f64, Vec<LyricLine>)> = None;
    let mut best_plain: Option<(f64, Vec<String>)> = None;

    for rec in records {
        if rec.instrumental == Some(true) {
            continue;
        }
        if !duration_matches(rec.duration, target_duration_secs, DURATION_TOLERANCE_SECS) {
            continue;
        }
        let delta = duration_delta(rec.duration, target_duration_secs);

        if let Some(raw_synced) = rec.synced_lyrics.as_deref() {
            let parsed = parse_lrc(raw_synced);
            if !parsed.is_empty()
                && best_synced
                    .as_ref()
                    .is_none_or(|(best_delta, _)| delta < *best_delta)
            {
                best_synced = Some((delta, parsed));
            }
        }

        if let Some(raw_plain) = rec.plain_lyrics.as_deref() {
            let lines = split_plain_lines(raw_plain);
            if !lines.is_empty()
                && best_plain
                    .as_ref()
                    .is_none_or(|(best_delta, _)| delta < *best_delta)
            {
                best_plain = Some((delta, lines));
            }
        }
    }

    if let Some((_, lines)) = best_synced {
        return Some(LyricsState::Synced {
            lines: with_instrumental_gaps(lines),
            source: "LRCLIB",
        });
    }
    if let Some((_, lines)) = best_plain {
        return Some(LyricsState::Plain {
            lines,
            source: "LRCLIB",
        });
    }
    None
}

/// Coordinates lyrics lookup:
/// Normalized query + duration match (+/-3 s) -> LRCLIB synced -> LRCLIB plain
/// -> InnerTube Lyrics -> `LyricsState::NotFound`.
pub struct LyricsFetcher {
    http: reqwest::Client,
    innertube: Option<Arc<InnertubeClient>>,
    cache: Mutex<LruCache<String, LyricsState>>,
}

impl LyricsFetcher {
    pub fn new(http: reqwest::Client, innertube: Option<Arc<InnertubeClient>>) -> Self {
        let cap = NonZeroUsize::new(LYRICS_CACHE_CAP).expect("non-zero lyrics cache cap");
        Self {
            http,
            innertube,
            cache: Mutex::new(LruCache::new(cap)),
        }
    }

    pub async fn fetch(&self, track: &Track) -> LyricsState {
        if let Some(cached) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&track.video_id)
            .cloned()
        {
            return cached;
        }

        let state = self.fetch_uncached(track).await;
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(track.video_id.clone(), state.clone());
        state
    }

    async fn fetch_uncached(&self, track: &Track) -> LyricsState {
        let title = normalize_title(&track.title);
        let artist = track
            .artists
            .first()
            .map(|a| normalize_artist(a))
            .unwrap_or_default();

        let mut plain_fallback: Option<Vec<String>> = None;

        // 1. Direct LRCLIB /api/get when both title and artist are available
        if !title.is_empty()
            && !artist.is_empty()
            && let Some(rec) = self
                .lrclib_get(&title, &artist, track.album.as_deref(), track.duration_secs)
                .await
        {
            match select_lrclib_result(&[rec], track.duration_secs) {
                Some(synced @ LyricsState::Synced { .. }) => return synced,
                Some(LyricsState::Plain { lines, .. }) => plain_fallback = Some(lines),
                _ => {}
            }
        }

        // 2. LRCLIB /api/search with duration match (+/-3 s)
        if !title.is_empty() {
            let candidates = self.lrclib_search(&title, &artist).await;
            match select_lrclib_result(&candidates, track.duration_secs) {
                Some(synced @ LyricsState::Synced { .. }) => return synced,
                Some(LyricsState::Plain { lines, .. }) if plain_fallback.is_none() => {
                    plain_fallback = Some(lines);
                }
                _ => {}
            }
        }

        // 3. InnerTube Lyrics (ANDROID_MUSIC synced timedLyricsData preferred over plain)
        let mut yt_plain_fallback: Option<Vec<String>> = None;
        if let Some(client) = &self.innertube
            && let Ok(next_page) = client.watch_next(&track.video_id).await
            && let Some(browse_id) = next_page.lyrics_browse_id
            && let Ok(Some(yt_lyrics)) = client.browse_lyrics(&browse_id).await
        {
            match yt_lyrics {
                InnertubeLyrics::Timed(timed) => {
                    let lines = timed
                        .into_iter()
                        .map(|t| LyricLine {
                            timestamp_ms: Some(t.start_ms),
                            text: t.text,
                            is_instrumental: false,
                            words: Vec::new(),
                        })
                        .collect();
                    return LyricsState::Synced {
                        lines: with_instrumental_gaps(lines),
                        source: "YouTube Music",
                    };
                }
                InnertubeLyrics::Plain(lines) => yt_plain_fallback = Some(lines),
            }
        }

        // 4. Plain fallbacks: LRCLIB plain -> InnerTube plain -> NotFound
        if let Some(lines) = plain_fallback {
            return LyricsState::Plain {
                lines,
                source: "LRCLIB",
            };
        }
        if let Some(lines) = yt_plain_fallback {
            return LyricsState::Plain {
                lines,
                source: "YouTube Music",
            };
        }

        LyricsState::NotFound
    }

    async fn lrclib_get(
        &self,
        title: &str,
        artist: &str,
        album: Option<&str>,
        duration_secs: Option<u32>,
    ) -> Option<LrclibRecord> {
        let mut params: Vec<(&str, String)> = vec![
            ("track_name", title.to_string()),
            ("artist_name", artist.to_string()),
        ];
        if let Some(alb) = album.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(("album_name", alb.to_string()));
        }
        if let Some(dur) = duration_secs.filter(|&d| d > 0) {
            params.push(("duration", dur.to_string()));
        }

        let resp = self
            .http
            .get(format!("{LRCLIB_BASE_URL}/get"))
            .header(USER_AGENT, LRCLIB_USER_AGENT)
            .query(&params)
            .timeout(std::time::Duration::from_secs(8))
            .send()
            .await
            .ok()?;

        if !resp.status().is_success() {
            return None;
        }
        resp.json::<LrclibRecord>().await.ok()
    }

    async fn lrclib_search(&self, title: &str, artist: &str) -> Vec<LrclibRecord> {
        let mut params: Vec<(&str, String)> = Vec::new();
        if !artist.is_empty() {
            params.push(("track_name", title.to_string()));
            params.push(("artist_name", artist.to_string()));
        } else {
            params.push(("q", title.to_string()));
        }

        let Ok(resp) = self
            .http
            .get(format!("{LRCLIB_BASE_URL}/search"))
            .header(USER_AGENT, LRCLIB_USER_AGENT)
            .query(&params)
            .timeout(std::time::Duration::from_secs(8))
            .send()
            .await
        else {
            return Vec::new();
        };

        if !resp.status().is_success() {
            return Vec::new();
        }
        resp.json::<Vec<LrclibRecord>>().await.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::{LrclibRecord, LyricsState, select_lrclib_result};

    #[test]
    fn prefers_synced_within_3s_tolerance_and_rejects_mismatched_duration() {
        let records = vec![
            LrclibRecord {
                duration: Some(250.0), // outside +/-3 s of 205
                instrumental: Some(false),
                synced_lyrics: Some("[00:01.00]Wrong version".to_string()),
                plain_lyrics: Some("Wrong version".to_string()),
            },
            LrclibRecord {
                duration: Some(206.5), // within +/-3 s of 205
                instrumental: Some(false),
                synced_lyrics: Some("[00:05.00]Right synced line".to_string()),
                plain_lyrics: Some("Right plain line".to_string()),
            },
            LrclibRecord {
                duration: Some(205.0),
                instrumental: Some(false),
                synced_lyrics: None,
                plain_lyrics: Some("Exact plain only".to_string()),
            },
        ];

        match select_lrclib_result(&records, Some(205)) {
            Some(LyricsState::Synced { lines, source }) => {
                assert_eq!(source, "LRCLIB");
                assert_eq!(lines.len(), 1);
                assert_eq!(lines[0].text, "Right synced line");
                assert_eq!(lines[0].timestamp_ms, Some(5_000));
            }
            other => panic!("expected Synced, got {other:?}"),
        }
    }

    #[test]
    fn falls_back_to_plain_when_synced_missing_or_returns_none() {
        let plain_only = vec![LrclibRecord {
            duration: Some(181.0),
            instrumental: Some(false),
            synced_lyrics: Some("".to_string()),
            plain_lyrics: Some("First verse\n\nSecond verse".to_string()),
        }];

        assert_eq!(
            select_lrclib_result(&plain_only, Some(180)),
            Some(LyricsState::Plain {
                lines: vec!["First verse".to_string(), "Second verse".to_string()],
                source: "LRCLIB",
            })
        );

        assert_eq!(select_lrclib_result(&plain_only, Some(195)), None);
    }
}
