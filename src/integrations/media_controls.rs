use std::time::{Duration, Instant};

use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};

use crate::innertube::Track;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaAction {
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
    Stop,
    SeekToMs(u64),
    SeekBySecs(i32),
}

/// Cross-platform OS media controls bridge (Linux MPRIS, Windows SMTC, macOS Now Playing).
/// Emits metadata/playback updates only when state actually changes (or every ~1 s for progress)
/// to avoid D-Bus / IPC overhead.
pub struct MediaControlsBridge {
    controls: MediaControls,
    last_video_id: Option<String>,
    last_duration_secs: Option<u32>,
    last_playing: Option<bool>,
    last_progress_push: Instant,
}

impl MediaControlsBridge {
    pub fn try_new<F>(hwnd: Option<*mut std::ffi::c_void>, on_action: F) -> Option<Self>
    where
        F: Fn(MediaAction) + Send + 'static,
    {
        // On Windows, `souvlaki::MediaControls::new` panics with `.expect(...)` if `hwnd` is
        // `None`, so bail out cleanly whenever a valid Win32 HWND is not available.
        #[cfg(target_os = "windows")]
        if hwnd.is_none() {
            return None;
        }

        let config = PlatformConfig {
            dbus_name: "lyra",
            display_name: "Lyra",
            hwnd,
        };
        let mut controls = match MediaControls::new(config) {
            Ok(c) => c,
            Err(err) => {
                eprintln!("[lyra-mpris] media controls unavailable: {err:?}");
                return None;
            }
        };

        if let Err(err) = controls.attach(move |event| {
            let action = match event {
                MediaControlEvent::Play => Some(MediaAction::Play),
                MediaControlEvent::Pause => Some(MediaAction::Pause),
                MediaControlEvent::Toggle => Some(MediaAction::Toggle),
                MediaControlEvent::Next => Some(MediaAction::Next),
                MediaControlEvent::Previous => Some(MediaAction::Previous),
                MediaControlEvent::Stop => Some(MediaAction::Stop),
                MediaControlEvent::SetPosition(MediaPosition(pos)) => {
                    Some(MediaAction::SeekToMs(pos.as_millis() as u64))
                }
                MediaControlEvent::SeekBy(dir, dur) => {
                    let secs = dur.as_secs().min(i32::MAX as u64) as i32;
                    let delta = match dir {
                        SeekDirection::Forward => secs,
                        SeekDirection::Backward => -secs,
                    };
                    Some(MediaAction::SeekBySecs(delta))
                }
                MediaControlEvent::Seek(dir) => {
                    let delta = match dir {
                        SeekDirection::Forward => 5,
                        SeekDirection::Backward => -5,
                    };
                    Some(MediaAction::SeekBySecs(delta))
                }
                _ => None,
            };
            if let Some(act) = action {
                on_action(act);
            }
        }) {
            eprintln!("[lyra-mpris] failed to attach media controls handler: {err:?}");
            return None;
        }

        Some(Self {
            controls,
            last_video_id: None,
            last_duration_secs: None,
            last_playing: None,
            last_progress_push: Instant::now() - Duration::from_secs(5),
        })
    }

    pub fn sync(
        &mut self,
        track: Option<&Track>,
        is_playing: bool,
        elapsed_ms: u64,
        duration_secs: Option<u32>,
        force_progress: bool,
    ) {
        let Some(track) = track else {
            if self.last_video_id.is_some() || self.last_playing.is_some() {
                self.last_video_id = None;
                self.last_duration_secs = None;
                self.last_playing = None;
                let _ = self.controls.set_playback(MediaPlayback::Stopped);
            }
            return;
        };

        let meta_changed = self.last_video_id.as_deref() != Some(track.video_id.as_str())
            || self.last_duration_secs != duration_secs;
        if meta_changed {
            self.last_video_id = Some(track.video_id.clone());
            self.last_duration_secs = duration_secs;
            let artist_joined = track.artists.join(", ");
            let artist = (!artist_joined.is_empty()).then_some(artist_joined.as_str());
            let duration = duration_secs
                .filter(|&d| d > 0)
                .map(|d| Duration::from_secs(u64::from(d)));
            let _ = self.controls.set_metadata(MediaMetadata {
                title: Some(&track.title),
                album: track.album.as_deref(),
                artist,
                cover_url: track.thumbnail_url.as_deref(),
                duration,
            });
        }

        let state_changed = self.last_playing != Some(is_playing);
        let progress_due =
            is_playing && self.last_progress_push.elapsed() >= Duration::from_secs(1);
        if meta_changed || state_changed || force_progress || progress_due {
            self.last_playing = Some(is_playing);
            self.last_progress_push = Instant::now();
            let progress = Some(MediaPosition(Duration::from_millis(elapsed_ms)));
            let playback = if is_playing {
                MediaPlayback::Playing { progress }
            } else {
                MediaPlayback::Paused { progress }
            };
            let _ = self.controls.set_playback(playback);
        }
    }
}
