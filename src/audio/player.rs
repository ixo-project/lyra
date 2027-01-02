use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::HeapRb;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;
use tokio::runtime::Handle;

use crate::audio::hls::{HlsSegment, play_hls_segments};
use crate::audio::local_file::play_local_file;
use crate::audio::stream::{
    AUDIO_RING_CAPACITY, RingMediaSource, StreamFetchError, StreamShared, run_http_streamer,
};

/// Fresh-URL retries allowed after HTTP 403 (googlevideo URLs sometimes reject the first
/// request of a just-resolved stream).
const MAX_403_RETRIES: u8 = 2;
/// Adaptive playback position emit intervals: 200 ms on Lyrics, 500 ms on normal views,
/// and 1000 ms while hidden in system tray to minimize UI wakeups and software repaints.
pub const TICK_INTERVAL_FAST_MS: u64 = 200;
pub const TICK_INTERVAL_NORMAL_MS: u64 = 500;
pub const TICK_INTERVAL_TRAY_MS: u64 = 1000;

/// Strict upper bound on temporary crossfade tail buffer size (~2.4 MB worst-case at 60 kHz stereo,
/// ~1.92 MB at 48 kHz stereo for 5 s). Allocated ONLY during the final 3-5 s of a track when
/// crossfade is enabled, and immediately freed + heap-trimmed once the transition completes.
const MAX_CROSSFADE_TAIL_SAMPLES: usize = 600_000;

/// Sample-accurate equal-power crossfade state handed from the decode thread to the cpal callback.
pub(crate) struct FadeOutTail {
    pub(crate) samples: Vec<f32>,
    pub(crate) pos: usize,
    pub(crate) total_frames: usize,
    pub(crate) fade_in_frame: usize,
    pub(crate) fade_in_total: usize,
    pub(crate) start_at_stream_frame: u64,
}

impl FadeOutTail {
    pub(crate) fn new(samples: Vec<f32>, channels: usize, start_at_stream_frame: u64) -> Self {
        let ch = channels.max(1);
        let total_frames = (samples.len() / ch).max(1);
        Self {
            samples,
            pos: 0,
            total_frames,
            fade_in_frame: 0,
            fade_in_total: total_frames,
            start_at_stream_frame,
        }
    }

    #[inline]
    pub(crate) fn equal_power_gains(&self, ch: usize) -> (f32, f32) {
        let frame_a = self.pos / ch.max(1);
        let t_a = (frame_a as f32 / self.total_frames.max(1) as f32).clamp(0.0, 1.0);
        let gain_a = (t_a * std::f32::consts::FRAC_PI_2).cos();
        let t_b = (self.fade_in_frame as f32 / self.fade_in_total.max(1) as f32).clamp(0.0, 1.0);
        let gain_b = (t_b * std::f32::consts::FRAC_PI_2).sin();
        (gain_a, gain_b)
    }
}

#[derive(Debug, Clone)]
pub enum AudioCommand {
    PlayUrl {
        video_id: String,
        url: String,
        ext: Option<String>,
        headers: Vec<(String, String)>,
        content_length: Option<u64>,
        duration_secs: Option<u32>,
        attempt: u8,
        start_at_secs: f32,
        crossfade_in: bool,
    },
    PlayHls {
        video_id: String,
        segments: Vec<HlsSegment>,
        first_segment: Option<Arc<[u8]>>,
        headers: Vec<(String, String)>,
        duration_secs: Option<u32>,
        start_at_secs: f32,
        crossfade_in: bool,
    },
    PlayFile {
        video_id: String,
        path: PathBuf,
        duration_secs: Option<u32>,
        start_at_secs: f32,
        crossfade_in: bool,
    },
    Pause,
    Resume,
    Stop,
    SeekRatio(f32),
    SetVolume(f32),
    SetMuted(bool),
}

#[derive(Debug, Clone)]
pub enum AudioEvent {
    Position {
        video_id: String,
        elapsed_ms: u64,
        elapsed_secs: u32,
        duration_secs: Option<u32>,
        ratio: f32,
    },
    Ended {
        video_id: String,
    },
    /// Emitted when the final 3-5 s of `video_id` have been captured into the bounded crossfade
    /// tail buffer so the next track can start fading in without waiting for silence.
    CrossfadeHandover {
        video_id: String,
    },
    NeedRefresh403 {
        video_id: String,
        attempt: u8,
        resume_secs: f32,
    },
    Error(String),
}

pub struct AudioEngine {
    cmd_tx: mpsc::Sender<AudioCommand>,
    paused: Arc<AtomicBool>,
    gain_bits: Arc<AtomicU32>,
    volume: Arc<AtomicU32>,
    duck_factor: Arc<AtomicU32>,
    muted: Arc<AtomicBool>,
    active_stream: Arc<Mutex<Option<Arc<StreamShared>>>>,
    cancel_hls: Arc<AtomicBool>,
    tick_interval_ms: Arc<AtomicU64>,
    crossfade_secs: Arc<AtomicU8>,
}

impl AudioEngine {
    pub fn spawn<F>(rt: Handle, http: reqwest::Client, initial_volume: f32, on_event: F) -> Self
    where
        F: Fn(AudioEvent) + Send + 'static,
    {
        let (cmd_tx, cmd_rx) = mpsc::channel::<AudioCommand>();
        let paused = Arc::new(AtomicBool::new(false));
        let vol_clamped = initial_volume.clamp(0.0, 1.0);
        let volume = Arc::new(AtomicU32::new(vol_clamped.to_bits()));
        let duck_factor = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let muted = Arc::new(AtomicBool::new(false));
        let gain_bits = Arc::new(AtomicU32::new(vol_clamped.to_bits()));
        let active_stream = Arc::new(Mutex::new(None));
        let cancel_hls = Arc::new(AtomicBool::new(false));
        let tick_interval_ms = Arc::new(AtomicU64::new(TICK_INTERVAL_NORMAL_MS));
        let crossfade_secs = Arc::new(AtomicU8::new(0));

        let paused_t = Arc::clone(&paused);
        let gain_t = Arc::clone(&gain_bits);
        let active_t = Arc::clone(&active_stream);
        let cancel_t = Arc::clone(&cancel_hls);
        let tick_t = Arc::clone(&tick_interval_ms);
        let cf_t = Arc::clone(&crossfade_secs);
        let _ = thread::Builder::new()
            .name("lyra-audio".to_string())
            .stack_size(1024 * 1024)
            .spawn(move || {
                audio_thread_main(
                    rt,
                    http,
                    cmd_rx,
                    paused_t,
                    gain_t,
                    active_t,
                    cancel_t,
                    tick_t,
                    cf_t,
                    on_event,
                );
            });

        Self {
            cmd_tx,
            paused,
            gain_bits,
            volume,
            duck_factor,
            muted,
            active_stream,
            cancel_hls,
            tick_interval_ms,
            crossfade_secs,
        }
    }

    pub fn set_tick_interval_ms(&self, ms: u64) {
        let clamped = ms.clamp(TICK_INTERVAL_FAST_MS, TICK_INTERVAL_TRAY_MS);
        self.tick_interval_ms.store(clamped, Ordering::Relaxed);
    }

    pub fn set_crossfade_secs(&self, secs: u8) {
        let normalized = crate::core::config::normalize_crossfade_secs(secs);
        self.crossfade_secs.store(normalized, Ordering::Relaxed);
    }

    fn abort_active_stream(&self) {
        self.cancel_hls.store(true, Ordering::Release);
        if let Ok(guard) = self.active_stream.lock()
            && let Some(shared) = guard.as_ref()
        {
            shared.abort();
        }
    }

    pub fn send(&self, cmd: AudioCommand) {
        match &cmd {
            AudioCommand::Pause => self.paused.store(true, Ordering::Release),
            AudioCommand::Resume => self.paused.store(false, Ordering::Release),
            AudioCommand::Stop => {
                self.paused.store(false, Ordering::Release);
                self.abort_active_stream();
            }
            AudioCommand::SetVolume(v) => {
                let c = v.clamp(0.0, 1.0);
                self.volume.store(c.to_bits(), Ordering::Relaxed);
                self.update_effective_gain();
            }
            AudioCommand::SetMuted(m) => {
                self.muted.store(*m, Ordering::Relaxed);
                self.update_effective_gain();
            }
            AudioCommand::PlayUrl { crossfade_in, .. }
            | AudioCommand::PlayHls { crossfade_in, .. }
            | AudioCommand::PlayFile { crossfade_in, .. } => {
                self.paused.store(false, Ordering::Release);
                if !crossfade_in {
                    self.abort_active_stream();
                }
            }
            AudioCommand::SeekRatio(_) => {}
        }
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn set_duck_factor(&self, factor: f32) {
        let clamped = factor.clamp(0.05, 1.0);
        self.duck_factor.store(clamped.to_bits(), Ordering::Relaxed);
        self.update_effective_gain();
    }

    fn update_effective_gain(&self) {
        let gain = if self.muted.load(Ordering::Relaxed) {
            0.0f32
        } else {
            let vol = f32::from_bits(self.volume.load(Ordering::Relaxed));
            let duck = f32::from_bits(self.duck_factor.load(Ordering::Relaxed));
            (vol * duck).clamp(0.0, 1.0)
        };
        self.gain_bits.store(gain.to_bits(), Ordering::Relaxed);
    }
}

pub(crate) struct ActiveOutput {
    stream: cpal::Stream,
    stream_paused: bool,
    pub(crate) sample_rate: u32,
    pub(crate) channels: usize,
    pub(crate) pcm_prod: ringbuf::HeapProd<f32>,
    /// Frames actually consumed by the sound card callback for the active song (drives progress bar).
    pub(crate) played_frames: Arc<AtomicU64>,
    /// Cumulative frames pushed into `pcm_prod` since last flush (for sample-exact crossfade handoff).
    stream_frames_pushed: u64,
    /// Cumulative frames popped from `pcm_cons` since last flush.
    stream_frames_played: Arc<AtomicU64>,
    /// Set by the decode thread to clear buffered PCM & active crossfade tail on seek/stop/switch.
    flush_pcm: Arc<AtomicBool>,
    pending_tail: Arc<Mutex<Option<FadeOutTail>>>,
    has_pending_tail: Arc<AtomicBool>,
    retire_tail: Arc<Mutex<Option<Vec<f32>>>>,
}

impl ActiveOutput {

    /// Reaps any completed crossfade tail buffer returned by the audio callback and trims heap
    /// immediately so crossfade leaves zero permanent RAM footprint.
    pub(crate) fn reap_retired_tail(&self) {
        if let Ok(mut guard) = self.retire_tail.try_lock()
            && let Some(old) = guard.take()
        {
            drop(old);
            crate::core::mem::trim_heap_now();
        }
    }

    /// Pushes interleaved PCM samples to the output ring buffer while tracking exact stream frames
    /// for sample-accurate crossfade handover.
    pub(crate) fn push_pcm_slice(&mut self, slice: &[f32]) -> usize {
        self.reap_retired_tail();
        let pushed = self.pcm_prod.push_slice(slice);
        if pushed > 0 {
            self.stream_frames_pushed = self
                .stream_frames_pushed
                .saturating_add((pushed / self.channels.max(1)) as u64);
        }
        pushed
    }

    /// Returns `true` when the active track should enter bounded tail capture for Seamless Crossfade.
    pub(crate) fn should_begin_crossfade_tail(
        elapsed_secs: f32,
        total_secs: Option<u32>,
        crossfade_secs: u8,
    ) -> bool {
        if crossfade_secs < 3 {
            return false;
        }
        let Some(dur) = total_secs else {
            return false;
        };
        if dur < u32::from(crossfade_secs) * 2 + 4 {
            return false;
        }
        elapsed_secs >= (dur as f32 - f32::from(crossfade_secs) - 0.15)
    }

    pub(crate) fn max_crossfade_tail_samples(&self, crossfade_secs: u8) -> usize {
        let secs = crossfade_secs.min(5) as usize;
        (secs * self.sample_rate as usize * self.channels.max(1)).min(MAX_CROSSFADE_TAIL_SAMPLES)
    }

    /// Installs the captured final 3-5 s of the outgoing track into the real-time mixer without
    /// flushing buffered pre-tail PCM, and emits `CrossfadeHandover` (or falls back to normal
    /// `Ended` if the captured tail is shorter than 0.25 s).
    pub(crate) fn finish_crossfade_tail<F>(
        &mut self,
        tail_samples: Vec<f32>,
        video_id: &str,
        on_event: &F,
    ) where
        F: Fn(AudioEvent),
    {
        let ch = self.channels.max(1);
        let min_samples = (self.sample_rate as usize * ch) / 4;
        if tail_samples.len() < min_samples {
            if !tail_samples.is_empty() {
                let mut offset = 0;
                while offset < tail_samples.len() {
                    let pushed = self.push_pcm_slice(&tail_samples[offset..]);
                    if pushed > 0 {
                        offset += pushed;
                    } else {
                        thread::sleep(Duration::from_millis(12));
                    }
                }
            }
            on_event(AudioEvent::Ended {
                video_id: video_id.to_string(),
            });
            return;
        }

        let aligned_len = (tail_samples.len() / ch) * ch;
        let mut aligned = tail_samples;
        aligned.truncate(aligned_len);
        let tail = FadeOutTail::new(aligned, ch, self.stream_frames_pushed);
        if let Ok(mut guard) = self.pending_tail.lock() {
            *guard = Some(tail);
            self.has_pending_tail.store(true, Ordering::Release);
        }
        on_event(AudioEvent::CrossfadeHandover {
            video_id: video_id.to_string(),
        });
    }

    /// Requests the cpal callback to drop buffered PCM samples AND any active crossfade tail
    /// immediately so seek, manual skip, and stop remain 100% click-free with zero bleed.
    pub(crate) fn flush_pcm(&mut self) {
        if let Ok(mut guard) = self.pending_tail.lock() {
            *guard = None;
        }
        self.has_pending_tail.store(false, Ordering::Release);
        self.flush_pcm.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_millis(50);
        while self.flush_pcm.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        self.stream_frames_pushed = 0;
        self.stream_frames_played.store(0, Ordering::Relaxed);
        self.reap_retired_tail();
    }

    /// Best-effort hardware/PipeWire stream pause so idle/paused audio does not wake
    /// the audio callback continuously, and trims transient heap pages on pause.
    pub(crate) fn set_stream_paused(&mut self, paused: bool) {
        if self.stream_paused == paused {
            return;
        }
        if paused {
            let _ = self.stream.pause();
            self.stream_paused = true;
            crate::core::mem::trim_heap_now();
        } else {
            let _ = self.stream.play();
            self.stream_paused = false;
        }
    }
}

/// Mixes one output frame (`ch_count` samples) from `pcm_cons` and any active `FadeOutTail`.
#[inline]
#[allow(clippy::too_many_arguments)]
fn pop_and_mix_frame(
    pcm_cons: &mut ringbuf::HeapCons<f32>,
    active_tail: &mut Option<FadeOutTail>,
    standalone_fade_in: &mut Option<(usize, usize)>,
    retire_tail: &Mutex<Option<Vec<f32>>>,
    stream_frames_played: &AtomicU64,
    played_cb: &AtomicU64,
    ch_count: usize,
    frame_scratch: &mut [f32; 8],
) -> bool {
    let ch = ch_count.clamp(1, 8);
    if let Some(tail) = active_tail.as_mut() {
        let cur_stream = stream_frames_played.load(Ordering::Relaxed);
        if cur_stream < tail.start_at_stream_frame {
            if pcm_cons.occupied_len() >= ch {
                let mut popped = 0;
                for slot in frame_scratch.iter_mut().take(ch) {
                    if let Some(v) = pcm_cons.try_pop() {
                        *slot = v;
                        popped += 1;
                    } else {
                        *slot = 0.0;
                    }
                }
                if popped == ch {
                    stream_frames_played.fetch_add(1, Ordering::Relaxed);
                    played_cb.fetch_add(1, Ordering::Relaxed);
                    return true;
                }
            }
            // Pre-tail drained early: snap handoff point to current frame seamlessly.
            tail.start_at_stream_frame = cur_stream;
        }

        let (gain_a, gain_b) = tail.equal_power_gains(ch);
        let has_b = pcm_cons.occupied_len() >= ch;
        for (c, slot) in frame_scratch.iter_mut().take(ch).enumerate() {
            let sa = tail.samples.get(tail.pos + c).copied().unwrap_or(0.0);
            let sb = if has_b {
                pcm_cons.try_pop().unwrap_or(0.0)
            } else {
                0.0
            };
            *slot = (sa * gain_a + sb * gain_b).clamp(-1.0, 1.0);
        }
        if has_b {
            tail.fade_in_frame = (tail.fade_in_frame + 1).min(tail.fade_in_total);
            stream_frames_played.fetch_add(1, Ordering::Relaxed);
            played_cb.fetch_add(1, Ordering::Relaxed);
        }
        tail.pos += ch;
        if tail.pos + ch > tail.samples.len() {
            let finished = active_tail.take().unwrap();
            if finished.fade_in_frame < finished.fade_in_total {
                *standalone_fade_in = Some((finished.fade_in_frame, finished.fade_in_total));
            }
            if let Ok(mut guard) = retire_tail.try_lock() {
                *guard = Some(finished.samples);
            }
        }
        return true;
    }

    if pcm_cons.occupied_len() >= ch {
        let mut scale = 1.0f32;
        if let Some((cur, total)) = standalone_fade_in.as_mut() {
            let t = (*cur as f32 / (*total).max(1) as f32).clamp(0.0, 1.0);
            scale = (t * std::f32::consts::FRAC_PI_2).sin();
            *cur += 1;
            if *cur >= *total {
                *standalone_fade_in = None;
            }
        }
        for slot in frame_scratch.iter_mut().take(ch) {
            *slot = pcm_cons.try_pop().unwrap_or(0.0) * scale;
        }
        stream_frames_played.fetch_add(1, Ordering::Relaxed);
        played_cb.fetch_add(1, Ordering::Relaxed);
        return true;
    }

    for slot in frame_scratch.iter_mut().take(ch) {
        *slot = 0.0;
    }
    false
}

fn open_cpal_output(
    paused: Arc<AtomicBool>,
    gain_bits: Arc<AtomicU32>,
) -> Result<ActiveOutput, String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "No audio output device available.".to_string())?;
    let default_cfg = device
        .default_output_config()
        .map_err(|e| format!("Audio config error: {e}"))?;

    let sample_rate = default_cfg.sample_rate().0;
    let channels = default_cfg.channels() as usize;
    let sample_format = default_cfg.sample_format();
    let config: cpal::StreamConfig = default_cfg.into();

    // ~0.33s lock-free PCM ring buffer (~128 KB at 48 kHz stereo f32)
    let pcm_cap = (sample_rate as usize * channels / 3).max(4096);
    let pcm_rb = HeapRb::<f32>::new(pcm_cap);
    let (pcm_prod, mut pcm_cons) = pcm_rb.split();
    let played_frames = Arc::new(AtomicU64::new(0));
    let played_cb = Arc::clone(&played_frames);
    let stream_frames_played = Arc::new(AtomicU64::new(0));
    let stream_played_cb = Arc::clone(&stream_frames_played);
    let flush_pcm = Arc::new(AtomicBool::new(false));
    let flush_cb = Arc::clone(&flush_pcm);
    let pending_tail: Arc<Mutex<Option<FadeOutTail>>> = Arc::new(Mutex::new(None));
    let pending_tail_cb = Arc::clone(&pending_tail);
    let has_pending_tail = Arc::new(AtomicBool::new(false));
    let has_pending_cb = Arc::clone(&has_pending_tail);
    let retire_tail: Arc<Mutex<Option<Vec<f32>>>> = Arc::new(Mutex::new(None));
    let retire_tail_cb = Arc::clone(&retire_tail);

    let err_fn = |err| {
        eprintln!("cpal stream error: {err}");
    };

    let sr_f = (sample_rate.max(8_000)) as f32;
    // Silky click-free exponential smoothing per audio frame (~120 ms attack down, ~420 ms release up)
    let attack_alpha = 1.0 - (-1.0 / (sr_f * 0.12)).exp();
    let release_alpha = 1.0 - (-1.0 / (sr_f * 0.42)).exp();
    let mut smooth_gain = f32::from_bits(gain_bits.load(Ordering::Relaxed));
    let ch_count = channels.max(1);
    let mut active_tail: Option<FadeOutTail> = None;
    let mut standalone_fade_in: Option<(usize, usize)> = None;
    let mut frame_scratch = [0.0f32; 8];

    let stream = match sample_format {
        cpal::SampleFormat::F32 => device.build_output_stream(
            &config,
            move |out: &mut [f32], _| {
                if flush_cb.load(Ordering::Acquire) {
                    pcm_cons.clear();
                    if let Some(old) = active_tail.take()
                        && let Ok(mut g) = retire_tail_cb.try_lock()
                    {
                        *g = Some(old.samples);
                    }
                    standalone_fade_in = None;
                    stream_played_cb.store(0, Ordering::Relaxed);
                    flush_cb.store(false, Ordering::Release);
                    out.fill(0.0);
                    return;
                }
                if paused.load(Ordering::Relaxed) {
                    out.fill(0.0);
                    return;
                }
                if has_pending_cb.load(Ordering::Acquire)
                    && let Ok(mut g) = pending_tail_cb.try_lock()
                    && let Some(t) = g.take()
                {
                    if let Some(old) = active_tail.replace(t)
                        && let Ok(mut rg) = retire_tail_cb.try_lock()
                    {
                        *rg = Some(old.samples);
                    }
                    standalone_fade_in = None;
                    has_pending_cb.store(false, Ordering::Release);
                }

                let target_gain = f32::from_bits(gain_bits.load(Ordering::Relaxed));

                if active_tail.is_none() && standalone_fade_in.is_none() {
                    let read = pcm_cons.pop_slice(out);
                    let frames = (read / ch_count) as u64;
                    played_cb.fetch_add(frames, Ordering::Relaxed);
                    stream_played_cb.fetch_add(frames, Ordering::Relaxed);
                    if (smooth_gain - target_gain).abs() < 0.0005 {
                        smooth_gain = target_gain;
                        for sample in &mut out[..read] {
                            *sample *= smooth_gain;
                        }
                    } else {
                        let alpha = if target_gain < smooth_gain {
                            attack_alpha
                        } else {
                            release_alpha
                        };
                        for frame in out[..read].chunks_mut(ch_count) {
                            smooth_gain += (target_gain - smooth_gain) * alpha;
                            for sample in frame {
                                *sample *= smooth_gain;
                            }
                        }
                    }
                    if read < out.len() {
                        out[read..].fill(0.0);
                    }
                } else {
                    let alpha = if target_gain < smooth_gain {
                        attack_alpha
                    } else {
                        release_alpha
                    };
                    for frame in out.chunks_mut(ch_count) {
                        pop_and_mix_frame(
                            &mut pcm_cons,
                            &mut active_tail,
                            &mut standalone_fade_in,
                            &retire_tail_cb,
                            &stream_played_cb,
                            &played_cb,
                            ch_count,
                            &mut frame_scratch,
                        );
                        if (smooth_gain - target_gain).abs() < 0.0005 {
                            smooth_gain = target_gain;
                        } else {
                            smooth_gain += (target_gain - smooth_gain) * alpha;
                        }
                        for (c, slot) in frame.iter_mut().enumerate() {
                            *slot = frame_scratch[c.min(7)] * smooth_gain;
                        }
                    }
                }
            },
            err_fn,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_output_stream(
            &config,
            move |out: &mut [i16], _| {
                if flush_cb.load(Ordering::Acquire) {
                    pcm_cons.clear();
                    if let Some(old) = active_tail.take()
                        && let Ok(mut g) = retire_tail_cb.try_lock()
                    {
                        *g = Some(old.samples);
                    }
                    standalone_fade_in = None;
                    stream_played_cb.store(0, Ordering::Relaxed);
                    flush_cb.store(false, Ordering::Release);
                    out.fill(0);
                    return;
                }
                if paused.load(Ordering::Relaxed) {
                    out.fill(0);
                    return;
                }
                if has_pending_cb.load(Ordering::Acquire)
                    && let Ok(mut g) = pending_tail_cb.try_lock()
                    && let Some(t) = g.take()
                {
                    if let Some(old) = active_tail.replace(t)
                        && let Ok(mut rg) = retire_tail_cb.try_lock()
                    {
                        *rg = Some(old.samples);
                    }
                    standalone_fade_in = None;
                    has_pending_cb.store(false, Ordering::Release);
                }
                let target_gain = f32::from_bits(gain_bits.load(Ordering::Relaxed));
                let alpha = if target_gain < smooth_gain {
                    attack_alpha
                } else {
                    release_alpha
                };
                for frame in out.chunks_mut(ch_count) {
                    pop_and_mix_frame(
                        &mut pcm_cons,
                        &mut active_tail,
                        &mut standalone_fade_in,
                        &retire_tail_cb,
                        &stream_played_cb,
                        &played_cb,
                        ch_count,
                        &mut frame_scratch,
                    );
                    if (smooth_gain - target_gain).abs() < 0.0005 {
                        smooth_gain = target_gain;
                    } else {
                        smooth_gain += (target_gain - smooth_gain) * alpha;
                    }
                    for (c, slot) in frame.iter_mut().enumerate() {
                        let scaled = (frame_scratch[c.min(7)] * smooth_gain).clamp(-1.0, 1.0);
                        *slot = (scaled * i16::MAX as f32) as i16;
                    }
                }
            },
            err_fn,
            None,
        ),
        cpal::SampleFormat::U16 => device.build_output_stream(
            &config,
            move |out: &mut [u16], _| {
                if flush_cb.load(Ordering::Acquire) {
                    pcm_cons.clear();
                    if let Some(old) = active_tail.take()
                        && let Ok(mut g) = retire_tail_cb.try_lock()
                    {
                        *g = Some(old.samples);
                    }
                    standalone_fade_in = None;
                    stream_played_cb.store(0, Ordering::Relaxed);
                    flush_cb.store(false, Ordering::Release);
                    out.fill(u16::MAX / 2);
                    return;
                }
                if paused.load(Ordering::Relaxed) {
                    out.fill(u16::MAX / 2);
                    return;
                }
                if has_pending_cb.load(Ordering::Acquire)
                    && let Ok(mut g) = pending_tail_cb.try_lock()
                    && let Some(t) = g.take()
                {
                    if let Some(old) = active_tail.replace(t)
                        && let Ok(mut rg) = retire_tail_cb.try_lock()
                    {
                        *rg = Some(old.samples);
                    }
                    standalone_fade_in = None;
                    has_pending_cb.store(false, Ordering::Release);
                }
                let target_gain = f32::from_bits(gain_bits.load(Ordering::Relaxed));
                let alpha = if target_gain < smooth_gain {
                    attack_alpha
                } else {
                    release_alpha
                };
                for frame in out.chunks_mut(ch_count) {
                    pop_and_mix_frame(
                        &mut pcm_cons,
                        &mut active_tail,
                        &mut standalone_fade_in,
                        &retire_tail_cb,
                        &stream_played_cb,
                        &played_cb,
                        ch_count,
                        &mut frame_scratch,
                    );
                    if (smooth_gain - target_gain).abs() < 0.0005 {
                        smooth_gain = target_gain;
                    } else {
                        smooth_gain += (target_gain - smooth_gain) * alpha;
                    }
                    for (c, slot) in frame.iter_mut().enumerate() {
                        let scaled =
                            (frame_scratch[c.min(7)] * smooth_gain).clamp(-1.0, 1.0) * 0.5 + 0.5;
                        *slot = (scaled * u16::MAX as f32) as u16;
                    }
                }
            },
            err_fn,
            None,
        ),
        other => {
            return Err(format!("Unsupported audio sample format: {other:?}"));
        }
    }
    .map_err(|e| format!("Could not open audio output stream: {e}"))?;

    stream
        .play()
        .map_err(|e| format!("Could not start audio output: {e}"))?;

    Ok(ActiveOutput {
        stream,
        stream_paused: false,
        sample_rate,
        channels,
        pcm_prod,
        played_frames,
        stream_frames_pushed: 0,
        stream_frames_played,
        flush_pcm,
        pending_tail,
        has_pending_tail,
        retire_tail,
    })
}

#[allow(clippy::too_many_arguments)]
fn audio_thread_main<F>(
    rt: Handle,
    http: reqwest::Client,
    cmd_rx: mpsc::Receiver<AudioCommand>,
    paused: Arc<AtomicBool>,
    gain_bits: Arc<AtomicU32>,
    active_stream: Arc<Mutex<Option<Arc<StreamShared>>>>,
    cancel_hls: Arc<AtomicBool>,
    tick_interval_ms: Arc<AtomicU64>,
    crossfade_secs: Arc<AtomicU8>,
    on_event: F,
) where
    F: Fn(AudioEvent) + Send + 'static,
{
    let mut output: Option<ActiveOutput> = None;
    let mut pending: Option<AudioCommand> = None;

    loop {
        let mut cmd = match pending.take() {
            Some(c) => c,
            None => match cmd_rx.recv() {
                Ok(c) => c,
                Err(_) => return,
            },
        };

        // Drain queued control commands so rapid track clicks skip straight to the latest Play/Stop.
        while let Ok(newer) = cmd_rx.try_recv() {
            match newer {
                AudioCommand::PlayUrl { .. }
                | AudioCommand::PlayHls { .. }
                | AudioCommand::PlayFile { .. }
                | AudioCommand::Stop => {
                    cmd = newer;
                }
                _ => {}
            }
        }

        match cmd {
            AudioCommand::PlayUrl {
                video_id,
                url,
                ext,
                headers,
                content_length,
                duration_secs,
                attempt,
                start_at_secs,
                crossfade_in,
            } => {
                if output.is_none() {
                    match open_cpal_output(Arc::clone(&paused), Arc::clone(&gain_bits)) {
                        Ok(out) => output = Some(out),
                        Err(err) => {
                            on_event(AudioEvent::Error(err));
                            continue;
                        }
                    }
                }
                if let Some(out) = output.as_mut() {
                    out.set_stream_paused(false);
                    if !crossfade_in {
                        out.flush_pcm();
                    }
                    out.played_frames.store(0, Ordering::Relaxed);
                    pending = play_stream_url(
                        &rt,
                        &http,
                        &cmd_rx,
                        &paused,
                        &active_stream,
                        &tick_interval_ms,
                        &crossfade_secs,
                        out,
                        &video_id,
                        &url,
                        ext.as_deref(),
                        headers,
                        content_length,
                        duration_secs,
                        attempt,
                        start_at_secs,
                        &on_event,
                    );
                    if let Ok(mut guard) = active_stream.lock() {
                        *guard = None;
                    }
                    out.reap_retired_tail();
                    crate::core::mem::trim_heap();
                }
            }
            AudioCommand::PlayHls {
                video_id,
                segments,
                first_segment,
                headers,
                duration_secs,
                start_at_secs,
                crossfade_in,
            } => {
                if output.is_none() {
                    match open_cpal_output(Arc::clone(&paused), Arc::clone(&gain_bits)) {
                        Ok(out) => output = Some(out),
                        Err(err) => {
                            on_event(AudioEvent::Error(err));
                            continue;
                        }
                    }
                }
                if let Some(out) = output.as_mut() {
                    cancel_hls.store(false, Ordering::Release);
                    out.set_stream_paused(false);
                    if !crossfade_in {
                        out.flush_pcm();
                    }
                    out.played_frames.store(0, Ordering::Relaxed);
                    pending = play_hls_segments(
                        &rt,
                        &http,
                        &cmd_rx,
                        &paused,
                        &cancel_hls,
                        &tick_interval_ms,
                        &crossfade_secs,
                        out,
                        &video_id,
                        &segments,
                        first_segment,
                        &headers,
                        duration_secs,
                        start_at_secs,
                        &on_event,
                    );
                    out.reap_retired_tail();
                    crate::core::mem::trim_heap();
                }
            }
            AudioCommand::PlayFile {
                video_id,
                path,
                duration_secs,
                start_at_secs,
                crossfade_in,
            } => {
                if output.is_none() {
                    match open_cpal_output(Arc::clone(&paused), Arc::clone(&gain_bits)) {
                        Ok(out) => output = Some(out),
                        Err(err) => {
                            on_event(AudioEvent::Error(err));
                            continue;
                        }
                    }
                }
                if let Some(out) = output.as_mut() {
                    out.set_stream_paused(false);
                    if !crossfade_in {
                        out.flush_pcm();
                    }
                    out.played_frames.store(0, Ordering::Relaxed);
                    pending = play_local_file(
                        &cmd_rx,
                        &paused,
                        &tick_interval_ms,
                        &crossfade_secs,
                        out,
                        &video_id,
                        &path,
                        duration_secs,
                        start_at_secs,
                        &on_event,
                    );
                    out.reap_retired_tail();
                    crate::core::mem::trim_heap();
                }
            }
            AudioCommand::Stop => {
                if let Some(mut out) = output.take() {
                    out.flush_pcm();
                    out.set_stream_paused(true);
                    out.played_frames.store(0, Ordering::Relaxed);
                }
                crate::core::mem::trim_heap_now();
            }
            _ => {}
        }
    }
}

struct StreamerTaskGuard(tokio::task::JoinHandle<()>);

impl Drop for StreamerTaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[allow(clippy::too_many_arguments)]
fn play_stream_url<F>(
    rt: &Handle,
    http: &reqwest::Client,
    cmd_rx: &mpsc::Receiver<AudioCommand>,
    paused: &Arc<AtomicBool>,
    active_stream: &Arc<Mutex<Option<Arc<StreamShared>>>>,
    tick_interval_ms: &Arc<AtomicU64>,
    crossfade_secs: &Arc<AtomicU8>,
    out: &mut ActiveOutput,
    video_id: &str,
    url: &str,
    ext: Option<&str>,
    headers: Vec<(String, String)>,
    content_length: Option<u64>,
    known_duration_secs: Option<u32>,
    attempt: u8,
    start_at_secs: f32,
    on_event: &F,
) -> Option<AudioCommand>
where
    F: Fn(AudioEvent),
{
    let net_rb = HeapRb::<u8>::new(AUDIO_RING_CAPACITY);
    let (prod, cons) = net_rb.split();
    let shared = Arc::new(StreamShared::new());
    if let Ok(mut guard) = active_stream.lock() {
        *guard = Some(Arc::clone(&shared));
    }
    let shared_net = Arc::clone(&shared);
    let http_clone = http.clone();
    let url_owned = url.to_string();

    // Abort-on-drop guard cancels in-flight HTTP/TLS requests and frees the HeapRb immediately
    // on track switch instead of letting orphaned streams accumulate during rapid clicks.
    let _streamer_guard = StreamerTaskGuard(rt.spawn(async move {
        run_http_streamer(
            http_clone,
            url_owned,
            headers,
            content_length,
            prod,
            shared_net,
        )
        .await;
    }));

    // Wait for first HTTP Range response headers so MediaSourceStream sees is_seekable() == true
    // and catches HTTP 403 / network errors before invoking symphonia probe.
    if !shared.wait_ready(Duration::from_secs(12)) {
        let was_aborted = shared.is_aborted();
        shared.abort();
        if was_aborted {
            out.flush_pcm();
            return None;
        }
        match shared.take_error() {
            Some(StreamFetchError::Http403) if attempt < MAX_403_RETRIES => {
                on_event(AudioEvent::NeedRefresh403 {
                    video_id: video_id.to_string(),
                    attempt: attempt + 1,
                    resume_secs: 0.0,
                });
            }
            Some(StreamFetchError::Http403) => {
                on_event(AudioEvent::Error(
                    "Stream URL expired (HTTP 403 after retry).".to_string(),
                ));
            }
            Some(StreamFetchError::Network(msg)) => {
                on_event(AudioEvent::Error(format!("Audio download error: {msg}")));
            }
            None => {
                on_event(AudioEvent::Error("Timed out waiting for audio stream.".to_string()));
            }
        }
        return None;
    }

    let media_source = RingMediaSource::new(cons, Arc::clone(&shared));
    let mss = MediaSourceStream::new(Box::new(media_source), Default::default());

    let mut hint = Hint::new();
    if let Some(e) = ext
        && !e.is_empty()
    {
        hint.with_extension(e);
    }

    let probed = match symphonia::default::get_probe().format(
        &hint,
        mss,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    ) {
        Ok(p) => p,
        Err(err) => {
            let was_aborted = shared.is_aborted();
            shared.abort();
            if was_aborted {
                out.flush_pcm();
                return None;
            }
            if matches!(shared.take_error(), Some(StreamFetchError::Http403))
                && attempt < MAX_403_RETRIES
            {
                on_event(AudioEvent::NeedRefresh403 {
                    video_id: video_id.to_string(),
                    attempt: attempt + 1,
                    resume_secs: 0.0,
                });
            } else {
                on_event(AudioEvent::Error(format!("Audio stream probe failed: {err}")));
            }
            return None;
        }
    };

    let mut format = probed.format;
    let Some(track) = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
    else {
        shared.abort();
        on_event(AudioEvent::Error("No playable audio track in stream.".to_string()));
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
            shared.abort();
            on_event(AudioEvent::Error(format!("Audio codec unsupported: {err}")));
            return None;
        }
    };

    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut resampled: Vec<f32> = Vec::new();
    let mut crossfade_tail: Option<Vec<f32>> = None;
    let mut crossfade_tail_cap: usize = 0;
    let mut last_pos_emit = Instant::now() - Duration::from_secs(1);
    let mut first_packet = true;
    // Position = seek base + frames the sound card really played (no decode-ahead jitter).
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
        // Handle incoming control commands between packets
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                AudioCommand::Stop => {
                    shared.abort();
                    out.flush_pcm();
                    return None;
                }
                next @ (AudioCommand::PlayUrl { .. }
                | AudioCommand::PlayHls { .. }
                | AudioCommand::PlayFile { .. }) => {
                    shared.abort();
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
                    shared.abort();
                    out.flush_pcm();
                    return None;
                }
                Ok(
                    next @ (AudioCommand::PlayUrl { .. }
                    | AudioCommand::PlayHls { .. }
                    | AudioCommand::PlayFile { .. }),
                ) => {
                    shared.abort();
                    out.flush_pcm();
                    return Some(next);
                }
                Ok(AudioCommand::SeekRatio(ratio)) => {
                    pending_seek = Some(ratio);
                }
                Ok(_) => {}
                Err(_) => {
                    shared.abort();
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
                shared.abort();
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
                let was_aborted = shared.is_aborted();
                shared.abort();
                if was_aborted {
                    out.flush_pcm();
                    return None;
                }
                if matches!(shared.take_error(), Some(StreamFetchError::Http403))
                    && attempt < MAX_403_RETRIES
                {
                    let played = out.played_frames.load(Ordering::Relaxed);
                    let resume_secs =
                        (base_secs + played as f32 / out.sample_rate.max(1) as f32).max(0.0);
                    on_event(AudioEvent::NeedRefresh403 {
                        video_id: video_id.to_string(),
                        attempt: attempt + 1,
                        resume_secs,
                    });
                } else {
                    on_event(AudioEvent::Error(format!("Audio read error: {err}")));
                }
                return None;
            }
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(_) => continue,
        };

        let spec = *decoded.spec();
        let src_channels = spec.channels.count().max(1);
        let src_rate = spec.rate;

        let played = out.played_frames.load(Ordering::Relaxed);
        let elapsed_f32 = (base_secs + played as f32 / out.sample_rate.max(1) as f32).max(0.0);

        // Emit on first decoded packet and at the adaptive tick cadence (100 ms Beat-Pulse / 200 ms Lyrics / 500 ms open / 1000 ms tray).
        let emit_interval = Duration::from_millis(tick_interval_ms.load(Ordering::Relaxed));
        if first_packet || last_pos_emit.elapsed() >= emit_interval {
            let elapsed_ms = (elapsed_f32 * 1000.0) as u64;
            let elapsed_secs = elapsed_f32 as u32;
            let ratio = total_secs
                .filter(|&d| d > 0)
                .map(|d| (elapsed_f32 / d as f32).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            on_event(AudioEvent::Position {
                video_id: video_id.to_string(),
                elapsed_ms,
                elapsed_secs,
                duration_secs: total_secs,
                ratio,
            });
            first_packet = false;
            last_pos_emit = Instant::now();
        }

        let buf = sample_buf.get_or_insert_with(|| {
            SampleBuffer::<f32>::new(decoded.capacity() as u64, spec)
        });
        buf.copy_interleaved_ref(decoded);
        let samples = buf.samples();

        adapt_and_resample(
            samples,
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
                shared.abort();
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
                        shared.abort();
                        out.flush_pcm();
                        return None;
                    }
                    next @ (AudioCommand::PlayUrl { .. }
                    | AudioCommand::PlayHls { .. }
                    | AudioCommand::PlayFile { .. }) => {
                        shared.abort();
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
                        shared.abort();
                        out.flush_pcm();
                        return None;
                    }
                    Ok(
                        next @ (AudioCommand::PlayUrl { .. }
                        | AudioCommand::PlayHls { .. }
                        | AudioCommand::PlayFile { .. }),
                    ) => {
                        shared.abort();
                        out.flush_pcm();
                        return Some(next);
                    }
                    Ok(AudioCommand::SeekRatio(ratio)) => {
                        pending_seek = Some(ratio);
                        break;
                    }
                    Ok(_) => continue,
                    Err(_) => {
                        shared.abort();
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn perform_seek<F>(
    format: &mut dyn symphonia::core::formats::FormatReader,
    decoder: &mut dyn symphonia::core::codecs::Decoder,
    out: &mut ActiveOutput,
    video_id: &str,
    track_id: u32,
    time_base: Option<symphonia::core::units::TimeBase>,
    total_secs: Option<u32>,
    ratio: f32,
    base_secs: &mut f32,
    last_pos_emit: &mut Instant,
    on_event: &F,
) where
    F: Fn(AudioEvent),
{
    let Some(dur) = total_secs.filter(|&d| d > 0) else {
        eprintln!("[lyra-audio] seek skipped for {video_id}: unknown duration");
        return;
    };

    let clamped = ratio.clamp(0.0, 1.0);
    let target_f64 = clamped as f64 * dur as f64;
    let target_secs = target_f64.floor() as u64;
    let target_frac = (target_f64 - target_secs as f64).clamp(0.0, 0.999);
    let target_time = Time::new(target_secs, target_frac);

    // Flush buffered PCM first so stale audio stops immediately.
    out.flush_pcm();

    match format.seek(
        SeekMode::Coarse,
        SeekTo::Time {
            time: target_time,
            track_id: Some(track_id),
        },
    ) {
        Ok(seeked_to) => {
            decoder.reset();
            let actual_secs = time_base
                .map(|tb| {
                    let t = tb.calc_time(seeked_to.actual_ts);
                    t.seconds as f32 + t.frac as f32
                })
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(target_f64 as f32);
            *base_secs = actual_secs;
            out.played_frames.store(0, Ordering::Relaxed);
            let actual_ratio = (actual_secs / dur as f32).clamp(0.0, 1.0);
            on_event(AudioEvent::Position {
                video_id: video_id.to_string(),
                elapsed_ms: (actual_secs * 1000.0) as u64,
                elapsed_secs: actual_secs as u32,
                duration_secs: total_secs,
                ratio: actual_ratio,
            });
            *last_pos_emit = Instant::now();
        }
        Err(err) => {
            eprintln!("[lyra-audio] seek to {target_secs}s failed for {video_id}: {err}");
            let played = out.played_frames.load(Ordering::Relaxed);
            let elapsed_f32 = (*base_secs + played as f32 / out.sample_rate.max(1) as f32).max(0.0);
            on_event(AudioEvent::Position {
                video_id: video_id.to_string(),
                elapsed_ms: (elapsed_f32 * 1000.0) as u64,
                elapsed_secs: elapsed_f32 as u32,
                duration_secs: total_secs,
                ratio: (elapsed_f32 / dur as f32).clamp(0.0, 1.0),
            });
            *last_pos_emit = Instant::now();
        }
    }
}

/// Lightweight channel-count adapter + linear resampler for matching track sample rate
/// (typically 44.1 kHz AAC) to OS audio device sample rate (often 48 kHz PipeWire/WASAPI).
pub fn adapt_and_resample(
    input: &[f32],
    src_channels: usize,
    src_rate: u32,
    dst_channels: usize,
    dst_rate: u32,
    out: &mut Vec<f32>,
) {
    out.clear();
    if input.is_empty() || src_channels == 0 || dst_channels == 0 || src_rate == 0 || dst_rate == 0
    {
        return;
    }

    let src_frames = input.len() / src_channels;
    if src_frames == 0 {
        return;
    }

    if src_rate == dst_rate && src_channels == dst_channels {
        out.extend_from_slice(input);
        return;
    }

    let dst_frames = ((src_frames as u64 * dst_rate as u64) / src_rate as u64).max(1) as usize;
    out.reserve(dst_frames * dst_channels);

    let step = src_frames as f64 / dst_frames as f64;
    for df in 0..dst_frames {
        let pos = df as f64 * step;
        let idx0 = (pos as usize).min(src_frames - 1);
        let idx1 = (idx0 + 1).min(src_frames - 1);
        let frac = (pos - idx0 as f64) as f32;

        for ch in 0..dst_channels {
            let s_ch = ch.min(src_channels - 1);
            let a = input[idx0 * src_channels + s_ch];
            let b = input[idx1 * src_channels + s_ch];
            out.push(a + (b - a) * frac);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use ringbuf::HeapRb;
    use ringbuf::traits::{Producer, Split};

    use super::{ActiveOutput, FadeOutTail, adapt_and_resample, pop_and_mix_frame};

    #[test]
    fn resampler_converts_mono_and_stereo_rates_cleanly() {
        // 441 frames of mono 44.1 kHz constant 0.5 -> ~480 frames of stereo 48 kHz
        let input = vec![0.5f32; 441];
        let mut out = Vec::new();
        adapt_and_resample(&input, 1, 44_100, 2, 48_000, &mut out);
        assert_eq!(out.len(), 480 * 2);
        assert!(out.iter().all(|&s| (s - 0.5).abs() < 1e-4));

        // Pass-through when rates and channels match
        let stereo = vec![0.25f32, -0.25, 0.75, -0.75];
        adapt_and_resample(&stereo, 2, 48_000, 2, 48_000, &mut out);
        assert_eq!(out, stereo);
    }

    #[test]
    fn crossfade_equal_power_mix_stays_unity_energy_and_bounds_tail() {
        assert!(!ActiveOutput::should_begin_crossfade_tail(170.0, Some(180), 0));
        assert!(!ActiveOutput::should_begin_crossfade_tail(8.0, Some(10), 4));
        assert!(ActiveOutput::should_begin_crossfade_tail(176.0, Some(180), 4));

        // 4 stereo frames of Track A pre-tail (0.2), then 4 frames of Track B (1.0),
        // with a 4-frame Track A tail (1.0) starting at frame 4.
        let rb = HeapRb::<f32>::new(64);
        let (mut prod, mut cons) = rb.split();
        prod.push_slice(&[0.2f32; 8]); // 4 stereo frames pre-tail
        prod.push_slice(&[1.0f32; 8]); // 4 stereo frames Track B

        let mut active_tail = Some(FadeOutTail::new(vec![1.0f32; 8], 2, 4));
        let mut standalone_fade_in = None;
        let retire = Mutex::new(None);
        let stream_played = AtomicU64::new(0);
        let played = AtomicU64::new(0);
        let mut scratch = [0.0f32; 8];

        // First 4 frames must play Track A pre-tail unmodified.
        for _ in 0..4 {
            assert!(pop_and_mix_frame(
                &mut cons,
                &mut active_tail,
                &mut standalone_fade_in,
                &retire,
                &stream_played,
                &played,
                2,
                &mut scratch,
            ));
            assert!((scratch[0] - 0.2).abs() < 1e-5);
        }
        assert_eq!(stream_played.load(Ordering::Relaxed), 4);

        // Next 4 frames mix Track A fade-out (cos) + Track B fade-in (sin) with equal power.
        for i in 0..4 {
            let (ga, gb) = active_tail.as_ref().unwrap().equal_power_gains(2);
            assert!((ga * ga + gb * gb - 1.0).abs() < 1e-4, "frame {i}: equal power");
            assert!(pop_and_mix_frame(
                &mut cons,
                &mut active_tail,
                &mut standalone_fade_in,
                &retire,
                &stream_played,
                &played,
                2,
                &mut scratch,
            ));
            assert!(scratch[0] >= 0.99 && scratch[0] <= 1.0);
        }

        // Tail finished and retired for non-RT deallocation!
        assert!(active_tail.is_none());
        assert!(retire.lock().unwrap().is_some());
    }
}
