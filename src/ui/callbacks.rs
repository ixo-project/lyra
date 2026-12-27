use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, SharedString};
use tokio::sync::mpsc::UnboundedSender;

use crate::core::AppCommand;
use crate::innertube::{SearchFilter, Track};
use crate::integrations::media_controls::MediaControlsBridge;
use crate::lyrics::LyricsState;
use crate::ui::state::{ShellState, filter_placeholder_by_mood};
use crate::ui::{AppWindow, UiImageCache, UiModels, dispatch_refresh, sync_ui};

#[derive(Clone)]
struct UiCtx {
    state: Rc<RefCell<ShellState>>,
    img_cache: Rc<RefCell<UiImageCache>>,
    models: Rc<UiModels>,
    media: Rc<RefCell<Option<MediaControlsBridge>>>,
    cmd_tx: UnboundedSender<AppCommand>,
}

impl UiCtx {
    fn sync(&self, app: &AppWindow) {
        sync_ui(
            &mut self.state.borrow_mut(),
            &mut self.img_cache.borrow_mut(),
            &self.models,
            &mut self.media.borrow_mut(),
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
    cmd_tx: UnboundedSender<AppCommand>,
) {
    let ctx = UiCtx {
        state,
        img_cache,
        models,
        media,
        cmd_tx,
    };
    wire_navigation(app, &ctx);
    wire_settings_and_search(app, &ctx);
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

fn wire_settings_and_search(app: &AppWindow, ctx: &UiCtx) {
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_sidebar(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.sidebar_collapsed = !s.config.sidebar_collapsed;
            app.set_sidebar_collapsed(s.config.sidebar_collapsed);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(s.config.clone()));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_dark_mode(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.dark_mode = !s.config.dark_mode;
            app.set_dark_mode(s.config.dark_mode);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(s.config.clone()));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_glass_mode(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.glass_mode = !s.config.glass_mode;
            app.set_glass_mode(s.config.glass_mode);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(s.config.clone()));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_save_yt_dlp_path(move |path| {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            let trimmed = path.trim();
            s.config.yt_dlp_path = if trimmed.is_empty() {
                "yt-dlp".to_string()
            } else {
                trimmed.to_string()
            };
            app.set_yt_dlp_path(SharedString::from(&s.config.yt_dlp_path));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(s.config.clone()));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_select_cookie_browser(move |browser| {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.cookies_from_browser = browser.trim().to_string();
            app.set_cookies_from_browser(SharedString::from(&s.config.cookies_from_browser));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(s.config.clone()));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_save_cookies(move |browser, file| {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.cookies_from_browser = browser.trim().to_string();
            s.config.cookies_file = file.trim().to_string();
            app.set_cookies_from_browser(SharedString::from(&s.config.cookies_from_browser));
            app.set_cookies_file(SharedString::from(&s.config.cookies_file));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(s.config.clone()));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_submit_search(move |query| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.submitted_query = query.trim().to_string();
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

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_preview_placeholders(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.preview_enabled = !s.preview_enabled;
                s.mixes_page = 1;
                s.listen_page = 1;
                let _ = c.cmd_tx.send(AppCommand::AudioStop);
                if !s.preview_enabled {
                    s.queue.clear_all();
                    s.now_track = None;
                    s.lyrics_state = LyricsState::Idle;
                    s.last_active_lyric_idx = None;
                    s.autoplay_inflight_seed = None;
                    s.is_playing = false;
                    s.set_buffering(false);
                    s.stream_active = false;
                    s.progress_ratio = 0.0;
                    s.elapsed_ms = 0;
                    s.elapsed_secs = 0;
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
                    filter_placeholder_by_mood(&s.placeholder.tracks, &s.active_mood)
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
                if !s.liked_ids.remove(&key) {
                    s.liked_ids.insert(key);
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
                if let Some(id) = s.now_track.as_ref().map(|t| t.video_id.clone())
                    && !s.liked_ids.remove(&id)
                {
                    s.liked_ids.insert(id);
                }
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
                        .placeholder
                        .cards
                        .iter()
                        .find(|(card, _)| card.id == card_id.as_str())
                        .map(|(_, m)| m.clone())
                        .unwrap_or_default();
                    let tracks: Vec<Track> = filter_placeholder_by_mood(&s.placeholder.tracks, &mood)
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
                let mood = s
                    .placeholder
                    .playlists
                    .iter()
                    .find(|p| p.id == pl_id.as_str())
                    .map(|p| p.mood.clone())
                    .unwrap_or_default();
                let tracks: Vec<Track> = filter_placeholder_by_mood(&s.placeholder.tracks, &mood)
                    .into_iter()
                    .cloned()
                    .collect();
                if s.play_track_list(tracks, 0).is_some() {
                    app.set_right_drawer(SharedString::from("queue"));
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
                                let _ = c.cmd_tx.send(AppCommand::PlayTrack { track });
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
                s.autoplay_inflight_seed = None;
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
    app.on_set_volume(move |ratio| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.config.volume = ratio.clamp(0.0, 1.0);
                s.muted = s.config.volume <= 0.001;
                let _ = c.cmd_tx.send(AppCommand::AudioVolume {
                    volume: s.config.volume,
                    muted: s.muted,
                });
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(s.config.clone()));
            }
            c.sync(&app);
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
