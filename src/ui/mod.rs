mod callbacks;
mod cat_assets;
pub mod state;
pub mod thumbnails;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::time::{Duration, Instant};

use lru::LruCache;
use slint::{Color, ComponentHandle, Image, ModelRc, SharedString, VecModel};
use tokio::runtime::Handle;
use tokio::sync::mpsc::UnboundedSender;

use crate::core::config::AppConfig;
use crate::core::{AppCommand, UiEvent, spawn_core};
use crate::innertube::{SearchFilter, ShelfCard, Track};
use crate::integrations::media_controls::{MediaAction, MediaControlsBridge};
use crate::lyrics::{LYRIC_TIMING_LEAD_MS, LyricLine, LyricsState, active_line_index};
use crate::ui::callbacks::wire_callbacks;
use crate::ui::state::{
    LISTEN_PAGE_SIZE, SIDEBAR_PLAYLIST_LIMIT, ShellState, filter_placeholder_by_mood,
    filter_placeholder_by_query, format_secs, paginate_flat, paginate_shelf_3x4,
};
use crate::ui::thumbnails::{COVER_THUMB_MAX_PX, THUMB_CACHE_CAP, ThumbSize};

slint::include_modules!();

const THUMB_RETRY_COOLDOWN: Duration = Duration::from_secs(30);

/// UI-thread cache of decoded `slint::Image` handles strictly capped at 32 entries.
pub(super) struct UiImageCache {
    images: LruCache<(String, ThumbSize), (Image, [u8; 3])>,
    requested: HashSet<(String, ThumbSize)>,
    failed_until: HashMap<(String, ThumbSize), Instant>,
}

impl UiImageCache {
    fn new() -> Self {
        let cap = NonZeroUsize::new(THUMB_CACHE_CAP).expect("non-zero cap");
        Self {
            images: LruCache::new(cap),
            requested: HashSet::new(),
            failed_until: HashMap::new(),
        }
    }

    /// Reads an already-decoded thumbnail without mutating LRU recency so off-screen
    /// views/queues never evict visible thumbnails.
    fn lookup_cached_only(&self, url: Option<&str>, kind: ThumbSize) -> Option<Image> {
        let url = url?.trim();
        if url.is_empty() {
            return None;
        }
        let key = (url.to_string(), kind);
        self.images.peek(&key).map(|(img, _)| img.clone())
    }

    fn lookup_ambient_rgb(&self, url: Option<&str>, kind: ThumbSize) -> Option<[u8; 3]> {
        let url = url?.trim();
        if url.is_empty() {
            return None;
        }
        let key = (url.to_string(), kind);
        self.images.peek(&key).map(|(_, rgb)| *rgb)
    }

    fn lookup_or_request(
        &mut self,
        url: Option<&str>,
        kind: ThumbSize,
        cmd_tx: &UnboundedSender<AppCommand>,
    ) -> Option<Image> {
        let url = url?.trim();
        if url.is_empty() {
            return None;
        }
        let key = (url.to_string(), kind);
        if let Some((img, _)) = self.images.get(&key) {
            return Some(img.clone());
        }
        let now = Instant::now();
        if let Some(&until) = self.failed_until.get(&key) {
            if now < until {
                return None;
            }
            self.failed_until.remove(&key);
        }
        if self.requested.insert(key.clone()) {
            let _ = cmd_tx.send(AppCommand::FetchThumb {
                url: key.0,
                kind: key.1,
            });
        }
        None
    }

    fn insert(&mut self, url: String, kind: ThumbSize, image: Image, ambient_rgb: [u8; 3]) {
        let key = (url, kind);
        self.requested.remove(&key);
        self.failed_until.remove(&key);
        self.images.put(key, (image, ambient_rgb));
    }

    fn mark_failed(&mut self, url: String, kind: ThumbSize) {
        let key = (url, kind);
        self.requested.remove(&key);
        self.failed_until
            .insert(key, Instant::now() + THUMB_RETRY_COOLDOWN);
    }

    pub(super) fn clear_failures(&mut self) {
        self.failed_until.clear();
    }
}

/// Persistent Slint `VecModel` handles bound once to `AppWindow` so rows update in-place
/// via `set_row_data` without tearing down `TouchArea`s mid-click or blinking.
pub(super) struct UiModels {
    mood_labels: Rc<VecModel<SharedString>>,
    mixes_col_1: Rc<VecModel<TrackItem>>,
    mixes_col_2: Rc<VecModel<TrackItem>>,
    mixes_col_3: Rc<VecModel<TrackItem>>,
    listen_again_cards: Rc<VecModel<ShelfCardItem>>,
    explore_cards: Rc<VecModel<ShelfCardItem>>,
    sidebar_playlists: Rc<VecModel<PlaylistNavItem>>,
    search_results: Rc<VecModel<TrackItem>>,
    search_cards: Rc<VecModel<ShelfCardItem>>,
    queue_items: Rc<VecModel<TrackItem>>,
    lyric_lines: Rc<VecModel<LyricLineItem>>,
}

impl UiModels {
    fn attach(app: &AppWindow) -> Rc<Self> {
        let m = Rc::new(Self {
            mood_labels: Rc::new(VecModel::default()),
            mixes_col_1: Rc::new(VecModel::default()),
            mixes_col_2: Rc::new(VecModel::default()),
            mixes_col_3: Rc::new(VecModel::default()),
            listen_again_cards: Rc::new(VecModel::default()),
            explore_cards: Rc::new(VecModel::default()),
            sidebar_playlists: Rc::new(VecModel::default()),
            search_results: Rc::new(VecModel::default()),
            search_cards: Rc::new(VecModel::default()),
            queue_items: Rc::new(VecModel::default()),
            lyric_lines: Rc::new(VecModel::default()),
        });
        app.set_mood_labels(ModelRc::from(m.mood_labels.clone()));
        app.set_mixes_col_1(ModelRc::from(m.mixes_col_1.clone()));
        app.set_mixes_col_2(ModelRc::from(m.mixes_col_2.clone()));
        app.set_mixes_col_3(ModelRc::from(m.mixes_col_3.clone()));
        app.set_listen_again_cards(ModelRc::from(m.listen_again_cards.clone()));
        app.set_explore_cards(ModelRc::from(m.explore_cards.clone()));
        app.set_sidebar_playlists(ModelRc::from(m.sidebar_playlists.clone()));
        app.set_search_results(ModelRc::from(m.search_results.clone()));
        app.set_search_cards(ModelRc::from(m.search_cards.clone()));
        app.set_queue_items(ModelRc::from(m.queue_items.clone()));
        app.set_lyric_lines(ModelRc::from(m.lyric_lines.clone()));
        m
    }
}

fn clear_vec_model_if_nonempty<T: Clone + 'static>(model: &VecModel<T>) -> bool {
    use slint::Model;
    let count = model.row_count();
    if count == 0 {
        return false;
    }
    for i in (0..count).rev() {
        model.remove(i);
    }
    true
}

fn sync_vec_model<T: Clone + PartialEq + 'static>(model: &VecModel<T>, next: &[T]) {
    use slint::Model;
    let old_len = model.row_count();
    let new_len = next.len();
    let shared = old_len.min(new_len);
    for (i, item) in next.iter().take(shared).enumerate() {
        if model.row_data(i).as_ref() != Some(item) {
            model.set_row_data(i, item.clone());
        }
    }
    for item in next.iter().skip(old_len) {
        model.push(item.clone());
    }
    for _ in new_len..old_len {
        let last = model.row_count() - 1;
        model.remove(last);
    }
}

pub fn run(rt: &Handle, initial_config: AppConfig) -> Result<(), Box<dyn std::error::Error>> {
    let app = AppWindow::new()?;
    let state = Rc::new(RefCell::new(ShellState::new(initial_config.clone())));
    let img_cache = Rc::new(RefCell::new(UiImageCache::new()));
    let models = UiModels::attach(&app);

    app.set_dark_mode(initial_config.dark_mode);
    app.set_glass_mode(initial_config.glass_mode);
    app.set_sidebar_collapsed(initial_config.sidebar_collapsed);
    app.set_yt_dlp_path(SharedString::from(&initial_config.yt_dlp_path));
    app.set_cookies_from_browser(SharedString::from(&initial_config.cookies_from_browser));
    app.set_cookies_file(SharedString::from(&initial_config.cookies_file));
    app.set_volume_ratio(initial_config.volume);

    let initial_scale = app.window().scale_factor().max(1.0);
    cat_assets::load_cat_assets(&app, initial_scale);

    let weak_for_events = app.as_weak();
    let (ui_tx, ui_rx) = tokio::sync::mpsc::unbounded_channel::<UiEvent>();

    let ui_tx_media = ui_tx.clone();
    let weak_for_media = app.as_weak();
    let media_controls = Rc::new(RefCell::new(MediaControlsBridge::try_new(move |action| {
        let _ = ui_tx_media.send(UiEvent::MediaControl(action));
        let weak = weak_for_media.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let _ = weak.upgrade();
        });
    })));

    let cmd_tx = spawn_core(rt, &initial_config, move |event| {
        let _ = ui_tx.send(event);
        let weak = weak_for_events.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let _ = weak.upgrade();
        });
    });

    let ui_rx = Rc::new(RefCell::new(ui_rx));
    let drain_timer = slint::Timer::default();
    {
        let weak = app.as_weak();
        let state = Rc::clone(&state);
        let img_cache = Rc::clone(&img_cache);
        let models = Rc::clone(&models);
        let media = Rc::clone(&media_controls);
        let ui_rx = Rc::clone(&ui_rx);
        let tx = cmd_tx.clone();
        drain_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(40),
            move || {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                let mut sync_kind = UiSyncKind::None;
                let mut rx = ui_rx.borrow_mut();
                while let Ok(ev) = rx.try_recv() {
                    let kind = apply_ui_event(
                        &mut state.borrow_mut(),
                        &mut img_cache.borrow_mut(),
                        &app,
                        &tx,
                        ev,
                    );
                    sync_kind = sync_kind.merge(kind);
                }
                match sync_kind {
                    UiSyncKind::Full => sync_ui(
                        &mut state.borrow_mut(),
                        &mut img_cache.borrow_mut(),
                        &models,
                        &mut media.borrow_mut(),
                        &app,
                        &tx,
                    ),
                    UiSyncKind::TickOnly => sync_playback_tick(
                        &mut state.borrow_mut(),
                        &models,
                        &mut media.borrow_mut(),
                        &app,
                    ),
                    UiSyncKind::None => {
                        let show_buf = state.borrow().show_buffering_indicator();
                        if app.get_is_buffering() != show_buf {
                            app.set_is_buffering(show_buf);
                        }
                    }
                }
            },
        );
    }

    wire_callbacks(
        &app,
        Rc::clone(&state),
        Rc::clone(&img_cache),
        Rc::clone(&models),
        Rc::clone(&media_controls),
        cmd_tx.clone(),
    );
    sync_ui(
        &mut state.borrow_mut(),
        &mut img_cache.borrow_mut(),
        &models,
        &mut media_controls.borrow_mut(),
        &app,
        &cmd_tx,
    );

    let _ = cmd_tx.send(AppCommand::LoadHome { mood_params: None });

    app.run()?;
    drop(drain_timer);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiSyncKind {
    None,
    TickOnly,
    Full,
}

impl UiSyncKind {
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Full, _) | (_, Self::Full) => Self::Full,
            (Self::TickOnly, _) | (_, Self::TickOnly) => Self::TickOnly,
            (Self::None, Self::None) => Self::None,
        }
    }
}

fn apply_ui_event(
    s: &mut ShellState,
    img_cache: &mut UiImageCache,
    app: &AppWindow,
    cmd_tx: &UnboundedSender<AppCommand>,
    event: UiEvent,
) -> UiSyncKind {
    match event {
        UiEvent::HomeLoaded(res) => {
            match res {
                Ok(feed) => {
                    if !feed.moods.is_empty() && s.active_mood.is_empty() {
                        s.live_moods = feed.moods;
                    }
                    s.live_home_tracks = feed.tracks;
                    s.live_home_cards = feed.cards;
                    s.mixes_page = 1;
                    s.listen_page = 1;
                    s.error_message.clear();
                    s.content_state = if s.live_home_tracks.is_empty() && s.live_home_cards.is_empty() {
                        "empty".to_string()
                    } else {
                        "ready".to_string()
                    };
                }
                Err(err) => {
                    if !s.preview_enabled {
                        s.error_message = err;
                        s.content_state = "error".to_string();
                    }
                }
            }
            UiSyncKind::Full
        }
        UiEvent::ExploreLoaded(res) => {
            match res {
                Ok(feed) => {
                    s.live_explore_cards = feed.cards;
                    s.error_message.clear();
                    s.content_state = if s.live_explore_cards.is_empty() {
                        "empty".to_string()
                    } else {
                        "ready".to_string()
                    };
                }
                Err(err) => {
                    if !s.preview_enabled {
                        s.error_message = err;
                        s.content_state = "error".to_string();
                    }
                }
            }
            UiSyncKind::Full
        }
        UiEvent::SearchLoaded { query, result } => {
            if query != s.submitted_query {
                return UiSyncKind::None;
            }
            match result {
                Ok(page) => {
                    s.live_search_tracks = page.tracks;
                    s.live_search_cards = page.cards;
                    s.error_message.clear();
                    s.content_state = "ready".to_string();
                }
                Err(err) => {
                    s.error_message = err;
                    s.content_state = "error".to_string();
                }
            }
            UiSyncKind::Full
        }
        UiEvent::CollectionLoaded(res) => {
            match res {
                Ok(tracks) => {
                    s.status_notice.clear();
                    if let Some(first) = s.play_track_list(tracks, 0) {
                        app.set_right_drawer(SharedString::from("queue"));
                        let _ = cmd_tx.send(AppCommand::PlayTrack { track: first });
                        if let Some(next_id) = s.next_queue_video_id() {
                            let _ = cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                        }
                        if let Some(seed) = s.take_autoplay_seed_if_needed() {
                            let _ = cmd_tx.send(AppCommand::LoadAutoplayRadio {
                                seed_video_id: seed,
                            });
                        }
                    } else {
                        s.status_notice =
                            "No playable tracks found in this collection.".to_string();
                    }
                }
                Err(err) => {
                    s.status_notice = err;
                }
            }
            UiSyncKind::Full
        }
        UiEvent::ThumbLoaded { url, kind, thumb } => {
            img_cache.insert(url, kind, thumb.to_slint_image(), thumb.ambient_rgb);
            UiSyncKind::Full
        }
        UiEvent::ThumbFailed { url, kind } => {
            img_cache.mark_failed(url, kind);
            UiSyncKind::None
        }
        UiEvent::PlaybackPosition {
            video_id,
            elapsed_ms,
            elapsed_secs,
            duration_secs,
            ratio,
        } => {
            if s.now_track
                .as_ref()
                .is_some_and(|t| t.video_id == video_id)
            {
                s.set_buffering(false);
                if s.seek_hold_until.is_some_and(|t| std::time::Instant::now() < t) {
                    return UiSyncKind::None;
                }
                s.elapsed_ms = elapsed_ms;
                s.elapsed_secs = elapsed_secs;
                if duration_secs.is_some() {
                    s.live_duration_secs = duration_secs;
                }
                s.progress_ratio = if ratio > 0.0 || elapsed_secs == 0 {
                    ratio.clamp(0.0, 1.0)
                } else {
                    let effective_dur = s
                        .live_duration_secs
                        .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
                    effective_dur
                        .filter(|&d| d > 0)
                        .map(|d| (elapsed_secs as f32 / d as f32).clamp(0.0, 1.0))
                        .unwrap_or(0.0)
                };
                return UiSyncKind::TickOnly;
            }
            UiSyncKind::None
        }
        UiEvent::PlaybackEnded { video_id } => {
            if s.now_track
                .as_ref()
                .is_some_and(|t| t.video_id == video_id)
                && let Some(next_track) = s.advance_after_end()
                && !s.preview_enabled
            {
                let _ = cmd_tx.send(AppCommand::PlayTrack { track: next_track });
                if let Some(upcoming_id) = s.next_queue_video_id() {
                    let _ = cmd_tx.send(AppCommand::PrefetchTrack {
                        video_id: upcoming_id,
                    });
                }
                if let Some(seed) = s.take_autoplay_seed_if_needed() {
                    let _ = cmd_tx.send(AppCommand::LoadAutoplayRadio {
                        seed_video_id: seed,
                    });
                }
            }
            UiSyncKind::Full
        }
        UiEvent::PlaybackError(err) => {
            s.is_playing = false;
            s.set_buffering(false);
            s.stream_active = false;
            s.status_notice = err;
            UiSyncKind::Full
        }
        UiEvent::LyricsLoaded { video_id, state } => {
            if !s.preview_enabled
                && s.now_track
                    .as_ref()
                    .is_some_and(|t| t.video_id == video_id)
            {
                s.lyrics_state = state;
                s.last_active_lyric_idx = None;
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        UiEvent::AutoplayLoaded {
            seed_video_id,
            tracks,
        } => {
            if s.autoplay_inflight_seed.as_deref() == Some(seed_video_id.as_str()) {
                s.autoplay_inflight_seed = None;
            }
            if s.preview_enabled || s.queue.items().is_empty() {
                return UiSyncKind::None;
            }
            let added = s.queue.append_radio_tracks(tracks, 20);
            if added > 0 {
                if let Some(next_id) = s.next_queue_video_id() {
                    let _ = cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        UiEvent::PreferHlsEnabled => {
            if !s.config.prefer_hls {
                s.config.prefer_hls = true;
                let _ = cmd_tx.send(AppCommand::UpdateConfig(s.config.clone()));
            }
            UiSyncKind::None
        }
        UiEvent::MediaControl(action) => apply_media_action(s, cmd_tx, action),
        UiEvent::ConfigSaved(res) => {
            match res {
                Ok(()) => app.set_settings_saved_note(SharedString::from("Saved to config.toml")),
                Err(err) => {
                    app.set_settings_saved_note(SharedString::from(format!("Save failed: {err}")))
                }
            }
            UiSyncKind::None
        }
    }
}

fn apply_media_action(
    s: &mut ShellState,
    cmd_tx: &UnboundedSender<AppCommand>,
    action: MediaAction,
) -> UiSyncKind {
    match action {
        MediaAction::Play => {
            if let Some(track) = s.now_track.clone()
                && !s.is_playing
            {
                s.is_playing = true;
                if !s.preview_enabled {
                    if s.stream_active {
                        let _ = cmd_tx.send(AppCommand::AudioResume);
                    } else {
                        s.stream_active = true;
                        s.set_buffering(true);
                        s.status_notice.clear();
                        let _ = cmd_tx.send(AppCommand::PlayTrack { track });
                    }
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        MediaAction::Pause => {
            if s.now_track.is_some() && s.is_playing {
                s.is_playing = false;
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::AudioPause);
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        MediaAction::Toggle => {
            let next = if s.is_playing {
                MediaAction::Pause
            } else {
                MediaAction::Play
            };
            apply_media_action(s, cmd_tx, next)
        }
        MediaAction::Next => {
            if let Some(track) = s.step_queue(1) {
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::PlayTrack { track });
                    if let Some(next_id) = s.next_queue_video_id() {
                        let _ = cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                    }
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: seed,
                        });
                    }
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        MediaAction::Previous => {
            if let Some(track) = s.step_queue(-1) {
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::PlayTrack { track });
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        MediaAction::Stop => {
            if s.now_track.is_some() {
                s.is_playing = false;
                s.set_buffering(false);
                s.stream_active = false;
                s.progress_ratio = 0.0;
                s.elapsed_ms = 0;
                s.elapsed_secs = 0;
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::AudioStop);
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        MediaAction::SeekToMs(ms) => {
            let dur = s
                .live_duration_secs
                .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
            if let Some(dur) = dur.filter(|&d| d > 0) {
                let dur_ms = u64::from(dur) * 1000;
                let clamped_ms = ms.min(dur_ms);
                let r = (clamped_ms as f32 / dur_ms as f32).clamp(0.0, 1.0);
                s.progress_ratio = r;
                s.elapsed_ms = clamped_ms;
                s.elapsed_secs = (clamped_ms / 1000) as u32;
                s.seek_hold_until =
                    Some(Instant::now() + Duration::from_millis(900));
                if !s.preview_enabled {
                    let _ = cmd_tx.send(AppCommand::AudioSeek(r));
                }
                return UiSyncKind::Full;
            }
            UiSyncKind::None
        }
        MediaAction::SeekBySecs(delta) => {
            let target_secs = (i64::from(s.elapsed_secs) + i64::from(delta)).max(0) as u64;
            apply_media_action(s, cmd_tx, MediaAction::SeekToMs(target_secs * 1000))
        }
    }
}

fn sync_media_controls(
    s: &ShellState,
    media: &mut Option<MediaControlsBridge>,
    force_progress: bool,
) {
    if let Some(bridge) = media.as_mut() {
        let total_secs = s
            .live_duration_secs
            .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
        bridge.sync(
            s.now_track.as_ref(),
            s.is_playing,
            s.elapsed_ms,
            total_secs,
            force_progress,
        );
    }
}

fn build_synced_lyric_items(lines: &[LyricLine], active_idx: Option<usize>) -> Vec<LyricLineItem> {
    lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let ts_secs = line.timestamp_ms.map(|ms| (ms / 1000) as u32).unwrap_or(0);
            let (is_past, distance) = match active_idx {
                Some(act) => (i < act, i.abs_diff(act).min(4) as i32),
                None => (false, (i + 1).min(4) as i32),
            };
            LyricLineItem {
                id: i as i32,
                time_label: SharedString::from(format_secs(ts_secs)),
                text: SharedString::from(&line.text),
                active: active_idx == Some(i),
                is_past,
                distance,
                is_instrumental: line.is_instrumental,
                seekable: line.timestamp_ms.is_some(),
            }
        })
        .collect()
}

/// Lightweight 120 ms playback tick update: touches ONLY scalar progress/time properties
/// and updates synced lyric highlight in-place only when the active line actually changes.
fn sync_playback_tick(
    s: &mut ShellState,
    models: &UiModels,
    media: &mut Option<MediaControlsBridge>,
    app: &AppWindow,
) {
    app.set_is_buffering(s.show_buffering_indicator());
    app.set_progress_ratio(s.progress_ratio);
    sync_media_controls(s, media, false);
    if let Some(track) = &s.now_track {
        let total_secs = s.live_duration_secs.or(track.duration_secs).unwrap_or(0);
        let elapsed_secs = if s.preview_enabled {
            ((s.progress_ratio.clamp(0.0, 1.0)) * total_secs as f32).round() as u32
        } else {
            s.elapsed_secs
        };
        app.set_elapsed_label(SharedString::from(format_secs(elapsed_secs)));
        app.set_duration_label(SharedString::from(if total_secs > 0 {
            format_secs(total_secs)
        } else {
            track.duration_label()
        }));

        if let LyricsState::Synced { lines, .. } = &s.lyrics_state {
            let elapsed_ms = if s.preview_enabled {
                u64::from(elapsed_secs) * 1000
            } else {
                s.elapsed_ms
            };
            let active_idx =
                active_line_index(lines, elapsed_ms.saturating_add(LYRIC_TIMING_LEAD_MS));
            if active_idx != s.last_active_lyric_idx {
                s.last_active_lyric_idx = active_idx;
                app.set_active_lyric_index(active_idx.map(|i| i as i32).unwrap_or(-1));
                let lyric_items = build_synced_lyric_items(lines, active_idx);
                sync_vec_model(&models.lyric_lines, &lyric_items);
            }
        }
    }
}

fn to_track_item(
    t: &Track,
    liked: bool,
    is_placeholder: bool,
    fetch_missing: bool,
    list_size: ThumbSize,
    img_cache: &mut UiImageCache,
    cmd_tx: &UnboundedSender<AppCommand>,
) -> TrackItem {
    let cover = if is_placeholder {
        None
    } else if fetch_missing {
        img_cache.lookup_or_request(t.thumbnail_url.as_deref(), list_size, cmd_tx)
    } else {
        img_cache.lookup_cached_only(t.thumbnail_url.as_deref(), list_size)
    };
    let has_cover = cover.is_some();
    TrackItem {
        id: SharedString::from(&t.video_id),
        title: SharedString::from(&t.title),
        subtitle: SharedString::from(t.subtitle()),
        duration: SharedString::from(t.duration_label()),
        liked,
        is_placeholder,
        cover: cover.unwrap_or_default(),
        has_cover,
    }
}

fn to_card_item(
    c: &ShelfCard,
    is_placeholder: bool,
    fetch_missing: bool,
    card_size: ThumbSize,
    img_cache: &mut UiImageCache,
    cmd_tx: &UnboundedSender<AppCommand>,
) -> ShelfCardItem {
    let cover = if is_placeholder {
        None
    } else if fetch_missing {
        img_cache.lookup_or_request(c.thumbnail_url.as_deref(), card_size, cmd_tx)
    } else {
        img_cache.lookup_cached_only(c.thumbnail_url.as_deref(), card_size)
    };
    let has_cover = cover.is_some();
    ShelfCardItem {
        id: SharedString::from(&c.id),
        title: SharedString::from(&c.title),
        subtitle: SharedString::from(&c.subtitle),
        is_placeholder,
        cover: cover.unwrap_or_default(),
        has_cover,
    }
}

pub(super) fn sync_ui(
    s: &mut ShellState,
    img_cache: &mut UiImageCache,
    models: &UiModels,
    media: &mut Option<MediaControlsBridge>,
    app: &AppWindow,
    cmd_tx: &UnboundedSender<AppCommand>,
) {
    let active_view = s.history.current().to_string();
    let queue_drawer_open = app.get_right_drawer() == "queue";

    app.set_active_view(SharedString::from(&active_view));
    app.set_can_go_back(s.history.can_go_back());
    app.set_can_go_forward(s.history.can_go_forward());
    app.set_preview_placeholders(s.preview_enabled);
    app.set_active_mood(SharedString::from(&s.active_mood));
    app.set_submitted_query(SharedString::from(&s.submitted_query));
    app.set_search_filter(SharedString::from(&s.search_filter));
    app.set_error_message(SharedString::from(&s.error_message));
    app.set_status_notice(SharedString::from(&s.status_notice));

    let (tracks_src, cards_src, explore_src, search_tracks_src, search_cards_src, is_placeholder) =
        if s.preview_enabled {
            let home_t: Vec<Track> =
                filter_placeholder_by_mood(&s.placeholder.tracks, &s.active_mood)
                    .into_iter()
                    .cloned()
                    .collect();
            let home_c: Vec<ShelfCard> = s
                .placeholder
                .cards
                .iter()
                .map(|(c, _)| c.clone())
                .collect();
            let search_t: Vec<Track> =
                filter_placeholder_by_query(&s.placeholder.tracks, &s.submitted_query)
                    .into_iter()
                    .cloned()
                    .collect();
            (home_t, home_c.clone(), home_c, search_t, Vec::new(), true)
        } else {
            (
                s.live_home_tracks.clone(),
                s.live_home_cards.clone(),
                s.live_explore_cards.clone(),
                s.live_search_tracks.clone(),
                s.live_search_cards.clone(),
                false,
            )
        };

    let mood_labels: Vec<SharedString> = if !s.preview_enabled && !s.live_moods.is_empty() {
        s.live_moods
            .iter()
            .map(|m| SharedString::from(&m.label))
            .collect()
    } else {
        ["Feel good", "Relax", "Focus", "Energize", "Workout", "Sleep", "Commute", "Sad"]
            .into_iter()
            .map(SharedString::from)
            .collect()
    };
    sync_vec_model(&models.mood_labels, &mood_labels);

    let content_state = if s.preview_enabled {
        "ready"
    } else {
        s.content_state.as_str()
    };
    app.set_content_state(SharedString::from(content_state));

    // Match exact physical widget pixels so Slint software renderer blits 1:1 without aliasing.
    let scale = app.window().scale_factor().max(1.0);
    let list_size = ThumbSize::list_for_scale(scale);
    let card_size = ThumbSize::card_for_scale(scale);

    // Sync ONLY the currently visible view and clear off-screen models so evicted
    // `slint::Image` RGBA buffers are immediately released from RAM.
    let mut freed_offscreen = false;
    if active_view == "home" {
        let (raw_cols, page, total_pages) = paginate_shelf_3x4(&tracks_src, s.mixes_page);
        s.mixes_page = page;
        app.set_mixes_page(page as i32);
        app.set_mixes_total_pages(total_pages as i32);
        let col_1: Vec<TrackItem> = raw_cols[0]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    is_placeholder,
                    true,
                    list_size,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let col_2: Vec<TrackItem> = raw_cols[1]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    is_placeholder,
                    true,
                    list_size,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let col_3: Vec<TrackItem> = raw_cols[2]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    is_placeholder,
                    true,
                    list_size,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        sync_vec_model(&models.mixes_col_1, &col_1);
        sync_vec_model(&models.mixes_col_2, &col_2);
        sync_vec_model(&models.mixes_col_3, &col_3);

        let (raw_cards, l_page, l_total) =
            paginate_flat(&cards_src, LISTEN_PAGE_SIZE, s.listen_page);
        s.listen_page = l_page;
        app.set_listen_page(l_page as i32);
        app.set_listen_total_pages(l_total as i32);
        let page_cards: Vec<ShelfCardItem> = raw_cards
            .iter()
            .map(|c| to_card_item(c, is_placeholder, true, card_size, img_cache, cmd_tx))
            .collect();
        sync_vec_model(&models.listen_again_cards, &page_cards);
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.mixes_col_1);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.mixes_col_2);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.mixes_col_3);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.listen_again_cards);
    }

    if active_view == "explore" {
        let exp_models: Vec<ShelfCardItem> = explore_src
            .iter()
            .take(LISTEN_PAGE_SIZE)
            .map(|c| to_card_item(c, is_placeholder, true, card_size, img_cache, cmd_tx))
            .collect();
        sync_vec_model(&models.explore_cards, &exp_models);
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.explore_cards);
    }

    let pl_models: Vec<PlaylistNavItem> = if s.preview_enabled {
        s.placeholder
            .playlists
            .iter()
            .take(SIDEBAR_PLAYLIST_LIMIT)
            .map(|p| PlaylistNavItem {
                id: SharedString::from(&p.id),
                title: SharedString::from(&p.title),
                subtitle: SharedString::from(&p.subtitle),
            })
            .collect()
    } else {
        Vec::new()
    };
    sync_vec_model(&models.sidebar_playlists, &pl_models);

    if active_view == "search" {
        let sr_tracks: Vec<TrackItem> = search_tracks_src
            .iter()
            .take(12)
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    is_placeholder,
                    true,
                    list_size,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let sr_cards: Vec<ShelfCardItem> = search_cards_src
            .iter()
            .take(LISTEN_PAGE_SIZE)
            .map(|c| to_card_item(c, is_placeholder, true, card_size, img_cache, cmd_tx))
            .collect();
        sync_vec_model(&models.search_results, &sr_tracks);
        sync_vec_model(&models.search_cards, &sr_cards);
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.search_results);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.search_cards);
    }

    app.set_has_queue(!s.queue.items().is_empty());
    if queue_drawer_open {
        let queue_models: Vec<TrackItem> = s
            .queue
            .items()
            .iter()
            .take(30)
            .enumerate()
            .map(|(idx, t)| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    is_placeholder,
                    idx < 8,
                    list_size,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        sync_vec_model(&models.queue_items, &queue_models);
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.queue_items);
    }

    if let Some(track) = &s.now_track {
        let total_secs = s.live_duration_secs.or(track.duration_secs).unwrap_or(0);
        let elapsed_secs = if s.preview_enabled {
            ((s.progress_ratio.clamp(0.0, 1.0)) * total_secs as f32).round() as u32
        } else {
            s.elapsed_secs
        };
        let now_cover = if is_placeholder {
            None
        } else {
            img_cache.lookup_or_request(track.thumbnail_url.as_deref(), list_size, cmd_tx)
        };
        let large_cover_size = ThumbSize::Cover(COVER_THUMB_MAX_PX);
        let now_cover_large = if is_placeholder || active_view != "lyrics" {
            None
        } else {
            img_cache.lookup_or_request(track.thumbnail_url.as_deref(), large_cover_size, cmd_tx)
        };
        let ambient_rgb = img_cache
            .lookup_ambient_rgb(track.thumbnail_url.as_deref(), large_cover_size)
            .or_else(|| img_cache.lookup_ambient_rgb(track.thumbnail_url.as_deref(), list_size));
        let ambient_color = match ambient_rgb {
            Some([r, g, b]) => {
                let alpha = if s.config.dark_mode { 96 } else { 52 };
                Color::from_argb_u8(alpha, r, g, b)
            }
            None => Color::from_argb_u8(0, 0, 0, 0),
        };
        app.set_lyrics_ambient_color(ambient_color);
        app.set_now_id(SharedString::from(&track.video_id));
        app.set_now_title(SharedString::from(&track.title));
        app.set_now_subtitle(SharedString::from(track.subtitle()));
        app.set_now_has_cover(now_cover.is_some());
        app.set_now_cover(now_cover.unwrap_or_default());
        app.set_now_has_cover_large(now_cover_large.is_some());
        app.set_now_cover_large(now_cover_large.unwrap_or_default());
        app.set_now_liked(s.liked_ids.contains(&track.video_id));
        app.set_elapsed_label(SharedString::from(format_secs(elapsed_secs)));
        app.set_duration_label(SharedString::from(if total_secs > 0 {
            format_secs(total_secs)
        } else {
            track.duration_label()
        }));

        let elapsed_ms = if s.preview_enabled {
            u64::from(elapsed_secs) * 1000
        } else {
            s.elapsed_ms
        };
        let (lyrics_status, lyrics_source, active_lyric_idx, lyric_models) = match &s.lyrics_state {
            LyricsState::Idle => ("idle", "", -1, Vec::new()),
            LyricsState::Loading => ("loading", "", -1, Vec::new()),
            LyricsState::NotFound => ("not-found", "", -1, Vec::new()),
            LyricsState::Synced { lines, source } => {
                let active_idx =
                    active_line_index(lines, elapsed_ms.saturating_add(LYRIC_TIMING_LEAD_MS));
                s.last_active_lyric_idx = active_idx;
                let items = build_synced_lyric_items(lines, active_idx);
                (
                    "synced",
                    *source,
                    active_idx.map(|i| i as i32).unwrap_or(-1),
                    items,
                )
            }
            LyricsState::Plain { lines, source } => {
                let items = lines
                    .iter()
                    .enumerate()
                    .map(|(i, text)| LyricLineItem {
                        id: i as i32,
                        time_label: SharedString::from(""),
                        text: SharedString::from(text),
                        active: false,
                        is_past: false,
                        distance: 0,
                        is_instrumental: false,
                        seekable: false,
                    })
                    .collect();
                ("plain", *source, -1, items)
            }
        };
        app.set_lyrics_status(SharedString::from(lyrics_status));
        app.set_lyrics_source(SharedString::from(lyrics_source));
        app.set_active_lyric_index(active_lyric_idx);
        sync_vec_model(&models.lyric_lines, &lyric_models);
    } else {
        app.set_now_id(SharedString::from(""));
        app.set_now_title(SharedString::from("Nothing playing"));
        app.set_now_subtitle(SharedString::from("Select a track from Home or Search"));
        app.set_now_has_cover(false);
        app.set_now_cover(Image::default());
        app.set_now_has_cover_large(false);
        app.set_now_cover_large(Image::default());
        app.set_now_liked(false);
        app.set_elapsed_label(SharedString::from("0:00"));
        app.set_duration_label(SharedString::from("0:00"));
        app.set_lyrics_status(SharedString::from("idle"));
        app.set_lyrics_source(SharedString::from(""));
        app.set_lyrics_ambient_color(Color::from_argb_u8(0, 0, 0, 0));
        app.set_active_lyric_index(-1);
        sync_vec_model(&models.lyric_lines, &[]);
    }

    if freed_offscreen {
        crate::core::mem::trim_heap();
    }

    app.set_is_playing(s.is_playing);
    app.set_is_buffering(s.show_buffering_indicator());
    app.set_shuffle_on(s.queue.is_shuffle());
    app.set_repeat_mode(SharedString::from(s.queue.repeat_mode().as_str()));
    app.set_progress_ratio(s.progress_ratio);
    app.set_volume_ratio(s.config.volume);
    app.set_muted(s.muted);
    sync_media_controls(s, media, true);
}

pub(super) fn dispatch_refresh(s: &mut ShellState, cmd_tx: &UnboundedSender<AppCommand>) {
    if s.preview_enabled {
        return;
    }
    s.error_message.clear();
    match s.history.current() {
        "home" => {
            s.content_state = "loading".to_string();
            let mood_params = s
                .live_moods
                .iter()
                .find(|m| m.label == s.active_mood)
                .map(|m| m.params.clone());
            let _ = cmd_tx.send(AppCommand::LoadHome { mood_params });
        }
        "explore" => {
            s.content_state = "loading".to_string();
            let _ = cmd_tx.send(AppCommand::LoadExplore);
        }
        "search" if !s.submitted_query.is_empty() => {
            s.content_state = "loading".to_string();
            let _ = cmd_tx.send(AppCommand::Search {
                query: s.submitted_query.clone(),
                filter: SearchFilter::from_label(&s.search_filter),
            });
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_cached_only_does_not_promote_hidden_search_thumbs_over_home() {
        let mut cache = UiImageCache::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let kind = ThumbSize::List(48);

        // Load 18 Home thumbs
        for i in 0..18 {
            let url = format!("https://img.example/home-{i}.jpg");
            assert!(cache.lookup_or_request(Some(&url), kind, &tx).is_none());
            cache.insert(url, kind, Image::default(), [100, 80, 90]);
        }
        // Navigate to Search and load 18 Search thumbs (evicts oldest 4 Home thumbs since 36 > 32)
        for i in 0..18 {
            let url = format!("https://img.example/search-{i}.jpg");
            assert!(cache.lookup_or_request(Some(&url), kind, &tx).is_none());
            cache.insert(url, kind, Image::default(), [100, 80, 90]);
        }
        while rx.try_recv().is_ok() {}

        // Return to Home: re-fetch missing Home thumbs while peering at Search cache
        for i in 0..18 {
            let url = format!("https://img.example/home-{i}.jpg");
            if cache.lookup_or_request(Some(&url), kind, &tx).is_none() {
                cache.insert(url, kind, Image::default(), [100, 80, 90]);
            }
            // Peek hidden Search thumbs (must NOT promote them to MRU)
            let hidden = format!("https://img.example/search-{i}.jpg");
            let _ = cache.lookup_cached_only(Some(&hidden), kind);
        }

        // Every single one of the 18 Home thumbs must now be present with zero re-requests
        while rx.try_recv().is_ok() {}
        for i in 0..18 {
            let url = format!("https://img.example/home-{i}.jpg");
            assert!(
                cache.lookup_or_request(Some(&url), kind, &tx).is_some(),
                "home thumb {i} must stay cached without eviction loop"
            );
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn failed_thumb_clears_requested_and_respects_retry_cooldown() {
        let mut cache = UiImageCache::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let kind = ThumbSize::List(48);
        let url = "https://img.example/flaky.jpg";

        assert!(cache.lookup_or_request(Some(url), kind, &tx).is_none());
        assert!(rx.try_recv().is_ok());

        cache.mark_failed(url.to_string(), kind);
        // During cooldown, do not spam FetchThumb
        assert!(cache.lookup_or_request(Some(url), kind, &tx).is_none());
        assert!(rx.try_recv().is_err());

        // Manual refresh clears failure cooldown and retries cleanly
        cache.clear_failures();
        assert!(cache.lookup_or_request(Some(url), kind, &tx).is_none());
        assert!(rx.try_recv().is_ok());
    }
}
