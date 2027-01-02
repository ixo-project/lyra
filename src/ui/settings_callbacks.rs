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
use crate::ui::{AppWindow, AutoVibeRuleItem, dispatch_refresh};

const SETTINGS_TABS: [(&str, &str); 14] = [
    ("playback", "playback autoplay radio hls stream audio crossfade overlap transition auto vibe game app trigger playlist auto duck volume ducking mic discord call voice meeting"),
    ("lyrics", "lyrics autoscroll synced instrumental dots romaji pinyin romanize"),
    ("themes", "themes dark light mode night paper color"),
    ("appearance", "appearance glass frosted transparency sidebar rail topbar layout dynamic cover color cat paw icons app icon pack kuro ginger classic mascot sharp hd thumbnails smooth scroll scrolling low end device"),
    ("island", "island dynamic floating docked notch nyanko kuro theme preset cyber pulse deck vinyl turntable spin minimal cinema preview glass solid frosted clear transparency opacity blur mica acrylic smart auto hide game fullscreen overlay hotkey shortcut alt tilde click through track peek snap position"),
    ("account", "account google login sign in channel youtube cookies browser"),
    ("connections", "connections spotify apple music playlist transfer import export csv m3u"),
    ("discord", "discord rpc rich presence paused hide details logo status app name client id"),
    ("general", "general tray close minimize preview placeholder"),
    ("downloads", "downloads yt-dlp ffmpeg offline m4a path"),
    ("shortcuts", "keyboard shortcuts hotkey space seek mute queue lyrics"),
    ("about", "about version lyra rust slint info update whats new changelog channel"),
    ("pet", "desktop pet nyanko companion cat roam corner sleep vibe click through kuro ginger mochi"),
    ("remote", "phone remote qr code scan wifi lan mobile control port token"),
];

fn sync_remote_settings_ui(app: &AppWindow, ctx: &UiCtx, render_qr: bool) {
    let (enabled, port, token) = {
        let s = ctx.state.borrow();
        (
            s.config.remote_enabled,
            s.config.remote_port,
            s.config.remote_token.clone(),
        )
    };
    let remote = ctx.remote.borrow();
    let running = remote.is_running();
    let active_port = remote.bound_port().unwrap_or(port);
    let pairing_url = remote.pairing_url(&token).unwrap_or_default();
    let display_url = remote.display_address().unwrap_or_default();
    let clients = remote.connected_clients_count();
    let status = if let Some(err) = remote.last_error() {
        err.to_string()
    } else if !enabled {
        "Disabled".to_string()
    } else if running {
        if clients == 0 {
            "Listening on local Wi-Fi (waiting for scan)".to_string()
        } else if clients == 1 {
            "Listening on local Wi-Fi (1 phone connected)".to_string()
        } else {
            format!("Listening on local Wi-Fi ({clients} phones connected)")
        }
    } else {
        "Starting local server...".to_string()
    };
    drop(remote);

    let (fw_hint, fw_cmd) = if enabled && running {
        crate::integrations::remote::detect_firewall_hint(active_port)
    } else {
        (String::new(), String::new())
    };
    app.set_remote_enabled(enabled);
    app.set_remote_running(running);
    app.set_remote_url(SharedString::from(&display_url));
    app.set_remote_status(SharedString::from(status));
    app.set_remote_firewall_hint(SharedString::from(fw_hint));
    app.set_remote_firewall_cmd(SharedString::from(fw_cmd));
    app.set_remote_port_text(SharedString::from(active_port.to_string()));

    if render_qr && enabled && running && !pairing_url.is_empty() {
        if let Some(img) = crate::integrations::qr::render_qr_slint_image(&pairing_url, 196) {
            app.set_remote_qr_image(img);
            app.set_has_remote_qr(true);
        } else {
            app.set_has_remote_qr(false);
            app.set_remote_qr_image(Image::default());
        }
    } else {
        app.set_has_remote_qr(false);
        app.set_remote_qr_image(Image::default());
    }
}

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
            let scale = app.window().scale_factor().max(1.0);
            crate::ui::cat_assets::load_icon_pack_previews(&app, scale);
            app.set_settings_open(true);
            c.sync(&app);
        }
    });

    let preview_timer: Rc<RefCell<Option<slint::Timer>>> = Rc::new(RefCell::new(None));
    let preview_spin: Rc<std::cell::Cell<f32>> = Rc::new(std::cell::Cell::new(0.0));
    let preview_wave: Rc<std::cell::Cell<i32>> = Rc::new(std::cell::Cell::new(0));
    let pet_preview_timer: Rc<RefCell<Option<slint::Timer>>> = Rc::new(RefCell::new(None));
    let pet_preview_step: Rc<std::cell::Cell<i32>> = Rc::new(std::cell::Cell::new(0));
    let remote_status_timer: Rc<RefCell<Option<slint::Timer>>> = Rc::new(RefCell::new(None));

    let weak = app.as_weak();
    let c = ctx.clone();
    let pt_close = Rc::clone(&preview_timer);
    let pet_pt_close = Rc::clone(&pet_preview_timer);
    let rem_t_close = Rc::clone(&remote_status_timer);
    app.on_close_settings_modal(move || {
        *pt_close.borrow_mut() = None;
        *pet_pt_close.borrow_mut() = None;
        *rem_t_close.borrow_mut() = None;
        if let Some(app) = weak.upgrade() {
            app.set_has_island_preview_vinyl_cover(false);
            app.set_island_preview_vinyl_cover(Image::default());
            app.set_has_remote_qr(false);
            app.set_remote_qr_image(Image::default());
            crate::ui::cat_assets::clear_icon_pack_previews(&app);
            app.set_settings_open(false);
            c.sync(&app);
            crate::core::mem::trim_heap_now();
            slint::Timer::single_shot(Duration::from_millis(160), || {
                crate::core::mem::trim_heap_now();
            });
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    let rem_t = Rc::clone(&remote_status_timer);
    app.on_remote_tab_active(move |active| {
        if !active {
            *rem_t.borrow_mut() = None;
            if let Some(app) = weak.upgrade() {
                app.set_has_remote_qr(false);
                app.set_remote_qr_image(Image::default());
            }
            return;
        }
        if let Some(app) = weak.upgrade() {
            sync_remote_settings_ui(&app, &c, true);
        }
        if rem_t.borrow().is_some() {
            return;
        }
        let timer = slint::Timer::default();
        let w_tick = weak.clone();
        let c_tick = c.clone();
        let rt_self = Rc::downgrade(&rem_t);
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(2),
            move || {
                let Some(app) = w_tick.upgrade() else {
                    if let Some(slot) = rt_self.upgrade() {
                        *slot.borrow_mut() = None;
                    }
                    return;
                };
                if !app.get_settings_open() || app.get_settings_tab() != "remote" {
                    if let Some(slot) = rt_self.upgrade() {
                        *slot.borrow_mut() = None;
                    }
                    app.set_has_remote_qr(false);
                    app.set_remote_qr_image(Image::default());
                    return;
                }
                let running = c_tick.remote.borrow().is_running();
                let active_port = c_tick
                    .remote
                    .borrow()
                    .bound_port()
                    .unwrap_or_else(|| c_tick.state.borrow().config.remote_port);
                let clients = c_tick.remote.borrow().connected_clients_count();
                let err = c_tick.remote.borrow().last_error().map(ToString::to_string);
                let enabled = c_tick.state.borrow().config.remote_enabled;
                let status = if let Some(e) = err {
                    e
                } else if !enabled {
                    "Disabled".to_string()
                } else if running {
                    if clients == 0 {
                        "Listening on local Wi-Fi (waiting for scan)".to_string()
                    } else if clients == 1 {
                        "Listening on local Wi-Fi (1 phone connected)".to_string()
                    } else {
                        format!("Listening on local Wi-Fi ({clients} phones connected)")
                    }
                } else {
                    "Starting local server...".to_string()
                };
                let (fw_hint, fw_cmd) = if enabled && running && clients == 0 {
                    crate::integrations::remote::detect_firewall_hint(active_port)
                } else {
                    (String::new(), String::new())
                };
                app.set_remote_running(running);
                app.set_remote_status(SharedString::from(status));
                app.set_remote_firewall_hint(SharedString::from(fw_hint));
                app.set_remote_firewall_cmd(SharedString::from(fw_cmd));
            },
        );
        *rem_t.borrow_mut() = Some(timer);
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_remote_enabled(move || {
        if let Some(app) = weak.upgrade() {
            let (enabled, port, token) = {
                let mut s = c.state.borrow_mut();
                s.config.remote_enabled = !s.config.remote_enabled;
                if s.config.remote_enabled && s.config.remote_token.trim().is_empty() {
                    s.config.remote_token =
                        crate::integrations::remote::generate_pairing_token();
                }
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                (
                    s.config.remote_enabled,
                    s.config.remote_port,
                    s.config.remote_token.clone(),
                )
            };
            c.remote.borrow_mut().sync(enabled, port, &token);
            if enabled {
                let s = c.state.borrow();
                crate::ui::sync_remote_snapshot(&c.remote, &s, &c.img_cache.borrow(), &app);
            }
            let show_qr = app.get_settings_open() && app.get_settings_tab() == "remote";
            sync_remote_settings_ui(&app, &c, show_qr);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_copy_remote_url(move || {
        if weak.upgrade().is_some() {
            let token = c.state.borrow().config.remote_token.clone();
            if let Some(url) = c.remote.borrow().pairing_url(&token) {
                let _ = c.cmd_tx.send(AppCommand::CopyToClipboard {
                    text: url,
                    label: "Phone Remote URL".to_string(),
                });
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_copy_remote_firewall_cmd(move || {
        if let Some(app) = weak.upgrade() {
            let cmd = app.get_remote_firewall_cmd().to_string();
            if !cmd.trim().is_empty() {
                let _ = c.cmd_tx.send(AppCommand::CopyToClipboard {
                    text: cmd,
                    label: "Firewall command".to_string(),
                });
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_regenerate_remote_token(move || {
        if let Some(app) = weak.upgrade() {
            let (enabled, port, token) = {
                let mut s = c.state.borrow_mut();
                s.config.remote_token =
                    crate::integrations::remote::generate_pairing_token();
                s.status_notice =
                    "Generated a new Phone Remote QR token. Previous phones must re-scan."
                        .to_string();
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                (
                    s.config.remote_enabled,
                    s.config.remote_port,
                    s.config.remote_token.clone(),
                )
            };
            c.remote.borrow_mut().sync(enabled, port, &token);
            let show_qr = app.get_settings_open() && app.get_settings_tab() == "remote";
            sync_remote_settings_ui(&app, &c, show_qr);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_save_remote_port(move |raw| {
        if let Some(app) = weak.upgrade() {
            let parsed = raw
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|&p| p >= 1024)
                .unwrap_or(crate::integrations::remote::DEFAULT_REMOTE_PORT);
            let (enabled, token) = {
                let mut s = c.state.borrow_mut();
                s.config.remote_port = parsed;
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                (s.config.remote_enabled, s.config.remote_token.clone())
            };
            c.remote.borrow_mut().sync(enabled, parsed, &token);
            if enabled {
                let s = c.state.borrow();
                crate::ui::sync_remote_snapshot(&c.remote, &s, &c.img_cache.borrow(), &app);
            }
            let show_qr = app.get_settings_open() && app.get_settings_tab() == "remote";
            sync_remote_settings_ui(&app, &c, show_qr);
        }
    });

    let weak = app.as_weak();
    let pet_pt = Rc::clone(&pet_preview_timer);
    let pet_step_ref = Rc::clone(&pet_preview_step);
    app.on_pet_preview_active(move |active| {
        if !active {
            *pet_pt.borrow_mut() = None;
            return;
        }
        if pet_pt.borrow().is_some() {
            return;
        }
        let timer = slint::Timer::default();
        let w_tick = weak.clone();
        let st_tick = Rc::clone(&pet_step_ref);
        let pt_self = Rc::downgrade(&pet_pt);
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(220),
            move || {
                let Some(app) = w_tick.upgrade() else {
                    if let Some(slot) = pt_self.upgrade() {
                        *slot.borrow_mut() = None;
                    }
                    return;
                };
                if !app.get_settings_open() || app.get_settings_tab() != "pet" {
                    if let Some(slot) = pt_self.upgrade() {
                        *slot.borrow_mut() = None;
                    }
                    return;
                }
                let next = st_tick.get().wrapping_add(1);
                st_tick.set(next);
                app.set_pet_preview_step(next);
            },
        );
        *pet_pt.borrow_mut() = Some(timer);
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
    app.on_set_crossfade_secs(move |secs| {
        if let Some(app) = weak.upgrade() {
            let normalized =
                crate::core::config::normalize_crossfade_secs(secs.clamp(0, 5) as u8);
            let mut s = c.state.borrow_mut();
            s.config.crossfade_secs = normalized;
            app.set_crossfade_secs(i32::from(normalized));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_auto_vibe_enabled(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.auto_vibe_enabled = !s.config.auto_vibe_enabled;
            app.set_auto_vibe_enabled(s.config.auto_vibe_enabled);
            if !s.config.auto_vibe_enabled {
                s.auto_vibe_active_app.clear();
                app.set_auto_vibe_active_app(SharedString::from(""));
            }
            let (_, pl_title) = s.current_auto_vibe_draft_playlist();
            app.set_auto_vibe_draft_playlist_title(SharedString::from(pl_title));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_auto_vibe_cycle_playlist(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            let count = s.auto_vibe_playlist_choices().len().max(1);
            s.auto_vibe_draft_playlist_idx = (s.auto_vibe_draft_playlist_idx + 1) % count;
            let (_, title) = s.current_auto_vibe_draft_playlist();
            app.set_auto_vibe_draft_playlist_title(SharedString::from(title));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_auto_vibe_toggle_draft_shuffle(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.auto_vibe_draft_shuffle = !s.auto_vibe_draft_shuffle;
            app.set_auto_vibe_draft_shuffle(s.auto_vibe_draft_shuffle);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_auto_vibe_use_active_app(move || {
        if let Some(app) = weak.upgrade() {
            let label = {
                let s = c.state.borrow();
                if !s.auto_vibe_active_app.is_empty() {
                    s.auto_vibe_active_app.clone()
                } else {
                    crate::integrations::auto_vibe::detect_active_app_label()
                }
            };
            if !label.is_empty() && !label.eq_ignore_ascii_case("lyra") {
                app.set_auto_vibe_draft_app(SharedString::from(label));
            } else {
                app.set_settings_saved_note(SharedString::from(
                    "Focus another app or type a keyword like valorant, cs2, or code.",
                ));
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_auto_vibe_add_rule(move |app_kw| {
        if let Some(app) = weak.upgrade() {
            let needle = app_kw.trim().to_string();
            if needle.is_empty() {
                return;
            }
            let mut s = c.state.borrow_mut();
            let (playlist_id, playlist_title) = s.current_auto_vibe_draft_playlist();
            let shuffle = s.auto_vibe_draft_shuffle;
            if let Some(existing) = s
                .config
                .auto_vibe_rules
                .iter_mut()
                .find(|r| r.app_match.eq_ignore_ascii_case(&needle))
            {
                existing.playlist_id = playlist_id;
                existing.playlist_title = playlist_title;
                existing.shuffle = shuffle;
            } else if s.config.auto_vibe_rules.len() < 24 {
                s.config.auto_vibe_rules.push(crate::core::config::AutoVibeRule {
                    app_match: needle,
                    playlist_id,
                    playlist_title,
                    shuffle,
                });
            }
            let items: Vec<AutoVibeRuleItem> = s
                .config
                .auto_vibe_rules
                .iter()
                .map(|r| AutoVibeRuleItem {
                    app_match: SharedString::from(&r.app_match),
                    playlist_id: SharedString::from(&r.playlist_id),
                    playlist_title: SharedString::from(&r.playlist_title),
                    shuffle: r.shuffle,
                })
                .collect();
            app.set_auto_vibe_rules(slint::ModelRc::new(slint::VecModel::from(items)));
            app.set_auto_vibe_draft_app(SharedString::from(""));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_auto_vibe_remove_rule(move |idx| {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            let i = idx as usize;
            if i < s.config.auto_vibe_rules.len() {
                s.config.auto_vibe_rules.remove(i);
                let items: Vec<AutoVibeRuleItem> = s
                    .config
                    .auto_vibe_rules
                    .iter()
                    .map(|r| AutoVibeRuleItem {
                        app_match: SharedString::from(&r.app_match),
                        playlist_id: SharedString::from(&r.playlist_id),
                        playlist_title: SharedString::from(&r.playlist_title),
                        shuffle: r.shuffle,
                    })
                    .collect();
                app.set_auto_vibe_rules(slint::ModelRc::new(slint::VecModel::from(items)));
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_auto_duck_enabled(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.auto_duck_enabled = !s.config.auto_duck_enabled;
            app.set_auto_duck_enabled(s.config.auto_duck_enabled);
            if !s.config.auto_duck_enabled {
                app.set_auto_duck_active(false);
                app.set_auto_duck_source(SharedString::from(""));
            }
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_auto_duck_level(move |level| {
        if let Some(app) = weak.upgrade() {
            let clamped = crate::core::config::clamp_auto_duck_level(level);
            let mut s = c.state.borrow_mut();
            s.config.auto_duck_level = clamped;
            app.set_auto_duck_level(clamped);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_auto_duck_mode(move |mode| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::core::config::normalize_auto_duck_mode(&mode);
            let mut s = c.state.borrow_mut();
            s.config.auto_duck_mode = normalized.clone();
            app.set_auto_duck_mode(SharedString::from(&normalized));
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
    app.on_set_app_icon_pack(move |pack| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::core::config::normalize_app_icon_pack(&pack);
            {
                let mut s = c.state.borrow_mut();
                s.config.app_icon_pack = normalized.clone();
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            }
            app.set_app_icon_pack(SharedString::from(&normalized));
            let scale = app.window().scale_factor().max(1.0);
            crate::ui::cat_assets::load_cat_assets(&app, scale, &normalized);
            c.tray.set_icon_pack(&normalized);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_island_enabled(move || {
        if let Some(app) = weak.upgrade() {
            let (enabled, spec) = {
                let mut s = c.state.borrow_mut();
                s.config.island_enabled = !s.config.island_enabled;
                app.set_island_enabled(s.config.island_enabled);
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                (s.config.island_enabled, s.config.island_hotkey.clone())
            };
            c.hotkey.borrow_mut().sync(&spec, enabled);
            if !enabled {
                c.island.borrow_mut().destroy();
            }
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
    app.on_set_island_game_mode(move |mode| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::core::config::normalize_island_game_mode(&mode);
            let mut s = c.state.borrow_mut();
            s.config.island_game_mode = normalized.clone();
            app.set_island_game_mode(SharedString::from(&normalized));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_island_hotkey(move |spec| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::integrations::hotkey::normalize_island_hotkey(&spec);
            let enabled = {
                let mut s = c.state.borrow_mut();
                s.config.island_hotkey = normalized.clone();
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                s.config.island_enabled
            };
            app.set_island_hotkey(SharedString::from(&normalized));
            app.set_island_hotkey_label(SharedString::from(
                crate::integrations::hotkey::format_hotkey_label(&normalized),
            ));
            app.set_island_hyprland_bind(SharedString::from(
                crate::integrations::hotkey::format_hyprland_bind(&normalized),
            ));
            c.hotkey.borrow_mut().sync(&normalized, enabled);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_capture_island_hotkey(move |key_text, alt, ctrl, shift, meta| {
        if let Some(app) = weak.upgrade() {
            if let Some(normalized) = crate::integrations::hotkey::capture_slint_key_combo(
                key_text.as_str(),
                alt,
                ctrl,
                shift,
                meta,
            ) {
                let enabled = {
                    let mut s = c.state.borrow_mut();
                    s.config.island_hotkey = normalized.clone();
                    let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                    s.config.island_enabled
                };
                app.set_island_hotkey(SharedString::from(&normalized));
                app.set_island_hotkey_label(SharedString::from(
                    crate::integrations::hotkey::format_hotkey_label(&normalized),
                ));
                app.set_island_hyprland_bind(SharedString::from(
                    crate::integrations::hotkey::format_hyprland_bind(&normalized),
                ));
                c.hotkey.borrow_mut().sync(&normalized, enabled);
            } else {
                c.state.borrow_mut().status_notice =
                    "Use a modifier + key (or F1-F12). Alt+F4 and Alt+Tab are reserved."
                        .to_string();
                c.sync(&app);
            }
        }
    });

    let c = ctx.clone();
    app.on_copy_island_hyprland_bind(move || {
        let bind = crate::integrations::hotkey::format_hyprland_bind(
            &c.state.borrow().config.island_hotkey,
        );
        let _ = c.cmd_tx.send(AppCommand::CopyToClipboard {
            text: bind,
            label: "Hyprland bind".to_string(),
        });
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_test_island_peek(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            if !s.config.island_enabled {
                s.config.island_enabled = true;
                app.set_island_enabled(true);
                let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
                let spec = s.config.island_hotkey.clone();
                c.hotkey.borrow_mut().sync(&spec, true);
            }
            crate::ui::island::toggle_manual_summon(
                &c.island,
                &mut s,
                &c.cmd_tx,
                &c.island_sink,
            );
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_island_track_peek(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.island_track_peek = !s.config.island_track_peek;
            app.set_island_track_peek(s.config.island_track_peek);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_island_game_click_through(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.island_game_click_through = !s.config.island_game_click_through;
            app.set_island_game_click_through(s.config.island_game_click_through);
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
    app.on_set_island_scale(move |scale| {
        if let Some(app) = weak.upgrade() {
            let clamped = crate::core::config::clamp_island_scale(scale);
            let mut s = c.state.borrow_mut();
            s.config.island_scale = clamped;
            app.set_island_scale(clamped);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            if c.island.borrow().is_visible() {
                crate::ui::island::sync_island(&c.island, &mut s, &c.cmd_tx, &c.island_sink);
            }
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
    app.on_toggle_pet_enabled(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.pet_enabled = !s.config.pet_enabled;
            app.set_pet_enabled(s.config.pet_enabled);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            crate::ui::pet::sync_desktop_pet(&c.pet, &s, &c.pet_sink);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_pet_coat(move |coat| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::core::config::normalize_pet_coat(&coat);
            let mut s = c.state.borrow_mut();
            s.config.pet_coat = normalized.clone();
            app.set_pet_coat(SharedString::from(&normalized));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            crate::ui::pet::sync_desktop_pet(&c.pet, &s, &c.pet_sink);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_pet_mode(move |mode| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::core::config::normalize_pet_mode(&mode);
            let mut s = c.state.borrow_mut();
            s.config.pet_mode = normalized.clone();
            app.set_pet_mode(SharedString::from(&normalized));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            crate::ui::pet::sync_desktop_pet(&c.pet, &s, &c.pet_sink);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_pet_corner(move |corner| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::core::config::normalize_pet_corner(&corner);
            let mut s = c.state.borrow_mut();
            s.config.pet_corner = normalized.clone();
            app.set_pet_corner(SharedString::from(&normalized));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            crate::ui::pet::sync_desktop_pet(&c.pet, &s, &c.pet_sink);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_pet_size(move |sz| {
        if let Some(app) = weak.upgrade() {
            let normalized = crate::core::config::normalize_pet_size(&sz);
            let mut s = c.state.borrow_mut();
            s.config.pet_size = normalized.clone();
            app.set_pet_size(SharedString::from(&normalized));
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            crate::ui::pet::sync_desktop_pet(&c.pet, &s, &c.pet_sink);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_pet_hide_in_games(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.pet_hide_in_games = !s.config.pet_hide_in_games;
            app.set_pet_hide_in_games(s.config.pet_hide_in_games);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            crate::ui::pet::sync_desktop_pet(&c.pet, &s, &c.pet_sink);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_pet_click_through(move || {
        if let Some(app) = weak.upgrade() {
            let mut s = c.state.borrow_mut();
            s.config.pet_click_through = !s.config.pet_click_through;
            app.set_pet_click_through(s.config.pet_click_through);
            let _ = c.cmd_tx.send(AppCommand::UpdateConfig(Box::new(s.config.clone())));
            crate::ui::pet::sync_desktop_pet(&c.pet, &s, &c.pet_sink);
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
            let mut should_quit = false;
            {
                let mut s = c.state.borrow_mut();
                if s.update_installing {
                    return;
                }
                if s.update_ready_to_restart {
                    if s.restart_after_exit.is_none()
                        && let Ok(exe) = std::env::current_exe()
                    {
                        let cleaned = exe
                            .to_string_lossy()
                            .strip_suffix(" (deleted)")
                            .map(std::path::PathBuf::from)
                            .unwrap_or(exe);
                        s.restart_after_exit = Some(cleaned);
                    }
                    crate::core::session::SavedSession::save_or_clear(
                        s.snapshot_session().as_ref(),
                    );
                    let _ = c.cmd_tx.send(AppCommand::AudioStop);
                    should_quit = true;
                } else if let Some(info) = s.pending_update.clone() {
                    match &info.delivery {
                        crate::core::updater::UpdateDeliveryMode::SystemPackageManualDownload {
                            notice,
                        } => {
                            s.update_status_note = notice.clone();
                            s.status_notice = notice.clone();
                            s.whats_new_open = false;
                            let _ = c
                                .cmd_tx
                                .send(AppCommand::OpenExternalUrl(info.release_url.clone()));
                        }
                        crate::core::updater::UpdateDeliveryMode::SystemPackageReady { .. } => {
                            let _ = c.cmd_tx.send(AppCommand::InstallUpdate(Box::new(info)));
                        }
                        _ => {
                            s.update_installing = true;
                            s.update_download_progress = 0.04;
                            s.update_status_note =
                                format!("Downloading Lyra {}...", info.version);
                            let _ = c.cmd_tx.send(AppCommand::InstallUpdate(Box::new(info)));
                        }
                    }
                }
            }
            if should_quit {
                let _ = slint::quit_event_loop();
                return;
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
                s.whats_new_for_update = s.pending_update.is_some() || s.update_ready_to_restart;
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
