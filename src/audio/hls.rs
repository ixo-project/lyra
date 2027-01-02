use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use reqwest::header::{HeaderName, HeaderValue};
use symphonia::core::audio::{Channels, SampleBuffer};
use symphonia::core::codecs::{CODEC_TYPE_AAC, CodecParameters, Decoder, DecoderOptions};
use symphonia::core::formats::Packet;
use tokio::runtime::Handle;

use crate::audio::player::{ActiveOutput, AudioCommand, AudioEvent, adapt_and_resample};

const AAC_SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];
const AAC_FRAME_SAMPLES: f64 = 1024.0;

#[derive(Debug, Clone, PartialEq)]
pub struct HlsSegment {
    pub start_secs: f64,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AdtsFrame {
    pub payload: Range<usize>,
    pub sample_rate: u32,
    pub channels: u16,
    pub next_offset: usize,
}

/// Extracts the audio rendition media playlist URL for `group_id` (e.g. `"234"`, AAC-LC)
/// from an HLS master playlist, preferring `audio_track_id` when the video has dubbed tracks.
pub fn parse_hls_master_audio_uri(
    master: &str,
    group_id: &str,
    audio_track_id: Option<&str>,
) -> Option<String> {
    let group_needle = format!("GROUP-ID=\"{group_id}\"");
    let matching: Vec<&str> = master
        .lines()
        .map(str::trim)
        .filter(|line| {
            line.starts_with("#EXT-X-MEDIA:")
                && line.contains("TYPE=AUDIO")
                && line.contains(&group_needle)
                && line.contains("URI=\"")
        })
        .collect();

    if matching.is_empty() {
        return None;
    }

    let picked = audio_track_id
        .and_then(|id| {
            let needle = format!("YT-EXT-AUDIO-CONTENT-ID=\"{id}\"");
            matching.iter().copied().find(|l| l.contains(&needle))
        })
        .or_else(|| matching.iter().copied().find(|l| l.contains("DEFAULT=YES")))
        .or_else(|| matching.first().copied())?;

    let after_uri = &picked[picked.find("URI=\"")? + 5..];
    let end = after_uri.find('"')?;
    Some(after_uri[..end].to_string())
}

/// Parses an HLS media playlist (`#EXTINF` + segment URLs) into timestamped segments and total duration.
pub fn parse_hls_media_playlist(media: &str) -> (Vec<HlsSegment>, f64) {
    let mut segments = Vec::new();
    let mut cursor_secs = 0.0;
    let mut next_dur = 0.0;

    for raw in media.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            next_dur = rest
                .split(',')
                .next()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(0.0);
        } else if !line.starts_with('#') {
            segments.push(HlsSegment {
                start_secs: cursor_secs,
                url: line.to_string(),
            });
            cursor_secs += next_dur;
            next_dur = 0.0;
        }
    }

    (segments, cursor_secs)
}

/// Skips an optional leading ID3v2 tag (Apple packed HLS audio starts with a timestamp ID3 header).
pub fn skip_id3_header(data: &[u8]) -> usize {
    if data.len() < 10 || &data[..3] != b"ID3" {
        return 0;
    }
    let size = data[6..10]
        .iter()
        .fold(0usize, |acc, &b| (acc << 7) | usize::from(b & 0x7F));
    let footer = if data[5] & 0x10 != 0 { 10 } else { 0 };
    (10 + size + footer).min(data.len())
}

/// Parses one ADTS AAC frame starting at `off`.
pub fn parse_adts_frame(data: &[u8], off: usize) -> Option<AdtsFrame> {
    let h = data.get(off..off + 7)?;
    if h[0] != 0xFF || (h[1] & 0xF6) != 0xF0 {
        return None;
    }
    let header_len = if (h[1] & 1) == 1 { 7 } else { 9 };
    let rate_idx = ((h[2] >> 2) & 0x0F) as usize;
    let sample_rate = *AAC_SAMPLE_RATES.get(rate_idx)?;
    let channels = u16::from(((h[2] & 1) << 2) | (h[3] >> 6));
    let frame_len =
        (usize::from(h[3] & 3) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
    if frame_len < header_len || off + frame_len > data.len() || (h[6] & 3) != 0 {
        return None;
    }
    Some(AdtsFrame {
        payload: (off + header_len)..(off + frame_len),
        sample_rate,
        channels,
        next_offset: off + frame_len,
    })
}

fn find_first_adts(data: &[u8], start: usize) -> Option<(usize, AdtsFrame)> {
    let limit = data.len().min(start.saturating_add(4096));
    for off in start..limit {
        if let Some(frame) = parse_adts_frame(data, off) {
            return Some((off, frame));
        }
    }
    None
}

fn segment_index_for_time(segments: &[HlsSegment], target_secs: f64) -> usize {
    if segments.is_empty() {
        return 0;
    }
    let mut best = 0;
    for (idx, seg) in segments.iter().enumerate() {
        if seg.start_secs <= target_secs {
            best = idx;
        } else {
            break;
        }
    }
    best
}

fn channel_mask(channels: u16) -> Channels {
    match channels {
        1 => Channels::FRONT_LEFT,
        _ => Channels::FRONT_LEFT | Channels::FRONT_RIGHT,
    }
}

async fn download_segment_bytes(
    http: reqwest::Client,
    url: String,
    headers: Vec<(String, String)>,
) -> Result<Arc<[u8]>, String> {
    let mut req = http.get(&url).timeout(Duration::from_secs(12));
    for (k, v) in &headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            req = req.header(name, val);
        }
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    if status == reqwest::StatusCode::FORBIDDEN {
        return Err("HTTP 403".to_string());
    }
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    resp.bytes()
        .await
        .map(|b| Arc::<[u8]>::from(&b[..]))
        .map_err(|e| e.to_string())
}

/// Abort-on-drop HLS segment download handle so switching tracks or seeking
/// cancels in-flight lookahead downloads immediately instead of letting them pile up.
struct SegmentFetch {
    rx: mpsc::Receiver<Result<Arc<[u8]>, String>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for SegmentFetch {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn spawn_segment_fetch(
    rt: &Handle,
    http: &reqwest::Client,
    url: String,
    headers: &[(String, String)],
) -> SegmentFetch {
    let (tx, rx) = mpsc::channel();
    let http_c = http.clone();
    let headers_c = headers.to_vec();
    let handle = rt.spawn(async move {
        let res = download_segment_bytes(http_c, url, headers_c).await;
        let _ = tx.send(res);
    });
    SegmentFetch { rx, handle }
}

fn wait_segment(
    fetch: &SegmentFetch,
    cmd_rx: &mpsc::Receiver<AudioCommand>,
    cancel: &AtomicBool,
    pending_seek: &mut Option<f32>,
) -> Result<Arc<[u8]>, SegmentWaitInterrupt> {
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(SegmentWaitInterrupt::Cancelled);
        }
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                AudioCommand::Stop => return Err(SegmentWaitInterrupt::Stop),
                next @ (AudioCommand::PlayUrl { .. }
                | AudioCommand::PlayHls { .. }
                | AudioCommand::PlayFile { .. }) => {
                    return Err(SegmentWaitInterrupt::NextCommand(Box::new(next)));
                }
                AudioCommand::SeekRatio(r) => {
                    *pending_seek = Some(r);
                    return Err(SegmentWaitInterrupt::Seek);
                }
                AudioCommand::Pause
                | AudioCommand::Resume
                | AudioCommand::SetVolume(_)
                | AudioCommand::SetMuted(_) => {}
            }
        }
        match fetch.rx.recv_timeout(Duration::from_millis(20)) {
            Ok(Ok(bytes)) => return Ok(bytes),
            Ok(Err(err)) => return Err(SegmentWaitInterrupt::Error(err)),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(SegmentWaitInterrupt::Error(
                    "Segment fetch task dropped.".to_string(),
                ));
            }
        }
    }
}

enum SegmentWaitInterrupt {
    Cancelled,
    Stop,
    NextCommand(Box<AudioCommand>),
    Seek,
    Error(String),
}

/// Plays HLS AAC-LC packed-audio segments (`itag=234`) directly with Symphonia's AAC decoder
/// and a single-segment lookahead (~100-150 KB RAM), supporting instant seek and resume.
#[allow(clippy::too_many_arguments)]
pub fn play_hls_segments<F>(
    rt: &Handle,
    http: &reqwest::Client,
    cmd_rx: &mpsc::Receiver<AudioCommand>,
    paused: &Arc<AtomicBool>,
    cancel: &Arc<AtomicBool>,
    tick_interval_ms: &Arc<AtomicU64>,
    crossfade_secs: &Arc<AtomicU8>,
    out: &mut ActiveOutput,
    video_id: &str,
    segments: &[HlsSegment],
    first_segment: Option<Arc<[u8]>>,
    headers: &[(String, String)],
    total_secs: Option<u32>,
    start_at_secs: f32,
    on_event: &F,
) -> Option<AudioCommand>
where
    F: Fn(AudioEvent),
{
    if segments.is_empty() {
        on_event(AudioEvent::Error("HLS playlist contained no audio segments.".to_string()));
        return None;
    }

    let mut seg_idx = segment_index_for_time(segments, f64::from(start_at_secs.max(0.0)));
    let mut skip_in_seg_secs =
        (f64::from(start_at_secs.max(0.0)) - segments[seg_idx].start_secs).max(0.0);
    let mut base_secs = start_at_secs.max(0.0);
    let mut decoder: Option<Box<dyn Decoder>> = None;
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut resampled: Vec<f32> = Vec::new();
    let mut crossfade_tail: Option<Vec<f32>> = None;
    let mut crossfade_tail_cap: usize = 0;
    let mut last_pos_emit = Instant::now() - Duration::from_secs(1);
    let mut first_frame = true;
    let mut pending_seek: Option<f32> = None;
    let mut preloaded_first = (seg_idx == 0).then_some(first_segment).flatten();

    out.played_frames.store(0, Ordering::Relaxed);

    let mut current_rx = if preloaded_first.is_some() {
        None
    } else {
        Some(spawn_segment_fetch(
            rt,
            http,
            segments[seg_idx].url.clone(),
            headers,
        ))
    };
    let mut next_rx: Option<(usize, SegmentFetch)> = None;

    loop {
        if let Some(ratio) = pending_seek.take()
            && let Some(dur) = total_secs.filter(|&d| d > 0)
        {
            crossfade_tail = None;
            let target_secs = f64::from(ratio.clamp(0.0, 1.0)) * f64::from(dur);
            out.flush_pcm();
            seg_idx = segment_index_for_time(segments, target_secs);
            skip_in_seg_secs = (target_secs - segments[seg_idx].start_secs).max(0.0);
            base_secs = target_secs as f32;
            out.played_frames.store(0, Ordering::Relaxed);
            if let Some(dec) = decoder.as_mut() {
                dec.reset();
            }
            current_rx = Some(spawn_segment_fetch(
                rt,
                http,
                segments[seg_idx].url.clone(),
                headers,
            ));
            next_rx = None;
            on_event(AudioEvent::Position {
                video_id: video_id.to_string(),
                elapsed_ms: (target_secs * 1000.0) as u64,
                elapsed_secs: target_secs as u32,
                duration_secs: total_secs,
                ratio: ratio.clamp(0.0, 1.0),
            });
            last_pos_emit = Instant::now();
        }

        if seg_idx >= segments.len() {
            if let Some(tail) = crossfade_tail.take() {
                out.finish_crossfade_tail(tail, video_id, on_event);
            } else {
                on_event(AudioEvent::Ended {
                    video_id: video_id.to_string(),
                });
            }
            return None;
        }

        // Start fetching segment `seg_idx + 1` while we decode `seg_idx` (1-segment lookahead).
        if seg_idx + 1 < segments.len() && next_rx.as_ref().is_none_or(|(i, _)| *i != seg_idx + 1)
        {
            next_rx = Some((
                seg_idx + 1,
                spawn_segment_fetch(rt, http, segments[seg_idx + 1].url.clone(), headers),
            ));
        }

        let bytes: Arc<[u8]> = if seg_idx == 0
            && let Some(preloaded) = preloaded_first.take()
        {
            preloaded
        } else {
            let fetch = match current_rx.take() {
                Some(r) => r,
                None => spawn_segment_fetch(rt, http, segments[seg_idx].url.clone(), headers),
            };

            match wait_segment(&fetch, cmd_rx, cancel, &mut pending_seek) {
                Ok(b) => b,
                Err(SegmentWaitInterrupt::Cancelled | SegmentWaitInterrupt::Stop) => {
                    out.flush_pcm();
                    return None;
                }
                Err(SegmentWaitInterrupt::NextCommand(next)) => {
                    out.flush_pcm();
                    return Some(*next);
                }
                Err(SegmentWaitInterrupt::Seek) => continue,
                Err(SegmentWaitInterrupt::Error(err)) => {
                    on_event(AudioEvent::Error(format!("HLS audio error: {err}")));
                    return None;
                }
            }
        };

        let start_off = skip_id3_header(&bytes);
        let Some((mut off, first_adts)) = find_first_adts(&bytes, start_off) else {
            seg_idx += 1;
            skip_in_seg_secs = 0.0;
            current_rx = next_rx
                .take()
                .filter(|(i, _)| *i == seg_idx)
                .map(|(_, r)| r);
            continue;
        };

        if decoder.is_none() {
            let mut params = CodecParameters::new();
            params
                .for_codec(CODEC_TYPE_AAC)
                .with_sample_rate(first_adts.sample_rate)
                .with_channels(channel_mask(first_adts.channels));
            match symphonia::default::get_codecs().make(&params, &DecoderOptions::default()) {
                Ok(d) => decoder = Some(d),
                Err(err) => {
                    on_event(AudioEvent::Error(format!("AAC decoder init failed: {err}")));
                    return None;
                }
            }
        }

        let mut frame_time_in_seg = 0.0f64;
        let mut seek_triggered = false;

        while let Some(frame) = parse_adts_frame(&bytes, off) {
            off = frame.next_offset;

            if cancel.load(Ordering::Acquire) {
                out.flush_pcm();
                return None;
            }

            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    AudioCommand::Stop => {
                        out.flush_pcm();
                        return None;
                    }
                    next @ (AudioCommand::PlayUrl { .. }
                    | AudioCommand::PlayHls { .. }
                    | AudioCommand::PlayFile { .. }) => {
                        out.flush_pcm();
                        return Some(next);
                    }
                    AudioCommand::SeekRatio(r) => {
                        pending_seek = Some(r);
                        seek_triggered = true;
                        break;
                    }
                    AudioCommand::Pause
                    | AudioCommand::Resume
                    | AudioCommand::SetVolume(_)
                    | AudioCommand::SetMuted(_) => {}
                }
            }
            if seek_triggered {
                break;
            }

            while paused.load(Ordering::Relaxed) {
                out.set_stream_paused(true);
                if cancel.load(Ordering::Acquire) {
                    out.flush_pcm();
                    return None;
                }
                match cmd_rx.recv() {
                    Ok(AudioCommand::Stop) => {
                        out.flush_pcm();
                        return None;
                    }
                    Ok(
                        next @ (AudioCommand::PlayUrl { .. }
                        | AudioCommand::PlayHls { .. }
                        | AudioCommand::PlayFile { .. }),
                    ) => {
                        out.flush_pcm();
                        return Some(next);
                    }
                    Ok(AudioCommand::SeekRatio(r)) => {
                        pending_seek = Some(r);
                        seek_triggered = true;
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => return None,
                }
            }
            out.set_stream_paused(false);
            if seek_triggered {
                break;
            }

            let frame_dur = AAC_FRAME_SAMPLES / f64::from(frame.sample_rate.max(1));
            if skip_in_seg_secs > 0.0 && frame_time_in_seg + frame_dur < skip_in_seg_secs {
                frame_time_in_seg += frame_dur;
                continue;
            }
            frame_time_in_seg += frame_dur;

            let packet = Packet::new_from_slice(0, 0, 1024, &bytes[frame.payload]);
            let Some(dec) = decoder.as_mut() else {
                break;
            };
            let decoded = match dec.decode(&packet) {
                Ok(d) => d,
                Err(_) => continue,
            };

            let spec = *decoded.spec();
            let src_channels = spec.channels.count().max(1);
            let src_rate = spec.rate;

            let played = out.played_frames.load(Ordering::Relaxed);
            let elapsed_f32 =
                (base_secs + played as f32 / out.sample_rate.max(1) as f32).max(0.0);

            let emit_interval = Duration::from_millis(tick_interval_ms.load(Ordering::Relaxed));
            if first_frame || last_pos_emit.elapsed() >= emit_interval {
                let ratio = total_secs
                    .filter(|&d| d > 0)
                    .map(|d| (elapsed_f32 / d as f32).clamp(0.0, 1.0))
                    .unwrap_or(0.0);
                on_event(AudioEvent::Position {
                    video_id: video_id.to_string(),
                    elapsed_ms: (elapsed_f32 * 1000.0) as u64,
                    elapsed_secs: elapsed_f32 as u32,
                    duration_secs: total_secs,
                    ratio,
                });
                first_frame = false;
                last_pos_emit = Instant::now();
            }

            let buf = sample_buf
                .get_or_insert_with(|| SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
            buf.copy_interleaved_ref(decoded);
            adapt_and_resample(
                buf.samples(),
                src_channels,
                src_rate,
                out.channels,
                out.sample_rate,
                &mut resampled,
            );

            if crossfade_tail.is_none() {
                let cf_secs = crossfade_secs.load(Ordering::Relaxed);
                if ActiveOutput::should_begin_crossfade_tail(elapsed_f32, total_secs, cf_secs) {
                    crossfade_tail_cap = out.max_crossfade_tail_samples(cf_secs);
                    crossfade_tail = Some(Vec::with_capacity(crossfade_tail_cap.min(262_144)));
                }
            }
            if let Some(tail) = crossfade_tail.as_mut() {
                let remaining = crossfade_tail_cap.saturating_sub(tail.len());
                let take = resampled.len().min(remaining);
                tail.extend_from_slice(&resampled[..take]);
                if tail.len() >= crossfade_tail_cap {
                    if let Some(captured) = crossfade_tail.take() {
                        out.finish_crossfade_tail(captured, video_id, on_event);
                    }
                    return None;
                }
                continue;
            }

            let mut offset = 0;
            while offset < resampled.len() {
                if cancel.load(Ordering::Acquire) {
                    out.flush_pcm();
                    return None;
                }
                if let Ok(cmd) = cmd_rx.try_recv() {
                    match cmd {
                        AudioCommand::Stop => {
                            out.flush_pcm();
                            return None;
                        }
                        next @ (AudioCommand::PlayUrl { .. }
                        | AudioCommand::PlayHls { .. }
                        | AudioCommand::PlayFile { .. }) => {
                            out.flush_pcm();
                            return Some(next);
                        }
                        AudioCommand::SeekRatio(r) => {
                            pending_seek = Some(r);
                            seek_triggered = true;
                            break;
                        }
                        AudioCommand::Pause
                        | AudioCommand::Resume
                        | AudioCommand::SetVolume(_)
                        | AudioCommand::SetMuted(_) => {}
                    }
                }
                if paused.load(Ordering::Relaxed) {
                    out.set_stream_paused(true);
                    match cmd_rx.recv() {
                        Ok(AudioCommand::Stop) => {
                            out.flush_pcm();
                            return None;
                        }
                        Ok(
                            next @ (AudioCommand::PlayUrl { .. }
                            | AudioCommand::PlayHls { .. }
                            | AudioCommand::PlayFile { .. }),
                        ) => {
                            out.flush_pcm();
                            return Some(next);
                        }
                        Ok(AudioCommand::SeekRatio(r)) => {
                            pending_seek = Some(r);
                            seek_triggered = true;
                            break;
                        }
                        Ok(_) => continue,
                        Err(_) => return None,
                    }
                }
                out.set_stream_paused(false);
                let pushed = out.push_pcm_slice(&resampled[offset..]);
                if pushed > 0 {
                    offset += pushed;
                } else {
                    thread::sleep(Duration::from_millis(24));
                }
            }
            if seek_triggered {
                break;
            }
        }

        if seek_triggered {
            continue;
        }

        seg_idx += 1;
        skip_in_seg_secs = 0.0;
        current_rx = next_rx
            .take()
            .filter(|(i, _)| *i == seg_idx)
            .map(|(_, r)| r);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        parse_adts_frame, parse_hls_master_audio_uri, parse_hls_media_playlist,
        segment_index_for_time, skip_id3_header,
    };

    #[test]
    fn parses_hls_master_and_media_playlists() {
        let master = "#EXTM3U\n\
#EXT-X-MEDIA:URI=\"https://m/234/dub\",TYPE=AUDIO,GROUP-ID=\"234\",YT-EXT-AUDIO-CONTENT-ID=\"ar.3\",DEFAULT=NO\n\
#EXT-X-MEDIA:URI=\"https://m/234/orig\",TYPE=AUDIO,GROUP-ID=\"234\",YT-EXT-AUDIO-CONTENT-ID=\"en.4\",DEFAULT=YES\n";
        assert_eq!(
            parse_hls_master_audio_uri(master, "234", Some("en.4")).as_deref(),
            Some("https://m/234/orig")
        );
        assert_eq!(
            parse_hls_master_audio_uri(master, "234", None).as_deref(),
            Some("https://m/234/orig")
        );

        let media = "#EXTM3U\n#EXTINF:5.0,\nhttps://seg/0\n#EXTINF:5.5,\nhttps://seg/1\n#EXT-X-ENDLIST\n";
        let (segs, total) = parse_hls_media_playlist(media);
        assert_eq!(segs.len(), 2);
        assert!((total - 10.5).abs() < 1e-6);
        assert_eq!(segment_index_for_time(&segs, 0.0), 0);
        assert_eq!(segment_index_for_time(&segs, 5.1), 1);
    }

    #[test]
    fn skips_id3_and_parses_adts_frame_header() {
        // ID3v2 header with synchsafe size = 4 (10 + 4 = 14 bytes), followed by a 9-byte ADTS frame
        let mut data = vec![b'I', b'D', b'3', 4, 0, 0, 0, 0, 0, 4, 1, 2, 3, 4];
        assert_eq!(skip_id3_header(&data), 14);

        // ADTS header: sync 0xFFF, MPEG-4, layer 0, no CRC (1) -> 0xFF, 0xF1
        // profile=AAC-LC(1), rate_idx=4 (44100Hz), priv=0, chan=2 -> byte2 = (1<<6)|(4<<2)|0 = 0x50
        // chan_low(2<<6=0x80) | frame_len=9 (bits: 0b00_00000001_001) -> byte3=0x80, byte4=0x01, byte5=0x20, byte6=0xFC
        data.extend_from_slice(&[0xFF, 0xF1, 0x50, 0x80, 0x01, 0x20, 0xFC, 0xAA, 0xBB]);
        let frame = parse_adts_frame(&data, 14).expect("valid ADTS frame");
        assert_eq!(frame.sample_rate, 44_100);
        assert_eq!(frame.channels, 2);
        assert_eq!(frame.payload, 21..23);
        assert_eq!(frame.next_offset, 23);
    }
}
