use slint::{ComponentHandle, SharedString};

use crate::core::AppCommand;
use crate::ui::AppWindow;
use crate::ui::callbacks::UiCtx;

fn open_inspector_for_row(app: &AppWindow, ctx: &UiCtx, row_idx: usize) {
    let default_query = {
        let mut s = ctx.state.borrow_mut();
        s.inspect_row_index = Some(row_idx);
        s.inspect_searching = false;
        if let Some(row) = s
            .transfer_session
            .as_ref()
            .and_then(|sess| sess.rows.get(row_idx))
        {
            s.inspect_tab = if row.is_doubtful() {
                "review".to_string()
            } else {
                "matched".to_string()
            };
        }
        s.transfer_session
            .as_ref()
            .and_then(|sess| sess.rows.get(row_idx))
            .map(|r| {
                if r.source.artists.is_empty() {
                    r.source.title.clone()
                } else {
                    format!("{} {}", r.source.title, r.source.primary_artist())
                }
            })
            .unwrap_or_default()
    };
    app.set_inspect_custom_query(SharedString::from(&default_query));
    ctx.sync(app);
}

fn advance_inspector_or_close(app: &AppWindow, ctx: &UiCtx, current_idx: usize) {
    let next_idx = {
        let s = ctx.state.borrow();
        s.transfer_session.as_ref().and_then(|sess| {
            let remaining = sess.unreviewed_doubtful_indices();
            remaining
                .iter()
                .copied()
                .find(|&idx| idx > current_idx)
                .or_else(|| remaining.first().copied())
        })
    };
    if let Some(next) = next_idx {
        open_inspector_for_row(app, ctx, next);
    } else {
        {
            let mut s = ctx.state.borrow_mut();
            s.inspect_row_index = None;
            s.inspect_searching = false;
        }
        ctx.sync(app);
    }
}

pub(super) fn wire_transfer(app: &AppWindow, ctx: &UiCtx) {
    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_start_spotify_login(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.spotify_login_busy {
                    return;
                }
                s.spotify_login_busy = true;
                s.transfer_message =
                    "Opening Spotify sign-in window... Complete sign-in and wait for open.spotify.com."
                        .to_string();
            }
            let _ = c.cmd_tx.send(AppCommand::StartSpotifyLogin);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_connect_spotify_sp_dc(move |raw| {
        if let Some(app) = weak.upgrade() {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            {
                let mut s = c.state.borrow_mut();
                if s.spotify_login_busy {
                    return;
                }
                s.spotify_login_busy = true;
                s.transfer_message = "Connecting Spotify with sp_dc cookie...".to_string();
            }
            let _ = c
                .cmd_tx
                .send(AppCommand::ConnectSpotifySpDc { sp_dc: trimmed });
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_sign_out_spotify(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.spotify_signed_in = false;
                s.spotify_login_busy = false;
                s.spotify_account_name.clear();
                s.spotify_playlists.clear();
                s.spotify_pl_page = 1;
                s.selected_spotify_id.clear();
            }
            let _ = c.cmd_tx.send(AppCommand::SignOutSpotify);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_select_spotify_playlist(move |pl_id| {
        if let Some(app) = weak.upgrade() {
            let id = pl_id.trim().to_string();
            let current_name = app.get_transfer_playlist_name().to_string();
            let next_name = {
                let mut s = c.state.borrow_mut();
                if s.selected_spotify_id == id {
                    s.selected_spotify_id.clear();
                    s.maybe_autofill_transfer_name(&current_name, "")
                } else {
                    s.selected_spotify_id = id.clone();
                    if id.eq_ignore_ascii_case("spotify:liked") {
                        s.transfer_destination = "liked".to_string();
                    } else if s.transfer_destination == "liked" {
                        s.transfer_destination = "playlist".to_string();
                    }
                    let picked = s
                        .spotify_playlists
                        .iter()
                        .find(|p| p.id == id)
                        .map(|p| p.name.clone())
                        .unwrap_or_default();
                    s.maybe_autofill_transfer_name(&current_name, &picked)
                }
            };
            if let Some(name) = next_name {
                app.set_transfer_playlist_name(SharedString::from(name));
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_refresh_spotify_library(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.spotify_login_busy {
                    return;
                }
                s.spotify_login_busy = true;
                s.transfer_message = "Syncing Spotify playlists...".to_string();
            }
            let _ = c.cmd_tx.send(AppCommand::RefreshSpotifyLibrary);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_spotify_pl_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.spotify_pl_page = s.spotify_pl_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_spotify_pl_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.spotify_pl_page = s.spotify_pl_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_transfer_studio(move |input| {
        if let Some(app) = weak.upgrade() {
            app.set_settings_open(false);
            let trimmed = input.trim().to_string();
            {
                let mut s = c.state.borrow_mut();
                s.history.navigate("transfer");
                if !trimmed.is_empty() {
                    s.transfer_status = "matching".to_string();
                    s.transfer_message.clear();
                    s.transfer_current_song.clear();
                    s.transfer_done = 0;
                    s.transfer_total = 0;
                    s.transfer_session = None;
                    s.inspect_row_index = None;
                    s.created_playlist_id.clear();
                    s.transfer_page = 1;
                }
            }
            if !trimmed.is_empty() {
                app.set_transfer_input(SharedString::from(&trimmed));
                let _ = c
                    .cmd_tx
                    .send(AppCommand::StartPlaylistTransfer { input: trimmed });
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_start_playlist_transfer(move |input| {
        if let Some(app) = weak.upgrade() {
            let trimmed = input.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            {
                let mut s = c.state.borrow_mut();
                s.transfer_status = "matching".to_string();
                s.transfer_message.clear();
                s.transfer_current_song.clear();
                s.transfer_done = 0;
                s.transfer_total = 0;
                s.transfer_session = None;
                s.inspect_row_index = None;
                s.created_playlist_id.clear();
                s.transfer_page = 1;
                if trimmed.eq_ignore_ascii_case("spotify:liked") {
                    s.transfer_destination = "liked".to_string();
                }
            }
            let _ = c
                .cmd_tx
                .send(AppCommand::StartPlaylistTransfer { input: trimmed });
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_cancel_playlist_transfer(move || {
        if let Some(app) = weak.upgrade() {
            let _ = c.cmd_tx.send(AppCommand::CancelPlaylistTransfer);
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_clear_playlist_transfer(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.transfer_session = None;
                s.transfer_status = "idle".to_string();
                s.transfer_message.clear();
                s.transfer_current_song.clear();
                s.transfer_done = 0;
                s.transfer_total = 0;
                s.transfer_page = 1;
                s.transfer_autofilled_name = None;
                s.selected_spotify_id.clear();
                s.inspect_row_index = None;
                s.inspect_tab = "review".to_string();
                s.inspect_list_page = 1;
                s.inspect_searching = false;
                s.created_playlist_id.clear();
            }
            app.set_transfer_input(SharedString::from(""));
            app.set_transfer_playlist_name(SharedString::from(""));
            app.set_inspect_custom_query(SharedString::from(""));
            crate::core::mem::trim_heap();
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_transfer_filter(move |flt| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.transfer_filter = flt.to_string();
                s.transfer_page = 1;
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_transfer_destination(move |dest| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if s.transfer_status == "committing" || s.transfer_status == "done" {
                    return;
                }
                s.transfer_destination = dest.to_string();
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_transfer_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.transfer_page = s.transfer_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_transfer_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.transfer_page = s.transfer_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_toggle_transfer_row(move |row_idx| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(session) = s.transfer_session.as_mut()
                    && let Ok(idx) = usize::try_from(row_idx)
                    && let Some(row) = session.rows.get_mut(idx)
                    && !row.candidates.is_empty()
                {
                    row.included = !row.included;
                    session.recompute_duplicates();
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_preview_transfer_track(move |video_id| {
        if let Some(app) = weak.upgrade() {
            let vid = video_id.trim();
            if vid.is_empty() {
                return;
            }
            let preview_track = {
                let s = c.state.borrow();
                s.find_transfer_track(vid)
            };
            if let Some(track) = preview_track {
                {
                    let mut s = c.state.borrow_mut();
                    s.select_track(track.clone());
                }
                let _ = c.cmd_tx.send(AppCommand::PlayTrack { track });
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_transfer_inspector(move |row_idx| {
        if let Some(app) = weak.upgrade()
            && let Ok(idx) = usize::try_from(row_idx)
        {
            open_inspector_for_row(&app, &c, idx);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_start_doubtful_review(move || {
        if let Some(app) = weak.upgrade() {
            let first = {
                let s = c.state.borrow();
                s.transfer_session
                    .as_ref()
                    .and_then(|sess| sess.unreviewed_doubtful_indices().first().copied())
            };
            if let Some(idx) = first {
                open_inspector_for_row(&app, &c, idx);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_close_transfer_inspector(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.inspect_row_index = None;
                s.inspect_searching = false;
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_set_inspect_tab(move |tab| {
        if let Some(app) = weak.upgrade() {
            let tab_str = tab.to_string();
            let first_row = {
                let mut s = c.state.borrow_mut();
                s.inspect_tab = tab_str.clone();
                s.inspect_list_page = 1;
                s.transfer_session.as_ref().and_then(|sess| {
                    sess.rows
                        .iter()
                        .find(|r| {
                            if tab_str == "matched" {
                                !r.is_doubtful()
                            } else {
                                r.is_doubtful()
                            }
                        })
                        .map(|r| r.index)
                })
            };
            if let Some(idx) = first_row {
                open_inspector_for_row(&app, &c, idx);
            } else {
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_inspect_list_prev_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.inspect_list_page = s.inspect_list_page.saturating_sub(1).max(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_inspect_list_next_page(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                s.inspect_list_page = s.inspect_list_page.saturating_add(1);
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_select_inspect_candidate(move |cand_idx| {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(row_idx) = s.inspect_row_index
                    && let Ok(ci) = usize::try_from(cand_idx)
                    && let Some(session) = s.transfer_session.as_mut()
                    && let Some(row) = session.rows.get_mut(row_idx)
                    && ci < row.candidates.len()
                {
                    row.selected_idx = ci;
                    row.included = true;
                    session.recompute_duplicates();
                }
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_search_inspect_custom(move |query| {
        if let Some(app) = weak.upgrade() {
            let q = query.trim().to_string();
            if q.is_empty() {
                return;
            }
            let payload = {
                let mut s = c.state.borrow_mut();
                let Some(row_idx) = s.inspect_row_index else {
                    return;
                };
                let Some(src) = s
                    .transfer_session
                    .as_ref()
                    .and_then(|sess| sess.rows.get(row_idx))
                    .map(|r| r.source.clone())
                else {
                    return;
                };
                s.inspect_searching = true;
                (row_idx, src)
            };
            let _ = c.cmd_tx.send(AppCommand::SearchTransferCustomCandidate {
                row_index: payload.0,
                source: payload.1,
                query: q,
            });
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_confirm_inspect_row(move || {
        if let Some(app) = weak.upgrade() {
            let current_idx = {
                let mut s = c.state.borrow_mut();
                let Some(idx) = s.inspect_row_index else {
                    return;
                };
                if let Some(session) = s.transfer_session.as_mut()
                    && let Some(row) = session.rows.get_mut(idx)
                {
                    row.reviewed = true;
                    if !row.candidates.is_empty() {
                        row.included = true;
                    }
                    session.recompute_duplicates();
                }
                idx
            };
            advance_inspector_or_close(&app, &c, current_idx);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_skip_inspect_row(move || {
        if let Some(app) = weak.upgrade() {
            let current_idx = {
                let mut s = c.state.borrow_mut();
                let Some(idx) = s.inspect_row_index else {
                    return;
                };
                if let Some(session) = s.transfer_session.as_mut()
                    && let Some(row) = session.rows.get_mut(idx)
                {
                    row.included = false;
                    row.reviewed = true;
                    session.recompute_duplicates();
                }
                idx
            };
            advance_inspector_or_close(&app, &c, current_idx);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_keep_rest_doubtful(move || {
        if let Some(app) = weak.upgrade() {
            {
                let mut s = c.state.borrow_mut();
                if let Some(session) = s.transfer_session.as_mut() {
                    for row in &mut session.rows {
                        if row.is_doubtful() {
                            row.reviewed = true;
                        }
                    }
                    session.recompute_duplicates();
                }
                s.inspect_row_index = None;
                s.inspect_searching = false;
            }
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_commit_playlist_transfer(move |playlist_name, destination| {
        if let Some(app) = weak.upgrade() {
            {
                let s = c.state.borrow();
                if s.transfer_status == "committing" || s.transfer_status == "done" {
                    return;
                }
            }
            let dest = destination.trim().to_string();
            if dest == "queue" {
                let tracks = {
                    let s = c.state.borrow();
                    s.transfer_session
                        .as_ref()
                        .map(|sess| sess.selected_tracks())
                        .unwrap_or_default()
                };
                if !tracks.is_empty() {
                    let count = tracks.len();
                    let first = {
                        let mut s = c.state.borrow_mut();
                        s.transfer_status = "done".to_string();
                        s.transfer_message = format!("Loaded {count} matched songs into Queue.");
                        s.play_track_list(tracks, 0)
                    };
                    if let Some(first) = first {
                        app.set_right_drawer(SharedString::from("queue"));
                        let _ = c.cmd_tx.send(AppCommand::PlayTrack { track: first });
                    }
                    c.sync(&app);
                }
                return;
            }

            let (title, video_ids) = {
                let mut s = c.state.borrow_mut();
                let ids = s
                    .transfer_session
                    .as_ref()
                    .map(|sess| sess.selected_video_ids())
                    .unwrap_or_default();
                let fallback_title = s
                    .transfer_session
                    .as_ref()
                    .map(|sess| sess.playlist_title.clone())
                    .unwrap_or_else(|| "Imported Playlist".to_string());
                let final_title = if playlist_name.trim().is_empty() {
                    fallback_title
                } else {
                    playlist_name.trim().to_string()
                };
                if !ids.is_empty() {
                    s.transfer_status = "committing".to_string();
                    s.created_playlist_id.clear();
                    s.transfer_message = if dest == "liked" {
                        format!("Adding {} songs to Liked Music...", ids.len())
                    } else {
                        format!("Creating private playlist \"{final_title}\"...")
                    };
                }
                (final_title, ids)
            };
            if !video_ids.is_empty() {
                let _ = c.cmd_tx.send(AppCommand::CommitPlaylistTransfer {
                    title,
                    destination: dest,
                    video_ids,
                });
                c.sync(&app);
            }
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_open_created_playlist(move |pl_id| {
        if let Some(app) = weak.upgrade() {
            let trimmed = pl_id.trim();
            if trimmed.is_empty() {
                return;
            }
            let browse_id = if trimmed.starts_with("VL") {
                trimmed.to_string()
            } else {
                format!("VL{trimmed}")
            };
            {
                let mut s = c.state.borrow_mut();
                s.status_notice.clear();
                s.collection_browse_id = browse_id.clone();
                s.collection_state = "loading".to_string();
                s.collection_error.clear();
                s.collection_filter.clear();
                s.collection_page = 1;
                s.live_collection = None;
                s.live_collection_suggestions.clear();
                s.collection_suggestions_loading = false;
                s.history.navigate("collection");
            }
            let _ = c.cmd_tx.send(AppCommand::OpenCollection { browse_id });
            c.sync(&app);
        }
    });

    let weak = app.as_weak();
    let c = ctx.clone();
    app.on_export_liked_csv(move || {
        if let Some(app) = weak.upgrade() {
            let (name, tracks) = {
                let s = c.state.borrow();
                if !s.live_liked_tracks.is_empty() {
                    ("Lyra_Liked_Music".to_string(), s.live_liked_tracks.clone())
                } else if !s.queue.items().is_empty() {
                    ("Lyra_Queue".to_string(), s.queue.items().to_vec())
                } else {
                    ("Lyra_Playlist".to_string(), Vec::new())
                }
            };
            if tracks.is_empty() {
                c.state.borrow_mut().status_notice =
                    "No Liked Music or Queue tracks available to export yet.".to_string();
                c.sync(&app);
                return;
            }
            let _ = c.cmd_tx.send(AppCommand::ExportTracksCsv { name, tracks });
        }
    });
}
