pub const DURATION_TOLERANCE_SECS: f64 = 3.0;

const NOISE_BRACKET_KEYWORDS: &[&str] = &[
    "official",
    "video",
    "audio",
    "lyric",
    "lyrics",
    "visualizer",
    "visualiser",
    "mv",
    "m/v",
    "music video",
    "hd",
    "hq",
    "4k",
    "remaster",
    "remastered",
    "explicit",
    "clean",
    "radio edit",
    "album version",
    "single version",
    "bonus track",
    "prod.",
    "feat.",
    "feat ",
    "ft.",
    "ft ",
    "featuring",
    "with ",
];

fn normalize_quotes(input: &str) -> String {
    input
        .replace(['\u{2018}', '\u{2019}'], "'")
        .replace(['\u{201C}', '\u{201D}'], "\"")
}

fn collapse_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_noise_segment(inner: &str) -> bool {
    let lower = inner.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    NOISE_BRACKET_KEYWORDS
        .iter()
        .any(|kw| lower == *kw || lower.starts_with(kw) || lower.contains(kw))
}

fn strip_noise_brackets(input: &str, open: char, close: char) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(open) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + open.len_utf8()..];
        let Some(end) = after_open.find(close) else {
            out.push_str(&rest[start..]);
            return out;
        };
        let inner = &after_open[..end];
        if !is_noise_segment(inner) {
            out.push(open);
            out.push_str(inner);
            out.push(close);
        }
        rest = &after_open[end + close.len_utf8()..];
    }
    out.push_str(rest);
    out
}

fn strip_trailing_feat(input: &str) -> &str {
    let lower = input.to_ascii_lowercase();
    for marker in [" feat. ", " feat ", " ft. ", " ft ", " featuring "] {
        if let Some(idx) = lower.find(marker) {
            return &input[..idx];
        }
    }
    input
}

/// Cleans YouTube Music track titles by removing video/audio/MV/lyrics/feat suffixes
/// while preserving meaningful version qualifiers like `(Acoustic)`.
pub fn normalize_title(raw: &str) -> String {
    let step1 = normalize_quotes(raw);
    let step2 = strip_noise_brackets(&step1, '(', ')');
    let step3 = strip_noise_brackets(&step2, '[', ']');
    let step4 = strip_trailing_feat(&step3);
    let trimmed = step4
        .trim()
        .trim_end_matches(['-', '|', '/', ':'])
        .trim();
    collapse_whitespace(trimmed)
}

/// Cleans YouTube Music artist names (removes `- Topic`, `VEVO`, and `feat.` suffixes).
pub fn normalize_artist(raw: &str) -> String {
    let step1 = normalize_quotes(raw);
    let step2 = strip_trailing_feat(&step1);
    let mut cleaned = step2.trim();

    for suffix in [" - Topic", " - topic", " VEVO", " vevo", "Vevo", "VEVO"] {
        if let Some(prefix) = cleaned.strip_suffix(suffix)
            && !prefix.trim().is_empty()
        {
            cleaned = prefix.trim();
        }
    }

    collapse_whitespace(cleaned)
}

/// Returns true if candidate duration is within `tolerance_secs` of target duration,
/// or if either side lacks duration metadata.
pub fn duration_matches(
    candidate_secs: Option<f64>,
    target_secs: Option<u32>,
    tolerance_secs: f64,
) -> bool {
    match (candidate_secs, target_secs) {
        (Some(cand), Some(target)) => (cand - f64::from(target)).abs() <= tolerance_secs,
        _ => true,
    }
}

pub fn duration_delta(candidate_secs: Option<f64>, target_secs: Option<u32>) -> f64 {
    match (candidate_secs, target_secs) {
        (Some(cand), Some(target)) => (cand - f64::from(target)).abs(),
        _ => f64::INFINITY,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DURATION_TOLERANCE_SECS, duration_matches, normalize_artist, normalize_title,
    };

    #[test]
    fn normalizes_common_youtube_title_suffixes() {
        assert_eq!(
            normalize_title("Blinding Lights (Official Audio)"),
            "Blinding Lights"
        );
        assert_eq!(
            normalize_title("Song Name [MV] (Official Music Video) [HD]"),
            "Song Name"
        );
        assert_eq!(
            normalize_title("Stay (feat. Justin Bieber) (Lyrics)"),
            "Stay"
        );
        assert_eq!(
            normalize_title("Dreaming ft. Someone (Visualizer)"),
            "Dreaming"
        );
        assert_eq!(
            normalize_title("Everlong (Acoustic) (Official Audio)"),
            "Everlong (Acoustic)"
        );
    }

    #[test]
    fn normalizes_artist_topic_and_vevo_suffixes() {
        assert_eq!(normalize_artist("Lauv - Topic"), "Lauv");
        assert_eq!(normalize_artist("TaylorSwiftVEVO"), "TaylorSwift");
        assert_eq!(normalize_artist("Artist A feat. Artist B"), "Artist A");
    }

    #[test]
    fn checks_duration_tolerance_within_3_seconds() {
        assert!(duration_matches(Some(205.0), Some(205), DURATION_TOLERANCE_SECS));
        assert!(duration_matches(Some(208.0), Some(205), DURATION_TOLERANCE_SECS));
        assert!(duration_matches(Some(202.0), Some(205), DURATION_TOLERANCE_SECS));
        assert!(!duration_matches(Some(208.5), Some(205), DURATION_TOLERANCE_SECS));
        assert!(duration_matches(Some(200.0), None, DURATION_TOLERANCE_SECS));
        assert!(duration_matches(None, Some(200), DURATION_TOLERANCE_SECS));
    }
}
