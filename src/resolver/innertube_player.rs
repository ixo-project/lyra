use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::header::{CONTENT_TYPE, HeaderName, HeaderValue, ORIGIN, USER_AGENT};
use serde_json::{Value, json};

use crate::audio::hls::{parse_hls_master_audio_uri, parse_hls_media_playlist};
use crate::resolver::cache::{DEFAULT_STREAM_TTL, ResolvedStream};

const PLAYER_ENDPOINT: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const EXPIRY_SAFETY_MARGIN: Duration = Duration::from_secs(5 * 60);
const MAX_PREFETCH_SEGMENT_BYTES: usize = 512 * 1024;

struct PlayerClientSpec {
    client_name: &'static str,
    client_name_id: &'static str,
    client_version: &'static str,
    device_make: &'static str,
    device_model: &'static str,
    os_name: &'static str,
    os_version: &'static str,
    user_agent: &'static str,
}

/// Direct InnerTube `/player` clients that serve unciphered progressive audio URLs
/// without JS deobfuscation or PO tokens (VISIONOS primary, IOS_PRODUCER for Made for Kids).
const PLAYER_CLIENTS: &[PlayerClientSpec] = &[
    PlayerClientSpec {
        client_name: "VISIONOS",
        client_name_id: "101",
        client_version: "1.02",
        device_make: "Apple",
        device_model: "RealityDevice17,1",
        os_name: "visionOS",
        os_version: "26.5.23O471",
        user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
    },
    PlayerClientSpec {
        client_name: "IOS_PRODUCER",
        client_name_id: "92",
        client_version: "0.147.945",
        device_make: "Apple",
        device_model: "iPhone16,2",
        os_name: "iPhone",
        os_version: "18.3.2.22D82",
        user_agent: "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
    },
];

fn classify_audio_mime(mime_type: &str) -> Option<(u8, &'static str)> {
    let lower = mime_type.to_ascii_lowercase();
    if !lower.starts_with("audio/") {
        return None;
    }
    if lower.contains("audio/mp4") {
        if lower.contains("mp4a.40.2") {
            return Some((3, "m4a"));
        }
        if !lower.contains("opus") {
            return Some((2, "m4a"));
        }
        return None;
    }
    if lower.contains("audio/mpeg") || lower.contains("audio/mp3") {
        return Some((1, "mp3"));
    }
    if (lower.contains("audio/ogg") || lower.contains("audio/webm")) && lower.contains("vorbis") {
        let ext = if lower.contains("webm") { "webm" } else { "ogg" };
        return Some((1, ext));
    }
    None
}

fn parse_u64_field(val: Option<&Value>) -> Option<u64> {
    let v = val?;
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn parse_expiry_duration(streaming_data: &Value) -> Duration {
    let parsed = parse_u64_field(streaming_data.get("expiresInSeconds"))
        .map(Duration::from_secs)
        .map(|d| d.saturating_sub(EXPIRY_SAFETY_MARGIN))
        .filter(|d| *d >= Duration::from_secs(60));

    match parsed {
        Some(ttl) => ttl.min(DEFAULT_STREAM_TTL),
        None => DEFAULT_STREAM_TTL,
    }
}

/// Prefers default/non-dubbed audio track when YouTube returns multiple language dubs for the same itag.
fn track_language_rank(fmt: &Value) -> u8 {
    let is_default = fmt
        .pointer("/audioTrack/audioIsDefault")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let display = fmt
        .pointer("/audioTrack/displayName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();

    if display.contains("original") {
        3
    } else if is_default || fmt.get("audioTrack").is_none() {
        2
    } else if display.contains("dubbed") {
        0
    } else {
        1
    }
}

/// Selects the highest-bitrate direct progressive audio format decodable by symphonia
/// (AAC-LC / M4A prioritized over MP3 / Vorbis; skips cipher-only and HLS manifests).
pub fn parse_player_audio_stream(root: &Value, user_agent: &str) -> Option<ResolvedStream> {
    let status = root
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)?;
    if !status.eq_ignore_ascii_case("OK") {
        return None;
    }

    let streaming_data = root.get("streamingData")?;
    let formats = streaming_data
        .get("adaptiveFormats")
        .and_then(Value::as_array)?;

    let mut best: Option<((u8, u8, u64), ResolvedStream)> = None;
    let ttl = parse_expiry_duration(streaming_data);

    for fmt in formats {
        let Some(url) = fmt.get("url").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if url.is_empty()
            || (!url.starts_with("https://") && !url.starts_with("http://"))
            || url.contains(".m3u8")
            || url.contains("/hls_playlist/")
        {
            continue;
        }

        let Some(mime) = fmt.get("mimeType").and_then(Value::as_str) else {
            continue;
        };
        let Some((mime_prio, ext)) = classify_audio_mime(mime) else {
            continue;
        };

        let lang_rank = track_language_rank(fmt);
        let bitrate = fmt
            .get("averageBitrate")
            .or_else(|| fmt.get("bitrate"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let key = (mime_prio, lang_rank, bitrate);

        if best.as_ref().is_none_or(|(best_key, _)| key > *best_key) {
            let content_length = parse_u64_field(fmt.get("contentLength")).filter(|&n| n > 0);
            let duration_secs = parse_u64_field(fmt.get("approxDurationMs"))
                .filter(|&ms| ms >= 1000)
                .map(|ms| (ms / 1000) as u32);
            let stream = ResolvedStream {
                url: url.to_string(),
                ext: Some(ext.to_string()),
                headers: vec![("User-Agent".to_string(), user_agent.to_string())],
                mime_type: Some(mime.to_string()),
                bitrate_kbps: (bitrate > 0).then_some((bitrate / 1000) as u32),
                content_length,
                duration_secs,
                hls_segments: None,
                first_segment: None,
                expires_at: Instant::now() + ttl,
            };
            best = Some((key, stream));
        }
    }

    best.map(|(_, stream)| stream)
}

async fn fetch_player_json(
    http: &reqwest::Client,
    video_id: &str,
    visitor_data: &str,
    spec: &PlayerClientSpec,
) -> Result<Value, String> {
    let visitor = visitor_data.trim();
    let mut client_obj = json!({
        "clientName": spec.client_name,
        "clientVersion": spec.client_version,
        "deviceMake": spec.device_make,
        "deviceModel": spec.device_model,
        "userAgent": spec.user_agent,
        "osName": spec.os_name,
        "osVersion": spec.os_version,
        "hl": "en",
        "gl": "US"
    });
    if !visitor.is_empty()
        && let Some(map) = client_obj.as_object_mut()
    {
        map.insert("visitorData".to_string(), Value::String(visitor.to_string()));
    }

    let body = json!({
        "context": { "client": client_obj },
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true
    });

    let mut req = http
        .post(PLAYER_ENDPOINT)
        .header(CONTENT_TYPE, "application/json")
        .header(USER_AGENT, spec.user_agent)
        .header(ORIGIN, "https://www.youtube.com")
        .header("X-YouTube-Client-Name", spec.client_name_id)
        .header("X-YouTube-Client-Version", spec.client_version)
        .json(&body)
        .timeout(Duration::from_secs(6));
    if !visitor.is_empty() {
        req = req.header("X-Goog-Visitor-Id", visitor);
    }

    let resp = req
        .send()
        .await
        .map_err(|err| format!("{} request failed: {err}", spec.client_name))?;
    if !resp.status().is_success() {
        return Err(format!("{} returned HTTP {}", spec.client_name, resp.status()));
    }
    resp.json::<Value>()
        .await
        .map_err(|err| format!("{} JSON parse failed: {err}", spec.client_name))
}

fn find_preferred_audio_track_id(root: &Value) -> Option<String> {
    let formats = root
        .pointer("/streamingData/adaptiveFormats")
        .and_then(Value::as_array)?;
    formats
        .iter()
        .filter(|f| f.get("itag").and_then(Value::as_u64) == Some(140))
        .max_by_key(|f| track_language_rank(f))
        .and_then(|f| f.pointer("/audioTrack/id"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

/// Resolves HLS audio-only AAC-LC (`GROUP-ID="234"`) segments from VISIONOS `/player`.
/// Used automatically on networks where YouTube cuts off progressive file URLs at 1 MiB.
pub async fn resolve_hls_direct(
    http: &reqwest::Client,
    video_id: &str,
    visitor_data: &str,
) -> Result<ResolvedStream, String> {
    let spec = &PLAYER_CLIENTS[0]; // VISIONOS
    let json = fetch_player_json(http, video_id, visitor_data, spec).await?;

    let status = json
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("UNKNOWN");
    if !status.eq_ignore_ascii_case("OK") {
        let reason = json
            .pointer("/playabilityStatus/reason")
            .and_then(Value::as_str)
            .unwrap_or("unplayable");
        return Err(format!("VISIONOS HLS {status}: {reason}"));
    }

    let streaming_data = json
        .get("streamingData")
        .ok_or_else(|| "VISIONOS response missing streamingData".to_string())?;
    let master_url = streaming_data
        .get("hlsManifestUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| "VISIONOS response missing hlsManifestUrl".to_string())?;

    let master_text = http
        .get(master_url)
        .header(USER_AGENT, spec.user_agent)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| format!("HLS master fetch failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("HLS master HTTP error: {e}"))?
        .text()
        .await
        .map_err(|e| format!("HLS master read failed: {e}"))?;

    let track_id = find_preferred_audio_track_id(&json);
    let media_url = parse_hls_master_audio_uri(&master_text, "234", track_id.as_deref())
        .ok_or_else(|| "HLS master missing AAC-LC group 234".to_string())?;

    let media_text = http
        .get(&media_url)
        .header(USER_AGENT, spec.user_agent)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| format!("HLS playlist fetch failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("HLS playlist HTTP error: {e}"))?
        .text()
        .await
        .map_err(|e| format!("HLS playlist read failed: {e}"))?;

    let (segments, total_secs_f64) = parse_hls_media_playlist(&media_text);
    if segments.is_empty() {
        return Err("HLS media playlist had 0 segments".to_string());
    }

    let duration_secs = parse_u64_field(json.pointer("/videoDetails/lengthSeconds"))
        .map(|s| s as u32)
        .or_else(|| (total_secs_f64 >= 1.0).then_some(total_secs_f64.round() as u32));
    let ttl = parse_expiry_duration(streaming_data);

    Ok(ResolvedStream {
        url: media_url,
        ext: Some("aac".to_string()),
        headers: vec![("User-Agent".to_string(), spec.user_agent.to_string())],
        mime_type: Some("audio/aac".to_string()),
        bitrate_kbps: Some(128),
        content_length: None,
        duration_secs,
        hls_segments: Some(segments),
        first_segment: None,
        expires_at: Instant::now() + ttl,
    })
}

/// Downloads HLS segment 0 bytes (~80 KB, capped at 512 KB) during hover/next prefetch
/// so clicking play starts decoding from RAM with zero network wait.
pub async fn prefetch_first_hls_segment(
    http: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
) -> Option<Arc<[u8]>> {
    let mut req = http.get(url).timeout(Duration::from_secs(5));
    for (k, v) in headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            req = req.header(name, val);
        }
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if let Some(len) = resp.content_length()
        && len as usize > MAX_PREFETCH_SEGMENT_BYTES
    {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    if bytes.is_empty() || bytes.len() > MAX_PREFETCH_SEGMENT_BYTES {
        return None;
    }
    Some(Arc::from(bytes.as_ref()))
}

/// Fast-path direct audio URL resolution via InnerTube `/youtubei/v1/player` using the same
/// shared `reqwest::Client` as the audio streamer (keeps IP family and TLS session identical).
pub async fn resolve_direct(
    http: &reqwest::Client,
    video_id: &str,
    visitor_data: &str,
) -> Result<ResolvedStream, String> {
    let mut last_err = String::from("no direct audio stream returned");

    for spec in PLAYER_CLIENTS {
        let json = match fetch_player_json(http, video_id, visitor_data, spec).await {
            Ok(v) => v,
            Err(err) => {
                last_err = err;
                continue;
            }
        };

        if let Some(stream) = parse_player_audio_stream(&json, spec.user_agent) {
            return Ok(stream);
        }

        let playability = json
            .pointer("/playabilityStatus/status")
            .and_then(Value::as_str)
            .unwrap_or("UNKNOWN");
        let reason = json
            .pointer("/playabilityStatus/reason")
            .and_then(Value::as_str)
            .unwrap_or("no direct format");
        last_err = format!("{} {}: {reason}", spec.client_name, playability);
    }

    Err(last_err)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::parse_player_audio_stream;

    #[test]
    fn picks_original_direct_aac_with_content_length_and_duration() {
        let fixture = json!({
            "playabilityStatus": { "status": "OK" },
            "streamingData": {
                "expiresInSeconds": "21540",
                "adaptiveFormats": [
                    {
                        "itag": 251,
                        "url": "https://rr1.googlevideo.com/videoplayback?itag=251",
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 160000
                    },
                    {
                        "itag": 140,
                        "url": "https://rr1.googlevideo.com/videoplayback?itag=140&lang=dub",
                        "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                        "bitrate": 131000,
                        "contentLength": "3400000",
                        "approxDurationMs": "205000",
                        "audioTrack": { "displayName": "Spanish (dubbed)", "audioIsDefault": false }
                    },
                    {
                        "itag": 140,
                        "url": "https://rr1.googlevideo.com/videoplayback?itag=140&lang=orig",
                        "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                        "bitrate": 131000,
                        "contentLength": "3412984",
                        "approxDurationMs": "205400",
                        "audioTrack": { "displayName": "English original", "audioIsDefault": true }
                    }
                ]
            }
        });

        let stream = parse_player_audio_stream(&fixture, "TestUA/1.0").expect("should pick original itag 140");
        assert_eq!(stream.url, "https://rr1.googlevideo.com/videoplayback?itag=140&lang=orig");
        assert_eq!(stream.ext.as_deref(), Some("m4a"));
        assert_eq!(stream.bitrate_kbps, Some(131));
        assert_eq!(stream.content_length, Some(3_412_984));
        assert_eq!(stream.duration_secs, Some(205));
    }

    #[test]
    fn rejects_non_ok_playability_status() {
        let fixture = json!({
            "playabilityStatus": {
                "status": "LOGIN_REQUIRED",
                "reason": "Sign in to confirm your age"
            },
            "streamingData": {
                "adaptiveFormats": [{
                    "url": "https://rr1.googlevideo.com/videoplayback?itag=140",
                    "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                    "bitrate": 128000
                }]
            }
        });
        assert!(parse_player_audio_stream(&fixture, "TestUA/1.0").is_none());
    }
}
