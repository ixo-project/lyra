use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::audio::player::{
    ActiveOutput, AudioCommand, AudioEvent, adapt_and_resample, perform_seek,
};

/// Plays a locally downloaded audio file (`.m4a`, `.mp3`, `.ogg`) directly from disk
/// with zero network ring buffer allocation and instant native file seeking.
#[allow(clippy::too_many_arguments)]
pub(crate) fn play_local_file<F>(
    cmd_rx: &mpsc::Receiver<AudioCommand>,
    paused: &Arc<AtomicBool>,
    tick_interval_ms: &Arc<AtomicU64>,
    crossfade_secs: &Arc<AtomicU8>,
    out: &mut ActiveOutput,
    video_id: &str,
    path: &Path,
    known_duration_secs: Option<u32>,
    start_at_secs: f32,
    on_event: &F,
) -> Option<AudioCommand>
where
    F: Fn(AudioEvent),
{
    let file = match File::open(path) {
        Ok(f) => f,
        Err(err) => {
            on_event(AudioEvent::Error(format!(
                "Could not open offline audio file: {err}"
            )));
            return None;
        }
    };

    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str())
        && !ext.is_empty()
    {
        hint.with_extension(ext);
    }

    let probed = match symphonia::default::get_probe().format(
        &hint,
        mss,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    ) {
        Ok(p) => p,
        Err(err) => {
            on_event(AudioEvent::Error(format!(
                "Offline audio file probe failed: {err}"
            )));
            return None;
        }
    };

    let mut format = probed.format;
    let Some(track) = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
    else {
        on_event(AudioEvent::Error(
            "No playable audio track found in offline file.".to_string(),
        ));
        return None;
    };

    let track_id = track.id;
    let time_base = track.codec_params.time_base;
    let codec_total_secs: Option<u32> = track.codec_params.n_frames.and_then(|frames| {
        let rate = track.codec_params.sample_rate?;
        if rate > 0 && frames > 0 {
            Some((frames / rate as u64) as u32)
        } else {
            None
        }
    });
    let total_secs = codec_total_secs.or(known_duration_secs);

    let mut decoder = match symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
    {
        Ok(d) => d,
        Err(err) => {
            on_event(AudioEvent::Error(format!(
                "Offline audio codec unsupported: {err}"
            )));
            return None;
        }
    };

    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut resampled: Vec<f32> = Vec::new();
    let mut crossfade_tail: Option<Vec<f32>> = None;
    let mut crossfade_tail_cap: usize = 0;
    let mut last_pos_emit = Instant::now() - Duration::from_secs(1);
    let mut first_packet = true;
    let mut base_secs: f32 = 0.0;
    let mut pending_seek: Option<f32> = if start_at_secs > 1.0 {
        total_secs
            .filter(|&d| d > 0)
            .map(|d| (start_at_secs / d as f32).clamp(0.0, 0.99))
    } else {
        None
    };
    out.played_frames.store(0, Ordering::Relaxed);

    loop {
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
                AudioCommand::SeekRatio(ratio) => {
                    pending_seek = Some(ratio);
                }
                AudioCommand::Pause
                | AudioCommand::Resume
                | AudioCommand::SetVolume(_)
                | AudioCommand::SetMuted(_) => {}
            }
        }

        if let Some(ratio) = pending_seek.take() {
            crossfade_tail = None;
            perform_seek(
                format.as_mut(),
                decoder.as_mut(),
                out,
                video_id,
                track_id,
                time_base,
                total_secs,
                ratio,
                &mut base_secs,
                &mut last_pos_emit,
                on_event,
            );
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
                Ok(AudioCommand::SeekRatio(ratio)) => {
                    pending_seek = Some(ratio);
                }
                Ok(_) => {}
                Err(_) => {
                    out.flush_pcm();
                    return None;
                }
            }
            continue;
        }
        out.set_stream_paused(false);

        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                if let Some(tail) = crossfade_tail.take() {
                    out.finish_crossfade_tail(tail, video_id, on_event);
                } else {
                    on_event(AudioEvent::Ended {
                        video_id: video_id.to_string(),
                    });
                }
                return None;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => {
                on_event(AudioEvent::Error(format!("Offline audio read error: {err}")));
                return None;
            }
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(_) => continue,
        };

        let spec = *decoded.spec();
        let src_channels = spec.channels.count().max(1);
        let src_rate = spec.rate;

        let played = out.played_frames.load(Ordering::Relaxed);
        let elapsed_f32 = (base_secs + played as f32 / out.sample_rate.max(1) as f32).max(0.0);

        let emit_interval = Duration::from_millis(tick_interval_ms.load(Ordering::Relaxed));
        if first_packet || last_pos_emit.elapsed() >= emit_interval {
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
            first_packet = false;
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
                    AudioCommand::SeekRatio(ratio) => {
                        pending_seek = Some(ratio);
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
                    Ok(AudioCommand::SeekRatio(ratio)) => {
                        pending_seek = Some(ratio);
                        break;
                    }
                    Ok(_) => continue,
                    Err(_) => {
                        out.flush_pcm();
                        return None;
                    }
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
    }
}
