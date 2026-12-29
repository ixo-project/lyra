use std::collections::HashSet;

use crate::innertube::{InnertubeClient, SearchFilter, Track};
use crate::transfer::sources::SourceTrack;

const VARIANT_KEYWORDS: &[&str] = &[
    "remix",
    "remixed",
    "karaoke",
    "slowed",
    "sped up",
    "nightcore",
    "unplugged",
    "orchestral",
    "rehearsal",
    "instrumental",
    "cover",
    "live",
    "8d",
];

const NOISE_SUFFIXES: &[&str] = &[
    "official audio",
    "official video",
    "official music video",
    "official lyric video",
    "lyric video",
    "lyrics",
    "visualizer",
    "audio",
    "remastered",
    "remaster",
    "radio edit",
    "single version",
    "album version",
    "deluxe edition",
    "deluxe",
    "bonus track",
    "explicit",
    "clean",
    "hd",
    "hq",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchConfidence {
    High,
    Review,
    NotFound,
}

#[derive(Debug, Clone)]
pub struct MatchedCandidate {
    pub track: Track,
    pub score: u8,
}

#[derive(Debug, Clone)]
pub struct MatchOutcome {
    pub confidence: MatchConfidence,
    pub matched_by_title: bool,
    pub reason: String,
    pub candidates: Vec<MatchedCandidate>,
}

/// Unicode-aware normalizer preserving CJK/Kana/Hangul and accented Latin letters while folding
/// punctuation for resilient Spotify/Apple vs YouTube Music matching.
pub fn normalize_text(raw: &str) -> String {
    let folded = raw
        .replace(['’', '‘', '`'], "'")
        .replace(['“', '”'], "\"")
        .replace(['\u{2013}', '\u{2014}', '\u{2212}'], "-")
        .replace('&', " and ");

    let mut out = String::with_capacity(folded.len());
    let mut prev_space = true;
    for ch in folded.chars() {
        for lower in ch.to_lowercase() {
            if lower.is_alphanumeric() {
                out.push(lower);
                prev_space = false;
            } else if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        }
    }
    out.trim().to_string()
}

/// Extracts featured artists from `(feat. X)` / `(with X)` and returns `(core_title, extra_artists)`.
pub fn extract_core_title_and_features(raw_title: &str) -> (String, Vec<String>) {
    let mut extra_artists = Vec::new();
    let mut out = String::with_capacity(raw_title.len());
    let chars: Vec<char> = raw_title.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '(' || ch == '[' {
            let close = if ch == '(' { ')' } else { ']' };
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == close) {
                let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                let inner_lower = inner.trim().to_ascii_lowercase();
                if let Some(feat) = strip_feat_prefix(&inner) {
                    for part in feat.split([',', '&']) {
                        let p = part.trim();
                        if !p.is_empty() {
                            extra_artists.push(p.to_string());
                        }
                    }
                    i = i + 2 + rel_end;
                    continue;
                }
                if is_noise_segment(&inner_lower) {
                    i = i + 2 + rel_end;
                    continue;
                }
            }
        }
        out.push(ch);
        i += 1;
    }

    let mut core = out.trim().to_string();
    if let Some((left, right)) = core.rsplit_once(" - ") {
        let right_lower = right.trim().to_ascii_lowercase();
        if is_noise_segment(&right_lower)
            || right_lower.starts_with("from ")
            || right_lower.contains("remaster")
            || right_lower.contains("soundtrack")
        {
            core = left.trim().to_string();
        }
    }

    if let Some((left, feat_tail)) = split_inline_feat(&core) {
        for part in feat_tail.split([',', '&']) {
            let p = part.trim();
            if !p.is_empty() {
                extra_artists.push(p.to_string());
            }
        }
        core = left;
    }

    (core.trim().to_string(), extra_artists)
}

fn strip_feat_prefix(segment: &str) -> Option<&str> {
    let trimmed = segment.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in ["feat. ", "feat ", "ft. ", "ft ", "featuring ", "with "] {
        if lower.starts_with(prefix) {
            return Some(trimmed[prefix.len()..].trim());
        }
    }
    None
}

fn split_inline_feat(title: &str) -> Option<(String, String)> {
    let lower = title.to_ascii_lowercase();
    for marker in [" feat. ", " feat ", " ft. ", " ft ", " featuring "] {
        if let Some(idx) = lower.find(marker) {
            let left = title[..idx].trim().to_string();
            let right = title[idx + marker.len()..].trim().to_string();
            if !left.is_empty() && !right.is_empty() {
                return Some((left, right));
            }
        }
    }
    None
}

fn is_noise_segment(lower: &str) -> bool {
    let trimmed = lower.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.starts_with("from ") || trimmed.starts_with("original ") {
        return true;
    }
    NOISE_SUFFIXES
        .iter()
        .any(|kw| trimmed == *kw || trimmed.contains(kw))
}

const CJK_VARIANT_SUBSTRINGS: &[(&str, &str)] = &[
    ("カラオケ", "karaoke"),
    ("歌ってみた", "cover"),
    ("カバー", "cover"),
    ("オルゴール", "instrumental"),
    ("弾き語り", "acoustic"),
];

fn variant_flags(text: &str) -> HashSet<&'static str> {
    let norm = format!(" {} ", normalize_text(text));
    let mut flags = HashSet::new();
    for &kw in VARIANT_KEYWORDS {
        let needle = format!(" {kw} ");
        if norm.contains(&needle) {
            let canonical = match kw {
                "remixed" => "remix",
                "sped up" => "nightcore",
                "unplugged" => "acoustic",
                other => other,
            };
            flags.insert(canonical);
        }
    }
    for &(sub, canonical) in CJK_VARIANT_SUBSTRINGS {
        if text.contains(sub) {
            flags.insert(canonical);
        }
    }
    flags
}

fn token_set(normalized: &str) -> HashSet<&str> {
    normalized
        .split_whitespace()
        .filter(|w| !w.is_empty())
        .collect()
}

fn dice_similarity(a: &str, b: &str) -> f32 {
    let sa = token_set(a);
    let sb = token_set(b);
    if sa.is_empty() || sb.is_empty() {
        return 0.0;
    }
    let inter = sa.intersection(&sb).count() as f32;
    (2.0 * inter) / ((sa.len() + sb.len()) as f32)
}

fn pair_title_score(a: &str, b: &str) -> i32 {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    if a == b {
        55
    } else if (a.chars().count() >= 4 && b.contains(a))
        || (b.chars().count() >= 4 && a.contains(b))
    {
        48
    } else {
        (dice_similarity(a, b) * 44.0).round() as i32
    }
}

/// Scores how well a YouTube Music candidate matches a Spotify/Apple Music source track (`0..=100`).
pub fn score_candidate(source: &SourceTrack, candidate: &Track) -> i32 {
    let (src_core_raw, src_feat) = extract_core_title_and_features(&source.title);
    let (cand_core_raw, cand_feat) = extract_core_title_and_features(&candidate.title);

    let src_core = normalize_text(&src_core_raw);
    let cand_core = normalize_text(&cand_core_raw);
    let src_full = normalize_text(&source.title);
    let cand_full = normalize_text(&candidate.title);

    if src_core.is_empty() && src_full.is_empty() {
        return 0;
    }

    // 1. Title similarity (up to 55 points), checking both stripped core and full dual-script titles.
    let title_score = pair_title_score(&src_core, &cand_core)
        .max(pair_title_score(&src_full, &cand_full))
        .max(pair_title_score(&src_core, &cand_full));

    // 2. Artist similarity (up to 30 points)
    let mut src_artists: Vec<String> = source
        .artists
        .iter()
        .chain(src_feat.iter())
        .map(|a| normalize_text(a))
        .filter(|a| !a.is_empty())
        .collect();
    src_artists.dedup();

    let mut cand_artists: Vec<String> = candidate
        .artists
        .iter()
        .chain(cand_feat.iter())
        .map(|a| normalize_text(a))
        .filter(|a| !a.is_empty())
        .collect();
    cand_artists.dedup();

    let artist_score: i32 = if src_artists.is_empty() {
        15
    } else {
        let primary = &src_artists[0];
        let exact_primary = cand_artists
            .iter()
            .any(|ca| ca == primary || ca.contains(primary) || primary.contains(ca));
        let in_cand_title = primary.chars().count() >= 3 && cand_full.contains(primary);
        if exact_primary {
            30
        } else if in_cand_title {
            24
        } else {
            let any_match = src_artists.iter().any(|sa| {
                cand_artists
                    .iter()
                    .any(|ca| ca == sa || ca.contains(sa) || sa.contains(ca))
                    || (sa.chars().count() >= 3 && cand_full.contains(sa))
            });
            if any_match {
                26
            } else {
                // Compare each individual artist pairwise so multi-artist credits (e.g.
                // "Azumi Takahashi, Lotus Juice, ATLUS GAME MUSIC" vs "Atlus Sound Team")
                // keep proportional token overlap instead of getting diluted by co-artists.
                let mut best_pair = 0.0f32;
                for sa in &src_artists {
                    for ca in &cand_artists {
                        best_pair = best_pair.max(dice_similarity(sa, ca));
                    }
                    best_pair = best_pair.max(dice_similarity(sa, &cand_full) * 0.85);
                }
                let joined_src = src_artists.join(" ");
                let joined_cand = format!("{} {}", cand_artists.join(" "), cand_full);
                let sim = best_pair.max(dice_similarity(&joined_src, &joined_cand));
                (sim * 24.0).round() as i32
            }
        }
    };

    // 3. Duration proximity (up to +15, penalty down to -45)
    let duration_score: i32 = match (source.duration_secs, candidate.duration_secs) {
        (Some(s), Some(c)) => {
            let diff = s.abs_diff(c);
            if diff <= 3 {
                15
            } else if diff <= 8 {
                10
            } else if diff <= 15 {
                4
            } else if diff <= 30 {
                -6
            } else if diff <= 90 {
                -22
            } else {
                -45
            }
        }
        _ => 6,
    };

    // 4. Variant mismatch penalty (avoid picking karaoke/slowed/remix/live unless requested)
    let src_variants = variant_flags(&source.title);
    let cand_variants = variant_flags(&candidate.title);
    let extra_variant_penalty: i32 = if cand_variants.difference(&src_variants).next().is_some() {
        -35
    } else if src_variants.difference(&cand_variants).next().is_some() {
        -15
    } else {
        0
    };

    // 5. Cross-script artist bridge (e.g. Spotify romanized "Yorushika"/"Yuuri" vs YTM "ヨルシカ"/"優里"):
    // when title is an exact/near-exact match and duration matches within 3s with zero variant mismatch,
    // don't drop the official recording just because the artist script differs.
    let exact_dur_match = match (source.duration_secs, candidate.duration_secs) {
        (Some(s), Some(c)) => s.abs_diff(c) <= 3,
        _ => false,
    };
    let effective_artist_score =
        if artist_score < 20 && title_score >= 52 && exact_dur_match && extra_variant_penalty == 0 {
            20
        } else {
            artist_score
        };

    (title_score + effective_artist_score + duration_score + extra_variant_penalty).clamp(0, 100)
}

fn rank_candidates(source: &SourceTrack, pool: Vec<Track>) -> Vec<MatchedCandidate> {
    let mut seen = HashSet::new();
    let mut scored: Vec<MatchedCandidate> = Vec::new();
    for track in pool {
        if track.video_id.is_empty() || !seen.insert(track.video_id.clone()) {
            continue;
        }
        let score = score_candidate(source, &track).clamp(0, 100) as u8;
        scored.push(MatchedCandidate { track, score });
    }
    scored.sort_by_key(|c| std::cmp::Reverse(c.score));
    scored
}

fn describe_reason(
    source: &SourceTrack,
    best: Option<&MatchedCandidate>,
    confidence: MatchConfidence,
    matched_by_title: bool,
) -> String {
    let Some(cand) = best else {
        return "Not found on YouTube Music".to_string();
    };
    let dur_diff = match (source.duration_secs, cand.track.duration_secs) {
        (Some(s), Some(c)) => Some(s.abs_diff(c)),
        _ => None,
    };
    match confidence {
        MatchConfidence::High => {
            if matched_by_title {
                "Matched by title fallback".to_string()
            } else if cand.score >= 86 {
                "Exact song match".to_string()
            } else {
                "Matched edition / title variant".to_string()
            }
        }
        MatchConfidence::Review => {
            if let Some(diff) = dur_diff
                && diff > 12
            {
                return format!("Duration differs by {diff}s - verify version");
            }
            if matched_by_title {
                "Matched by title - verify artist or version".to_string()
            } else {
                "Title or artist differs slightly - check match".to_string()
            }
        }
        MatchConfidence::NotFound => "Not found on YouTube Music".to_string(),
    }
}

/// 3-stage automatic YouTube Music matcher modeled after Aeri:
/// 1) `Songs` search with full title + primary artist
/// 2) `Songs` search with cleaned core title + primary artist (handles remaster/feat differences)
/// 3) Unfiltered `All` search by title alone (catches uploads/videos or alternate titles)
pub async fn match_track_on_ytm(client: &InnertubeClient, source: &SourceTrack) -> MatchOutcome {
    let (core_title_raw, _) = extract_core_title_and_features(&source.title);
    let core_title = if core_title_raw.is_empty() {
        source.title.trim().to_string()
    } else {
        core_title_raw
    };
    let artist = source.primary_artist().trim();

    let mut pool: Vec<Track> = Vec::new();
    let mut matched_by_title = false;

    // Stage 1: Full title + artist in public Songs catalog (score all returned tracks)
    let q1 = if artist.is_empty() {
        source.title.trim().to_string()
    } else {
        format!("{} {}", source.title.trim(), artist)
    };
    if let Ok(page) = client.search_catalog(&q1, SearchFilter::Songs).await {
        pool.extend(page.tracks);
    }

    let mut ranked = rank_candidates(source, pool.clone());
    let has_non_ascii_title = !core_title.is_ascii();
    if ranked.first().is_some_and(|c| c.score >= if has_non_ascii_title { 80 } else { 72 }) {
        let cap = if ranked[0].score >= 88 { 2 } else { 5 };
        let candidates: Vec<MatchedCandidate> = ranked.into_iter().take(cap).collect();
        let reason = describe_reason(source, candidates.first(), MatchConfidence::High, false);
        return MatchOutcome {
            confidence: MatchConfidence::High,
            matched_by_title: false,
            reason,
            candidates,
        };
    }

    // Stage 2a: Cleaned core title + primary artist (handles remaster/feat suffix differences)
    let norm_raw = normalize_text(&source.title);
    let norm_core = normalize_text(&core_title);
    if !norm_core.is_empty() && norm_core != norm_raw {
        let q2 = if artist.is_empty() {
            core_title.clone()
        } else {
            format!("{core_title} {artist}")
        };
        if let Ok(page) = client.search_catalog(&q2, SearchFilter::Songs).await {
            pool.extend(page.tracks);
        }
        ranked = rank_candidates(source, pool.clone());
        if ranked.first().is_some_and(|c| c.score >= 72) {
            let cap = if ranked[0].score >= 88 { 2 } else { 5 };
            let candidates: Vec<MatchedCandidate> = ranked.into_iter().take(cap).collect();
            let reason = describe_reason(source, candidates.first(), MatchConfidence::High, false);
            return MatchOutcome {
                confidence: MatchConfidence::High,
                matched_by_title: false,
                reason,
                candidates,
            };
        }
    }

    // Stage 2b: Title-only Songs search (catches cross-script artists like Yorushika/ヨルシカ
    // and multi-artist OSTs where primary artist credits differ between Spotify and YTM).
    if !core_title.is_empty() && !artist.is_empty() {
        if let Ok(page) = client.search_catalog(&core_title, SearchFilter::Songs).await {
            pool.extend(page.tracks);
        }
        ranked = rank_candidates(source, pool.clone());
        if ranked.first().is_some_and(|c| c.score >= 76) {
            let cap = if ranked[0].score >= 88 { 2 } else { 5 };
            let candidates: Vec<MatchedCandidate> = ranked.into_iter().take(cap).collect();
            let reason = describe_reason(source, candidates.first(), MatchConfidence::High, true);
            return MatchOutcome {
                confidence: MatchConfidence::High,
                matched_by_title: true,
                reason,
                candidates,
            };
        }
    }

    // Stage 3: Unfiltered All search (includes Top Result card + Songs + Videos)
    let q3 = if artist.is_empty() {
        core_title.clone()
    } else {
        format!("{core_title} {artist}")
    };
    if !q3.is_empty() {
        if let Ok(page) = client.search_catalog(&q3, SearchFilter::All).await {
            pool.extend(page.tracks);
        }
        ranked = rank_candidates(source, pool);
        matched_by_title = true;
    }

    let best_score = ranked.first().map(|c| c.score).unwrap_or(0);
    if best_score >= 74 {
        let cap = if best_score >= 88 { 2 } else { 5 };
        let candidates: Vec<MatchedCandidate> = ranked.into_iter().take(cap).collect();
        let reason =
            describe_reason(source, candidates.first(), MatchConfidence::High, matched_by_title);
        MatchOutcome {
            confidence: MatchConfidence::High,
            matched_by_title,
            reason,
            candidates,
        }
    } else if best_score >= 30 && !ranked.is_empty() {
        let candidates: Vec<MatchedCandidate> =
            ranked.into_iter().take(MAX_REVIEW_CANDIDATES).collect();
        let reason = describe_reason(
            source,
            candidates.first(),
            MatchConfidence::Review,
            matched_by_title,
        );
        MatchOutcome {
            confidence: MatchConfidence::Review,
            matched_by_title,
            reason,
            candidates,
        }
    } else {
        let fallback_candidates: Vec<MatchedCandidate> = ranked.into_iter().take(3).collect();
        MatchOutcome {
            confidence: MatchConfidence::NotFound,
            matched_by_title: false,
            reason: "Not found on YouTube Music".to_string(),
            candidates: fallback_candidates,
        }
    }
}

const MAX_REVIEW_CANDIDATES: usize = 8;
const MAX_CUSTOM_SEARCH_RESULTS: usize = 16;

/// Combines unfiltered `All` (Top Result + Songs + Videos) and `Songs` search hits into a
/// deduplicated scrollable list (up to 16 candidates), keeping `All` top matches first so
/// YouTube Music's primary hit is never pushed out by lower-relevance song rows.
pub(crate) fn merge_custom_search_candidates(
    source: &SourceTrack,
    all_tracks: Vec<Track>,
    song_tracks: Vec<Track>,
) -> Vec<MatchedCandidate> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for track in all_tracks.into_iter().chain(song_tracks) {
        if track.video_id.is_empty() || !seen.insert(track.video_id.clone()) {
            continue;
        }
        let score = score_candidate(source, &track).clamp(0, 100) as u8;
        out.push(MatchedCandidate { track, score });
        if out.len() >= MAX_CUSTOM_SEARCH_RESULTS {
            break;
        }
    }
    out
}

/// Interactive custom search used inside the Doubtful-Song Inspector ("Find it yourself").
pub async fn custom_search_for_source(
    client: &InnertubeClient,
    source: &SourceTrack,
    query: &str,
) -> Vec<MatchedCandidate> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let all_tracks = client
        .search_catalog(trimmed, SearchFilter::All)
        .await
        .map(|p| p.tracks)
        .unwrap_or_default();
    let song_tracks = client
        .search_catalog(trimmed, SearchFilter::Songs)
        .await
        .map(|p| p.tracks)
        .unwrap_or_default();
    merge_custom_search_candidates(source, all_tracks, song_tracks)
}

#[cfg(test)]
mod tests {
    use crate::innertube::Track;
    use crate::transfer::sources::SourceTrack;

    use super::{extract_core_title_and_features, score_candidate};

    fn ytm_track(id: &str, title: &str, artists: &[&str], duration_secs: Option<u32>) -> Track {
        Track {
            video_id: id.to_string(),
            title: title.to_string(),
            artists: artists.iter().map(|s| (*s).to_string()).collect(),
            album: None,
            duration_secs,
            thumbnail_url: None,
            is_video: false,
        }
    }

    #[test]
    fn matches_differing_remaster_and_feat_titles_cleanly() {
        let (core, feat) = extract_core_title_and_features("Clarity (feat. Foxes) - 2012 Remaster");
        assert_eq!(core, "Clarity");
        assert_eq!(feat, vec!["Foxes"]);

        let src = SourceTrack {
            title: "Happier - Radio Edit".to_string(),
            artists: vec!["Marshmello".to_string(), "Bastille".to_string()],
            album: None,
            duration_secs: Some(214),
            cover_url: None,
        };
        let cand = ytm_track("vid1", "Happier (feat. Bastille)", &["Marshmello"], Some(214));
        assert!(score_candidate(&src, &cand) >= 90);
    }

    #[test]
    fn penalizes_karaoke_slowed_and_remix_variants_below_originals() {
        let src = SourceTrack {
            title: "Die For You".to_string(),
            artists: vec!["The Weeknd".to_string()],
            album: Some("Starboy".to_string()),
            duration_secs: Some(260),
            cover_url: None,
        };
        let original = ytm_track("orig", "Die For You", &["The Weeknd"], Some(260));
        let slowed = ytm_track(
            "slow",
            "Die For You (Slowed + Reverb)",
            &["The Weeknd"],
            Some(300),
        );
        let karaoke = ytm_track(
            "kar",
            "Die For You (Karaoke Version)",
            &["The Weeknd"],
            Some(260),
        );
        let remix = ytm_track("rem", "Die For You (Remix)", &["The Weeknd"], Some(260));

        let s_orig = score_candidate(&src, &original);
        assert!(s_orig >= 95);
        assert!(score_candidate(&src, &slowed) < s_orig - 35);
        assert!(score_candidate(&src, &karaoke) < s_orig - 30);
        assert!(score_candidate(&src, &remix) < s_orig - 30);
    }

    #[test]
    fn by_title_fallback_scores_artist_dash_title_video_uploads() {
        let src = SourceTrack {
            title: "Yoru ni Kakeru".to_string(),
            artists: vec!["YOASOBI".to_string()],
            album: None,
            duration_secs: Some(261),
            cover_url: None,
        };
        let upload = ytm_track(
            "vid_u",
            "YOASOBI - Yoru ni Kakeru (Official Audio)",
            &["JPop Archive"],
            Some(262),
        );
        let score = score_candidate(&src, &upload);
        assert!(score >= 75, "expected high fallback score, got {score}");
    }

    #[test]
    fn dual_script_cjk_and_romaji_titles_score_high() {
        let src = SourceTrack {
            title: "Shinunoga E-Wa".to_string(),
            artists: vec!["Fujii Kaze".to_string()],
            album: None,
            duration_secs: Some(185),
            cover_url: None,
        };
        let ytm = ytm_track(
            "vid_fk",
            "死ぬのがいいわ (Shinunoga E-Wa)",
            &["Fujii Kaze"],
            Some(186),
        );
        let score = score_candidate(&src, &ytm);
        assert!(score >= 85, "expected high dual-script score, got {score}");
    }

    #[test]
    fn cjk_cross_script_artist_matches_and_japanese_karaoke_is_penalized() {
        let src = SourceTrack {
            title: "ただ君に晴れ".to_string(),
            artists: vec!["Yorushika".to_string()],
            album: None,
            duration_secs: Some(198),
            cover_url: None,
        };
        let official = ytm_track("yt_yoru", "ただ君に晴れ", &["ヨルシカ"], Some(198));
        let karaoke = ytm_track(
            "yt_kar",
            "ただ君に晴れ(カラオケ)",
            &["歌っちゃ王"],
            Some(198),
        );
        let s_off = score_candidate(&src, &official);
        let s_kar = score_candidate(&src, &karaoke);
        assert!(s_off >= 85, "expected official CJK track >= 85, got {s_off}");
        assert!(s_kar < s_off - 30, "expected karaoke penalized: {s_kar} vs {s_off}");
    }

    #[test]
    fn multi_artist_ost_and_single_word_titles_score_high() {
        let august_src = SourceTrack {
            title: "august".to_string(),
            artists: vec!["Taylor Swift".to_string()],
            album: Some("folklore".to_string()),
            duration_secs: Some(262),
            cover_url: None,
        };
        let august_ytm = ytm_track("yt_aug", "august", &["Taylor Swift"], Some(262));
        assert_eq!(score_candidate(&august_src, &august_ytm), 100);

        let p3_src = SourceTrack {
            title: "It's Going Down Now".to_string(),
            artists: vec![
                "Azumi Takahashi".to_string(),
                "Lotus Juice".to_string(),
                "アトラスサウンドチーム".to_string(),
                "ATLUS GAME MUSIC".to_string(),
            ],
            album: None,
            duration_secs: Some(186),
            cover_url: None,
        };
        let p3_ytm = ytm_track(
            "yt_p3",
            "It's Going Down Now",
            &["Atlus Sound Team", "Azumi Takahashi"],
            Some(187),
        );
        assert!(score_candidate(&p3_src, &p3_ytm) >= 95);
    }

    #[test]
    fn custom_search_keeps_all_top_result_first_and_returns_more_than_six_deduped() {
        let src = SourceTrack {
            title: "Pelangi".to_string(),
            artists: vec!["Hivi!".to_string()],
            album: None,
            duration_secs: Some(217),
            cover_url: None,
        };
        let all_hits = vec![
            ytm_track("hivi_pelangi", "Pelangi", &["HIVI!"], Some(217)),
            ytm_track("dup_1", "Pelangi", &["Tasya"], Some(229)),
        ];
        let song_hits: Vec<Track> = (0..18)
            .map(|i| {
                if i == 0 {
                    ytm_track("dup_1", "Pelangi", &["Tasya"], Some(229))
                } else {
                    ytm_track(&format!("song_{i}"), &format!("Song {i}"), &["Artist"], Some(200))
                }
            })
            .collect();

        let merged = super::merge_custom_search_candidates(&src, all_hits, song_hits);
        assert_eq!(merged.len(), 16);
        assert_eq!(merged[0].track.video_id, "hivi_pelangi");
        assert_eq!(merged[1].track.video_id, "dup_1");
        assert_eq!(merged.iter().filter(|c| c.track.video_id == "dup_1").count(), 1);
    }
}
