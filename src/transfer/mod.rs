pub mod matcher;
pub mod sources;
pub mod spotify_account;

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use directories::{ProjectDirs, UserDirs};

use crate::innertube::{InnertubeClient, Track};
use crate::transfer::matcher::{MatchConfidence, MatchedCandidate, match_track_on_ytm};
use crate::transfer::sources::{SourceTrack, load_source_playlist};

#[derive(Debug, Clone)]
pub struct TransferRow {
    pub index: usize,
    pub source: SourceTrack,
    pub confidence: MatchConfidence,
    pub matched_by_title: bool,
    pub reason: String,
    pub candidates: Vec<MatchedCandidate>,
    pub selected_idx: usize,
    pub included: bool,
    pub reviewed: bool,
    pub is_duplicate: bool,
}

impl TransferRow {
    pub fn selected_candidate(&self) -> Option<&MatchedCandidate> {
        self.candidates.get(self.selected_idx)
    }

    pub fn selected_track(&self) -> Option<&Track> {
        self.selected_candidate().map(|c| &c.track)
    }

    pub fn is_doubtful(&self) -> bool {
        matches!(
            self.confidence,
            MatchConfidence::Review | MatchConfidence::NotFound
        )
    }

    pub fn status_tag(&self) -> &'static str {
        if !self.included {
            return "skipped";
        }
        if self.is_duplicate {
            return "duplicate";
        }
        if self.selected_track().is_some()
            && (self.confidence == MatchConfidence::High || self.reviewed)
        {
            return "matched";
        }
        match self.confidence {
            MatchConfidence::High => "matched",
            MatchConfidence::Review => "review",
            MatchConfidence::NotFound => "not_found",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TransferSession {
    pub source_name: String,
    pub playlist_title: String,
    pub rows: Vec<TransferRow>,
}

impl TransferSession {
    pub fn recompute_duplicates(&mut self) {
        let mut seen = HashSet::new();
        for row in &mut self.rows {
            row.is_duplicate = false;
            if row.included
                && let Some(track) = row.selected_track()
                && !seen.insert(track.video_id.clone())
            {
                row.is_duplicate = true;
            }
        }
    }

    pub fn unreviewed_doubtful_indices(&self) -> Vec<usize> {
        self.rows
            .iter()
            .filter(|r| r.is_doubtful() && !r.reviewed)
            .map(|r| r.index)
            .collect()
    }

    /// Returns `(matched_high, review, not_found, included_unique)`.
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        let mut matched = 0;
        let mut review = 0;
        let mut not_found = 0;
        let mut included_ids = HashSet::new();
        for r in &self.rows {
            match r.confidence {
                MatchConfidence::High => matched += 1,
                MatchConfidence::Review => review += 1,
                MatchConfidence::NotFound => not_found += 1,
            }
            if r.included
                && let Some(t) = r.selected_track()
            {
                included_ids.insert(t.video_id.as_str());
            }
        }
        (matched, review, not_found, included_ids.len())
    }

    pub fn duplicate_count(&self) -> usize {
        self.rows.iter().filter(|r| r.is_duplicate).count()
    }

    pub fn selected_tracks(&self) -> Vec<Track> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for r in &self.rows {
            if r.included
                && let Some(t) = r.selected_track()
                && seen.insert(t.video_id.clone())
            {
                out.push(t.clone());
            }
        }
        out
    }

    pub fn selected_video_ids(&self) -> Vec<String> {
        self.selected_tracks()
            .into_iter()
            .map(|t| t.video_id)
            .collect()
    }
}

/// Fetches a playlist from Spotify / Apple Music / CSV / text and matches every track against
/// YouTube Music using the 3-stage matcher with automatic by-title fallback.
pub async fn run_playlist_lookup_and_match<F>(
    http: &reqwest::Client,
    client: &InnertubeClient,
    raw_input: &str,
    mut on_progress: F,
) -> Result<TransferSession, String>
where
    F: FnMut(usize, usize, String, String),
{
    let source = load_source_playlist(http, raw_input).await?;
    let total = source.tracks.len();
    on_progress(0, total, source.title.clone(), String::new());

    let mut rows = Vec::with_capacity(total);
    for (idx, src_track) in source.tracks.into_iter().enumerate() {
        let current_label = if src_track.artists.is_empty() {
            src_track.title.clone()
        } else {
            format!("{} - {}", src_track.title, src_track.primary_artist())
        };
        let outcome = match_track_on_ytm(client, &src_track).await;
        let included = outcome.confidence != MatchConfidence::NotFound
            && !outcome.candidates.is_empty();
        let reviewed = outcome.confidence == MatchConfidence::High;
        rows.push(TransferRow {
            index: idx,
            source: src_track,
            confidence: outcome.confidence,
            matched_by_title: outcome.matched_by_title,
            reason: outcome.reason,
            candidates: outcome.candidates,
            selected_idx: 0,
            included,
            reviewed,
            is_duplicate: false,
        });
        on_progress(idx + 1, total, source.title.clone(), current_label);
        if (idx + 1).is_multiple_of(8) {
            crate::core::mem::trim_heap();
        }
        if idx + 1 < total {
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }

    let mut session = TransferSession {
        source_name: source.source_name.to_string(),
        playlist_title: source.title,
        rows,
    };
    session.recompute_duplicates();
    crate::core::mem::trim_heap_now();
    Ok(session)
}

fn sanitize_filename(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == ' ' {
            out.push(ch);
        }
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join("_");
    if collapsed.is_empty() {
        "lyra_playlist".to_string()
    } else {
        collapsed.chars().take(60).collect()
    }
}

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

fn exports_directory() -> Result<PathBuf, String> {
    if let Some(user_dirs) = UserDirs::new()
        && let Some(dl) = user_dirs.download_dir()
    {
        return Ok(dl.join("lyra-exports"));
    }
    ProjectDirs::from("org", "ixo", "lyra")
        .map(|d| d.data_local_dir().join("exports"))
        .ok_or_else(|| "Could not resolve exports directory.".to_string())
}

/// Exports tracks to both UTF-8 CSV (Exportify-compatible columns) and M3U playlist files.
pub fn export_tracks_to_csv_and_m3u(
    playlist_name: &str,
    tracks: &[Track],
) -> Result<PathBuf, String> {
    if tracks.is_empty() {
        return Err("No tracks available to export.".to_string());
    }
    let dir = exports_directory()?;
    fs::create_dir_all(&dir).map_err(|e| format!("Could not create export dir: {e}"))?;

    let stem = sanitize_filename(playlist_name);
    let csv_path = dir.join(format!("{stem}.csv"));
    let m3u_path = dir.join(format!("{stem}.m3u"));

    let mut csv =
        String::from("Track Name,Artist Name(s),Album Name,Duration (ms),YouTube Music URL\n");
    let mut m3u = String::from("#EXTM3U\n");
    for t in tracks {
        let artists = t.artists.join(", ");
        let album = t.album.as_deref().unwrap_or("");
        let dur_ms = t
            .duration_secs
            .map(|s| (u64::from(s) * 1000).to_string())
            .unwrap_or_default();
        let url = format!("https://music.youtube.com/watch?v={}", t.video_id);
        csv.push_str(&format!(
            "{},{},{},{},{}\n",
            csv_escape(&t.title),
            csv_escape(&artists),
            csv_escape(album),
            dur_ms,
            csv_escape(&url),
        ));

        let dur_secs = t.duration_secs.map(|s| s as i64).unwrap_or(-1);
        let label = if artists.is_empty() {
            t.title.clone()
        } else {
            format!("{artists} - {}", t.title)
        };
        m3u.push_str(&format!("#EXTINF:{dur_secs},{label}\n{url}\n"));
    }

    fs::write(&csv_path, csv).map_err(|e| format!("Could not write CSV export: {e}"))?;
    let _ = fs::write(&m3u_path, m3u);
    Ok(csv_path)
}
