pub mod config;
pub mod mem;
pub mod queue;

use std::sync::{Arc, RwLock};

use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::audio::{AudioCommand, AudioEngine, AudioEvent};
use crate::core::config::AppConfig;
use crate::innertube::{HomeFeed, InnertubeClient, SearchFilter, SearchPage, Track};
use crate::lyrics::{LyricsFetcher, LyricsState};
use crate::resolver::{ResolvedStream, StreamResolver};
use crate::ui::thumbnails::{DecodedThumb, ThumbSize, ThumbnailLoader};

#[derive(Debug, Clone)]
pub enum AppCommand {
    LoadHome { mood_params: Option<String> },
    LoadExplore,
    Search { query: String, filter: SearchFilter },
    OpenCollection { browse_id: String },
    FetchThumb { url: String, kind: ThumbSize },
    PlayTrack { track: Track },
    LoadAutoplayRadio { seed_video_id: String },
    PrefetchTrack { video_id: String },
    HoverPrefetchTrack { video_id: String },
    AudioPause,
    AudioResume,
    AudioStop,
    AudioSeek(f32),
    AudioVolume { volume: f32, muted: bool },
    UpdateConfig(AppConfig),
}

#[derive(Debug, Clone)]
pub enum UiEvent {
    HomeLoaded(Result<HomeFeed, String>),
    ExploreLoaded(Result<HomeFeed, String>),
    SearchLoaded {
        query: String,
        result: Result<SearchPage, String>,
    },
    CollectionLoaded(Result<Vec<Track>, String>),
    ThumbLoaded {
        url: String,
        kind: ThumbSize,
        thumb: DecodedThumb,
    },
    ThumbFailed {
        url: String,
        kind: ThumbSize,
    },
    PlaybackPosition {
        video_id: String,
        elapsed_ms: u64,
        elapsed_secs: u32,
        duration_secs: Option<u32>,
        ratio: f32,
    },
    PlaybackEnded {
        video_id: String,
    },
    PlaybackError(String),
    LyricsLoaded {
        video_id: String,
        state: LyricsState,
    },
    AutoplayLoaded {
        seed_video_id: String,
        tracks: Vec<Track>,
    },
    PreferHlsEnabled,
    MediaControl(crate::integrations::media_controls::MediaAction),
    ConfigSaved(Result<(), String>),
}

fn dispatch_resolved_stream(
    audio: &AudioEngine,
    video_id: String,
    stream: ResolvedStream,
    fallback_duration_secs: Option<u32>,
    attempt: u8,
    start_at_secs: f32,
) {
    let duration_secs = stream.duration_secs.or(fallback_duration_secs);
    if let Some(segments) = stream.hls_segments {
        audio.send(AudioCommand::PlayHls {
            video_id,
            segments,
            first_segment: stream.first_segment,
            headers: stream.headers,
            duration_secs,
            start_at_secs,
        });
    } else {
        audio.send(AudioCommand::PlayUrl {
            video_id,
            url: stream.url,
            ext: stream.ext,
            headers: stream.headers,
            content_length: stream.content_length,
            duration_secs,
            attempt,
        });
    }
}

/// Spawns the async background controller on the 2-worker Tokio runtime.
/// All network, thumbnail decoding, yt-dlp subprocess, and audio streaming run off the UI thread.
pub fn spawn_core<F>(
    rt: &Handle,
    initial_config: &AppConfig,
    on_event: F,
) -> mpsc::UnboundedSender<AppCommand>
where
    F: Fn(UiEvent) + Send + Sync + 'static,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<AppCommand>();
    let emit = Arc::new(on_event);
    let worker_handle = rt.clone();
    let initial_volume = initial_config.volume;
    let initial_yt_dlp = initial_config.yt_dlp_path.clone();
    let initial_browser = initial_config.cookies_from_browser.clone();
    let initial_cookies_file = initial_config.cookies_file.clone();
    let initial_prefer_hls = initial_config.prefer_hls;

    rt.spawn(async move {
        // Single shared rustls-tls HTTP client across InnerTube, /player resolve, audio streaming,
        // thumbnails, and LRCLIB (avoids duplicate TLS stacks and keeps idle sockets bounded).
        let shared_http = reqwest::Client::builder()
            .cookie_store(true)
            .connect_timeout(std::time::Duration::from_secs(10))
            .pool_max_idle_per_host(2)
            .pool_idle_timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let client = Some(Arc::new(InnertubeClient::with_http(shared_http.clone())));
        let resolver = Arc::new(StreamResolver::new(
            shared_http.clone(),
            client.clone(),
            initial_yt_dlp,
            initial_browser,
            initial_cookies_file,
            initial_prefer_hls,
        ));
        let thumb_loader = Arc::new(ThumbnailLoader::new(shared_http.clone()));
        let lyrics_fetcher = Arc::new(LyricsFetcher::new(shared_http.clone(), client.clone()));
        let mut hover_prefetch_task: Option<tokio::task::JoinHandle<()>> = None;

        let (audio_ev_tx, mut audio_ev_rx) = mpsc::unbounded_channel::<AudioEvent>();
        let audio = Arc::new(AudioEngine::spawn(
            worker_handle.clone(),
            shared_http,
            initial_volume,
            move |ev| {
                let _ = audio_ev_tx.send(ev);
            },
        ));
        type ActivePlaySlot = Arc<RwLock<Option<(String, Option<u32>)>>>;
        let active_play: ActivePlaySlot = Arc::new(RwLock::new(None));

        // Forward audio thread events to UI (and auto-refresh once on HTTP 403)
        {
            let resolver_403 = Arc::clone(&resolver);
            let audio_403 = Arc::clone(&audio);
            let emit_audio = Arc::clone(&emit);
            let handle_403 = worker_handle.clone();
            let active_403 = Arc::clone(&active_play);
            worker_handle.spawn(async move {
                while let Some(ev) = audio_ev_rx.recv().await {
                    match ev {
                        AudioEvent::Position {
                            video_id,
                            elapsed_ms,
                            elapsed_secs,
                            duration_secs,
                            ratio,
                        } => emit_audio(UiEvent::PlaybackPosition {
                            video_id,
                            elapsed_ms,
                            elapsed_secs,
                            duration_secs,
                            ratio,
                        }),
                        AudioEvent::Ended { video_id } => {
                            emit_audio(UiEvent::PlaybackEnded { video_id });
                        }
                        AudioEvent::Error(msg) => emit_audio(UiEvent::PlaybackError(msg)),
                        AudioEvent::NeedRefresh403 {
                            video_id,
                            attempt,
                            resume_secs,
                        } => {
                            let res = Arc::clone(&resolver_403);
                            let aud = Arc::clone(&audio_403);
                            let em = Arc::clone(&emit_audio);
                            let active_check = Arc::clone(&active_403);
                            let known_dur = active_403
                                .read()
                                .ok()
                                .and_then(|g| g.as_ref().filter(|(id, _)| id == &video_id).and_then(|(_, d)| *d));
                            handle_403.spawn(async move {
                                tokio::time::sleep(std::time::Duration::from_millis(
                                    250 * u64::from(attempt),
                                ))
                                .await;
                                match res.refresh_after_403(&video_id).await {
                                    Ok(stream) => {
                                        if res.prefer_hls() {
                                            em(UiEvent::PreferHlsEnabled);
                                        }
                                        let still_selected = active_check
                                            .read()
                                            .ok()
                                            .and_then(|g| g.as_ref().map(|(id, _)| id == &video_id))
                                            .unwrap_or(false);
                                        if still_selected {
                                            dispatch_resolved_stream(
                                                &aud,
                                                video_id,
                                                stream,
                                                known_dur,
                                                attempt,
                                                resume_secs,
                                            );
                                        }
                                    }
                                    Err(err) => {
                                        let still_selected = active_check
                                            .read()
                                            .ok()
                                            .and_then(|g| g.as_ref().map(|(id, _)| id == &video_id))
                                            .unwrap_or(false);
                                        if still_selected {
                                            em(UiEvent::PlaybackError(err.to_string()));
                                        }
                                    }
                                }
                            });
                        }
                    }
                }
            });
        }

        while let Some(cmd) = rx.recv().await {
            match cmd {
                AppCommand::LoadHome { mood_params } => {
                    let Some(client) = client.clone() else {
                        emit(UiEvent::HomeLoaded(Err(
                            "HTTP client failed to initialize.".to_string(),
                        )));
                        continue;
                    };
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = client
                            .browse_home(mood_params.as_deref())
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::HomeLoaded(res));
                    });
                }
                AppCommand::LoadExplore => {
                    let Some(client) = client.clone() else {
                        emit(UiEvent::ExploreLoaded(Err(
                            "HTTP client failed to initialize.".to_string(),
                        )));
                        continue;
                    };
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = client.browse_explore().await.map_err(|e| e.to_string());
                        emit(UiEvent::ExploreLoaded(res));
                    });
                }
                AppCommand::Search { query, filter } => {
                    let Some(client) = client.clone() else {
                        emit(UiEvent::SearchLoaded {
                            query,
                            result: Err("HTTP client failed to initialize.".to_string()),
                        });
                        continue;
                    };
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let result = client
                            .search(&query, filter)
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::SearchLoaded { query, result });
                    });
                }
                AppCommand::OpenCollection { browse_id } => {
                    let Some(client) = client.clone() else {
                        emit(UiEvent::CollectionLoaded(Err(
                            "HTTP client failed to initialize.".to_string(),
                        )));
                        continue;
                    };
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = client
                            .browse_collection(&browse_id)
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::CollectionLoaded(res));
                    });
                }
                AppCommand::FetchThumb { url, kind } => {
                    let loader = Arc::clone(&thumb_loader);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        if let Some(thumb) = loader.fetch(url.clone(), kind).await {
                            emit(UiEvent::ThumbLoaded { url, kind, thumb });
                        } else {
                            emit(UiEvent::ThumbFailed { url, kind });
                        }
                    });
                }
                AppCommand::PlayTrack { track } => {
                    if let Ok(mut guard) = active_play.write() {
                        *guard = Some((track.video_id.clone(), track.duration_secs));
                    }
                    // Immediately silence & abort the previous track while resolving the new one.
                    audio.send(AudioCommand::Stop);

                    let lyrics = Arc::clone(&lyrics_fetcher);
                    let emit_lyrics = Arc::clone(&emit);
                    let track_for_lyrics = track.clone();
                    worker_handle.spawn(async move {
                        let state = lyrics.fetch(&track_for_lyrics).await;
                        emit_lyrics(UiEvent::LyricsLoaded {
                            video_id: track_for_lyrics.video_id,
                            state,
                        });
                    });

                    let resolver = Arc::clone(&resolver);
                    let audio = Arc::clone(&audio);
                    let emit = Arc::clone(&emit);
                    let active_check = Arc::clone(&active_play);
                    worker_handle.spawn(async move {
                        match resolver.resolve(&track.video_id).await {
                            Ok(stream) => {
                                let still_selected = active_check
                                    .read()
                                    .ok()
                                    .and_then(|g| g.as_ref().map(|(id, _)| id == &track.video_id))
                                    .unwrap_or(false);
                                if still_selected {
                                    dispatch_resolved_stream(
                                        &audio,
                                        track.video_id,
                                        stream,
                                        track.duration_secs,
                                        0,
                                        0.0,
                                    );
                                }
                            }
                            Err(err) => {
                                let still_selected = active_check
                                    .read()
                                    .ok()
                                    .and_then(|g| g.as_ref().map(|(id, _)| id == &track.video_id))
                                    .unwrap_or(false);
                                if still_selected {
                                    emit(UiEvent::PlaybackError(err.to_string()));
                                }
                            }
                        }
                    });
                }
                AppCommand::LoadAutoplayRadio { seed_video_id } => {
                    let Some(client) = client.clone() else {
                        continue;
                    };
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        if let Ok(tracks) = client.radio(&seed_video_id).await
                            && !tracks.is_empty()
                        {
                            emit(UiEvent::AutoplayLoaded {
                                seed_video_id,
                                tracks,
                            });
                        }
                    });
                }
                AppCommand::PrefetchTrack { video_id } => {
                    let resolver = Arc::clone(&resolver);
                    worker_handle.spawn(async move {
                        resolver.prefetch_fast(&video_id).await;
                    });
                }
                AppCommand::HoverPrefetchTrack { video_id } => {
                    if let Some(prev) = hover_prefetch_task.take() {
                        prev.abort();
                    }
                    let resolver = Arc::clone(&resolver);
                    hover_prefetch_task = Some(worker_handle.spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(35)).await;
                        resolver.prefetch_fast(&video_id).await;
                    }));
                }
                AppCommand::AudioPause => audio.send(AudioCommand::Pause),
                AppCommand::AudioResume => audio.send(AudioCommand::Resume),
                AppCommand::AudioStop => {
                    if let Ok(mut guard) = active_play.write() {
                        *guard = None;
                    }
                    audio.send(AudioCommand::Stop);
                }
                AppCommand::AudioSeek(ratio) => audio.send(AudioCommand::SeekRatio(ratio)),
                AppCommand::AudioVolume { volume, muted } => {
                    audio.send(AudioCommand::SetVolume(volume));
                    audio.send(AudioCommand::SetMuted(muted));
                }
                AppCommand::UpdateConfig(cfg) => {
                    resolver.update_settings(
                        cfg.yt_dlp_path.clone(),
                        cfg.cookies_from_browser.clone(),
                        cfg.cookies_file.clone(),
                    );
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = tokio::task::spawn_blocking(move || cfg.save())
                            .await
                            .map_err(|e| e.to_string())
                            .and_then(|io_res| io_res.map_err(|e| e.to_string()));
                        emit(UiEvent::ConfigSaved(res));
                    });
                }
            }
        }
    });

    tx
}
