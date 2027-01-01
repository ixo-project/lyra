use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Image, Model, SharedString};

use crate::core::AppCommand;
use crate::core::config::{
    DEFAULT_DISCORD_CLIENT_ID, DEFAULT_DISCORD_CUSTOM_APP_NAME, DEFAULT_DISCORD_LOGO_URL,
};
use crate::integrations::discord_rpc::DiscordRpcConfig;
use crate::lyrics::LyricsState;
use crate::ui::callbacks::UiCtx;
use crate::ui::{AppWindow, dispatch_refresh};

const SETTINGS_TABS: [(&str, &str); 12] = [
    ("playback", "playback autoplay radio hls stream audio"),
    ("lyrics", "lyrics autoscroll synced instrumental dots romaji pinyin romanize"),
    ("themes", "themes dark light mode night paper color"),
    ("appearance", "appearance glass frosted transparency sidebar rail topbar layout dynamic cover color cat paw icons sharp hd thumbnails smooth scroll scrolling low end device"),
    ("island", "island dynamic floating docked notch nyanko kuro theme preset cyber pulse deck vinyl turntable spin minimal cinema preview glass solid frosted clear transparency opacity blur mica acrylic smart auto hide game fullscreen peek snap position"),
    ("account", "account google login sign in channel youtube cookies browser"),
    ("connections", "connections spotify apple music playlist transfer import export csv m3u"),
    ("discord", "discord rpc rich presence paused hide details logo status app name client id"),
    ("general", "general tray close minimize preview placeholder"),
    ("downloads", "downloads yt-dlp ffmpeg offline m4a path"),
    ("shortcuts", "keyboard shortcuts hotkey space seek mute queue lyrics"),
    ("about", "about version lyra rust slint info update whats new changelog channel"),
];

pub(super) fn wire_settings(app: &AppWindow, ctx: &UiCtx) {
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_settings_modal(move |tab| {
        if let Some(app) = weak.upgrade() {
            let trimmed = tab.trim();
            if !trimmed.is_empty() {
                app.set_settings_tab(SharedString::from(trimmed));
            }
            app.set_settings_search(SharedString::from(""));
            for idx in 0..SETTINGS_TABS.len() {
                c.models.settings_tab_vis.set_row_data(idx, true);
            }
            app.set_settings_open(true);
            c.sync(&app);
        }
    });

    let preview_timer: Rc<RefCell<Option<slint::Timer>>> = Rc::new(RefCell::new(None));
    let preview_spin: Rc<std::cell::Cell<f32>> = Rc::new(std::cell::Cell::new(0.0));
    let preview_wave: Rc<std::cell::Cell<i32>> = Rc::new(std::cell::Cell::new(0));

    let weak = app.as_weak();
    let c = ctx.clone();
    let pt_close = Rc::clone(&preview_timer);
    app.on_close_settings_modal(move || {
        *pt_close.borrow_mut() = None;
        if let Some(app) = weak.upgrade() {
            app.set_has_island_preview_vinyl_cover(false);
            app.set_island_preview_vinyl_cover(Image::default());
            app.set_settings_open(false);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    let pt_preview = Rc::clone(&preview_timer);
    let spin_ref = Rc::clone(&preview_spin);
    let wave_ref = Rc::clone(&preview_wave);
    app.on_island_preview_active(move |active| {
        if !active {
            *pt_preview.borrow_mut() = None;
            if let Some(app) = weak.upgrade() {
                app.set_has_island_preview_vinyl_cover(false);
                app.set_island_preview_vinyl_cover(Image::default());
            }
            return;
        }
        if pt_preview.borrow().is_some() {
            return;
        }
        let timer = slint::Timer::default();
        let w_tick = weak.clone();
        let c_tick = c.clone();
        let s_tick = Rc::clone(&spin_ref);
        let wv_tick = Rc::clone(&wave_ref);
        let pt_self = Rc::downgrade(&pt_preview);
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(55),
            move || {
                let Some(app) = w_tick.upgrade() else {
                    if let Some(slot) = pt_self.upgrade() {
                        *slot.borrow_mut() = None;
                    }
                    return;
                };
                if !app.get_settings_open() || app.get_settings_tab() != "island" {
                    if let Some(slot) = pt_self.upgrade() {
                        *slot.borrow_mut() = None;
                    }
                    app.set_has_island_preview_vinyl_cover(false);
                    app.set_island_preview_vinyl_cover(Image::default());
                    return;
                }
                let theme = c_tick.state.borrow().config.island_theme.clone();
                let next_wave = wv_tick.get().wrapping_add(1);
                wv_tick.set(next_wave);
                app.set_island_preview_wave_tick(next_wave);

                if theme == "vinyl" {
                    let next_deg = (s_tick.get() + 5.5) % 360.0;
                    s_tick.set(next_deg);
                    app.set_island_preview_spin_deg(next_deg);
                    let vinyl_img = if app.get_now_has_cover()
                        && let Some(buf) = app.get_now_cover().to_rgba8()
                    {
                        crate::ui::island::render_rotated_vinyl_image(
                            Some((buf.width(), buf.height(), buf.as_bytes())),
                            64,
                            next_deg,
                        )
                    } else {
                        crate::ui::island::render_rotated_vinyl_image(None, 64, next_deg)
                    };
                    app.set_island_preview_vinyl_cover(vinyl_img);
                    app.set_has_island_preview_vinyl_cover(true);
                } else if app.get_has_island_preview_vinyl_cover() {
                    app.set_has_island_preview_vinyl_cover(false);
                    app.set_island_preview_vinyl_cover(Image::default());
                }
            },
        );
        *pt_preview.borrow_mut() = Some(timer);
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_filter_settings(move |query| {
        if let Some(app) = weak.upgrade() {
            let q = query.trim().to_ascii_lowercase();
            let current = app.get_settings_tab().to_string();
            let mut first_match: Option<&str> = None;
            let mut current_visible = false;

            for (idx, (id, keywords)) in SETTINGS_TABS.iter().enumerate() {
                let matched = q.is_empty() || keywords.contains(&q);
                c.models.settings_tab_vis.set_row_data(idx, matched);
                if matched {
                    if first_match.is_none() {
                        first_match = Some(*id);
                    }
                    if *id == current {
                        current_visible = true;
                    }
                }
            }
            if !current_visible
                && let Some(target) = first_match
            {
                app.set_settings_tab(SharedString::from(target));
            }
        }
    });
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_sidebar(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            let next_layout = if s.config.nav_layout == "rail" {
                "sidebar"
            } else {
                "rail"
            };
            s.config.nav_layout = next_layout.to_string();
            s.config.sidebar_collapsed = next_layout == "rail";
            app.set_nav_layout(SharedString::from(next_layout));
            app.set_sidebar_collapsed(s.config.sidebar_collapsed);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_nav_layout(move |mode| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::core::config::normalize_nav_layout(&mode);
            let mut s = c.state.borrow_mut();
            s.config.nav_layout = normalized.clone();
            s.config.sidebar_collapsed = normalized == "rail";
            app.set_nav_layout(SharedString::from(&normalized));
            app.set_sidebar_collapsed(s.config.sidebar_collapsed);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_dark_mode(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.config.dark_mode = !s.config.dark_mode;
                app.set_dark_mode(s.config.dark_mode);
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_glass_mode(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.config.glass_mode = !s.config.glass_mode;
                app.set_glass_mode(s.config.glass_mode);
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_dynamic_color(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.config.dynamic_color = !s.config.dynamic_color;
                app.set_dynamic_color(s.config.dynamic_color);
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_cat_icons(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.cat_icons = !s.config.cat_icons;
            app.set_cat_icons(s.config.cat_icons);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_hq_thumbnails(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.config.hq_thumbnails = !s.config.hq_thumbnails;
                app.set_hq_thumbnails(s.config.hq_thumbnails);
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            }
            {
                let mut cache = c.img_cache.borrow_mut();
                cache.evict_card_thumbs();
                cache.evict_large_covers();
                cache.clear_failures();
            }
            crate::core::mem::trim_heap_now();
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_smooth_scrolling(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.smooth_scrolling = !s.config.smooth_scrolling;
            app.set_smooth_scrolling(s.config.smooth_scrolling);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_autoplay(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.autoplay_enabled = !s.config.autoplay_enabled;
            app.set_autoplay_enabled(s.config.autoplay_enabled);
            if s.config.autoplay_enabled
                && let Some(seed) = s.take_autoplay_seed_if_needed()
            {
                let _ = c.cmd_tx.send(AppCommand::LoadAutoplayRadio {
                    seed_video_id: seed,
                });
            }
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_prefer_hls(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.prefer_hls = !s.config.prefer_hls;
            app.set_prefer_hls(s.config.prefer_hls);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_lyrics_autoscroll(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.lyrics_autoscroll = !s.config.lyrics_autoscroll;
            app.set_lyrics_autoscroll(s.config.lyrics_autoscroll);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_lyrics_instrumental(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.config.lyrics_show_instrumental = !s.config.lyrics_show_instrumental;
                app.set_lyrics_show_instrumental(s.config.lyrics_show_instrumental);
                s.last_active_lyric_idx = None;
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_lyrics_romanize(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.config.lyrics_romanize = !s.config.lyrics_romanize;
                app.set_lyrics_romanize(s.config.lyrics_romanize);
                s.last_active_lyric_idx = None;
                if s.config.lyrics_romanize {
                    let lyrics_visible =
                        s.history.current() == "lyrics" || app.get_right_drawer() == "lyrics";
                    if lyrics_visible {
                        crate::ui::maybe_request_lyrics_romanization(&mut s, &c.cmd_tx);
                    }
                } else {
                    s.romanize_loading = false;
                }
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_close_to_tray(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.close_to_tray = !s.config.close_to_tray;
            app.set_close_to_tray(s.config.close_to_tray);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_island_enabled(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.island_enabled = !s.config.island_enabled;
            app.set_island_enabled(s.config.island_enabled);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_island_floating(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.island_floating = !s.config.island_floating;
            app.set_island_floating(s.config.island_floating);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_island_smart_hide(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.island_smart_hide = !s.config.island_smart_hide;
            app.set_island_smart_hide(s.config.island_smart_hide);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_island_auto_hide_paused(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.island_auto_hide_paused = !s.config.island_auto_hide_paused;
            app.set_island_auto_hide_paused(s.config.island_auto_hide_paused);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_island_position(move |pos| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::core::config::normalize_island_position(&pos);
            let mut s = c.state.borrow_mut();
            s.config.island_position = normalized.clone();
            app.set_island_position(SharedString::from(&normalized));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_island_theme(move |theme| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::core::config::normalize_island_theme(&theme);
            let mut s = c.state.borrow_mut();
            s.config.island_theme = normalized.clone();
            app.set_island_theme(SharedString::from(&normalized));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_island_glass_style(move |style| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::core::config::normalize_island_glass_style(&style);
            let mut s = c.state.borrow_mut();
            s.config.island_glass_style = normalized.clone();
            app.set_island_glass_style(SharedString::from(&normalized));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_island_opacity(move |opacity| {
        if let Some(app) = weak.upgrade() {
            let clamped = crate::core::config::clamp_island_opacity(opacity);
            let mut s = c.state.borrow_mut();
            s.config.island_opacity = clamped;
            app.set_island_opacity(clamped);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_island_blur_mode(move |mode| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::core::config::normalize_island_blur_mode(&mode);
            let mut s = c.state.borrow_mut();
            s.config.island_blur_mode = normalized.clone();
            app.set_island_blur_mode(SharedString::from(&normalized));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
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
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_select_cookie_browser(move |browser| {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.cookies_from_browser = browser.trim().to_string();
            app.set_cookies_from_browser(SharedString::from(&s.config.cookies_from_browser));
            s.auth_status_note = "Checking cookies...".to_string();
            app.set_auth_status_note(SharedString::from(&s.auth_status_note));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_start_google_login(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.google_login_busy {
                    return;
                }
                s.google_login_busy = true;
                s.auth_status_note =
                    "Opening Google sign-in window... Complete sign-in and wait for music.youtube.com."
                        .to_string();
            }
            let _ = c.cmd_tx.send(AppCommand::StartGoogleLogin);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_sign_out_account(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.google_login_busy = false;
                s.config.cookies_from_browser.clear();
                s.config.cookies_file.clear();
                s.config.account_page_id.clear();
                app.set_cookies_from_browser(SharedString::from(""));
                app.set_cookies_file(SharedString::from(""));
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                let _ = c.cmd_tx.send(AppCommand::SignOutAccount);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_select_account_channel(move |page_id| {
        if let Some(app) = weak.upgrade() {
            let pid = page_id.trim().to_string();
            {
                let mut s = c.state.borrow_mut();
                s.config.account_page_id = pid.clone();
                s.auth_status_note = "Switching YouTube channel...".to_string();
                s.library_state = "loading".to_string();
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                let _ = c
                    .cmd_tx
                    .send(AppCommand::SelectAccountChannel { page_id: pid });
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_save_cookies(move |browser, file_or_raw| {
        if let Some(app) = weak.upgrade() {
            let br = browser.trim().to_string();
            let raw = file_or_raw.trim().to_string();
            {
                let mut s = c.state.borrow_mut();
                s.config.cookies_from_browser = br.clone();
                s.auth_status_note = "Verifying YouTube Music cookies...".to_string();
                app.set_cookies_from_browser(SharedString::from(&br));
                app.set_auth_status_note(SharedString::from(&s.auth_status_note));
            }
            let _ = c.cmd_tx.send(AppCommand::SaveCookieInput {
                raw_cookie_or_path: raw,
                browser: br,
            });
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_refresh_auth(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.auth_status_note = "Refreshing account cookies...".to_string();
            }
            let _ = c.cmd_tx.send(AppCommand::RefreshAuth);
            c.sync(&app);
        }
    });

    // Discord Rich Presence callbacks (instant apply + live preview sync)
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_discord_rpc(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.discord_rpc_enabled = !s.config.discord_rpc_enabled;
            app.set_discord_rpc_enabled(s.config.discord_rpc_enabled);
            c.discord
                .borrow_mut()
                .update_config(DiscordRpcConfig::from_app_config(&s.config));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_discord_show_paused(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.discord_show_paused = !s.config.discord_show_paused;
            app.set_discord_show_paused(s.config.discord_show_paused);
            c.discord
                .borrow_mut()
                .update_config(DiscordRpcConfig::from_app_config(&s.config));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_discord_hide_details(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.discord_hide_details = !s.config.discord_hide_details;
            app.set_discord_hide_details(s.config.discord_hide_details);
            c.discord
                .borrow_mut()
                .update_config(DiscordRpcConfig::from_app_config(&s.config));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_discord_show_logo(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.discord_show_logo = !s.config.discord_show_logo;
            app.set_discord_show_logo(s.config.discord_show_logo);
            c.discord
                .borrow_mut()
                .update_config(DiscordRpcConfig::from_app_config(&s.config));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_save_discord_logo_url(move |url| {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            let trimmed = url.trim();
            s.config.discord_logo_url = if trimmed.is_empty() {
                DEFAULT_DISCORD_LOGO_URL.to_string()
            } else {
                trimmed.to_string()
            };
            app.set_discord_logo_url(SharedString::from(&s.config.discord_logo_url));
            c.discord
                .borrow_mut()
                .update_config(DiscordRpcConfig::from_app_config(&s.config));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_discord_show_button(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.discord_show_button = !s.config.discord_show_button;
            app.set_discord_show_button(s.config.discord_show_button);
            c.discord
                .borrow_mut()
                .update_config(DiscordRpcConfig::from_app_config(&s.config));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_discord_app_name_mode(move |mode| {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.discord_app_name_mode = mode.trim().to_string();
            app.set_discord_app_name_mode(SharedString::from(&s.config.discord_app_name_mode));
            c.discord
                .borrow_mut()
                .update_config(DiscordRpcConfig::from_app_config(&s.config));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_save_discord_custom_app_name(move |name| {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            let trimmed = name.trim();
            s.config.discord_custom_app_name = if trimmed.is_empty() {
                DEFAULT_DISCORD_CUSTOM_APP_NAME.to_string()
            } else {
                trimmed.to_string()
            };
            app.set_discord_custom_app_name(SharedString::from(
                &s.config.discord_custom_app_name,
            ));
            c.discord
                .borrow_mut()
                .update_config(DiscordRpcConfig::from_app_config(&s.config));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_discord_status_text(move |mode| {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.discord_status_text = mode.trim().to_string();
            app.set_discord_status_text(SharedString::from(&s.config.discord_status_text));
            c.discord
                .borrow_mut()
                .update_config(DiscordRpcConfig::from_app_config(&s.config));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_save_discord_client_id(move |client_id| {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            let trimmed = client_id.trim();
            s.config.discord_client_id = if trimmed.is_empty() {
                DEFAULT_DISCORD_CLIENT_ID.to_string()
            } else {
                trimmed.to_string()
            };
            app.set_discord_client_id(SharedString::from(&s.config.discord_client_id));
            c.discord
                .borrow_mut()
                .update_config(DiscordRpcConfig::from_app_config(&s.config));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_reset_discord_settings(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.reset_discord_defaults();
            app.set_discord_rpc_enabled(s.config.discord_rpc_enabled);
            app.set_discord_show_paused(s.config.discord_show_paused);
            app.set_discord_hide_details(s.config.discord_hide_details);
            app.set_discord_show_logo(s.config.discord_show_logo);
            app.set_discord_logo_url(SharedString::from(&s.config.discord_logo_url));
            app.set_discord_show_button(s.config.discord_show_button);
            app.set_discord_app_name_mode(SharedString::from(&s.config.discord_app_name_mode));
            app.set_discord_custom_app_name(SharedString::from(
                &s.config.discord_custom_app_name,
            ));
            app.set_discord_status_text(SharedString::from(&s.config.discord_status_text));
            app.set_discord_client_id(SharedString::from(&s.config.discord_client_id));
            c.discord
                .borrow_mut()
                .update_config(DiscordRpcConfig::from_app_config(&s.config));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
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
                    s.lyrics_loaded_video_id.clear();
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

    // --- Auto-Update & What's New callbacks ---
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_auto_check_updates(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.auto_check_updates = !s.config.auto_check_updates;
            app.set_auto_check_updates(s.config.auto_check_updates);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_update_channel(move |ch| {
        if let Some(app) = weak.upgrade() {
            let norm = crate::core::updater::normalize_update_channel(&ch);
            {
                let mut s = c.state.borrow_mut();
                if s.config.update_channel == norm {
                    return;
                }
                s.config.update_channel = norm.clone();
                s.pending_update = None;
                s.update_status_note = format!("Switched to {norm} channel. Checking...");
                s.update_checking = true;
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                let _ = c.cmd_tx.send(AppCommand::CheckForUpdates {
                    channel: norm,
                    manual: false,
                });
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_check_for_updates(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.update_checking || s.update_installing {
                    return;
                }
                s.update_checking = true;
                s.update_status_note = "Checking GitHub Releases...".to_string();
                let ch = s.config.update_channel.clone();
                let _ = c.cmd_tx.send(AppCommand::CheckForUpdates {
                    channel: ch,
                    manual: true,
                });
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_install_update(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.update_installing {
                    return;
                }
                if let Some(info) = s.pending_update.clone() {
                    s.update_installing = true;
                    s.update_download_progress = 0.04;
                    s.update_status_note = format!("Downloading Lyra {}...", info.version);
                    let _ = c.cmd_tx.send(AppCommand::InstallUpdate(Box::new(info)));
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_whats_new(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.whats_new_for_update = s.pending_update.is_some();
                s.whats_new_open = true;
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_close_whats_new(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.update_installing {
                    return;
                }
                s.whats_new_open = false;
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_releases_page(move || {
        if weak.upgrade().is_some() {
            let url = c
                .state
                .borrow()
                .pending_update
                .as_ref()
                .map(|u| u.release_url.clone())
                .unwrap_or_else(|| crate::core::updater::RELEASES_PAGE_URL.to_string());
            let _ = c.cmd_tx.send(AppCommand::OpenExternalUrl(url));
        }
    });
}
