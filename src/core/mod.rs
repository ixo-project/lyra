pub mod config;
pub mod mem;
pub mod queue;
pub mod session;

use std::sync::{Arc, RwLock};

use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::audio::{AudioCommand, AudioEngine, AudioEvent};
use crate::auth;
use crate::core::config::AppConfig;
use crate::core::session::SavedSession;
use crate::downloader::{DownloadEntry, DownloadEvent, DownloadManager};
use crate::innertube::{
    AccountProfile, HomeFeed, InnertubeClient, LibraryFeed, SearchFilter, SearchPage, Track,
};
use crate::lyrics::{LyricsFetcher, LyricsState};
use crate::resolver::{ResolvedStream, StreamResolver};
use crate::transfer::matcher::{MatchedCandidate, custom_search_for_source};
use crate::transfer::sources::SourceTrack;
use crate::transfer::spotify_account::{self, SpotifyPlaylistSummary};
use crate::transfer::{TransferSession, export_tracks_to_csv_and_m3u, run_playlist_lookup_and_match};
use crate::ui::thumbnails::{DecodedThumb, ThumbSize, ThumbnailLoader};

#[derive(Debug, Clone)]
pub enum AppCommand {
    LoadHome { mood_params: Option<String> },
    LoadExplore,
    LoadLibrary,
    Search { query: String, filter: SearchFilter },
    OpenCollection { browse_id: String },
    FetchThumb { url: String, kind: ThumbSize },
    PlayTrack { track: Track },
    PlayTrackAt { track: Track, start_at_secs: f32 },
    SaveSession(Option<SavedSession>),
    LoadAutoplayRadio { seed_video_id: String },
    PrefetchTrack { video_id: String },
    HoverPrefetchTrack { video_id: String },
    SetTrackLiked { video_id: String, liked: bool },
    DownloadTrack { track: Track },
    RemoveDownload { video_id: String },
    RefreshAuth,
    StartGoogleLogin,
    SaveCookieInput { raw_cookie_or_path: String, browser: String },
    SignOutAccount,
    SelectAccountChannel { page_id: String },
    StartPlaylistTransfer { input: String },
    CancelPlaylistTransfer,
    StartSpotifyLogin,
    ConnectSpotifySpDc { sp_dc: String },
    SignOutSpotify,
    RefreshSpotifyLibrary,
    SearchTransferCustomCandidate {
        row_index: usize,
        source: SourceTrack,
        query: String,
    },
    CommitPlaylistTransfer { title: String, destination: String, video_ids: Vec<String> },
    ExportTracksCsv { name: String, tracks: Vec<Track> },
    ResolveExternalMusicLink { url: String },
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
    LibraryLoaded(Result<LibraryFeed, String>),
    AuthUpdated {
        authenticated: bool,
        message: Option<String>,
        cookies_file: Option<String>,
    },
    AccountProfileLoaded(Option<AccountProfile>),
    AccountAvatarCached,
    SidebarPlaylistsLoaded(Vec<crate::innertube::ShelfCard>),
    SpotifyAuthUpdated {
        signed_in: bool,
        user_name: String,
        message: Option<String>,
    },
    SpotifyLibraryLoaded(Result<Vec<SpotifyPlaylistSummary>, String>),
    TransferProgress {
        done: usize,
        total: usize,
        title: String,
        current_song: String,
    },
    TransferReady(Result<TransferSession, String>),
    TransferCustomCandidatesLoaded {
        row_index: usize,
        candidates: Vec<MatchedCandidate>,
    },
    TransferCommitted(Result<(String, Option<String>), String>),
    ExportCompleted(Result<String, String>),
    ExternalLinkResolved {
        query: String,
        notice: String,
    },
    DownloadsUpdated(Vec<DownloadEntry>),
    DownloadStatus(String),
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
    TrayControl(crate::integrations::tray::TrayAction),
    ConfigSaved(Result<(), String>),
}

async fn cache_account_avatar_bytes<F>(http: &reqwest::Client, url: &str, emit: &Arc<F>)
where
    F: Fn(UiEvent) + Send + Sync + 'static,
{
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return;
    }
    let resp = http
        .get(trimmed)
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux x86_64; rv:134.0) Gecko/20100101 Firefox/134.0",
        )
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await;
    if let Ok(r) = resp
        && r.status().is_success()
        && let Ok(bytes) = r.bytes().await
        && !bytes.is_empty()
    {
        auth::save_cached_account_avatar(&bytes);
        emit(UiEvent::AccountAvatarCached);
    }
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
            start_at_secs,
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
    let initial_page_id = initial_config.account_page_id.clone();
    let initial_prefer_hls = initial_config.prefer_hls;

    rt.spawn(async move {
        // Single shared rustls-tls HTTP client with balanced keep-alive pool across
        // InnerTube, /player, HLS manifest, and thumbnail CDN hosts (fast playback, low TLS RAM).
        let shared_http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .tcp_nodelay(true)
            .pool_max_idle_per_host(3)
            .pool_idle_timeout(std::time::Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let client = Arc::new(InnertubeClient::with_http(shared_http.clone()));
        client.set_page_id(initial_page_id.clone());
        let resolver = Arc::new(StreamResolver::new(
            shared_http.clone(),
            Some(Arc::clone(&client)),
            initial_yt_dlp.clone(),
            initial_browser.clone(),
            initial_cookies_file.clone(),
            initial_prefer_hls,
        ));
        let emit_dl = Arc::clone(&emit);
        let downloader = Arc::new(DownloadManager::spawn(
            &worker_handle,
            initial_yt_dlp.clone(),
            initial_browser.clone(),
            initial_cookies_file.clone(),
            move |ev| match ev {
                DownloadEvent::Status(msg) => emit_dl(UiEvent::DownloadStatus(msg)),
                DownloadEvent::Updated(list) => emit_dl(UiEvent::DownloadsUpdated(list)),
            },
        ));
        emit(UiEvent::DownloadsUpdated(downloader.list_entries()));

        let mut last_auth_settings = (
            initial_yt_dlp.clone(),
            initial_browser.clone(),
            initial_cookies_file.clone(),
        );

        // Synchronous local cookie bootstrap (< 0.1 ms) so `client` is ALREADY authenticated
        // before the UI's first `LoadHome` arrives, eliminating duplicate startup Home fetches
        // and avoiding eager 5 MB VLLM JSON parsing before the user opens Library.
        if let Some(cookies) = auth::load_local_cookies_sync(&initial_cookies_file) {
            client.set_auth(cookies);
            emit(UiEvent::AuthUpdated {
                authenticated: true,
                message: None,
                cookies_file: None,
            });
            let cached_profile = auth::load_cached_account_profile();
            let has_cached_avatar = auth::account_avatar_cache_path().is_some_and(|p| p.is_file());
            if let Some(ref prof) = cached_profile {
                emit(UiEvent::AccountProfileLoaded(Some(prof.clone())));
            }
            if has_cached_avatar {
                emit(UiEvent::AccountAvatarCached);
            }

            let client_init = Arc::clone(&client);
            let http_init = shared_http.clone();
            let emit_init = Arc::clone(&emit);
            let need_profile = cached_profile.is_none();
            let cached_avatar_url = cached_profile.and_then(|p| p.avatar_url);
            worker_handle.spawn(async move {
                // Lightweight sidebar playlist list only (LibraryLiked + History load lazily on tab click).
                if let Ok(pls) = client_init.browse_library_playlists().await {
                    emit_init(UiEvent::SidebarPlaylistsLoaded(pls));
                }
                let avatar_url = if need_profile {
                    if let Ok(prof) = client_init.fetch_account_profile().await {
                        auth::save_cached_account_profile(&prof);
                        let url = prof.avatar_url.clone();
                        emit_init(UiEvent::AccountProfileLoaded(Some(prof)));
                        url
                    } else {
                        None
                    }
                } else {
                    cached_avatar_url
                };
                if !has_cached_avatar
                    && let Some(url) = avatar_url
                {
                    cache_account_avatar_bytes(&http_init, &url, &emit_init).await;
                }
                crate::core::mem::trim_heap_now();
            });
        } else if !initial_browser.trim().is_empty() {
            let client_init = Arc::clone(&client);
            let http_init = shared_http.clone();
            let emit_init = Arc::clone(&emit);
            let (yt, br, cf) = last_auth_settings.clone();
            worker_handle.spawn(async move {
                match auth::load_auth_cookies(&yt, &br, &cf).await {
                    Ok(cookies) => {
                        let authenticated = cookies.is_authenticated();
                        client_init.set_auth(cookies);
                        emit_init(UiEvent::AuthUpdated {
                            authenticated,
                            message: None,
                            cookies_file: None,
                        });
                        if authenticated {
                            if let Ok(prof) = client_init.fetch_account_profile().await {
                                auth::save_cached_account_profile(&prof);
                                let url = prof.avatar_url.clone();
                                emit_init(UiEvent::AccountProfileLoaded(Some(prof)));
                                if let Some(u) = url {
                                    cache_account_avatar_bytes(&http_init, &u, &emit_init).await;
                                }
                            }
                            if let Ok(pls) = client_init.browse_library_playlists().await {
                                emit_init(UiEvent::SidebarPlaylistsLoaded(pls));
                            }
                        }
                    }
                    Err(err) => {
                        emit_init(UiEvent::AuthUpdated {
                            authenticated: false,
                            message: Some(err),
                            cookies_file: None,
                        });
                    }
                }
                crate::core::mem::trim_heap_now();
            });
        }

        // Restore saved Spotify session from local disk cache with 0 startup HTTP calls.
        if let Some(sp_session) = spotify_account::load_spotify_session() {
            let connected = sp_session.is_connected();
            let name = sp_session.effective_display_name();
            emit(UiEvent::SpotifyAuthUpdated {
                signed_in: connected,
                user_name: name,
                message: None,
            });
            if !sp_session.cached_library.is_empty() {
                emit(UiEvent::SpotifyLibraryLoaded(Ok(sp_session.cached_library)));
            }
        }

        let thumb_loader = Arc::new(ThumbnailLoader::new(shared_http.clone()));
        let lyrics_fetcher = Arc::new(LyricsFetcher::new(
            shared_http.clone(),
            Some(Arc::clone(&client)),
        ));
        let mut active_play_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_lyrics_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_radio_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_prefetch_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut hover_prefetch_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_login_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut active_transfer_task: Option<tokio::task::JoinHandle<()>> = None;
        let mut last_play_at: Option<std::time::Instant> = None;

        let (audio_ev_tx, mut audio_ev_rx) = mpsc::unbounded_channel::<AudioEvent>();
        let audio = Arc::new(AudioEngine::spawn(
            worker_handle.clone(),
            shared_http.clone(),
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
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = client
                            .browse_home(mood_params.as_deref())
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::HomeLoaded(res));
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::LoadExplore => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = client.browse_explore().await.map_err(|e| e.to_string());
                        emit(UiEvent::ExploreLoaded(res));
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::LoadLibrary => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        if !client.is_authenticated() {
                            emit(UiEvent::LibraryLoaded(Err(
                                "Connect YouTube cookies in Settings to view your Library."
                                    .to_string(),
                            )));
                            return;
                        }
                        let res = client.browse_library().await.map_err(|e| e.to_string());
                        emit(UiEvent::LibraryLoaded(res));
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::Search { query, filter } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let result = client
                            .search(&query, filter)
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::SearchLoaded { query, result });
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::OpenCollection { browse_id } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = client
                            .browse_collection(&browse_id)
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::CollectionLoaded(res));
                        crate::core::mem::trim_heap();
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
                AppCommand::SaveSession(session) => {
                    worker_handle.spawn(async move {
                        let _ = tokio::task::spawn_blocking(move || {
                            SavedSession::save_or_clear(session.as_ref());
                        })
                        .await;
                    });
                }
                AppCommand::PlayTrack { track } => {
                    let start_at_secs = 0.0f32;
                    let rapid_switch = last_play_at
                        .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(90));
                    last_play_at = Some(std::time::Instant::now());

                    if let Ok(mut guard) = active_play.write() {
                        *guard = Some((track.video_id.clone(), track.duration_secs));
                    }
                    // Abort in-flight tasks from previous clicks so rapid track-switching
                    // never piles up concurrent JSON/HTTP allocations on the heap.
                    if let Some(prev) = active_play_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_lyrics_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_prefetch_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = hover_prefetch_task.take() {
                        prev.abort();
                    }
                    // Immediately silence & abort the previous track while resolving the new one.
                    audio.send(AudioCommand::Stop);

                    let lyrics = Arc::clone(&lyrics_fetcher);
                    let emit_lyrics = Arc::clone(&emit);
                    let track_for_lyrics = track.clone();
                    active_lyrics_task = Some(worker_handle.spawn(async move {
                        // Brief debounce skips lyrics network/JSON churn when user spams Next.
                        tokio::time::sleep(std::time::Duration::from_millis(220)).await;
                        let state = lyrics.fetch(&track_for_lyrics).await;
                        emit_lyrics(UiEvent::LyricsLoaded {
                            video_id: track_for_lyrics.video_id,
                            state,
                        });
                        crate::core::mem::trim_heap();
                    }));

                    // Play immediately from local offline file when available (0 network I/O).
                    if let Some(local_path) = downloader.local_file_for(&track.video_id) {
                        audio.send(AudioCommand::PlayFile {
                            video_id: track.video_id,
                            path: local_path,
                            duration_secs: track.duration_secs,
                            start_at_secs,
                        });
                        continue;
                    }

                    let resolver = Arc::clone(&resolver);
                    let audio = Arc::clone(&audio);
                    let emit = Arc::clone(&emit);
                    let active_check = Arc::clone(&active_play);
                    active_play_task = Some(worker_handle.spawn(async move {
                        // Normal clicks resolve with 0 ms delay; only key-repeat spam (< 90 ms)
                        // coalesces briefly so aborted repeats skip /player JSON allocations.
                        if rapid_switch {
                            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                        }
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
                                        start_at_secs,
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
                        crate::core::mem::trim_heap();
                        tokio::time::sleep(std::time::Duration::from_millis(450)).await;
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::PlayTrackAt {
                    track,
                    start_at_secs,
                } => {
                    last_play_at = Some(std::time::Instant::now());

                    if let Ok(mut guard) = active_play.write() {
                        *guard = Some((track.video_id.clone(), track.duration_secs));
                    }
                    if let Some(prev) = active_play_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_lyrics_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_prefetch_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = hover_prefetch_task.take() {
                        prev.abort();
                    }
                    audio.send(AudioCommand::Stop);

                    let lyrics = Arc::clone(&lyrics_fetcher);
                    let emit_lyrics = Arc::clone(&emit);
                    let track_for_lyrics = track.clone();
                    active_lyrics_task = Some(worker_handle.spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(220)).await;
                        let state = lyrics.fetch(&track_for_lyrics).await;
                        emit_lyrics(UiEvent::LyricsLoaded {
                            video_id: track_for_lyrics.video_id,
                            state,
                        });
                        crate::core::mem::trim_heap();
                    }));

                    if let Some(local_path) = downloader.local_file_for(&track.video_id) {
                        audio.send(AudioCommand::PlayFile {
                            video_id: track.video_id,
                            path: local_path,
                            duration_secs: track.duration_secs,
                            start_at_secs,
                        });
                        continue;
                    }

                    let resolver = Arc::clone(&resolver);
                    let audio = Arc::clone(&audio);
                    let emit = Arc::clone(&emit);
                    let active_check = Arc::clone(&active_play);
                    active_play_task = Some(worker_handle.spawn(async move {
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
                                        start_at_secs,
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
                        crate::core::mem::trim_heap();
                        tokio::time::sleep(std::time::Duration::from_millis(450)).await;
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::LoadAutoplayRadio { seed_video_id } => {
                    if let Some(prev) = active_radio_task.take() {
                        prev.abort();
                    }
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    active_radio_task = Some(worker_handle.spawn(async move {
                        if let Ok(tracks) = client.radio(&seed_video_id).await
                            && !tracks.is_empty()
                        {
                            emit(UiEvent::AutoplayLoaded {
                                seed_video_id,
                                tracks,
                            });
                        }
                        crate::core::mem::trim_heap();
                    }));
                }
                AppCommand::SetTrackLiked { video_id, liked } => {
                    let client = Arc::clone(&client);
                    worker_handle.spawn(async move {
                        if client.is_authenticated()
                            && let Err(err) = client.set_track_liked(&video_id, liked).await
                        {
                            eprintln!("[lyra-auth] failed to sync like state: {err}");
                        }
                    });
                }
                AppCommand::DownloadTrack { track } => {
                    if !downloader.enqueue(track) {
                        emit(UiEvent::DownloadStatus(
                            "Track is already saved offline or queued.".to_string(),
                        ));
                    }
                }
                AppCommand::RemoveDownload { video_id } => {
                    match downloader.remove(&video_id) {
                        Ok(updated) => {
                            emit(UiEvent::DownloadsUpdated(updated));
                            emit(UiEvent::DownloadStatus(String::new()));
                        }
                        Err(err) => emit(UiEvent::DownloadStatus(err)),
                    }
                }
                AppCommand::RefreshAuth => {
                    let client = Arc::clone(&client);
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    let (yt, br, cf) = last_auth_settings.clone();
                    worker_handle.spawn(async move {
                        match auth::load_auth_cookies(&yt, &br, &cf).await {
                            Ok(cookies) => {
                                let authenticated = cookies.is_authenticated();
                                client.set_auth(cookies);
                                emit(UiEvent::AuthUpdated {
                                    authenticated,
                                    message: Some(if authenticated {
                                        "Connected to your YouTube Music account.".to_string()
                                    } else {
                                        "Signed out (browsing without an account).".to_string()
                                    }),
                                    cookies_file: None,
                                });
                                if authenticated {
                                    if let Ok(prof) = client.fetch_account_profile().await {
                                        auth::save_cached_account_profile(&prof);
                                        let url = prof.avatar_url.clone();
                                        emit(UiEvent::AccountProfileLoaded(Some(prof)));
                                        if let Some(u) = url {
                                            cache_account_avatar_bytes(&http, &u, &emit).await;
                                        }
                                    }
                                    let home = client
                                        .browse_home(None)
                                        .await
                                        .map_err(|e| e.to_string());
                                    emit(UiEvent::HomeLoaded(home));
                                    if let Ok(pls) = client.browse_library_playlists().await {
                                        emit(UiEvent::SidebarPlaylistsLoaded(pls));
                                    }
                                } else {
                                    emit(UiEvent::AccountProfileLoaded(None));
                                }
                            }
                            Err(err) => {
                                client.set_auth(auth::AuthCookies::default());
                                emit(UiEvent::AccountProfileLoaded(None));
                                emit(UiEvent::AuthUpdated {
                                    authenticated: false,
                                    message: Some(err),
                                    cookies_file: None,
                                });
                            }
                        }
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::StartGoogleLogin => {
                    if let Some(prev) = active_login_task.take() {
                        prev.abort();
                    }
                    let client = Arc::clone(&client);
                    let http = shared_http.clone();
                    let resolver = Arc::clone(&resolver);
                    let downloader = Arc::clone(&downloader);
                    let emit = Arc::clone(&emit);
                    let yt_path = last_auth_settings.0.clone();
                    active_login_task = Some(worker_handle.spawn(async move {
                        match auth::login_with_google_webview().await {
                            Ok((cookie_path, cookies)) => {
                                let path_str = cookie_path.to_string_lossy().to_string();
                                client.set_auth(cookies);
                                resolver.update_settings(
                                    yt_path.clone(),
                                    String::new(),
                                    path_str.clone(),
                                );
                                downloader.update_settings(
                                    yt_path,
                                    String::new(),
                                    path_str.clone(),
                                );
                                emit(UiEvent::AuthUpdated {
                                    authenticated: true,
                                    message: Some("Signed in with Google.".to_string()),
                                    cookies_file: Some(path_str),
                                });
                                if let Ok(prof) = client.fetch_account_profile().await {
                                    auth::save_cached_account_profile(&prof);
                                    let url = prof.avatar_url.clone();
                                    emit(UiEvent::AccountProfileLoaded(Some(prof)));
                                    if let Some(u) = url {
                                        cache_account_avatar_bytes(&http, &u, &emit).await;
                                    }
                                }
                                let home = client
                                    .browse_home(None)
                                    .await
                                    .map_err(|e| e.to_string());
                                emit(UiEvent::HomeLoaded(home));
                                if let Ok(pls) = client.browse_library_playlists().await {
                                    emit(UiEvent::SidebarPlaylistsLoaded(pls));
                                }
                            }
                            Err(err) => {
                                emit(UiEvent::AuthUpdated {
                                    authenticated: client.is_authenticated(),
                                    message: Some(err),
                                    cookies_file: None,
                                });
                            }
                        }
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::SaveCookieInput {
                    raw_cookie_or_path,
                    browser,
                } => {
                    let client = Arc::clone(&client);
                    let http = shared_http.clone();
                    let resolver = Arc::clone(&resolver);
                    let downloader = Arc::clone(&downloader);
                    let emit = Arc::clone(&emit);
                    let yt_path = last_auth_settings.0.clone();
                    worker_handle.spawn(async move {
                        let raw = raw_cookie_or_path.trim();
                        let br = browser.trim();
                        let looks_like_inline_cookie = !raw.is_empty()
                            && !std::path::Path::new(raw).is_file()
                            && (raw.contains('=') || raw.contains('\t'));

                        let result = if looks_like_inline_cookie {
                            auth::save_pasted_cookie_input(raw).map(|(p, c)| {
                                (Some(p.to_string_lossy().to_string()), c)
                            })
                        } else {
                            auth::load_auth_cookies(&yt_path, br, raw)
                                .await
                                .map(|c| (Some(raw.to_string()), c))
                        };

                        match result {
                            Ok((saved_file, cookies)) => {
                                let authenticated = cookies.is_authenticated();
                                client.set_auth(cookies);
                                let cf_val = saved_file.clone().unwrap_or_default();
                                resolver.update_settings(
                                    yt_path.clone(),
                                    br.to_string(),
                                    cf_val.clone(),
                                );
                                downloader.update_settings(yt_path, br.to_string(), cf_val);
                                emit(UiEvent::AuthUpdated {
                                    authenticated,
                                    message: Some(if authenticated {
                                        "Connected to your YouTube Music account.".to_string()
                                    } else {
                                        "Cookies cleared (browsing signed out).".to_string()
                                    }),
                                    cookies_file: saved_file,
                                });
                                if authenticated {
                                    if let Ok(prof) = client.fetch_account_profile().await {
                                        auth::save_cached_account_profile(&prof);
                                        let url = prof.avatar_url.clone();
                                        emit(UiEvent::AccountProfileLoaded(Some(prof)));
                                        if let Some(u) = url {
                                            cache_account_avatar_bytes(&http, &u, &emit).await;
                                        }
                                    }
                                    let home = client
                                        .browse_home(None)
                                        .await
                                        .map_err(|e| e.to_string());
                                    emit(UiEvent::HomeLoaded(home));
                                    if let Ok(pls) = client.browse_library_playlists().await {
                                        emit(UiEvent::SidebarPlaylistsLoaded(pls));
                                    }
                                } else {
                                    emit(UiEvent::AccountProfileLoaded(None));
                                }
                            }
                            Err(err) => {
                                emit(UiEvent::AuthUpdated {
                                    authenticated: client.is_authenticated(),
                                    message: Some(err),
                                    cookies_file: None,
                                });
                            }
                        }
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::SignOutAccount => {
                    if let Some(prev) = active_login_task.take() {
                        prev.abort();
                    }
                    auth::clear_saved_auth_files();
                    client.set_auth(auth::AuthCookies::default());
                    client.set_page_id(String::new());
                    last_auth_settings.1.clear();
                    last_auth_settings.2.clear();
                    resolver.update_settings(
                        last_auth_settings.0.clone(),
                        String::new(),
                        String::new(),
                    );
                    downloader.update_settings(
                        last_auth_settings.0.clone(),
                        String::new(),
                        String::new(),
                    );
                    emit(UiEvent::AccountProfileLoaded(None));
                    emit(UiEvent::AuthUpdated {
                        authenticated: false,
                        message: Some("Signed out of Google / YouTube Music.".to_string()),
                        cookies_file: Some(String::new()),
                    });
                    let client_home = Arc::clone(&client);
                    let emit_home = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let home = client_home
                            .browse_home(None)
                            .await
                            .map_err(|e| e.to_string());
                        emit_home(UiEvent::HomeLoaded(home));
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::SelectAccountChannel { page_id } => {
                    client.set_page_id(page_id);
                    let client = Arc::clone(&client);
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        if let Ok(prof) = client.fetch_account_profile().await {
                            auth::save_cached_account_profile(&prof);
                            let url = prof.avatar_url.clone();
                            emit(UiEvent::AccountProfileLoaded(Some(prof)));
                            if let Some(u) = url {
                                cache_account_avatar_bytes(&http, &u, &emit).await;
                            }
                        }
                        let home = client
                            .browse_home(None)
                            .await
                            .map_err(|e| e.to_string());
                        emit(UiEvent::HomeLoaded(home));
                        if let Ok(pls) = client.browse_library_playlists().await {
                            emit(UiEvent::SidebarPlaylistsLoaded(pls));
                        }
                        crate::core::mem::trim_heap_now();
                    });
                }
                AppCommand::ConnectSpotifySpDc { sp_dc } => {
                    if let Some(prev) = active_login_task.take() {
                        prev.abort();
                    }
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    active_login_task = Some(worker_handle.spawn(async move {
                        match spotify_account::connect_spotify_with_sp_dc(&http, &sp_dc).await {
                            Ok(session) => {
                                let name = session.effective_display_name();
                                emit(UiEvent::SpotifyAuthUpdated {
                                    signed_in: true,
                                    user_name: name,
                                    message: Some("Signed in to Spotify via sp_dc cookie.".to_string()),
                                });
                                let lib =
                                    spotify_account::fetch_spotify_library(&http, &session).await;
                                emit(UiEvent::SpotifyLibraryLoaded(lib));
                            }
                            Err(err) => {
                                emit(UiEvent::SpotifyAuthUpdated {
                                    signed_in: false,
                                    user_name: String::new(),
                                    message: Some(err),
                                });
                            }
                        }
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::StartSpotifyLogin => {
                    if let Some(prev) = active_login_task.take() {
                        prev.abort();
                    }
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    active_login_task = Some(worker_handle.spawn(async move {
                        match spotify_account::login_with_spotify_webview(&http).await {
                            Ok(session) => {
                                let name = session.effective_display_name();
                                emit(UiEvent::SpotifyAuthUpdated {
                                    signed_in: true,
                                    user_name: name,
                                    message: Some("Signed in to Spotify.".to_string()),
                                });
                                let lib =
                                    spotify_account::fetch_spotify_library(&http, &session).await;
                                emit(UiEvent::SpotifyLibraryLoaded(lib));
                            }
                            Err(err) => {
                                emit(UiEvent::SpotifyAuthUpdated {
                                    signed_in: false,
                                    user_name: String::new(),
                                    message: Some(err),
                                });
                            }
                        }
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::SignOutSpotify => {
                    spotify_account::clear_spotify_session();
                    emit(UiEvent::SpotifyAuthUpdated {
                        signed_in: false,
                        user_name: String::new(),
                        message: Some("Signed out of Spotify.".to_string()),
                    });
                }
                AppCommand::RefreshSpotifyLibrary => {
                    if let Some(prev) = active_login_task.take() {
                        prev.abort();
                    }
                    let http = shared_http.clone();
                    let emit = Arc::clone(&emit);
                    active_login_task = Some(worker_handle.spawn(async move {
                        match spotify_account::refresh_spotify_library(&http).await {
                            Ok((session, list)) => {
                                let count = list.len();
                                emit(UiEvent::SpotifyAuthUpdated {
                                    signed_in: true,
                                    user_name: session.effective_display_name(),
                                    message: Some(format!(
                                        "Synced {count} Spotify playlists and Liked Songs."
                                    )),
                                });
                                emit(UiEvent::SpotifyLibraryLoaded(Ok(list)));
                            }
                            Err(err) => {
                                let existing_name = spotify_account::load_spotify_session()
                                    .map(|s| s.effective_display_name())
                                    .unwrap_or_default();
                                emit(UiEvent::SpotifyAuthUpdated {
                                    signed_in: !existing_name.is_empty(),
                                    user_name: existing_name,
                                    message: Some(err),
                                });
                            }
                        }
                        crate::core::mem::trim_heap_now();
                    }));
                }
                AppCommand::SearchTransferCustomCandidate {
                    row_index,
                    source,
                    query,
                } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let candidates = custom_search_for_source(&client, &source, &query).await;
                        emit(UiEvent::TransferCustomCandidatesLoaded {
                            row_index,
                            candidates,
                        });
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::StartPlaylistTransfer { input } => {
                    if let Some(prev) = active_transfer_task.take() {
                        prev.abort();
                    }
                    let http = shared_http.clone();
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    active_transfer_task = Some(worker_handle.spawn(async move {
                        let emit_prog = Arc::clone(&emit);
                        let res = run_playlist_lookup_and_match(
                            &http,
                            &client,
                            &input,
                            move |done, total, title, current_song| {
                                emit_prog(UiEvent::TransferProgress {
                                    done,
                                    total,
                                    title,
                                    current_song,
                                });
                            },
                        )
                        .await;
                        emit(UiEvent::TransferReady(res));
                        crate::core::mem::trim_heap();
                    }));
                }
                AppCommand::CancelPlaylistTransfer => {
                    if let Some(prev) = active_transfer_task.take() {
                        prev.abort();
                    }
                    emit(UiEvent::TransferReady(Err(
                        "Playlist matching canceled.".to_string(),
                    )));
                    crate::core::mem::trim_heap();
                }
                AppCommand::CommitPlaylistTransfer {
                    title,
                    destination,
                    video_ids,
                } => {
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        if video_ids.is_empty() {
                            emit(UiEvent::TransferCommitted(Err(
                                "No matched songs selected to import.".to_string(),
                            )));
                            return;
                        }
                        if destination == "liked" {
                            if !client.is_authenticated() {
                                emit(UiEvent::TransferCommitted(Err(
                                    "Sign in with Google first to add songs to Liked Music."
                                        .to_string(),
                                )));
                                return;
                            }
                            let mut liked_ok = 0usize;
                            for vid in &video_ids {
                                if client.set_track_liked(vid, true).await.is_ok() {
                                    liked_ok += 1;
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                            }
                            emit(UiEvent::TransferCommitted(Ok((
                                format!(
                                    "Added {liked_ok} songs to your YouTube Music Liked Music."
                                ),
                                None,
                            ))));
                            let lib = client.browse_library().await.map_err(|e| e.to_string());
                            emit(UiEvent::LibraryLoaded(lib));
                        } else {
                            let desc = "Imported via Lyra";
                            match client
                                .create_playlist(&title, desc, "PRIVATE", &video_ids)
                                .await
                            {
                                Ok(pl_id) => {
                                    emit(UiEvent::TransferCommitted(Ok((
                                        format!(
                                            "Created private YouTube Music playlist \"{}\" with {} songs.",
                                            title.trim(),
                                            video_ids.len()
                                        ),
                                        Some(pl_id),
                                    ))));
                                    let lib =
                                        client.browse_library().await.map_err(|e| e.to_string());
                                    emit(UiEvent::LibraryLoaded(lib));
                                }
                                Err(err) => emit(UiEvent::TransferCommitted(Err(err.to_string()))),
                            }
                        }
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::ExportTracksCsv { name, tracks } => {
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = tokio::task::spawn_blocking(move || {
                            export_tracks_to_csv_and_m3u(&name, &tracks)
                        })
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r)
                        .map(|path| format!("Exported CSV and M3U to {}", path.display()));
                        emit(UiEvent::ExportCompleted(res));
                    });
                }
                AppCommand::ResolveExternalMusicLink { url } => {
                    let http = shared_http.clone();
                    let client = Arc::clone(&client);
                    let emit = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        match crate::transfer::sources::load_source_playlist(&http, &url).await {
                            Ok(source) => {
                                if let Some(first) = source.tracks.first() {
                                    let query = if first.artists.is_empty() {
                                        first.title.clone()
                                    } else {
                                        format!("{} {}", first.title, first.primary_artist())
                                    };
                                    emit(UiEvent::ExternalLinkResolved {
                                        query: query.clone(),
                                        notice: format!(
                                            "Resolved {} link: {}",
                                            source.source_name, query
                                        ),
                                    });
                                    let result = client
                                        .search(&query, SearchFilter::All)
                                        .await
                                        .map_err(|e| e.to_string());
                                    emit(UiEvent::SearchLoaded { query, result });
                                }
                            }
                            Err(err) => emit(UiEvent::PlaybackError(err)),
                        }
                        crate::core::mem::trim_heap();
                    });
                }
                AppCommand::PrefetchTrack { video_id } => {
                    if let Some(prev) = active_prefetch_task.take() {
                        prev.abort();
                    }
                    let resolver = Arc::clone(&resolver);
                    active_prefetch_task = Some(worker_handle.spawn(async move {
                        resolver.prefetch_fast(&video_id).await;
                    }));
                }
                AppCommand::HoverPrefetchTrack { video_id } => {
                    if let Some(prev) = hover_prefetch_task.take() {
                        prev.abort();
                    }
                    let resolver = Arc::clone(&resolver);
                    hover_prefetch_task = Some(worker_handle.spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(45)).await;
                        resolver.prefetch_fast(&video_id).await;
                    }));
                }
                AppCommand::AudioPause => audio.send(AudioCommand::Pause),
                AppCommand::AudioResume => audio.send(AudioCommand::Resume),
                AppCommand::AudioStop => {
                    if let Ok(mut guard) = active_play.write() {
                        *guard = None;
                    }
                    if let Some(prev) = active_play_task.take() {
                        prev.abort();
                    }
                    if let Some(prev) = active_lyrics_task.take() {
                        prev.abort();
                    }
                    audio.send(AudioCommand::Stop);
                }
                AppCommand::AudioSeek(ratio) => audio.send(AudioCommand::SeekRatio(ratio)),
                AppCommand::AudioVolume { volume, muted } => {
                    audio.send(AudioCommand::SetVolume(volume));
                    audio.send(AudioCommand::SetMuted(muted));
                }
                AppCommand::UpdateConfig(cfg) => {
                    let next_auth_settings = (
                        cfg.yt_dlp_path.clone(),
                        cfg.cookies_from_browser.clone(),
                        cfg.cookies_file.clone(),
                    );
                    let auth_changed = next_auth_settings != last_auth_settings;
                    last_auth_settings = next_auth_settings.clone();

                    resolver.update_settings(
                        cfg.yt_dlp_path.clone(),
                        cfg.cookies_from_browser.clone(),
                        cfg.cookies_file.clone(),
                    );
                    resolver.set_prefer_hls(cfg.prefer_hls);
                    downloader.update_settings(
                        cfg.yt_dlp_path.clone(),
                        cfg.cookies_from_browser.clone(),
                        cfg.cookies_file.clone(),
                    );
                    let emit_save = Arc::clone(&emit);
                    worker_handle.spawn(async move {
                        let res = tokio::task::spawn_blocking(move || cfg.save())
                            .await
                            .map_err(|e| e.to_string())
                            .and_then(|io_res| io_res.map_err(|e| e.to_string()));
                        emit_save(UiEvent::ConfigSaved(res));
                    });

                    if auth_changed {
                        let client = Arc::clone(&client);
                        let http = shared_http.clone();
                        let emit = Arc::clone(&emit);
                        let (yt, br, cf) = next_auth_settings;
                        worker_handle.spawn(async move {
                            match auth::load_auth_cookies(&yt, &br, &cf).await {
                                Ok(cookies) => {
                                    let authenticated = cookies.is_authenticated();
                                    client.set_auth(cookies);
                                    emit(UiEvent::AuthUpdated {
                                        authenticated,
                                        message: Some(if authenticated {
                                            "Connected to your YouTube Music account.".to_string()
                                        } else {
                                            "Cookies cleared (browsing signed out).".to_string()
                                        }),
                                        cookies_file: None,
                                    });
                                    if authenticated {
                                        let profile = client.fetch_account_profile().await.ok();
                                        if let Some(p) = &profile {
                                            auth::save_cached_account_profile(p);
                                        }
                                        let avatar_url =
                                            profile.as_ref().and_then(|p| p.avatar_url.clone());
                                        emit(UiEvent::AccountProfileLoaded(profile));
                                        if let Some(url) = avatar_url {
                                            cache_account_avatar_bytes(&http, &url, &emit).await;
                                        }
                                        let home = client
                                            .browse_home(None)
                                            .await
                                            .map_err(|e| e.to_string());
                                        emit(UiEvent::HomeLoaded(home));
                                        if let Ok(pls) = client.browse_library_playlists().await {
                                            emit(UiEvent::SidebarPlaylistsLoaded(pls));
                                        }
                                    } else {
                                        emit(UiEvent::AccountProfileLoaded(None));
                                    }
                                }
                                Err(err) => {
                                    client.set_auth(auth::AuthCookies::default());
                                    emit(UiEvent::AccountProfileLoaded(None));
                                    emit(UiEvent::AuthUpdated {
                                        authenticated: false,
                                        message: Some(err),
                                        cookies_file: None,
                                    });
                                }
                            }
                            crate::core::mem::trim_heap_now();
                        });
                    }
                }
            }
        }
    });

    tx
}
