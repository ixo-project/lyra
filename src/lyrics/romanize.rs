//! Lightweight on-demand romanization for non-Latin lyrics (Japanese Romaji, Chinese Pinyin,
//! Korean Revised Romanization, Cyrillic, Thai, etc.).
//!
//! - Zero extra Cargo crates and 0 KB idle RAM when disabled or playing Latin-script songs.
//! - Pure-Rust local transliterator handles Hiragana, Katakana, and Hangul offline in < 0.1 ms.
//! - For CJK ideographs (Kanji/Hanzi) and other scripts, batches lines through Google's lightweight
//!   public transliteration endpoint (`dt=rm`) using the shared `reqwest` client, with automatic
//!   fallback to local transliteration if offline.

use serde_json::Value;

use super::LyricsState;

const TRANSLITERATE_URL: &str = "https://translate.googleapis.com/translate_a/single";
const BATCH_MAX_LINES: usize = 16;
const BATCH_MAX_CHARS: usize = 1200;
/// Pilcrow delimiter survives Google `dt=rm` intact across Japanese, Chinese, Korean, and other
/// scripts (whereas raw `\n` is collapsed into spaces, causing line misalignment).
const BATCH_DELIMITER: &str = " ¶ ";
const BATCH_DELIMITER_CHAR: char = '¶';

/// Returns `true` when `ch` belongs to a non-Latin writing script that benefits from
/// romanized pronunciation guides (Japanese, Chinese, Korean, Cyrillic, Thai, Greek, Arabic, Indic).
fn is_non_latin_script_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0370..=0x03FF // Greek
            | 0x0400..=0x052F // Cyrillic
            | 0x0590..=0x06FF // Hebrew & Arabic
            | 0x0900..=0x0D7F // Devanagari & Indic
            | 0x0E00..=0x0E7F // Thai
            | 0x1100..=0x11FF // Hangul Jamo
            | 0x3040..=0x309F // Hiragana
            | 0x30A0..=0x30FF // Katakana
            | 0x3130..=0x318F // Hangul Compatibility Jamo
            | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs (Kanji / Hanzi)
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0xFF66..=0xFF9F // Halfwidth Katakana
    )
}

/// Returns `true` when `ch` requires contextual/dictionary reading (Kanji, Hanzi, Thai, etc.)
/// rather than pure phonetic kana/Hangul rules.
fn needs_contextual_reading(ch: char) -> bool {
    is_non_latin_script_char(ch)
        && !matches!(
            ch as u32,
            0x3040..=0x309F // Hiragana
                | 0x30A0..=0x30FF // Katakana
                | 0xAC00..=0xD7AF // Hangul Syllables
        )
}

pub fn has_non_latin_script(text: &str) -> bool {
    text.chars().any(is_non_latin_script_char)
}

pub fn lyrics_have_non_latin(state: &LyricsState) -> bool {
    match state {
        LyricsState::Synced { lines, .. } => lines
            .iter()
            .any(|l| !l.is_instrumental && has_non_latin_script(&l.text)),
        LyricsState::Plain { lines, .. } => lines.iter().any(|l| has_non_latin_script(l)),
        _ => false,
    }
}

/// Extracts plain raw lines in exact display index order from a `LyricsState`.
pub fn extract_raw_lines(state: &LyricsState) -> Vec<String> {
    match state {
        LyricsState::Synced { lines, .. } => lines
            .iter()
            .map(|l| {
                if l.is_instrumental {
                    String::new()
                } else {
                    l.text.clone()
                }
            })
            .collect(),
        LyricsState::Plain { lines, .. } => lines.clone(),
        _ => Vec::new(),
    }
}

/// Offline pure-Rust transliterator for Japanese Hiragana/Katakana (Hepburn) and Korean Hangul
/// (Revised Romanization). Returns `None` if no characters were transliterated.
pub fn romanize_local_line(line: &str) -> Option<String> {
    if !has_non_latin_script(line) {
        return None;
    }

    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len() * 2);
    let mut changed = false;
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];

        // Korean Hangul syllable decomposition (U+AC00..=U+D7A3)
        if ('\u{AC00}'..='\u{D7A3}').contains(&ch) {
            let code = ch as u32 - 0xAC00;
            let lead = (code / 588) as usize;
            let vowel = ((code % 588) / 28) as usize;
            let tail = (code % 28) as usize;
            out.push_str(HANGUL_LEADS[lead]);
            out.push_str(HANGUL_VOWELS[vowel]);
            out.push_str(HANGUL_TAILS[tail]);
            changed = true;
            i += 1;
            continue;
        }

        // Convert Katakana to Hiragana for unified Hepburn table lookup
        let hira = to_hiragana(ch);

        // Long vowel mark (ー): repeat the last ASCII vowel if present
        if ch == 'ー' {
            if let Some(last) = out.chars().last()
                && matches!(last, 'a' | 'e' | 'i' | 'o' | 'u')
            {
                out.push(last);
                changed = true;
            }
            i += 1;
            continue;
        }

        // Sokuon (っ/ッ): double the initial consonant of the following kana
        if hira == 'っ' {
            if let Some(&next_ch) = chars.get(i + 1) {
                let next_hira = to_hiragana(next_ch);
                let next_rom = chars
                    .get(i + 2)
                    .and_then(|&c2| kana_digraph(next_hira, to_hiragana(c2)))
                    .or_else(|| kana_single(next_hira));
                if let Some(rom) = next_rom
                    && let Some(first_c) = rom.chars().next()
                    && first_c.is_ascii_alphabetic()
                {
                    let doubled = if rom.starts_with("ch") { 't' } else { first_c };
                    out.push(doubled);
                    changed = true;
                    i += 1;
                    continue;
                }
            }
            i += 1;
            continue;
        }

        // 2-character kana digraph (e.g. きゃ -> kya, しゅ -> shu)
        if let Some(&next_ch) = chars.get(i + 1)
            && let Some(digraph) = kana_digraph(hira, to_hiragana(next_ch))
        {
            out.push_str(digraph);
            changed = true;
            i += 2;
            continue;
        }

        // Single kana character
        if let Some(single) = kana_single(hira) {
            out.push_str(single);
            changed = true;
            i += 1;
            continue;
        }

        out.push(ch);
        i += 1;
    }

    if changed {
        let trimmed = out.trim().to_string();
        if !trimmed.is_empty() && trimmed != line.trim() {
            return Some(trimmed);
        }
    }
    None
}

fn to_hiragana(ch: char) -> char {
    let code = ch as u32;
    if (0x30A1..=0x30F6).contains(&code) {
        char::from_u32(code - 0x60).unwrap_or(ch)
    } else {
        ch
    }
}

fn kana_digraph(a: char, b: char) -> Option<&'static str> {
    Some(match (a, b) {
        ('き', 'ゃ') => "kya",
        ('き', 'ゅ') => "kyu",
        ('き', 'ょ') => "kyo",
        ('し', 'ゃ') => "sha",
        ('し', 'ゅ') => "shu",
        ('し', 'ょ') => "sho",
        ('ち', 'ゃ') => "cha",
        ('ち', 'ゅ') => "chu",
        ('ち', 'ょ') => "cho",
        ('に', 'ゃ') => "nya",
        ('に', 'ゅ') => "nyu",
        ('に', 'ょ') => "nyo",
        ('ひ', 'ゃ') => "hya",
        ('ひ', 'ゅ') => "hyu",
        ('ひ', 'ょ') => "hyo",
        ('み', 'ゃ') => "mya",
        ('み', 'ゅ') => "myu",
        ('み', 'ょ') => "myo",
        ('り', 'ゃ') => "rya",
        ('り', 'ゅ') => "ryu",
        ('り', 'ょ') => "ryo",
        ('ぎ', 'ゃ') => "gya",
        ('ぎ', 'ゅ') => "gyu",
        ('ぎ', 'ょ') => "gyo",
        ('じ', 'ゃ') => "ja",
        ('じ', 'ゅ') => "ju",
        ('じ', 'ょ') => "jo",
        ('び', 'ゃ') => "bya",
        ('び', 'ゅ') => "byu",
        ('び', 'ょ') => "byo",
        ('ぴ', 'ゃ') => "pya",
        ('ぴ', 'ゅ') => "pyu",
        ('ぴ', 'ょ') => "pyo",
        ('ふ', 'ぁ') => "fa",
        ('ふ', 'ぃ') => "fi",
        ('ふ', 'ぇ') => "fe",
        ('ふ', 'ぉ') => "fo",
        ('て', 'ぃ') => "ti",
        ('で', 'ぃ') => "di",
        ('う', 'ぃ') => "wi",
        ('う', 'ぇ') => "we",
        ('う', 'ぉ') => "wo",
        ('ヴ', 'ぁ') => "va",
        ('ヴ', 'ぃ') => "vi",
        ('ヴ', 'ぇ') => "ve",
        ('ヴ', 'ぉ') => "vo",
        _ => return None,
    })
}

fn kana_single(ch: char) -> Option<&'static str> {
    Some(match ch {
        'あ' | 'ぁ' => "a",
        'い' | 'ぃ' => "i",
        'う' | 'ぅ' => "u",
        'え' | 'ぇ' => "e",
        'お' | 'ぉ' => "o",
        'か' => "ka",
        'き' => "ki",
        'く' => "ku",
        'け' => "ke",
        'こ' => "ko",
        'さ' => "sa",
        'し' => "shi",
        'す' => "su",
        'せ' => "se",
        'そ' => "so",
        'た' => "ta",
        'ち' => "chi",
        'つ' => "tsu",
        'て' => "te",
        'と' => "to",
        'な' => "na",
        'に' => "ni",
        'ぬ' => "nu",
        'ね' => "ne",
        'の' => "no",
        'は' => "ha",
        'ひ' => "hi",
        'ふ' => "fu",
        'へ' => "he",
        'ほ' => "ho",
        'ま' => "ma",
        'み' => "mi",
        'む' => "mu",
        'め' => "me",
        'も' => "mo",
        'や' | 'ゃ' => "ya",
        'ゆ' | 'ゅ' => "yu",
        'よ' | 'ょ' => "yo",
        'ら' => "ra",
        'り' => "ri",
        'る' => "ru",
        'れ' => "re",
        'ろ' => "ro",
        'わ' | 'ゎ' => "wa",
        'ゐ' => "wi",
        'ゑ' => "we",
        'を' => "o",
        'ん' => "n",
        'が' => "ga",
        'ぎ' => "gi",
        'ぐ' => "gu",
        'げ' => "ge",
        'ご' => "go",
        'ざ' => "za",
        'じ' => "ji",
        'ず' => "zu",
        'ぜ' => "ze",
        'ぞ' => "zo",
        'だ' => "da",
        'ぢ' => "ji",
        'づ' => "zu",
        'で' => "de",
        'ど' => "do",
        'ば' => "ba",
        'び' => "bi",
        'ぶ' => "bu",
        'べ' => "be",
        'ぼ' => "bo",
        'ぱ' => "pa",
        'ぴ' => "pi",
        'ぷ' => "pu",
        'ぺ' => "pe",
        'ぽ' => "po",
        'ゔ' => "vu",
        _ => return None,
    })
}

const HANGUL_LEADS: [&str; 19] = [
    "g", "kk", "n", "d", "tt", "r", "m", "b", "pp", "s", "ss", "", "j", "jj", "ch", "k", "t", "p",
    "h",
];

const HANGUL_VOWELS: [&str; 21] = [
    "a", "ae", "ya", "yae", "eo", "e", "yeo", "ye", "o", "wa", "wae", "oe", "yo", "u", "wo", "we",
    "wi", "yu", "eu", "ui", "i",
];

const HANGUL_TAILS: [&str; 28] = [
    "", "k", "k", "k", "n", "n", "n", "t", "l", "k", "m", "p", "l", "l", "l", "l", "m", "p", "p",
    "t", "t", "ng", "t", "t", "k", "t", "p", "t",
];

/// Parses the `dt=rm` JSON array from Google's public transliteration endpoint.
/// The response shape is `[[[..., null, null, "<source_romanization>"]], ...]`.
pub fn parse_google_rm_response(json: &Value) -> Option<String> {
    let sentences = json.get(0)?.as_array()?;
    let mut parts = Vec::new();
    for seg in sentences {
        if let Some(arr) = seg.as_array()
            && let Some(rm) = arr.get(3).and_then(Value::as_str)
            && !rm.trim().is_empty()
        {
            parts.push(rm);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(""))
    }
}

fn detect_batch_source_lang(batch: &[&str]) -> &'static str {
    let mut has_kana = false;
    let mut has_hangul = false;
    let mut has_cjk = false;
    for line in batch {
        for ch in line.chars() {
            let code = ch as u32;
            if (0x3040..=0x30FF).contains(&code) || (0xFF66..=0xFF9F).contains(&code) {
                has_kana = true;
            } else if (0xAC00..=0xD7AF).contains(&code) || (0x1100..=0x11FF).contains(&code) {
                has_hangul = true;
            } else if (0x3400..=0x9FFF).contains(&code) {
                has_cjk = true;
            }
        }
    }
    if has_kana {
        "ja"
    } else if has_hangul {
        "ko"
    } else if has_cjk {
        "zh-CN"
    } else {
        "auto"
    }
}

async fn fetch_batch_romanization(http: &reqwest::Client, batch: &[&str]) -> Option<Vec<String>> {
    let joined = batch
        .iter()
        .map(|s| s.replace(BATCH_DELIMITER_CHAR, " "))
        .collect::<Vec<_>>()
        .join(BATCH_DELIMITER);
    let sl = detect_batch_source_lang(batch);
    let resp = http
        .get(TRANSLITERATE_URL)
        .query(&[
            ("client", "gtx"),
            ("sl", sl),
            ("tl", "en"),
            ("dt", "rm"),
            ("q", joined.as_str()),
        ])
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux x86_64; rv:134.0) Gecko/20100101 Firefox/134.0",
        )
        .timeout(std::time::Duration::from_secs(7))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json = resp.json::<Value>().await.ok()?;
    let raw_rm = parse_google_rm_response(&json)?;
    let split: Vec<String> = raw_rm
        .split(BATCH_DELIMITER_CHAR)
        .map(|s| s.trim().to_string())
        .collect();
    if split.len() == batch.len() {
        Some(split)
    } else {
        None
    }
}

/// Romanizes every non-Latin lyric line in `lines`, returning a `Vec<String>` aligned 1:1 with
/// `lines` (empty string for Latin/instrumental lines so UI only shows sub-lines where helpful).
pub async fn romanize_lines(http: &reqwest::Client, lines: &[String]) -> Vec<String> {
    let mut out = vec![String::new(); lines.len()];
    let mut remote_indices = Vec::new();

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !has_non_latin_script(trimmed) {
            continue;
        }
        if trimmed.chars().any(needs_contextual_reading) {
            remote_indices.push(idx);
        } else if let Some(local) = romanize_local_line(trimmed) {
            out[idx] = local;
        }
    }

    if remote_indices.is_empty() {
        return out;
    }

    // Group contextual CJK/other lines into compact batches to minimize round-trips.
    let mut pos = 0;
    while pos < remote_indices.len() {
        let mut batch_idxs = Vec::new();
        let mut batch_texts = Vec::new();
        let mut char_sum = 0usize;

        while pos < remote_indices.len() && batch_idxs.len() < BATCH_MAX_LINES {
            let idx = remote_indices[pos];
            let text = lines[idx].trim();
            let add_len = text.len() + 1;
            if !batch_idxs.is_empty() && char_sum + add_len > BATCH_MAX_CHARS {
                break;
            }
            batch_idxs.push(idx);
            batch_texts.push(text);
            char_sum += add_len;
            pos += 1;
        }

        if let Some(rm_lines) = fetch_batch_romanization(http, &batch_texts).await {
            for (&idx, rm) in batch_idxs.iter().zip(rm_lines) {
                if !rm.is_empty() && rm != lines[idx].trim() {
                    out[idx] = rm;
                } else if let Some(local) = romanize_local_line(&lines[idx]) {
                    out[idx] = local;
                }
            }
        } else {
            // Offline or mismatched line count: gracefully fall back to local kana/Hangul reading.
            for &idx in &batch_idxs {
                if let Some(local) = romanize_local_line(&lines[idx]) {
                    out[idx] = local;
                }
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn detects_non_latin_scripts_accurately() {
        assert!(!has_non_latin_script("December (again) - Neck Deep"));
        assert!(!has_non_latin_script("Café résumé naïve 123"));
        assert!(has_non_latin_script("就算 雨後沒有彩虹"));
        assert!(has_non_latin_script("点描の唄"));
        assert!(has_non_latin_script("ありがとう"));
        assert!(has_non_latin_script("사랑해"));
        assert!(has_non_latin_script("Привет мир"));
    }

    #[test]
    fn local_romanizer_handles_kana_sokuon_chouon_and_hangul() {
        assert_eq!(
            romanize_local_line("ありがとう").as_deref(),
            Some("arigatou")
        );
        assert_eq!(
            romanize_local_line("ちょっとまって").as_deref(),
            Some("chottomatte")
        );
        assert_eq!(
            romanize_local_line("コーヒー").as_deref(),
            Some("koohii")
        );
        assert_eq!(
            romanize_local_line("きょうのそら").as_deref(),
            Some("kyounosora")
        );
        assert_eq!(
            romanize_local_line("사랑해").as_deref(),
            Some("saranghae")
        );
        assert_eq!(romanize_local_line("Hello world"), None);
    }

    #[test]
    fn parses_google_rm_transliteration_fixture_for_japanese_and_chinese() {
        let jp_fixture = json!([
            [[null, null, null, "Heiki yo daijōbudayo ¶ negai ni kawatte"]],
            null,
            "ja"
        ]);
        let jp_raw = parse_google_rm_response(&jp_fixture).expect("jp rm");
        let jp_lines: Vec<&str> = jp_raw.split(BATCH_DELIMITER_CHAR).map(str::trim).collect();
        assert_eq!(jp_lines, vec!["Heiki yo daijōbudayo", "negai ni kawatte"]);
        assert_eq!(
            detect_batch_source_lang(&["平気よ大丈夫だよ", "願いに変わって"]),
            "ja"
        );

        let zh_fixture = json!([
            [[null, null, null, "Jiùsuàn yǔhòu méiyǒu cǎihóng ¶ nǐ yīrán shì zuìměi"]],
            null,
            "zh-CN"
        ]);
        let zh_raw = parse_google_rm_response(&zh_fixture).expect("zh rm");
        let zh_lines: Vec<&str> = zh_raw.split(BATCH_DELIMITER_CHAR).map(str::trim).collect();
        assert_eq!(
            zh_lines,
            vec!["Jiùsuàn yǔhòu méiyǒu cǎihóng", "nǐ yīrán shì zuìměi"]
        );
        assert_eq!(detect_batch_source_lang(&["就算 雨後沒有彩虹"]), "zh-CN");
        assert_eq!(detect_batch_source_lang(&["사랑해 너를 기억해"]), "ko");
    }
}
