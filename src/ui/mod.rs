mod callbacks;
mod cat_assets;
mod settings_callbacks;
pub mod state;
pub mod thumbnails;
mod transfer_callbacks;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lru::LruCache;
use slint::{Color, ComponentHandle, Image, ModelRc, SharedString, VecModel};
use tokio::runtime::Handle;
use tokio::sync::mpsc::UnboundedSender;

use crate::core::config::AppConfig;
use crate::core::session::SavedSession;
use crate::core::{AppCommand, UiEvent, spawn_core};
use crate::innertube::{SearchFilter, ShelfCard, Track};
use crate::integrations::discord_rpc::{DiscordRpcBridge, DiscordRpcConfig};
use crate::integrations::media_controls::{MediaAction, MediaControlsBridge};
use crate::integrations::tray::{TrayAction, TrayBridge};
use crate::lyrics::{
    LYRIC_TIMING_LEAD_MS, LyricLine, LyricsState, active_line_index, active_line_progress,
};
use crate::ui::callbacks::wire_callbacks;
use crate::ui::state::{
    DOWNLOADS_PAGE_SIZE, INSPECT_LIST_PAGE_SIZE, LISTEN_PAGE_SIZE, QUEUE_PAGE_SIZE,
    SIDEBAR_PLAYLIST_LIMIT, SPOTIFY_PL_PAGE_SIZE, ShellState, TRANSFER_PAGE_SIZE,
    filter_placeholder_by_mood, filter_placeholder_by_query, format_secs, paginate_flat,
    paginate_shelf_3x4,
};
use crate::ui::thumbnails::{COVER_THUMB_MAX_PX, THUMB_CACHE_CAP, ThumbSize};

slint::include_modules!();

const THUMB_RETRY_COOLDOWN: Duration = Duration::from_secs(6);

struct CachedUiImage {
    image: Image,
    ambient_rgb: [u8; 3],
    backdrop: Option<Image>,
}

/// UI-thread cache of decoded `slint::Image` handles strictly capped at 32 entries.
pub(super) struct UiImageCache {
    images: LruCache<(String, ThumbSize), CachedUiImage>,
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
        self.images.peek(&key).map(|entry| entry.image.clone())
    }

    fn lookup_ambient_rgb(&self, url: Option<&str>, kind: ThumbSize) -> Option<[u8; 3]> {
        let url = url?.trim();
        if url.is_empty() {
            return None;
        }
        let key = (url.to_string(), kind);
        self.images.peek(&key).map(|entry| entry.ambient_rgb)
    }

    fn lookup_backdrop(&self, url: Option<&str>, kind: ThumbSize) -> Option<Image> {
        let url = url?.trim();
        if url.is_empty() {
            return None;
        }
        let key = (url.to_string(), kind);
        self.images
            .peek(&key)
            .and_then(|entry| entry.backdrop.clone())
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
        if let Some(entry) = self.images.get(&key) {
            return Some(entry.image.clone());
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

    fn insert(
        &mut self,
        url: String,
        kind: ThumbSize,
        image: Image,
        ambient_rgb: [u8; 3],
        backdrop: Option<Image>,
    ) {
        let key = (url, kind);
        self.requested.remove(&key);
        self.failed_until.remove(&key);
        self.images.put(
            key,
            CachedUiImage {
                image,
                ambient_rgb,
                backdrop,
            },
        );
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

    /// Drops every cached decoded `slint::Image` (invoked when hiding to the system tray).
    pub(super) fn clear_all(&mut self) {
        self.images.clear();
        self.requested.clear();
        self.failed_until.clear();
    }

    /// Evicts large 256x256 Spicy Lyrics cover buffers (`~262 KB` each) when leaving Lyrics
    /// so past song covers never accumulate inside the 32-entry LRU.
    fn evict_large_covers(&mut self) -> bool {
        let large_keys: Vec<(String, ThumbSize)> = self
            .images
            .iter()
            .filter(|((_, kind), _)| *kind == ThumbSize::Cover(COVER_THUMB_MAX_PX))
            .map(|(k, _)| k.clone())
            .collect();
        let evicted = !large_keys.is_empty();
        for key in large_keys {
            self.images.pop(&key);
        }
        evicted
    }

    /// Evicts Spotify/Apple transfer source covers when leaving Transfer Studio so they
    /// never occupy LRU slots or resident RAM during regular playback.
    fn evict_transfer_covers(&mut self) -> bool {
        let transfer_keys: Vec<(String, ThumbSize)> = self
            .images
            .iter()
            .filter(|((url, _), _)| {
                url.contains("scdn.co")
                    || url.contains("spotifycdn.com")
                    || url.contains("mzstatic.com")
            })
            .map(|(k, _)| k.clone())
            .collect();
        let evicted = !transfer_keys.is_empty();
        for key in transfer_keys {
            self.images.pop(&key);
        }
        evicted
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
    library_col_1: Rc<VecModel<TrackItem>>,
    library_col_2: Rc<VecModel<TrackItem>>,
    library_col_3: Rc<VecModel<TrackItem>>,
    library_playlists: Rc<VecModel<ShelfCardItem>>,
    history_col_1: Rc<VecModel<TrackItem>>,
    history_col_2: Rc<VecModel<TrackItem>>,
    history_col_3: Rc<VecModel<TrackItem>>,
    download_items: Rc<VecModel<TrackItem>>,
    sidebar_playlists: Rc<VecModel<PlaylistNavItem>>,
    search_results: Rc<VecModel<TrackItem>>,
    search_cards: Rc<VecModel<ShelfCardItem>>,
    queue_items: Rc<VecModel<TrackItem>>,
    lyric_lines: Rc<VecModel<LyricLineItem>>,
    account_channels: Rc<VecModel<AccountChannelItem>>,
    transfer_rows: Rc<VecModel<TransferRowItem>>,
    inspect_master_rows: Rc<VecModel<TransferRowItem>>,
    inspect_candidates: Rc<VecModel<TransferCandidateItem>>,
    spotify_playlists: Rc<VecModel<SpotifyPlaylistItem>>,
    pub(super) settings_tab_vis: Rc<VecModel<bool>>,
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
            library_col_1: Rc::new(VecModel::default()),
            library_col_2: Rc::new(VecModel::default()),
            library_col_3: Rc::new(VecModel::default()),
            library_playlists: Rc::new(VecModel::default()),
            history_col_1: Rc::new(VecModel::default()),
            history_col_2: Rc::new(VecModel::default()),
            history_col_3: Rc::new(VecModel::default()),
            download_items: Rc::new(VecModel::default()),
            sidebar_playlists: Rc::new(VecModel::default()),
            search_results: Rc::new(VecModel::default()),
            search_cards: Rc::new(VecModel::default()),
            queue_items: Rc::new(VecModel::default()),
            lyric_lines: Rc::new(VecModel::default()),
            account_channels: Rc::new(VecModel::default()),
            transfer_rows: Rc::new(VecModel::default()),
            inspect_master_rows: Rc::new(VecModel::default()),
            inspect_candidates: Rc::new(VecModel::default()),
            spotify_playlists: Rc::new(VecModel::default()),
            settings_tab_vis: Rc::new(VecModel::from(vec![true; 11])),
        });
        app.set_mood_labels(ModelRc::from(m.mood_labels.clone()));
        app.set_mixes_col_1(ModelRc::from(m.mixes_col_1.clone()));
        app.set_mixes_col_2(ModelRc::from(m.mixes_col_2.clone()));
        app.set_mixes_col_3(ModelRc::from(m.mixes_col_3.clone()));
        app.set_listen_again_cards(ModelRc::from(m.listen_again_cards.clone()));
        app.set_explore_cards(ModelRc::from(m.explore_cards.clone()));
        app.set_library_col_1(ModelRc::from(m.library_col_1.clone()));
        app.set_library_col_2(ModelRc::from(m.library_col_2.clone()));
        app.set_library_col_3(ModelRc::from(m.library_col_3.clone()));
        app.set_library_playlists(ModelRc::from(m.library_playlists.clone()));
        app.set_history_col_1(ModelRc::from(m.history_col_1.clone()));
        app.set_history_col_2(ModelRc::from(m.history_col_2.clone()));
        app.set_history_col_3(ModelRc::from(m.history_col_3.clone()));
        app.set_download_items(ModelRc::from(m.download_items.clone()));
        app.set_sidebar_playlists(ModelRc::from(m.sidebar_playlists.clone()));
        app.set_search_results(ModelRc::from(m.search_results.clone()));
        app.set_search_cards(ModelRc::from(m.search_cards.clone()));
        app.set_queue_items(ModelRc::from(m.queue_items.clone()));
        app.set_lyric_lines(ModelRc::from(m.lyric_lines.clone()));
        app.set_account_channels(ModelRc::from(m.account_channels.clone()));
        app.set_transfer_rows(ModelRc::from(m.transfer_rows.clone()));
        app.set_inspect_master_rows(ModelRc::from(m.inspect_master_rows.clone()));
        app.set_inspect_candidates(ModelRc::from(m.inspect_candidates.clone()));
        app.set_spotify_playlists(ModelRc::from(m.spotify_playlists.clone()));
        app.set_settings_tab_vis(ModelRc::from(m.settings_tab_vis.clone()));
        m
    }

    fn clear_all_for_tray(&self) {
        clear_vec_model_if_nonempty(&self.mixes_col_1);
        clear_vec_model_if_nonempty(&self.mixes_col_2);
        clear_vec_model_if_nonempty(&self.mixes_col_3);
        clear_vec_model_if_nonempty(&self.listen_again_cards);
        clear_vec_model_if_nonempty(&self.explore_cards);
        clear_vec_model_if_nonempty(&self.library_col_1);
        clear_vec_model_if_nonempty(&self.library_col_2);
        clear_vec_model_if_nonempty(&self.library_col_3);
        clear_vec_model_if_nonempty(&self.library_playlists);
        clear_vec_model_if_nonempty(&self.history_col_1);
        clear_vec_model_if_nonempty(&self.history_col_2);
        clear_vec_model_if_nonempty(&self.history_col_3);
        clear_vec_model_if_nonempty(&self.download_items);
        clear_vec_model_if_nonempty(&self.search_results);
        clear_vec_model_if_nonempty(&self.search_cards);
        clear_vec_model_if_nonempty(&self.queue_items);
        clear_vec_model_if_nonempty(&self.lyric_lines);
        clear_vec_model_if_nonempty(&self.account_channels);
        clear_vec_model_if_nonempty(&self.transfer_rows);
        clear_vec_model_if_nonempty(&self.inspect_master_rows);
        clear_vec_model_if_nonempty(&self.inspect_candidates);
        clear_vec_model_if_nonempty(&self.spotify_playlists);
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
    let mut initial_state = ShellState::new(initial_config.clone());
    if let Some(saved) = SavedSession::load() {
        initial_state.restore_saved_session(saved);
    }
    let state = Rc::new(RefCell::new(initial_state));
    let img_cache = Rc::new(RefCell::new(UiImageCache::new()));
    let models = UiModels::attach(&app);

    app.set_dark_mode(initial_config.dark_mode);
    app.set_glass_mode(initial_config.glass_mode);
    app.set_sidebar_collapsed(initial_config.sidebar_collapsed);
    app.set_yt_dlp_path(SharedString::from(&initial_config.yt_dlp_path));
    app.set_cookies_from_browser(SharedString::from(&initial_config.cookies_from_browser));
    app.set_cookies_file(SharedString::from(&initial_config.cookies_file));
    app.set_autoplay_enabled(initial_config.autoplay_enabled);
    app.set_prefer_hls(initial_config.prefer_hls);
    app.set_lyrics_autoscroll(initial_config.lyrics_autoscroll);
    app.set_lyrics_show_instrumental(initial_config.lyrics_show_instrumental);
    app.set_close_to_tray(initial_config.close_to_tray);
    app.set_discord_rpc_enabled(initial_config.discord_rpc_enabled);
    app.set_discord_show_paused(initial_config.discord_show_paused);
    app.set_discord_hide_details(initial_config.discord_hide_details);
    app.set_discord_show_logo(initial_config.discord_show_logo);
    app.set_discord_logo_url(SharedString::from(&initial_config.discord_logo_url));
    app.set_discord_show_button(initial_config.discord_show_button);
    app.set_discord_app_name_mode(SharedString::from(&initial_config.discord_app_name_mode));
    app.set_discord_custom_app_name(SharedString::from(&initial_config.discord_custom_app_name));
    app.set_discord_status_text(SharedString::from(&initial_config.discord_status_text));
    app.set_discord_client_id(SharedString::from(&initial_config.discord_client_id));
    app.set_volume_ratio(initial_config.volume);

    let initial_scale = app.window().scale_factor().max(1.0);
    cat_assets::load_cat_assets(&app, initial_scale);

    let (ui_tx, ui_rx) = tokio::sync::mpsc::unbounded_channel::<UiEvent>();
    let drain_scheduled = Arc::new(AtomicBool::new(false));

    #[cfg(not(target_os = "windows"))]
    let media_controls = {
        let ui_tx_media = ui_tx.clone();
        let weak_for_media = app.as_weak();
        let sched_media = Arc::clone(&drain_scheduled);
        Rc::new(RefCell::new(MediaControlsBridge::try_new(
            None,
            move |action| {
                let _ = ui_tx_media.send(UiEvent::MediaControl(action));
                if !sched_media.swap(true, Ordering::AcqRel) {
                    let weak = weak_for_media.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = weak.upgrade() {
                            app.invoke_drain_ui_events();
                        }
                    });
                }
            },
        )))
    };

    #[cfg(target_os = "windows")]
    let (media_controls, ui_tx_media_win, sched_media_win) = (
        Rc::new(RefCell::new(None::<MediaControlsBridge>)),
        ui_tx.clone(),
        Arc::clone(&drain_scheduled),
    );

    let discord_rpc = Rc::new(RefCell::new(DiscordRpcBridge::new(
        DiscordRpcConfig::from_app_config(&initial_config),
    )));

    let ui_tx_tray = ui_tx.clone();
    let weak_for_tray = app.as_weak();
    let sched_tray = Arc::clone(&drain_scheduled);
    let tray_bridge = Rc::new(TrayBridge::spawn(rt, move |action| {
        let _ = ui_tx_tray.send(UiEvent::TrayControl(action));
        if !sched_tray.swap(true, Ordering::AcqRel) {
            let weak = weak_for_tray.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = weak.upgrade() {
                    app.invoke_drain_ui_events();
                }
            });
        }
    }));

    let weak_for_events = app.as_weak();
    let sched_events = Arc::clone(&drain_scheduled);
    let cmd_tx = spawn_core(rt, &initial_config, move |event| {
        let _ = ui_tx.send(event);
        if !sched_events.swap(true, Ordering::AcqRel) {
            let weak = weak_for_events.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = weak.upgrade() {
                    app.invoke_drain_ui_events();
                }
            });
        }
    });

    // Intercept window close button: hide to system tray (evicting all decoded UI thumbnails
    // and trimming glibc heap) when enabled and a system tray host is available.
    {
        let weak = app.as_weak();
        let state = Rc::clone(&state);
        let img_cache = Rc::clone(&img_cache);
        let models = Rc::clone(&models);
        let tray = Rc::clone(&tray_bridge);
        let tx = cmd_tx.clone();
        app.window().on_close_requested(move || {
            let hide_to_tray = state.borrow().config.close_to_tray && tray.is_available();
            if hide_to_tray {
                if let Some(app) = weak.upgrade() {
                    let mut s = state.borrow_mut();
                    if let Some(snap) = s.take_session_to_save(true) {
                        let _ = tx.send(AppCommand::SaveSession(snap));
                    }
                    hide_window_to_tray(
                        &mut s,
                        &mut img_cache.borrow_mut(),
                        &models,
                        &app,
                    );
                }
                slint::CloseRequestResponse::HideWindow
            } else {
                SavedSession::save_or_clear(state.borrow().snapshot_session().as_ref());
                let _ = tx.send(AppCommand::AudioStop);
                let _ = slint::quit_event_loop();
                slint::CloseRequestResponse::HideWindow
            }
        });
    }

    let ui_rx = Rc::new(RefCell::new(ui_rx));
    {
        let weak = app.as_weak();
        let state = Rc::clone(&state);
        let img_cache = Rc::clone(&img_cache);
        let models = Rc::clone(&models);
        let media = Rc::clone(&media_controls);
        let discord = Rc::clone(&discord_rpc);
        let ui_rx = Rc::clone(&ui_rx);
        let sched = Arc::clone(&drain_scheduled);
        let tx = cmd_tx.clone();
        app.on_drain_ui_events(move || {
            sched.store(false, Ordering::Release);
            let Some(app) = weak.upgrade() else {
                return;
            };
            let mut sync_kind = UiSyncKind::None;
            let mut tray_actions = Vec::new();
            {
                let mut rx = ui_rx.borrow_mut();
                while let Ok(ev) = rx.try_recv() {
                    if let UiEvent::TrayControl(act) = ev {
                        tray_actions.push(act);
                        continue;
                    }
                    let kind = apply_ui_event(
                        &mut state.borrow_mut(),
                        &mut img_cache.borrow_mut(),
                        &app,
                        &tx,
                        ev,
                    );
                    sync_kind = sync_kind.merge(kind);
                }
            }

            for act in tray_actions {
                match act {
                    TrayAction::ToggleWindow => {
                        let hidden = state.borrow().window_hidden;
                        if hidden {
                            restore_window_from_tray(&mut state.borrow_mut(), &app);
                            sync_kind = UiSyncKind::Full;
                        } else {
                            let mut s = state.borrow_mut();
                            if let Some(snap) = s.take_session_to_save(true) {
                                let _ = tx.send(AppCommand::SaveSession(snap));
                            }
                            hide_window_to_tray(
                                &mut s,
                                &mut img_cache.borrow_mut(),
                                &models,
                                &app,
                            );
                            let _ = app.hide();
                        }
                    }
                    TrayAction::PlayPause => {
                        let k = apply_media_action(
                            &mut state.borrow_mut(),
                            &tx,
                            MediaAction::Toggle,
                        );
                        sync_kind = sync_kind.merge(k);
                    }
                    TrayAction::Next => {
                        let k =
                            apply_media_action(&mut state.borrow_mut(), &tx, MediaAction::Next);
                        sync_kind = sync_kind.merge(k);
                    }
                    TrayAction::Previous => {
                        let k = apply_media_action(
                            &mut state.borrow_mut(),
                            &tx,
                            MediaAction::Previous,
                        );
                        sync_kind = sync_kind.merge(k);
                    }
                    TrayAction::Quit => {
                        SavedSession::save_or_clear(state.borrow().snapshot_session().as_ref());
                        let _ = tx.send(AppCommand::AudioStop);
                        let _ = slint::quit_event_loop();
                        return;
                    }
                }
            }

            if state.borrow().window_hidden {
                let mut s = state.borrow_mut();
                let force_save = !s.is_playing;
                if let Some(snap) = s.take_session_to_save(force_save) {
                    let _ = tx.send(AppCommand::SaveSession(snap));
                }
                sync_media_controls(&s, &mut media.borrow_mut(), sync_kind == UiSyncKind::Full);
                sync_discord_rpc(&s, &mut discord.borrow_mut());
                return;
            }

            match sync_kind {
                UiSyncKind::Full => sync_ui(
                    &mut state.borrow_mut(),
                    &mut img_cache.borrow_mut(),
                    &models,
                    &mut media.borrow_mut(),
                    &mut discord.borrow_mut(),
                    &app,
                    &tx,
                ),
                UiSyncKind::TickOnly => {
                    let mut s = state.borrow_mut();
                    if let Some(snap) = s.take_session_to_save(false) {
                        let _ = tx.send(AppCommand::SaveSession(snap));
                    }
                    sync_playback_tick(
                        &mut s,
                        &models,
                        &mut media.borrow_mut(),
                        &mut discord.borrow_mut(),
                        &app,
                    );
                }
                UiSyncKind::None => {
                    let show_buf = state.borrow().show_buffering_indicator();
                    if app.get_is_buffering() != show_buf {
                        app.set_is_buffering(show_buf);
                    }
                }
            }
        });
    }

    wire_callbacks(
        &app,
        Rc::clone(&state),
        Rc::clone(&img_cache),
        Rc::clone(&models),
        Rc::clone(&media_controls),
        Rc::clone(&discord_rpc),
        cmd_tx.clone(),
    );
    sync_ui(
        &mut state.borrow_mut(),
        &mut img_cache.borrow_mut(),
        &models,
        &mut media_controls.borrow_mut(),
        &mut discord_rpc.borrow_mut(),
        &app,
        &cmd_tx,
    );

    let _ = cmd_tx.send(AppCommand::LoadHome { mood_params: None });

    // Use `run_event_loop_until_quit` so hiding the window to the system tray keeps
    // audio, MPRIS, Discord RPC, and the tray alive until the user clicks Quit.
    app.show()?;

    // On Windows, SMTC requires the native Win32 HWND which is only created after `show()`
    // and the event loop begins running. Attach lazily via a short single-shot timer.
    #[cfg(target_os = "windows")]
    {
        let weak_win = app.as_weak();
        let media_slot = Rc::clone(&media_controls);
        let ui_tx_media = ui_tx_media_win;
        let sched_media = sched_media_win;
        slint::Timer::single_shot(Duration::from_millis(250), move || {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let Some(app) = weak_win.upgrade() else {
                return;
            };
            let hwnd = app
                .window()
                .window_handle()
                .window_handle()
                .ok()
                .and_then(|wh| match wh.as_raw() {
                    RawWindowHandle::Win32(h) => {
                        Some(h.hwnd.get() as *mut std::ffi::c_void)
                    }
                    _ => None,
                });
            let weak_for_cb = app.as_weak();
            if let Some(bridge) = MediaControlsBridge::try_new(hwnd, move |action| {
                let _ = ui_tx_media.send(UiEvent::MediaControl(action));
                if !sched_media.swap(true, Ordering::AcqRel) {
                    let weak = weak_for_cb.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = weak.upgrade() {
                            app.invoke_drain_ui_events();
                        }
                    });
                }
            }) {
                *media_slot.borrow_mut() = Some(bridge);
            }
        });
    }

    slint::run_event_loop_until_quit()?;
    SavedSession::save_or_clear(state.borrow().snapshot_session().as_ref());
    drop(tray_bridge);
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
        UiEvent::AuthUpdated {
            authenticated,
            message,
            cookies_file,
        } => {
            s.google_login_busy = false;
            s.is_authenticated = authenticated;
            s.auth_status_note = message.unwrap_or_default();
            if let Some(cf) = cookies_file
                && s.config.cookies_file != cf
            {
                s.config.cookies_file = cf.clone();
                if !cf.is_empty() {
                    s.config.cookies_from_browser.clear();
                    app.set_cookies_from_browser(SharedString::from(""));
                }
                app.set_cookies_file(SharedString::from(&cf));
                let _ = cmd_tx.send(AppCommand::UpdateConfig(s.config.clone()));
            }
            if authenticated {
                s.library_state = "empty".to_string();
                s.library_error.clear();
                reload_cached_account_avatar(app, true);
            } else {
                s.account_profile = None;
                s.live_liked_tracks.clear();
                s.live_library_playlists.clear();
                s.live_history_tracks.clear();
                s.library_state = "empty".to_string();
                s.library_error.clear();
                reload_cached_account_avatar(app, false);
            }
            UiSyncKind::Full
        }
        UiEvent::AccountProfileLoaded(profile) => {
            s.account_profile = profile;
            reload_cached_account_avatar(app, s.is_authenticated);
            UiSyncKind::Full
        }
        UiEvent::AccountAvatarCached => {
            if !s.window_hidden {
                reload_cached_account_avatar(app, s.is_authenticated);
            }
            UiSyncKind::None
        }
        UiEvent::SidebarPlaylistsLoaded(playlists) => {
            s.live_library_playlists = playlists;
            UiSyncKind::Full
        }
        UiEvent::SpotifyAuthUpdated {
            signed_in,
            user_name,
            message,
        } => {
            s.spotify_login_busy = false;
            s.spotify_signed_in = signed_in;
            s.spotify_account_name = user_name;
            if !signed_in {
                s.spotify_playlists.clear();
                s.spotify_pl_page = 1;
            }
            if let Some(msg) = message {
                s.transfer_message = msg;
            }
            UiSyncKind::Full
        }
        UiEvent::SpotifyLibraryLoaded(res) => {
            match res {
                Ok(list) => {
                    s.spotify_playlists = list;
                    s.spotify_pl_page = 1;
                }
                Err(err) => {
                    s.transfer_message = err;
                }
            }
            UiSyncKind::Full
        }
        UiEvent::TransferProgress {
            done,
            total,
            title,
            current_song,
        } => {
            s.transfer_status = "matching".to_string();
            s.transfer_done = done;
            s.transfer_total = total;
            s.transfer_current_song = current_song;
            if !title.is_empty() {
                app.set_transfer_playlist_name(SharedString::from(&title));
            }
            UiSyncKind::Full
        }
        UiEvent::TransferReady(res) => {
            s.transfer_current_song.clear();
            match res {
                Ok(session) => {
                    let (matched, review, not_found, _) = session.counts();
                    let name = session.playlist_title.clone();
                    app.set_transfer_playlist_name(SharedString::from(&name));
                    s.transfer_message = format!(
                        "Loaded {} ({}): {} matched, {} need a look, {} not found.",
                        name, session.source_name, matched, review, not_found
                    );
                    s.transfer_filter = if review > 0 {
                        "review".to_string()
                    } else {
                        "all".to_string()
                    };
                    s.transfer_page = 1;
                    s.inspect_row_index = None;
                    s.created_playlist_id.clear();
                    s.transfer_status = "ready".to_string();
                    s.transfer_session = Some(session);
                }
                Err(err) => {
                    s.transfer_status = "error".to_string();
                    s.transfer_message = err;
                }
            }
            UiSyncKind::Full
        }
        UiEvent::TransferCustomCandidatesLoaded {
            row_index,
            candidates,
        } => {
            s.inspect_searching = false;
            if let Some(session) = s.transfer_session.as_mut()
                && let Some(row) = session.rows.get_mut(row_index)
                && !candidates.is_empty()
            {
                row.candidates = candidates;
                row.selected_idx = 0;
                row.included = true;
                session.recompute_duplicates();
            }
            UiSyncKind::Full
        }
        UiEvent::TransferCommitted(res) => {
            match res {
                Ok((msg, pl_id)) => {
                    s.transfer_status = "done".to_string();
                    s.transfer_message = msg.clone();
                    s.status_notice = msg;
                    s.created_playlist_id = pl_id.unwrap_or_default();
                }
                Err(err) => {
                    s.transfer_status = "error".to_string();
                    s.transfer_message = err;
                }
            }
            UiSyncKind::Full
        }
        UiEvent::ExportCompleted(res) => {
            match res {
                Ok(msg) => {
                    s.transfer_message = msg.clone();
                    s.status_notice = msg;
                }
                Err(err) => {
                    s.transfer_message = err.clone();
                    s.status_notice = err;
                }
            }
            UiSyncKind::Full
        }
        UiEvent::ExternalLinkResolved { query, notice } => {
            s.submitted_query = query.clone();
            s.status_notice = notice;
            s.content_state = "loading".to_string();
            app.set_search_query(SharedString::from(&query));
            UiSyncKind::Full
        }
        UiEvent::LibraryLoaded(res) => {
            match res {
                Ok(feed) => {
                    for t in &feed.liked_tracks {
                        s.liked_ids.insert(t.video_id.clone());
                    }
                    s.live_liked_tracks = feed.liked_tracks;
                    s.live_library_playlists = feed.playlists;
                    s.live_history_tracks = feed.history_tracks;
                    s.library_page = 1;
                    s.library_pl_page = 1;
                    s.history_page = 1;
                    s.library_error.clear();
                    s.library_state = if s.live_liked_tracks.is_empty()
                        && s.live_library_playlists.is_empty()
                        && s.live_history_tracks.is_empty()
                    {
                        "empty".to_string()
                    } else {
                        "ready".to_string()
                    };
                }
                Err(err) => {
                    s.library_error = err;
                    s.library_state = "error".to_string();
                }
            }
            UiSyncKind::Full
        }
        UiEvent::DownloadsUpdated(entries) => {
            s.set_downloads(entries);
            UiSyncKind::Full
        }
        UiEvent::DownloadStatus(msg) => {
            s.download_status = msg;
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
            let img = thumb.to_slint_image();
            let backdrop = thumb.to_backdrop_image();
            img_cache.insert(url, kind, img, thumb.ambient_rgb, backdrop);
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
                app.set_prefer_hls(true);
                let _ = cmd_tx.send(AppCommand::UpdateConfig(s.config.clone()));
            }
            UiSyncKind::None
        }
        UiEvent::MediaControl(action) => apply_media_action(s, cmd_tx, action),
        UiEvent::TrayControl(_) => UiSyncKind::None,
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
                        let start_at_secs = s.elapsed_secs as f32;
                        if start_at_secs > 1.0 {
                            s.seek_hold_until =
                                Some(Instant::now() + Duration::from_millis(900));
                        }
                        let _ = cmd_tx.send(AppCommand::PlayTrackAt {
                            track,
                            start_at_secs,
                        });
                        if let Some(next_id) = s.next_queue_video_id() {
                            let _ = cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                        }
                        if let Some(seed) = s.take_autoplay_seed_if_needed() {
                            let _ = cmd_tx.send(AppCommand::LoadAutoplayRadio {
                                seed_video_id: seed,
                            });
                        }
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

fn hide_window_to_tray(
    s: &mut ShellState,
    img_cache: &mut UiImageCache,
    models: &UiModels,
    app: &AppWindow,
) {
    s.window_hidden = true;
    app.set_settings_open(false);
    models.clear_all_for_tray();
    img_cache.clear_all();
    app.set_now_has_cover(false);
    app.set_now_cover(Image::default());
    app.set_now_has_cover_large(false);
    app.set_now_cover_large(Image::default());
    app.set_lyrics_has_backdrop(false);
    app.set_lyrics_backdrop(Image::default());
    app.set_has_account_avatar(false);
    app.set_account_avatar(Image::default());
    app.set_cat_mascot(Image::default());
    app.set_cat_sleeping(Image::default());
    app.set_cat_vibing(Image::default());
    app.set_cat_empty(Image::default());
    app.set_cat_error(Image::default());
    crate::core::mem::trim_heap_now();
    // Run one more trim right after the Wayland/OS surface unmaps its software framebuffer.
    slint::Timer::single_shot(Duration::from_millis(60), || {
        crate::core::mem::trim_heap_now();
    });
}

/// Decodes the local 0600 disk-cached Google avatar (`~/.config/lyra/account_avatar.img`,
/// ~6-12 KB) directly into `AppWindow` so it survives thumbnail LRU churn and minimize-to-tray
/// restore instantaneously with zero network roundtrips.
fn reload_cached_account_avatar(app: &AppWindow, is_authenticated: bool) {
    if !is_authenticated {
        app.set_has_account_avatar(false);
        app.set_account_avatar(Image::default());
        return;
    }
    let Some(bytes) = crate::auth::load_cached_account_avatar_bytes() else {
        return;
    };
    let scale = app.window().scale_factor().max(1.0);
    if let Ok(thumb) = thumbnails::decode_and_downscale(&bytes, ThumbSize::list_for_scale(scale)) {
        app.set_account_avatar(thumb.to_slint_image());
        app.set_has_account_avatar(true);
    }
}

fn restore_window_from_tray(s: &mut ShellState, app: &AppWindow) {
    s.window_hidden = false;
    let scale = app.window().scale_factor().max(1.0);
    cat_assets::load_cat_assets(app, scale);
    reload_cached_account_avatar(app, s.is_authenticated);
    let _ = app.show();
}

fn sync_discord_rpc(s: &ShellState, discord: &mut DiscordRpcBridge) {
    let total_secs = s
        .live_duration_secs
        .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
    discord.sync(s.now_track.as_ref(), s.is_playing, s.elapsed_secs, total_secs);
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

/// Builds visible synced lyric items and returns `(visible_active_idx, items)`.
/// Each item keeps its original index in `id` so click-to-seek maps back accurately even
/// when instrumental markers are hidden in Settings.
fn build_synced_lyric_items(
    lines: &[LyricLine],
    active_idx: Option<usize>,
    active_progress: f32,
    show_instrumental: bool,
) -> (i32, Vec<LyricLineItem>) {
    let mut visible_active = -1i32;
    let mut out = Vec::with_capacity(lines.len());
    for (orig_idx, line) in lines.iter().enumerate() {
        if !show_instrumental && line.is_instrumental {
            continue;
        }
        let is_active = active_idx == Some(orig_idx);
        if is_active {
            visible_active = out.len() as i32;
        }
        let ts_secs = line.timestamp_ms.map(|ms| (ms / 1000) as u32).unwrap_or(0);
        let (is_past, distance) = match active_idx {
            Some(act) => (orig_idx < act, orig_idx.abs_diff(act).min(4) as i32),
            None => (false, (orig_idx + 1).min(4) as i32),
        };
        out.push(LyricLineItem {
            id: orig_idx as i32,
            time_label: SharedString::from(format_secs(ts_secs)),
            text: SharedString::from(&line.text),
            active: is_active,
            is_past,
            distance,
            is_instrumental: line.is_instrumental,
            seekable: line.timestamp_ms.is_some(),
            line_progress: if is_active {
                active_progress.clamp(0.0, 1.0)
            } else if is_past {
                1.0
            } else {
                0.0
            },
        });
    }
    (visible_active, out)
}

/// Lightweight 200 ms playback tick update: touches Slint properties only when values
/// visibly change (elapsed second changed, progress moved >= ~1 px, or active lyric line changed)
/// so the software renderer stays near idle CPU while playing.
fn sync_playback_tick(
    s: &mut ShellState,
    models: &UiModels,
    media: &mut Option<MediaControlsBridge>,
    discord: &mut DiscordRpcBridge,
    app: &AppWindow,
) {
    let show_buf = s.show_buffering_indicator();
    if app.get_is_buffering() != show_buf {
        app.set_is_buffering(show_buf);
    }
    if (s.progress_ratio - s.last_ui_progress_ratio).abs() >= 0.0008
        || s.progress_ratio <= 0.0
        || s.progress_ratio >= 0.999
    {
        s.last_ui_progress_ratio = s.progress_ratio;
        app.set_progress_ratio(s.progress_ratio);
    }
    sync_media_controls(s, media, false);
    sync_discord_rpc(s, discord);
    if let Some(track) = &s.now_track {
        let total_secs = s.live_duration_secs.or(track.duration_secs).unwrap_or(0);
        let elapsed_secs = if s.preview_enabled {
            ((s.progress_ratio.clamp(0.0, 1.0)) * total_secs as f32).round() as u32
        } else {
            s.elapsed_secs
        };
        if s.last_ui_elapsed_secs != Some(elapsed_secs) {
            s.last_ui_elapsed_secs = Some(elapsed_secs);
            app.set_elapsed_label(SharedString::from(format_secs(elapsed_secs)));
        }
        if s.last_ui_duration_secs != Some(total_secs) {
            s.last_ui_duration_secs = Some(total_secs);
            app.set_duration_label(SharedString::from(if total_secs > 0 {
                format_secs(total_secs)
            } else {
                track.duration_label()
            }));
        }

        let lyrics_visible =
            s.history.current() == "lyrics" || app.get_right_drawer() == "lyrics";
        if lyrics_visible && let LyricsState::Synced { lines, .. } = &s.lyrics_state {
            let elapsed_ms = if s.preview_enabled {
                u64::from(elapsed_secs) * 1000
            } else {
                s.elapsed_ms
            };
            let lead_ms = elapsed_ms.saturating_add(LYRIC_TIMING_LEAD_MS);
            let active_idx = active_line_index(lines, lead_ms);
            let line_prog = active_idx
                .map(|i| active_line_progress(lines, i, lead_ms))
                .unwrap_or(0.0);
            if active_idx != s.last_active_lyric_idx {
                s.last_active_lyric_idx = active_idx;
                s.last_active_lyric_progress = line_prog;
                let (visible_idx, lyric_items) = build_synced_lyric_items(
                    lines,
                    active_idx,
                    line_prog,
                    s.config.lyrics_show_instrumental,
                );
                app.set_active_lyric_index(visible_idx);
                sync_vec_model(&models.lyric_lines, &lyric_items);
            } else if active_idx.is_some()
                && s.history.current() == "lyrics"
                && (line_prog - s.last_active_lyric_progress).abs() >= 0.025
            {
                use slint::Model;
                let vis = app.get_active_lyric_index();
                if let Ok(vis_idx) = usize::try_from(vis)
                    && let Some(mut row) = models.lyric_lines.row_data(vis_idx)
                {
                    row.line_progress = line_prog;
                    models.lyric_lines.set_row_data(vis_idx, row);
                    s.last_active_lyric_progress = line_prog;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn to_track_item(
    t: &Track,
    liked: bool,
    downloaded: bool,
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
        downloaded,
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

fn build_transfer_row_item(
    r: &crate::transfer::TransferRow,
    list_size: ThumbSize,
    fetch_match_cover: bool,
    img_cache: &mut UiImageCache,
    cmd_tx: &UnboundedSender<AppCommand>,
) -> TransferRowItem {
    let sel_cand = r.selected_candidate();
    let sel_track = sel_cand.map(|c| &c.track);
    let src_cov = img_cache.lookup_or_request(r.source.cover_url.as_deref(), list_size, cmd_tx);
    let has_source_cover = src_cov.is_some();
    let match_cov = if fetch_match_cover {
        sel_track.and_then(|t| {
            img_cache.lookup_or_request(t.thumbnail_url.as_deref(), list_size, cmd_tx)
        })
    } else {
        None
    };
    let has_match_cover = match_cov.is_some();
    TransferRowItem {
        index: r.index as i32,
        track_number: (r.index + 1) as i32,
        source_title: SharedString::from(&r.source.title),
        source_artist: SharedString::from(r.source.artists_label()),
        source_duration: SharedString::from(
            r.source.duration_secs.map(format_secs).unwrap_or_default(),
        ),
        source_cover: src_cov.unwrap_or_default(),
        has_source_cover,
        match_id: SharedString::from(sel_track.map(|t| t.video_id.as_str()).unwrap_or("")),
        match_title: SharedString::from(sel_track.map(|t| t.title.as_str()).unwrap_or("")),
        match_subtitle: SharedString::from(sel_track.map(Track::subtitle).unwrap_or_default()),
        match_duration: SharedString::from(
            sel_track.map(Track::duration_label).unwrap_or_default(),
        ),
        match_cover: match_cov.unwrap_or_default(),
        has_match_cover,
        score_label: SharedString::from(
            sel_cand.map(|c| format!("{}%", c.score)).unwrap_or_default(),
        ),
        reason: SharedString::from(&r.reason),
        status: SharedString::from(r.status_tag()),
        included: r.included,
        reviewed: r.reviewed,
        has_match: sel_track.is_some(),
    }
}

pub(super) fn sync_ui(
    s: &mut ShellState,
    img_cache: &mut UiImageCache,
    models: &UiModels,
    media: &mut Option<MediaControlsBridge>,
    discord: &mut DiscordRpcBridge,
    app: &AppWindow,
    cmd_tx: &UnboundedSender<AppCommand>,
) {
    if s.window_hidden {
        sync_media_controls(s, media, true);
        sync_discord_rpc(s, discord);
        return;
    }

    let active_view = s.history.current().to_string();
    let queue_drawer_open = app.get_right_drawer() == "queue";

    app.set_active_view(SharedString::from(&active_view));
    app.set_can_go_back(s.history.can_go_back());
    app.set_can_go_forward(s.history.can_go_forward());
    app.set_preview_placeholders(s.preview_enabled);
    app.set_is_authenticated(s.is_authenticated);
    app.set_google_login_busy(s.google_login_busy);
    app.set_auth_status_note(SharedString::from(&s.auth_status_note));
    if let Some(profile) = &s.account_profile {
        app.set_account_name(SharedString::from(&profile.name));
        app.set_account_handle(SharedString::from(&profile.handle));
        app.set_account_email(SharedString::from(&profile.email));
    } else {
        app.set_account_name(SharedString::from(""));
        app.set_account_handle(SharedString::from(""));
        app.set_account_email(SharedString::from(""));
    }
    app.set_library_state(SharedString::from(if s.preview_enabled {
        "ready"
    } else {
        s.library_state.as_str()
    }));
    app.set_library_error(SharedString::from(&s.library_error));
    app.set_downloads_summary(SharedString::from(s.downloads_summary()));
    app.set_download_status(SharedString::from(&s.download_status));
    app.set_active_mood(SharedString::from(&s.active_mood));
    app.set_submitted_query(SharedString::from(&s.submitted_query));
    app.set_search_filter(SharedString::from(&s.search_filter));
    app.set_error_message(SharedString::from(&s.error_message));
    app.set_status_notice(SharedString::from(&s.status_notice));

    let (tracks_src, cards_src, explore_src, search_tracks_src, search_cards_src, is_placeholder) =
        if s.preview_enabled {
            let mood = s.active_mood.clone();
            let query = s.submitted_query.clone();
            let cat = s.placeholder_catalog();
            let home_t: Vec<Track> = filter_placeholder_by_mood(&cat.tracks, &mood)
                .into_iter()
                .cloned()
                .collect();
            let home_c: Vec<ShelfCard> = cat.cards.iter().map(|(c, _)| c.clone()).collect();
            let search_t: Vec<Track> = filter_placeholder_by_query(&cat.tracks, &query)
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

    // Account avatar is decoded directly from local 0600 disk cache (~6-12 KB) via
    // `reload_cached_account_avatar` so shelf LRU eviction never wipes it.
    if !s.is_authenticated && app.get_has_account_avatar() {
        app.set_has_account_avatar(false);
        app.set_account_avatar(Image::default());
    }

    app.set_spotify_signed_in(s.spotify_signed_in);
    app.set_spotify_login_busy(s.spotify_login_busy);
    app.set_spotify_account_name(SharedString::from(&s.spotify_account_name));
    app.set_selected_spotify_id(SharedString::from(&s.selected_spotify_id));
    app.set_transfer_badge(SharedString::from(s.transfer_sidebar_badge()));
    app.set_transfer_progress_ratio(s.transfer_progress_ratio());

    let settings_open = app.get_settings_open();
    if settings_open {
        let ch_items: Vec<AccountChannelItem> = s
            .account_profile
            .as_ref()
            .map(|p| {
                p.channels
                    .iter()
                    .map(|c| AccountChannelItem {
                        name: SharedString::from(&c.name),
                        handle: SharedString::from(&c.handle),
                        page_id: SharedString::from(&c.page_id),
                        selected: c.selected,
                    })
                    .collect()
            })
            .unwrap_or_default();
        sync_vec_model(&models.account_channels, &ch_items);
    } else {
        clear_vec_model_if_nonempty(&models.account_channels);
    }

    // Sync ONLY the currently visible view and clear off-screen models so evicted
    // `slint::Image` RGBA buffers are immediately released from RAM.
    let mut freed_offscreen = false;

    if active_view == "transfer" {
        app.set_transfer_status(SharedString::from(&s.transfer_status));
        app.set_transfer_message(SharedString::from(&s.transfer_message));
        app.set_transfer_current_song(SharedString::from(&s.transfer_current_song));
        app.set_transfer_done(s.transfer_done as i32);
        app.set_transfer_total(s.transfer_total as i32);
        app.set_transfer_filter(SharedString::from(&s.transfer_filter));
        app.set_transfer_destination(SharedString::from(&s.transfer_destination));
        app.set_created_playlist_id(SharedString::from(&s.created_playlist_id));
        app.set_inspect_searching(s.inspect_searching);

        // Spotify Library checklist (paged <= 6 rows/page)
        let (sp_page_items, sp_page, sp_total) =
            paginate_flat(&s.spotify_playlists, SPOTIFY_PL_PAGE_SIZE, s.spotify_pl_page);
        s.spotify_pl_page = sp_page;
        app.set_spotify_pl_page(sp_page as i32);
        app.set_spotify_pl_total_pages(sp_total as i32);
        let sp_models: Vec<SpotifyPlaylistItem> = sp_page_items
            .iter()
            .map(|pl| {
                let cov = img_cache.lookup_or_request(pl.image_url.as_deref(), list_size, cmd_tx);
                let has_cover = cov.is_some();
                SpotifyPlaylistItem {
                    id: SharedString::from(&pl.id),
                    title: SharedString::from(&pl.name),
                    subtitle: SharedString::from(&pl.subtitle),
                    is_liked: pl.is_liked_songs,
                    selected: pl.id == s.selected_spotify_id,
                    cover: cov.unwrap_or_default(),
                    has_cover,
                }
            })
            .collect();
        sync_vec_model(&models.spotify_playlists, &sp_models);

        if let Some(session) = &s.transfer_session {
            let (matched, review, not_found, included) = session.counts();
            let duplicates = session.duplicate_count();
            let unreviewed = session.unreviewed_doubtful_indices();
            app.set_transfer_matched_count(matched as i32);
            app.set_transfer_review_count(review as i32);
            app.set_transfer_not_found_count(not_found as i32);
            app.set_transfer_duplicate_count(duplicates as i32);
            app.set_transfer_included_count(included as i32);
            app.set_transfer_unreviewed_count(unreviewed.len() as i32);

            if let Some(insp_idx) = s.inspect_row_index
                && let Some(row) = session.rows.get(insp_idx)
            {
                app.set_inspect_row_index(insp_idx as i32);
                app.set_inspect_tab(SharedString::from(&s.inspect_tab));
                app.set_inspect_source_title(SharedString::from(&row.source.title));
                app.set_inspect_source_artist(SharedString::from(row.source.artists_label()));
                app.set_inspect_source_duration(SharedString::from(
                    row.source
                        .duration_secs
                        .map(format_secs)
                        .unwrap_or_default(),
                ));
                let src_cov = img_cache.lookup_or_request(
                    row.source.cover_url.as_deref(),
                    list_size,
                    cmd_tx,
                );
                app.set_inspect_has_source_cover(src_cov.is_some());
                app.set_inspect_source_cover(src_cov.unwrap_or_default());
                app.set_inspect_reason(SharedString::from(&row.reason));
                app.set_inspect_using_current_pick(row.selected_idx == 0);

                // Left master list (paged <= 8 rows/page) filtered by `inspect_tab`
                let master_filtered: Vec<&crate::transfer::TransferRow> = session
                    .rows
                    .iter()
                    .filter(|r| {
                        if s.inspect_tab == "matched" {
                            !r.is_doubtful()
                        } else {
                            r.is_doubtful()
                        }
                    })
                    .collect();
                let pos_in_tab = master_filtered
                    .iter()
                    .position(|r| r.index == insp_idx)
                    .map(|p| p + 1)
                    .unwrap_or(insp_idx + 1);
                let tab_total = master_filtered.len().max(1);
                let source_upper = session.source_name.to_ascii_uppercase();
                app.set_inspect_counter_label(SharedString::from(format!(
                    "ON {source_upper}  -  {pos_in_tab} OF {tab_total}"
                )));

                let (master_page_rows, m_page, m_total) = paginate_flat(
                    &master_filtered,
                    INSPECT_LIST_PAGE_SIZE,
                    s.inspect_list_page,
                );
                s.inspect_list_page = m_page;
                app.set_inspect_list_page(m_page as i32);
                app.set_inspect_list_total_pages(m_total as i32);
                let master_models: Vec<TransferRowItem> = master_page_rows
                    .into_iter()
                    .map(|r| build_transfer_row_item(r, list_size, false, img_cache, cmd_tx))
                    .collect();
                sync_vec_model(&models.inspect_master_rows, &master_models);

                let cand_models: Vec<TransferCandidateItem> = row
                    .candidates
                    .iter()
                    .enumerate()
                    .map(|(ci, cand)| {
                        let cov = img_cache.lookup_or_request(
                            cand.track.thumbnail_url.as_deref(),
                            list_size,
                            cmd_tx,
                        );
                        let has_cover = cov.is_some();
                        TransferCandidateItem {
                            cand_index: ci as i32,
                            video_id: SharedString::from(&cand.track.video_id),
                            title: SharedString::from(&cand.track.title),
                            subtitle: SharedString::from(cand.track.subtitle()),
                            duration: SharedString::from(cand.track.duration_label()),
                            score_label: SharedString::from(format!("{}%", cand.score)),
                            kind_label: SharedString::from(if cand.track.is_video {
                                "VIDEO"
                            } else {
                                "SONG"
                            }),
                            is_current_pick: ci == 0,
                            selected: ci == row.selected_idx,
                            cover: cov.unwrap_or_default(),
                            has_cover,
                        }
                    })
                    .collect();
                sync_vec_model(&models.inspect_candidates, &cand_models);
                freed_offscreen |= clear_vec_model_if_nonempty(&models.transfer_rows);
            } else {
                app.set_inspect_row_index(-1);
                app.set_inspect_has_source_cover(false);
                app.set_inspect_source_cover(Image::default());
                freed_offscreen |= clear_vec_model_if_nonempty(&models.inspect_master_rows);
                freed_offscreen |= clear_vec_model_if_nonempty(&models.inspect_candidates);

                let filtered: Vec<&crate::transfer::TransferRow> = session
                    .rows
                    .iter()
                    .filter(|r| match s.transfer_filter.as_str() {
                        "review" => {
                            r.confidence == crate::transfer::matcher::MatchConfidence::Review
                                || r.matched_by_title
                        }
                        "matched" => {
                            r.confidence == crate::transfer::matcher::MatchConfidence::High
                        }
                        "not_found" => {
                            r.confidence == crate::transfer::matcher::MatchConfidence::NotFound
                        }
                        _ => true,
                    })
                    .collect();
                let (page_rows, t_page, t_total) =
                    paginate_flat(&filtered, TRANSFER_PAGE_SIZE, s.transfer_page);
                s.transfer_page = t_page;
                app.set_transfer_page(t_page as i32);
                app.set_transfer_total_pages(t_total as i32);

                let slint_rows: Vec<TransferRowItem> = page_rows
                    .into_iter()
                    .map(|r| build_transfer_row_item(r, list_size, true, img_cache, cmd_tx))
                    .collect();
                sync_vec_model(&models.transfer_rows, &slint_rows);
            }
        } else {
            app.set_inspect_row_index(-1);
            app.set_inspect_has_source_cover(false);
            app.set_inspect_source_cover(Image::default());
            app.set_transfer_matched_count(0);
            app.set_transfer_review_count(0);
            app.set_transfer_not_found_count(0);
            app.set_transfer_duplicate_count(0);
            app.set_transfer_included_count(0);
            app.set_transfer_unreviewed_count(0);
            app.set_transfer_page(1);
            app.set_transfer_total_pages(1);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.transfer_rows);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.inspect_master_rows);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.inspect_candidates);
        }
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.transfer_rows);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.inspect_master_rows);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.inspect_candidates);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.spotify_playlists);
        freed_offscreen |= img_cache.evict_transfer_covers();
    }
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
                    s.downloaded_ids.contains(&t.video_id),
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
                    s.downloaded_ids.contains(&t.video_id),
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
                    s.downloaded_ids.contains(&t.video_id),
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
        s.placeholder_catalog()
            .playlists
            .iter()
            .take(SIDEBAR_PLAYLIST_LIMIT)
            .map(|p| PlaylistNavItem {
                id: SharedString::from(&p.id),
                title: SharedString::from(&p.title),
                subtitle: SharedString::from(&p.subtitle),
            })
            .collect()
    } else if s.is_authenticated {
        s.live_library_playlists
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

    if active_view == "library" {
        let lib_tracks_src: Vec<Track> = if s.preview_enabled {
            s.placeholder_catalog()
                .tracks
                .iter()
                .take(12)
                .map(|(t, _)| t.clone())
                .collect()
        } else {
            s.live_liked_tracks.clone()
        };
        let lib_cards_src: Vec<ShelfCard> = if s.preview_enabled {
            s.placeholder_catalog()
                .cards
                .iter()
                .map(|(c, _)| c.clone())
                .collect()
        } else {
            s.live_library_playlists.clone()
        };
        let (raw_cols, page, total_pages) = paginate_shelf_3x4(&lib_tracks_src, s.library_page);
        s.library_page = page;
        app.set_library_page(page as i32);
        app.set_library_total_pages(total_pages as i32);
        let l1: Vec<TrackItem> = raw_cols[0]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    true,
                    list_size,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let l2: Vec<TrackItem> = raw_cols[1]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    true,
                    list_size,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let l3: Vec<TrackItem> = raw_cols[2]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    true,
                    list_size,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        sync_vec_model(&models.library_col_1, &l1);
        sync_vec_model(&models.library_col_2, &l2);
        sync_vec_model(&models.library_col_3, &l3);

        let (raw_pls, pl_page, pl_total) =
            paginate_flat(&lib_cards_src, LISTEN_PAGE_SIZE, s.library_pl_page);
        s.library_pl_page = pl_page;
        app.set_library_pl_page(pl_page as i32);
        app.set_library_pl_total_pages(pl_total as i32);
        let pl_cards: Vec<ShelfCardItem> = raw_pls
            .iter()
            .map(|c| to_card_item(c, is_placeholder, true, card_size, img_cache, cmd_tx))
            .collect();
        sync_vec_model(&models.library_playlists, &pl_cards);

        let (hist_cols, h_page, h_total) =
            paginate_shelf_3x4(&s.live_history_tracks, s.history_page);
        s.history_page = h_page;
        app.set_history_page(h_page as i32);
        app.set_history_total_pages(h_total as i32);
        let h1: Vec<TrackItem> = hist_cols[0]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    false,
                    true,
                    list_size,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let h2: Vec<TrackItem> = hist_cols[1]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    false,
                    true,
                    list_size,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        let h3: Vec<TrackItem> = hist_cols[2]
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    false,
                    true,
                    list_size,
                    img_cache,
                    cmd_tx,
                )
            })
            .collect();
        sync_vec_model(&models.history_col_1, &h1);
        sync_vec_model(&models.history_col_2, &h2);
        sync_vec_model(&models.history_col_3, &h3);
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.library_col_1);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.library_col_2);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.library_col_3);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.library_playlists);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.history_col_1);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.history_col_2);
        freed_offscreen |= clear_vec_model_if_nonempty(&models.history_col_3);
    }

    if active_view == "downloads" {
        let (page_entries, d_page, d_total) =
            paginate_flat(&s.downloads, DOWNLOADS_PAGE_SIZE, s.downloads_page);
        s.downloads_page = d_page;
        app.set_downloads_page(d_page as i32);
        app.set_downloads_total_pages(d_total as i32);
        let dl_models: Vec<TrackItem> = page_entries
            .iter()
            .map(|entry| {
                let mut t = entry.to_track();
                let size_tag = entry.size_label();
                let mut item = to_track_item(
                    &t,
                    s.liked_ids.contains(&t.video_id),
                    true,
                    false,
                    true,
                    list_size,
                    img_cache,
                    cmd_tx,
                );
                t.album = Some(size_tag.clone());
                item.subtitle = SharedString::from(format!("{} - {}", item.subtitle, size_tag));
                item
            })
            .collect();
        sync_vec_model(&models.download_items, &dl_models);
    } else {
        freed_offscreen |= clear_vec_model_if_nonempty(&models.download_items);
    }

    if active_view == "search" {
        let sr_tracks: Vec<TrackItem> = search_tracks_src
            .iter()
            .take(12)
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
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
    app.set_queue_total_count(s.queue.items().len() as i32);
    if queue_drawer_open {
        let (page_tracks, q_page, q_total) =
            paginate_flat(s.queue.items(), QUEUE_PAGE_SIZE, s.queue_page);
        s.queue_page = q_page;
        app.set_queue_page(q_page as i32);
        app.set_queue_total_pages(q_total as i32);
        let queue_models: Vec<TrackItem> = page_tracks
            .iter()
            .map(|t| {
                to_track_item(
                    t,
                    s.liked_ids.contains(&t.video_id),
                    s.downloaded_ids.contains(&t.video_id),
                    is_placeholder,
                    true,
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
            freed_offscreen |= img_cache.evict_large_covers();
            None
        } else {
            img_cache.lookup_or_request(track.thumbnail_url.as_deref(), large_cover_size, cmd_tx)
        };
        let lyrics_backdrop = if is_placeholder || active_view != "lyrics" {
            None
        } else {
            img_cache.lookup_backdrop(track.thumbnail_url.as_deref(), large_cover_size)
        };
        let ambient_rgb = img_cache
            .lookup_ambient_rgb(track.thumbnail_url.as_deref(), large_cover_size)
            .or_else(|| img_cache.lookup_ambient_rgb(track.thumbnail_url.as_deref(), list_size));
        let ambient_color = match ambient_rgb {
            Some([r, g, b]) => {
                let alpha = if s.config.dark_mode { 112 } else { 64 };
                Color::from_argb_u8(alpha, r, g, b)
            }
            None => Color::from_argb_u8(0, 0, 0, 0),
        };
        app.set_lyrics_ambient_color(ambient_color);
        app.set_lyrics_has_backdrop(lyrics_backdrop.is_some());
        app.set_lyrics_backdrop(lyrics_backdrop.unwrap_or_default());
        app.set_now_id(SharedString::from(&track.video_id));
        app.set_now_title(SharedString::from(&track.title));
        app.set_now_subtitle(SharedString::from(track.subtitle()));
        let artist_joined = track.artists.join(", ");
        app.set_now_artist(SharedString::from(if artist_joined.is_empty() {
            "YouTube Music"
        } else {
            artist_joined.as_str()
        }));
        app.set_now_album(SharedString::from(
            track
                .album
                .as_deref()
                .filter(|a| !a.trim().is_empty())
                .unwrap_or("Single"),
        ));
        app.set_now_has_cover(now_cover.is_some());
        app.set_now_cover(now_cover.unwrap_or_default());
        app.set_now_has_cover_large(now_cover_large.is_some());
        app.set_now_cover_large(now_cover_large.unwrap_or_default());
        app.set_now_liked(s.liked_ids.contains(&track.video_id));
        app.set_now_downloaded(s.downloaded_ids.contains(&track.video_id));
        s.last_ui_elapsed_secs = Some(elapsed_secs);
        s.last_ui_duration_secs = Some(total_secs);
        app.set_elapsed_label(SharedString::from(format_secs(elapsed_secs)));
        app.set_duration_label(SharedString::from(if total_secs > 0 {
            format_secs(total_secs)
        } else {
            track.duration_label()
        }));

        let lyrics_visible = active_view == "lyrics" || app.get_right_drawer() == "lyrics";
        if lyrics_visible {
            let elapsed_ms = if s.preview_enabled {
                u64::from(elapsed_secs) * 1000
            } else {
                s.elapsed_ms
            };
            let (lyrics_status, lyrics_source, active_lyric_idx, lyric_models) =
                match &s.lyrics_state {
                    LyricsState::Idle => ("idle", "", -1, Vec::new()),
                    LyricsState::Loading => ("loading", "", -1, Vec::new()),
                    LyricsState::NotFound => ("not-found", "", -1, Vec::new()),
                    LyricsState::Synced { lines, source } => {
                        let lead_ms = elapsed_ms.saturating_add(LYRIC_TIMING_LEAD_MS);
                        let active_idx = active_line_index(lines, lead_ms);
                        let line_prog = active_idx
                            .map(|i| active_line_progress(lines, i, lead_ms))
                            .unwrap_or(0.0);
                        s.last_active_lyric_idx = active_idx;
                        s.last_active_lyric_progress = line_prog;
                        let (visible_idx, items) = build_synced_lyric_items(
                            lines,
                            active_idx,
                            line_prog,
                            s.config.lyrics_show_instrumental,
                        );
                        ("synced", *source, visible_idx, items)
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
                                line_progress: 0.0,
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
            s.last_active_lyric_idx = None;
            app.set_active_lyric_index(-1);
            freed_offscreen |= clear_vec_model_if_nonempty(&models.lyric_lines);
        }
    } else {
        app.set_now_id(SharedString::from(""));
        app.set_now_title(SharedString::from("Nothing playing"));
        app.set_now_subtitle(SharedString::from("Select a track from Home or Search"));
        app.set_now_artist(SharedString::from(""));
        app.set_now_album(SharedString::from(""));
        app.set_now_has_cover(false);
        app.set_now_cover(Image::default());
        app.set_now_has_cover_large(false);
        app.set_now_cover_large(Image::default());
        app.set_now_liked(false);
        app.set_now_downloaded(false);
        s.last_ui_elapsed_secs = None;
        s.last_ui_duration_secs = None;
        app.set_elapsed_label(SharedString::from("0:00"));
        app.set_duration_label(SharedString::from("0:00"));
        app.set_lyrics_status(SharedString::from("idle"));
        app.set_lyrics_source(SharedString::from(""));
        app.set_lyrics_ambient_color(Color::from_argb_u8(0, 0, 0, 0));
        app.set_lyrics_has_backdrop(false);
        app.set_lyrics_backdrop(Image::default());
        app.set_active_lyric_index(-1);
        sync_vec_model(&models.lyric_lines, &[]);
    }

    if freed_offscreen {
        crate::core::mem::trim_heap();
    }

    let show_buf = s.show_buffering_indicator();
    if s.is_buffering && !show_buf && !s.buffering_timer_armed {
        s.buffering_timer_armed = true;
        let weak = app.as_weak();
        slint::Timer::single_shot(Duration::from_millis(410), move || {
            if let Some(app) = weak.upgrade() {
                app.invoke_drain_ui_events();
            }
        });
    }

    app.set_is_playing(s.is_playing);
    app.set_is_buffering(show_buf);
    app.set_shuffle_on(s.queue.is_shuffle());
    app.set_repeat_mode(SharedString::from(s.queue.repeat_mode().as_str()));
    s.last_ui_progress_ratio = s.progress_ratio;
    app.set_progress_ratio(s.progress_ratio);
    app.set_volume_ratio(s.config.volume);
    app.set_muted(s.muted);
    let force_save = !s.is_playing;
    if let Some(snap) = s.take_session_to_save(force_save) {
        let _ = cmd_tx.send(AppCommand::SaveSession(snap));
    }
    sync_media_controls(s, media, true);
    sync_discord_rpc(s, discord);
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
        "library" if s.is_authenticated => {
            s.library_state = "loading".to_string();
            s.library_error.clear();
            let _ = cmd_tx.send(AppCommand::LoadLibrary);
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
            cache.insert(url, kind, Image::default(), [100, 80, 90], None);
        }
        // Navigate to Search and load 18 Search thumbs (evicts oldest 4 Home thumbs since 36 > 32)
        for i in 0..18 {
            let url = format!("https://img.example/search-{i}.jpg");
            assert!(cache.lookup_or_request(Some(&url), kind, &tx).is_none());
            cache.insert(url, kind, Image::default(), [100, 80, 90], None);
        }
        while rx.try_recv().is_ok() {}

        // Return to Home: re-fetch missing Home thumbs while peering at Search cache
        for i in 0..18 {
            let url = format!("https://img.example/home-{i}.jpg");
            if cache.lookup_or_request(Some(&url), kind, &tx).is_none() {
                cache.insert(url, kind, Image::default(), [100, 80, 90], None);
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
