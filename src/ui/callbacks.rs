use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, SharedString};
use tokio::sync::mpsc::UnboundedSender;

use crate::core::AppCommand;
use crate::innertube::{SearchFilter, Track};
use crate::integrations::discord_rpc::DiscordRpcBridge;
use crate::integrations::media_controls::MediaControlsBridge;
use crate::lyrics::LyricsState;
use crate::ui::settings_callbacks::wire_settings;
use crate::ui::state::{QUEUE_PAGE_SIZE, ShellState, filter_placeholder_by_mood};
use crate::ui::transfer_callbacks::wire_transfer;
use crate::ui::{AppWindow, UiImageCache, UiModels, dispatch_refresh, sync_ui};

#[derive(Clone)]
pub(super) struct UiCtx {
    pub(super) state: Rc<RefCell<ShellState>>,
    pub(super) img_cache: Rc<RefCell<UiImageCache>>,
    pub(super) models: Rc<UiModels>,
    pub(super) media: Rc<RefCell<Option<MediaControlsBridge>>>,
    pub(super) discord: Rc<RefCell<DiscordRpcBridge>>,
    pub(super) cmd_tx: UnboundedSender<AppCommand>,
}

impl UiCtx {
    pub(super) fn sync(&self, app: &AppWindow) {
        sync_ui(
            &mut self.state.borrow_mut(),
            &mut self.img_cache.borrow_mut(),
            &self.models,
            &mut self.media.borrow_mut(),
            &mut self.discord.borrow_mut(),
            app,
            &self.cmd_tx,
        );
    }
}

pub(super) fn wire_callbacks(
    app: &AppWindow,
    state: Rc<RefCell<ShellState>>,
    img_cache: Rc<RefCell<UiImageCache>>,
    models: Rc<UiModels>,
    media: Rc<RefCell<Option<MediaControlsBridge>>>,
    discord: Rc<RefCell<DiscordRpcBridge>>,
    cmd_tx: UnboundedSender<AppCommand>,
) {
    let ctx = UiCtx {
        state,
        img_cache,
        models,
        media,
        discord,
        cmd_tx,
    };
    wire_navigation(app, &ctx);
    wire_settings(app, &ctx);
    wire_transfer(app, &ctx);
    wire_search(app, &ctx);
    wire_shelves_and_playback(app, &ctx);
}

fn wire_navigation(app: &AppWindow, ctx: &UiCtx) {
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_navigate(move |view| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.history.navigate(view.as_str());
                if !s.preview_enabled && view == "explore" && s.live_explore_cards.is_empty() {
                    s.content_state = "loading".to_string();
                    let _ = c.cmd_tx.send(AppCommand::LoadExplore);
                } else if !s.preview_enabled && view == "home" && s.live_home_tracks.is_empty() {
                    dispatch_refresh(&mut s, &c.cmd_tx);
                } else if !s.preview_enabled
                    && view == "library"
                    && s.is_authenticated
                    && s.library_state != "ready"
                    && s.library_state != "loading"
                {
                    s.library_state = "loading".to_string();
                    s.library_error.clear();
                    let _ = c.cmd_tx.send(AppCommand::LoadLibrary);
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_go_back(move || {
        if let Some(app) = weak.upgrade() {
            c.state.borrow_mut().history.go_back();
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_go_forward(move || {
        if let Some(app) = weak.upgrade() {
            c.state.borrow_mut().history.go_forward();
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_refresh_view(move || {
        if let Some(app) = weak.upgrade() {
            c.img_cache.borrow_mut().clear_failures();
            dispatch_refresh(&mut c.state.borrow_mut(), &c.cmd_tx);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_retry_load(move || {
        if let Some(app) = weak.upgrade() {
            c.img_cache.borrow_mut().clear_failures();
            dispatch_refresh(&mut c.state.borrow_mut(), &c.cmd_tx);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_dismiss_notice(move || {
        if let Some(app) = weak.upgrade() {
            c.state.borrow_mut().status_notice.clear();
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_drawer(move |name| {
        if let Some(app) = weak.upgrade() {
            let next = if name.is_empty() || app.get_right_drawer() == name {
                SharedString::from("")
            } else {
                name
            };
            if next.as_str() == "queue" {
                let mut s = c.state.borrow_mut();
                if let Some(idx) = s.queue.current_index() {
                    s.queue_page = (idx / QUEUE_PAGE_SIZE) + 1;
                }
            }
            app.set_right_drawer(next);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_lyrics_stage(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.history.current() == "lyrics" {
                    if s.history.can_go_back() {
                        s.history.go_back();
                    } else {
                        s.history.navigate("home");
                    }
                } else {
                    if app.get_right_drawer() == "lyrics" {
                        app.set_right_drawer(SharedString::from(""));
                    }
                    s.history.navigate("lyrics");
                }
            }
            c.sync(&app);
        }
    });
}

fn wire_search(app: &AppWindow, ctx: &UiCtx) {
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_submit_search(move |query| {
        if let Some(app) = weak.upgrade() {
            let trimmed = query.trim().to_string();
            if let Some(link) = crate::transfer::sources::detect_external_music_url(&trimmed) {
                if link.is_single_track() {
                    {
                        let mut s = c.state.borrow_mut();
                        s.submitted_query = trimmed.clone();
                        s.history.navigate("search");
                        s.content_state = "loading".to_string();
                        let _ = c.cmd_tx.send(AppCommand::ResolveExternalMusicLink {
                            url: trimmed,
                        });
                    }
                    c.sync(&app);
                    return;
                } else {
                    {
                        let mut s = c.state.borrow_mut();
                        s.history.navigate("transfer");
                        s.transfer_status = "matching".to_string();
                        s.transfer_message.clear();
                        s.transfer_current_song.clear();
                        s.transfer_done = 0;
                        s.transfer_total = 0;
                        s.transfer_session = None;
                        s.inspect_row_index = None;
                        s.created_playlist_id.clear();
                    }
                    app.set_settings_open(false);
                    app.set_transfer_input(SharedString::from(&trimmed));
                    let _ = c.cmd_tx.send(AppCommand::StartPlaylistTransfer {
                        input: trimmed,
                    });
                    c.sync(&app);
                    return;
                }
            }
            {
                let mut s = c.state.borrow_mut();
                s.submitted_query = trimmed;
                s.history.navigate("search");
                if !s.preview_enabled && !s.submitted_query.is_empty() {
                    s.content_state = "loading".to_string();
                    let _ = c.cmd_tx.send(AppCommand::Search {
                        query: s.submitted_query.clone(),
                        filter: SearchFilter::from_label(&s.search_filter),
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_clear_search(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.submitted_query.clear();
                s.live_search_tracks.clear();
                s.live_search_cards.clear();
                app.set_search_query(SharedString::from(""));
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_search_filter(move |flt| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.search_filter = flt.to_string();
                if !s.preview_enabled && !s.submitted_query.is_empty() {
                    s.content_state = "loading".to_string();
                    let _ = c.cmd_tx.send(AppCommand::Search {
                        query: s.submitted_query.clone(),
                        filter: SearchFilter::from_label(&s.search_filter),
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_select_mood(move |mood| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.active_mood == mood.as_str() {
                    s.active_mood.clear();
                } else {
                    s.active_mood = mood.to_string();
                }
                s.mixes_page = 1;
                if !s.preview_enabled {
                    dispatch_refresh(&mut s, &c.cmd_tx);
                }
            }
            c.sync(&app);
        }
    });
}

fn wire_shelves_and_playback(app: &AppWindow, ctx: &UiCtx) {
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_mixes_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.mixes_page = s.mixes_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_mixes_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.mixes_page = s.mixes_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_all_mixes(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                let tracks: Vec<Track> = if s.preview_enabled {
                    let mood = s.active_mood.clone();
                    filter_placeholder_by_mood(&s.placeholder_catalog().tracks, &mood)
                        .into_iter()
                        .cloned()
                        .collect()
                } else {
                    s.live_home_tracks.clone()
                };
                if let Some(first) = s.play_track_list(tracks, 0)
                    && !s.preview_enabled
                {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                    if let Some(next_id) = s.next_queue_video_id() {
                        let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                    }
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: seed,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_listen_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.listen_page = s.listen_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_listen_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.listen_page = s.listen_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_history_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.history_page = s.history_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_history_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.history_page = s.history_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_track(move |id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.now_track
                    .as_ref()
                    .is_some_and(|t| t.video_id == id.as_str())
                    && s.stream_active
                {
                    s.is_playing = !s.is_playing;
                    if !s.preview_enabled {
                        let _ = c.cmd_tx.send(if s.is_playing {
                            AppCommand::AudioResume
                        } else {
                            AppCommand::AudioPause
                        });
                    }
                } else if let Some(track) = s.find_track(id.as_str()) {
                    s.select_track(track.clone());
                    if !s.preview_enabled {
                        let _ = c.cmd_tx.send(AppCommand::PlayTrack { track });
                        if let Some(next_id) = s.next_queue_video_id() {
                            let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                        }
                        if let Some(seed) = s.take_autoplay_seed_if_needed() {
                            let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                                seed_video_id: seed,
                            });
                        }
                    }
                }
            }
            c.sync(&app);
        }
    });

    let c = ctx.clone();
    app.on_hover_track(move |id| {
        let s = c.state.borrow();
        let vid = id.trim();
        if s.preview_enabled || vid.is_empty() {
            return;
        }
        if s.now_track.as_ref().is_some_and(|t| t.video_id == vid) {
            return;
        }
        let _ = c.cmd_tx.send(AppCommand::HoverPrefetchTrack {
            video_id: vid.to_string(),
        });
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_like_track(move |id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                let key = id.to_string();
                let liked = if s.liked_ids.remove(&key) {
                    s.live_liked_tracks.retain(|t| t.video_id != key);
                    false
                } else {
                    s.liked_ids.insert(key.clone());
                    if let Some(track) = s.find_track(&key)
                        && !s.live_liked_tracks.iter().any(|t| t.video_id == key)
                    {
                        s.live_liked_tracks.insert(0, track);
                    }
                    true
                };
                if s.is_authenticated && !s.preview_enabled {
                    let _ = c.cmd_tx.send(AppCommand::SetTrackLiked {
                        video_id: key,
                        liked,
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_like_now(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.now_track.clone() {
                    let id = track.video_id.clone();
                    let liked = if s.liked_ids.remove(&id) {
                        s.live_liked_tracks.retain(|t| t.video_id != id);
                        false
                    } else {
                        s.liked_ids.insert(id.clone());
                        if !s.live_liked_tracks.iter().any(|t| t.video_id == id) {
                            s.live_liked_tracks.insert(0, track);
                        }
                        true
                    };
                    if s.is_authenticated && !s.preview_enabled {
                        let _ = c.cmd_tx.send(AppCommand::SetTrackLiked {
                            video_id: id,
                            liked,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_download_track(move |id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if !s.preview_enabled
                    && let Some(track) = s.find_track(id.as_str())
                {
                    s.download_status = format!("Queued offline download: {}...", track.title);
                    let _ = c.cmd_tx.send(AppCommand::DownloadTrack { track });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_download_now(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if !s.preview_enabled
                    && let Some(track) = s.now_track.clone()
                {
                    s.download_status = format!("Queued offline download: {}...", track.title);
                    let _ = c.cmd_tx.send(AppCommand::DownloadTrack { track });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_remove_download(move |id| {
        if let Some(app) = weak.upgrade() {
            let _ = c.cmd_tx.send(AppCommand::RemoveDownload {
                video_id: id.to_string(),
            });
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_all_liked(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                let tracks: Vec<Track> = if s.preview_enabled {
                    s.placeholder_catalog()
                        .tracks
                        .iter()
                        .map(|(t, _)| t.clone())
                        .collect()
                } else {
                    s.live_liked_tracks.clone()
                };
                if let Some(first) = s.play_track_list(tracks, 0)
                    && !s.preview_enabled
                {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                    if let Some(next_id) = s.next_queue_video_id() {
                        let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_library_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.library_page = s.library_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_library_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.library_page = s.library_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_library_pl_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.library_pl_page = s.library_pl_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_library_pl_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.library_pl_page = s.library_pl_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_play_all_downloads(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                let tracks: Vec<Track> = s.downloads.iter().map(|d| d.to_track()).collect();
                if let Some(first) = s.play_track_list(tracks, 0) {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_downloads_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.downloads_page = s.downloads_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_downloads_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.downloads_page = s.downloads_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_shelf_card(move |card_id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.preview_enabled {
                    let mood = s
                        .placeholder_catalog()
                        .cards
                        .iter()
                        .find(|(card, _)| card.id == card_id.as_str())
                        .map(|(_, m)| m.clone())
                        .unwrap_or_default();
                    let tracks: Vec<Track> =
                        filter_placeholder_by_mood(&s.placeholder_catalog().tracks, &mood)
                            .into_iter()
                            .cloned()
                            .collect();
                    if s.play_track_list(tracks, 0).is_some() {
                        app.set_right_drawer(SharedString::from("queue"));
                    }
                } else {
                    s.status_notice = "Loading collection tracks...".to_string();
                    let _ = c.cmd_tx.send(AppCommand::OpenCollection {
                        browse_id: card_id.to_string(),
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_playlist(move |pl_id| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.preview_enabled {
                    let mood = s
                        .placeholder_catalog()
                        .playlists
                        .iter()
                        .find(|p| p.id == pl_id.as_str())
                        .map(|p| p.mood.clone())
                        .unwrap_or_default();
                    let tracks: Vec<Track> =
                        filter_placeholder_by_mood(&s.placeholder_catalog().tracks, &mood)
                            .into_iter()
                            .cloned()
                            .collect();
                    if s.play_track_list(tracks, 0).is_some() {
                        app.set_right_drawer(SharedString::from("queue"));
                    }
                } else {
                    s.status_notice = "Loading playlist tracks...".to_string();
                    let _ = c.cmd_tx.send(AppCommand::OpenCollection {
                        browse_id: pl_id.to_string(),
                    });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_play_pause(move || {
        if let Some(app) = weak.upgrade() {
            let changed = {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.now_track.clone() {
                    s.is_playing = !s.is_playing;
                    if !s.preview_enabled {
                        if s.is_playing {
                            if s.stream_active {
                                let _ = c.cmd_tx.send(AppCommand::AudioResume);
                            } else {
                                s.stream_active = true;
                                s.set_buffering(true);
                                s.status_notice.clear();
                                let start_at_secs = s.elapsed_secs as f32;
                                if start_at_secs > 1.0 {
                                    s.seek_hold_until = Some(
                                        std::time::Instant::now()
                                            + std::time::Duration::from_millis(900),
                                    );
                                }
                                let _ = c.cmd_tx.send(AppCommand::PlayTrackAt {
                                    track,
                                    start_at_secs,
                                });
                                if let Some(next_id) = s.next_queue_video_id() {
                                    let _ = c
                                        .cmd_tx
                                        .send(AppCommand::PrefetchTrack { video_id: next_id });
                                }
                                if let Some(seed) = s.take_autoplay_seed_if_needed() {
                                    let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                                        seed_video_id: seed,
                                    });
                                }
                            }
                        } else {
                            let _ = c.cmd_tx.send(AppCommand::AudioPause);
                        }
                    }
                    true
                } else {
                    false
                }
            };
            if changed {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_prev_track(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.step_queue(-1)
                    && !s.preview_enabled
                {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_next_track(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(track) = s.step_queue(1)
                    && !s.preview_enabled
                {
                    let _ = c.cmd_tx.send(AppCommand::PlayTrack { track });
                    if let Some(next_id) = s.next_queue_video_id() {
                        let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                    }
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: seed,
                        });
                    }
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_shuffle(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.queue.toggle_shuffle();
                if !s.preview_enabled
                    && let Some(next_id) = s.next_queue_video_id()
                {
                    let _ = c.cmd_tx.send(AppCommand::PrefetchTrack { video_id: next_id });
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_cycle_repeat(move || {
        if let Some(app) = weak.upgrade() {
            c.state.borrow_mut().queue.cycle_repeat();
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_remove_queue_item(move |id| {
        if let Some(app) = weak.upgrade() {
            let removed = {
                let mut s = c.state.borrow_mut();
                if s.queue.remove_by_id(id.as_str()) {
                    if let Some(seed) = s.take_autoplay_seed_if_needed() {
                        let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                            seed_video_id: seed,
                        });
                    }
                    true
                } else {
                    false
                }
            };
            if removed {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_clear_upcoming_queue(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.queue.clear_upcoming();
                s.queue_page = 1;
                s.autoplay_inflight_seed = None;
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_queue_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.queue_page = s.queue_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_queue_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.queue_page = s.queue_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_seek_by_secs(move |delta| {
        if let Some(app) = weak.upgrade() {
            let updated = {
                let mut s = c.state.borrow_mut();
                let dur = s
                    .live_duration_secs
                    .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
                if let Some(dur) = dur.filter(|&d| d > 0) {
                    let target_secs = (i64::from(s.elapsed_secs) + i64::from(delta))
                        .clamp(0, i64::from(dur)) as u32;
                    let r = (target_secs as f32 / dur as f32).clamp(0.0, 1.0);
                    s.progress_ratio = r;
                    s.elapsed_secs = target_secs;
                    s.elapsed_ms = u64::from(target_secs) * 1000;
                    s.seek_hold_until =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(900));
                    if !s.preview_enabled {
                        let _ = c.cmd_tx.send(AppCommand::AudioSeek(r));
                    }
                    true
                } else {
                    false
                }
            };
            if updated {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_seek_to(move |ratio| {
        if let Some(app) = weak.upgrade() {
            let updated = {
                let mut s = c.state.borrow_mut();
                if s.now_track.is_some() {
                    let r = ratio.clamp(0.0, 1.0);
                    s.progress_ratio = r;
                    s.seek_hold_until =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(900));
                    if let Some(dur) = s.live_duration_secs.or_else(|| {
                        s.now_track.as_ref().and_then(|t| t.duration_secs)
                    }) {
                        let secs_f32 = r * dur as f32;
                        s.elapsed_ms = (secs_f32 * 1000.0).round() as u64;
                        s.elapsed_secs = secs_f32.round() as u32;
                    }
                    if !s.preview_enabled {
                        let _ = c.cmd_tx.send(AppCommand::AudioSeek(r));
                    }
                    true
                } else {
                    false
                }
            };
            if updated {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_preview_volume(move |ratio| {
        if let Some(app) = weak.upgrade() {
            let (vol, muted) = {
                let mut s = c.state.borrow_mut();
                s.config.volume = ratio.clamp(0.0, 1.0);
                s.muted = s.config.volume <= 0.001;
                let _ = c.cmd_tx.send(AppCommand::AudioVolume {
                    volume: s.config.volume,
                    muted: s.muted,
                });
                (s.config.volume, s.muted)
            };
            app.set_volume_ratio(vol);
            app.set_muted(muted);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_volume(move |ratio| {
        if let Some(app) = weak.upgrade() {
            let (vol, muted) = {
                let mut s = c.state.borrow_mut();
                s.config.volume = ratio.clamp(0.0, 1.0);
                s.muted = s.config.volume <= 0.001;
                let _ = c.cmd_tx.send(AppCommand::AudioVolume {
                    volume: s.config.volume,
                    muted: s.muted,
                });
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(s.config.clone()));
                (s.config.volume, s.muted)
            };
            app.set_volume_ratio(vol);
            app.set_muted(muted);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_mute(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.muted = !s.muted;
                let _ = c.cmd_tx.send(AppCommand::AudioVolume {
                    volume: s.config.volume,
                    muted: s.muted,
                });
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_select_lyric_line(move |line_id| {
        if let Some(app) = weak.upgrade() {
            let updated = {
                let mut s = c.state.borrow_mut();
                let duration = s
                    .live_duration_secs
                    .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
                let target_ms = match &s.lyrics_state {
                    LyricsState::Synced { lines, .. } => usize::try_from(line_id)
                        .ok()
                        .and_then(|idx| lines.get(idx))
                        .and_then(|l| l.timestamp_ms),
                    _ => None,
                };
                if let (Some(duration), Some(ts_ms)) = (duration.filter(|&d| d > 0), target_ms) {
                    let r = (ts_ms as f32 / (duration as f32 * 1000.0)).clamp(0.0, 1.0);
                    s.progress_ratio = r;
                    s.seek_hold_until =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(900));
                    s.elapsed_ms = ts_ms;
                    s.elapsed_secs = (ts_ms / 1000) as u32;
                    if !s.preview_enabled {
                        let _ = c.cmd_tx.send(AppCommand::AudioSeek(r));
                    }
                    true
                } else {
                    false
                }
            };
            if updated {
                c.sync(&app);
            }
        }
    });
}
