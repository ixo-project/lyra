/// Lead time applied during live playback so the active lyric highlights on-beat.
pub const LYRIC_TIMING_LEAD_MS: u64 = 150;
const INTRO_INSTRUMENTAL_MIN_MS: u64 = 5_500;
const GAP_INSTRUMENTAL_MIN_MS: u64 = 8_000;
const LINE_TAIL_BEFORE_GAP_MS: u64 = 3_500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricWord {
    pub start_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricLine {
    pub timestamp_ms: Option<u64>,
    pub text: String,
    pub is_instrumental: bool,
    pub words: Vec<LyricWord>,
}

fn parse_timestamp_tag(tag: &str) -> Option<u64> {
    let trimmed = tag.trim();
    let (min_str, rest) = trimmed.split_once(':')?;
    if min_str.is_empty() || !min_str.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mins: u64 = min_str.parse().ok()?;

    let (sec_str, frac_ms) = if let Some((s, f)) = rest.split_once('.').or_else(|| rest.split_once(':')) {
        if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        if f.is_empty() || !f.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let ms = match f.len() {
            1 => f.parse::<u64>().ok()? * 100,
            2 => f.parse::<u64>().ok()? * 10,
            _ => f[..3].parse::<u64>().ok()?,
        };
        (s, ms)
    } else {
        if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        (rest, 0)
    };

    let secs: u64 = sec_str.parse().ok()?;
    Some(mins.saturating_mul(60_000).saturating_add(secs.saturating_mul(1000)).saturating_add(frac_ms))
}

fn parse_offset_ms(tag: &str) -> Option<i64> {
    let (key, val) = tag.split_once(':')?;
    if !key.trim().eq_ignore_ascii_case("offset") {
        return None;
    }
    val.trim().parse::<i64>().ok()
}

fn apply_offset(ts_ms: u64, offset_ms: i64) -> u64 {
    if offset_ms >= 0 {
        ts_ms.saturating_add(offset_ms as u64)
    } else {
        ts_ms.saturating_sub(offset_ms.unsigned_abs())
    }
}

/// Parses optional Enhanced LRC inline word timestamps (`<mm:ss.xx>word ...`)
/// returning cleaned plain text alongside per-word start timestamps.
fn parse_enhanced_words(raw_text: &str, offset_ms: i64) -> (String, Vec<LyricWord>) {
    if !raw_text.contains('<') {
        return (raw_text.trim().to_string(), Vec::new());
    }
    let mut words: Vec<LyricWord> = Vec::new();
    let mut clean = String::with_capacity(raw_text.len());
    let mut rest = raw_text.trim();
    let mut pending_ts: Option<u64> = None;

    while !rest.is_empty() {
        if let Some(open_idx) = rest.find('<') {
            let before = &rest[..open_idx];
            if !before.is_empty() {
                clean.push_str(before);
                if let Some(ts) = pending_ts {
                    let trimmed = before.trim();
                    if !trimmed.is_empty() {
                        words.push(LyricWord {
                            start_ms: apply_offset(ts, offset_ms),
                            text: trimmed.to_string(),
                        });
                    }
                }
            }
            let after_open = &rest[open_idx + 1..];
            if let Some(close_idx) = after_open.find('>') {
                let tag = &after_open[..close_idx];
                if let Some(ts) = parse_timestamp_tag(tag) {
                    pending_ts = Some(ts);
                    rest = &after_open[close_idx + 1..];
                    continue;
                }
            }
            // Literal '<' (not a valid timestamp tag): keep as plain text.
            clean.push('<');
            rest = after_open;
        } else {
            clean.push_str(rest);
            if let Some(ts) = pending_ts {
                let trimmed = rest.trim();
                if !trimmed.is_empty() {
                    words.push(LyricWord {
                        start_ms: apply_offset(ts, offset_ms),
                        text: trimmed.to_string(),
                    });
                }
            }
            break;
        }
    }

    let normalized = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    (normalized, words)
}

/// Parses standard LRC (`[mm:ss.xx] text`) and Enhanced LRC (`[mm:ss.xx]<mm:ss.xx>word`)
/// into sorted `LyricLine`s. Supports multiple timestamps per line and `[offset:...]`.
pub fn parse_lrc(raw: &str) -> Vec<LyricLine> {
    let mut offset_ms: i64 = 0;
    let mut entries: Vec<(u64, String, Vec<LyricWord>)> = Vec::new();

    for line in raw.lines() {
        let mut rest = line.trim();
        if rest.is_empty() {
            continue;
        }

        let mut timestamps = Vec::new();
        while rest.starts_with('[') {
            let Some(close_idx) = rest.find(']') else {
                break;
            };
            let tag = &rest[1..close_idx];
            if let Some(ts) = parse_timestamp_tag(tag) {
                timestamps.push(ts);
                rest = &rest[close_idx + 1..];
            } else {
                if let Some(off) = parse_offset_ms(tag) {
                    offset_ms = off;
                }
                rest = &rest[close_idx + 1..];
                if timestamps.is_empty() && rest.trim().is_empty() {
                    break;
                }
            }
        }

        let (text, words) = parse_enhanced_words(rest, offset_ms);
        if timestamps.is_empty() || text.is_empty() {
            continue;
        }
        let multi = timestamps.len() > 1;
        for ts in timestamps {
            entries.push((
                ts,
                text.clone(),
                if multi { Vec::new() } else { words.clone() },
            ));
        }
    }

    let mut lines: Vec<LyricLine> = entries
        .into_iter()
        .map(|(ts, text, words)| LyricLine {
            timestamp_ms: Some(apply_offset(ts, offset_ms)),
            text,
            is_instrumental: false,
            words,
        })
        .collect();

    lines.sort_by_key(|l| l.timestamp_ms.unwrap_or(u64::MAX));
    lines
}

/// Inserts subtle instrumental break markers (`...`) for long intros (> 5.5 s) and
/// long musical interludes (> 8 s between consecutive synced lines).
pub fn with_instrumental_gaps(lines: Vec<LyricLine>) -> Vec<LyricLine> {
    if lines.is_empty() {
        return lines;
    }

    let mut out = Vec::with_capacity(lines.len() + 4);
    if let Some(first_ts) = lines[0].timestamp_ms
        && first_ts >= INTRO_INSTRUMENTAL_MIN_MS
    {
        out.push(LyricLine {
            timestamp_ms: Some(0),
            text: "...".to_string(),
            is_instrumental: true,
            words: Vec::new(),
        });
    }

    for i in 0..lines.len() {
        let cur_ts = lines[i].timestamp_ms;
        let next_ts = lines.get(i + 1).and_then(|n| n.timestamp_ms);
        out.push(lines[i].clone());
        if let (Some(a), Some(b)) = (cur_ts, next_ts)
            && b.saturating_sub(a) >= GAP_INSTRUMENTAL_MIN_MS
        {
            out.push(LyricLine {
                timestamp_ms: Some(a.saturating_add(LINE_TAIL_BEFORE_GAP_MS)),
                text: "...".to_string(),
                is_instrumental: true,
                words: Vec::new(),
            });
        }
    }

    out
}

/// Returns the index of the latest synced lyric line at or before `position_ms`.
pub fn active_line_index(lines: &[LyricLine], position_ms: u64) -> Option<usize> {
    let mut active = None;
    for (idx, line) in lines.iter().enumerate() {
        let Some(ts) = line.timestamp_ms else {
            continue;
        };
        if position_ms >= ts {
            active = Some(idx);
        } else {
            break;
        }
    }
    active
}

/// Computes normalized sing-along progress (`0.0..=1.0`) for `lines[active_idx]`:
/// uses real Enhanced LRC `<mm:ss.xx>` word timestamps when available, or smooth
/// duration-interpolated progress for standard line-synced and instrumental entries.
pub fn active_line_progress(lines: &[LyricLine], active_idx: usize, position_ms: u64) -> f32 {
    let Some(line) = lines.get(active_idx) else {
        return 0.0;
    };
    let Some(start_ms) = line.timestamp_ms else {
        return 0.0;
    };
    if position_ms <= start_ms {
        return 0.0;
    }

    let next_start_ms = lines
        .get(active_idx + 1)
        .and_then(|n| n.timestamp_ms)
        .filter(|&ns| ns > start_ms);

    // Enhanced LRC word-synced progress when word timestamps exist.
    if !line.words.is_empty() {
        let total_chars: usize = line.words.iter().map(|w| w.text.chars().count().max(1)).sum();
        if total_chars > 0 {
            let mut completed: f32 = 0.0;
            for (wi, w) in line.words.iter().enumerate() {
                let w_len = w.text.chars().count().max(1) as f32;
                let w_end = line
                    .words
                    .get(wi + 1)
                    .map(|nw| nw.start_ms)
                    .or(next_start_ms)
                    .unwrap_or_else(|| w.start_ms.saturating_add(650))
                    .max(w.start_ms.saturating_add(120));
                if position_ms >= w_end {
                    completed += w_len;
                } else if position_ms > w.start_ms {
                    let frac = (position_ms - w.start_ms) as f32 / (w_end - w.start_ms) as f32;
                    completed += w_len * frac.clamp(0.0, 1.0);
                    break;
                } else {
                    break;
                }
            }
            return (completed / total_chars as f32).clamp(0.0, 1.0);
        }
    }

    let default_dur = if line.is_instrumental { 5_000 } else { 4_000 };
    let max_vocal_dur = 6_500u64;
    let span_ms = match next_start_ms {
        Some(ns) => {
            let raw = ns.saturating_sub(start_ms).max(400);
            if line.is_instrumental {
                raw
            } else {
                raw.min(max_vocal_dur)
            }
        }
        None => default_dur,
    };

    ((position_ms - start_ms) as f32 / span_ms as f32).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::{
        LyricLine, active_line_index, active_line_progress, parse_lrc, with_instrumental_gaps,
    };

    #[test]
    fn parses_timestamps_multiple_tags_and_ignores_metadata() {
        let sample = "\
[ar:Lauv]
[ti:Paris in the Rain]
[00:12.50]All I know is
[00:16.250][01:02.10]We could go anywhere we want
[00:20.00]
[00:25]Final line
";
        let parsed = parse_lrc(sample);
        assert_eq!(
            parsed,
            vec![
                LyricLine {
                    timestamp_ms: Some(12_500),
                    text: "All I know is".to_string(),
                    is_instrumental: false,
                    words: Vec::new(),
                },
                LyricLine {
                    timestamp_ms: Some(16_250),
                    text: "We could go anywhere we want".to_string(),
                    is_instrumental: false,
                    words: Vec::new(),
                },
                LyricLine {
                    timestamp_ms: Some(25_000),
                    text: "Final line".to_string(),
                    is_instrumental: false,
                    words: Vec::new(),
                },
                LyricLine {
                    timestamp_ms: Some(62_100),
                    text: "We could go anywhere we want".to_string(),
                    is_instrumental: false,
                    words: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn parses_enhanced_lrc_word_tags_and_computes_progress() {
        let sample = "[00:10.00]<00:10.00>Hello <00:11.00>world\n[00:12.00]Next\n";
        let parsed = parse_lrc(sample);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].text, "Hello world");
        assert_eq!(parsed[0].words.len(), 2);
        assert_eq!(parsed[0].words[0].start_ms, 10_000);
        assert_eq!(parsed[0].words[1].start_ms, 11_000);

        let mid = active_line_progress(&parsed, 0, 11_000);
        assert!((mid - 0.5).abs() < 0.05, "expected ~0.5 at word boundary, got {mid}");
        assert!((active_line_progress(&parsed, 0, 12_000) - 1.0).abs() < 0.01);
    }

    #[test]
    fn inserts_instrumental_markers_for_long_intro_and_interlude() {
        let parsed = parse_lrc("[00:08.00]First verse\n[00:20.00]Chorus\n");
        let enriched = with_instrumental_gaps(parsed);
        assert_eq!(enriched.len(), 4);
        assert!(enriched[0].is_instrumental);
        assert_eq!(enriched[0].timestamp_ms, Some(0));
        assert_eq!(enriched[1].text, "First verse");
        assert!(enriched[2].is_instrumental);
        assert_eq!(enriched[2].timestamp_ms, Some(11_500));
        assert_eq!(enriched[3].text, "Chorus");
    }

    #[test]
    fn applies_lrc_offset_and_finds_active_line() {
        let sample = "[offset:-500]\n[00:05.00]Line A\n[00:10.00]Line B\n";
        let parsed = parse_lrc(sample);
        assert_eq!(parsed[0].timestamp_ms, Some(4_500));
        assert_eq!(parsed[1].timestamp_ms, Some(9_500));

        assert_eq!(active_line_index(&parsed, 2_000), None);
        assert_eq!(active_line_index(&parsed, 4_500), Some(0));
        assert_eq!(active_line_index(&parsed, 9_499), Some(0));
        assert_eq!(active_line_index(&parsed, 9_500), Some(1));
        assert_eq!(active_line_index(&parsed, 40_000), Some(1));
    }
}
