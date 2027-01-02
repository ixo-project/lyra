//! Lazy, zero-idle-RAM controller for the Interactive Nyanko Floating Island ("Lyra Island")
//! and native OS frosted-glass backdrop effects (Windows 11 DWM Mica/Acrylic & Hyprland blur).
//!
//! Smart Auto-Hide guarantees (when `config.island_smart_hide == true`):
//! - Empty Desktop -> Island shown normally (`364x46` compact pill -> `476x176` hover expand).
//! - Regular App focused -> Island auto-hides & frees framebuffer; moving cursor to the snapped
//!   top/bottom screen edge peeks the Island cleanly for 1.8 s so you can hover-expand it.
//! - Fullscreen Game / Video -> 100% suppressed (no hover peek, zero interference while gaming).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{
    Color, ComponentHandle, Image, PhysicalPosition, PhysicalSize, Rgba8Pixel, SharedPixelBuffer,
    SharedString,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::core::AppCommand;
use crate::lyrics::LyricsState;
use crate::lyrics::lrc::{LYRIC_TIMING_LEAD_MS, active_line_index, active_line_progress};
use crate::ui::island_platform::{
    IslandSurfaceLayout, NativeIslandHandle, create_island_window_with_native_surface,
};
use crate::ui::state::{ShellState, format_secs};
use crate::ui::thumbnails::{DecodedThumb, ThumbSize, derive_dynamic_palette};
use crate::ui::LyraIslandWindow;

pub const COMPACT_WIDTH: f32 = 364.0;
pub const COMPACT_HEIGHT: f32 = 46.0;
pub const EXPANDED_WIDTH: f32 = 476.0;
pub const EXPANDED_HEIGHT: f32 = 176.0;
pub const NOTCH_EAR_PX: f32 = 18.0;

const COLLAPSE_GRACE_MS: u64 = 380;
const INITIAL_HOVER_GUARD_MS: u64 = 240;
const HOVER_WATCHDOG_MS: u64 = 300;
const SMART_POLL_MS: u64 = 450;
const EDGE_PEEK_HOLD_MS: u64 = 1800;
const TRACK_PEEK_HOLD_MS: u64 = 3000;
const MANUAL_SUMMON_IDLE_HIDE_MS: u64 = 4500;
const MORPH_DURATION_MS: f32 = 185.0;
const SLIDE_IN_DURATION_MS: f32 = 195.0;
const SLIDE_OUT_DURATION_MS: f32 = 165.0;
const MORPH_TICK_MS: u64 = 24;
const MOTION_TICK_MS: u64 = 110;
const VINYL_LABEL_PX: u32 = 64;
const VINYL_COMPACT_LABEL_PX: u32 = 32;
const PET_COMBO_WINDOW_MS: u64 = 2600;
const RUB_WINDOW_MS: u64 = 900;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Logical geometry of a currently visible Lyra Island relative to the primary monitor,
/// allowing the Standalone Desktop Pet to climb onto and perch on top of the Island!
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IslandDockObstacle {
    pub left_x: f32,
    pub right_x: f32,
    /// Height of the Island's top roof above the monitor's bottom edge (logical px).
    pub top_from_bottom: f32,
    /// True when the Island is snapped/docked along the bottom edge.
    pub is_bottom: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopContext {
    Desktop,
    FullscreenOrGame,
    NormalApp { cursor_at_edge: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IslandAction {
    TogglePlay,
    PrevTrack,
    NextTrack,
    ToggleLike,
    SeekRatio(u32), // ratio * 10_000 for Eq
    OpenMain,
    RefreshSmartVisibility,
}

pub type ActionSink = Rc<dyn Fn(IslandAction)>;

#[derive(Debug, Clone, PartialEq)]
pub struct IslandLyricView {
    pub line: String,
    pub status: String,
    pub progress: f32,
}

/// Lazy manager for the floating Nyanko Island window.
pub struct IslandController {
    window: Option<LyraIslandWindow>,
    native_surface: Option<NativeIslandHandle>,
    expanded: bool,
    hovered: bool,
    hiding: bool,
    squishing: bool,
    treating: bool,
    hidden_by_smart: bool,
    click_through_active: bool,
    in_fullscreen_game: bool,
    manual_summon: bool,
    track_peek_until: Option<Instant>,
    peek_until: Option<Instant>,
    opened_at: Option<Instant>,
    current_w: f32,
    current_h: f32,
    slide_offset: f32,
    position_mode: String,
    island_theme: String,
    island_floating: bool,
    island_scale: f32,
    smart_hide: bool,
    window_hidden: bool,
    game_mode: String,
    game_click_through: bool,
    blur_mode: String,
    glass_style: String,
    glass_opacity: f32,
    cover_url: Option<String>,
    pending_cover_url: Option<String>,
    cached_cover: Option<Image>,
    cover_rgba: Option<(u32, u32, Vec<u8>)>,
    cover_ambient_rgb: Option<[u8; 3]>,
    last_track_id: String,
    last_title: String,
    last_artist: String,
    last_lyric: String,
    last_lyric_status: String,
    last_lyric_progress: f32,
    last_progress_ratio: f32,
    last_elapsed_secs: Option<u32>,
    last_duration_secs: Option<u32>,
    last_playing: Option<bool>,
    last_liked: Option<bool>,
    last_dark_mode: Option<bool>,
    last_dynamic_color: Option<bool>,
    last_island_theme: String,
    last_island_floating: Option<bool>,
    last_island_position: String,
    last_glass_style: String,
    last_glass_opacity: f32,
    last_island_scale: f32,
    last_blur_mode: String,
    last_click_through: Option<bool>,
    spin_deg: f32,
    wave_tick: i32,
    beat_toggle: bool,
    rub_wiggle: bool,
    pet_combo: u8,
    last_pet_at: Option<Instant>,
    last_rub_x: Option<f32>,
    last_rub_dir: i8,
    rub_reversals: u8,
    last_rub_at: Option<Instant>,
    collapse_timer: Option<slint::Timer>,
    hover_guard_timer: Option<slint::Timer>,
    hover_watchdog_timer: Option<slint::Timer>,
    morph_timer: Option<slint::Timer>,
    slide_timer: Option<slint::Timer>,
    motion_timer: Option<slint::Timer>,
    reaction_timer: Option<slint::Timer>,
    treat_timer: Option<slint::Timer>,
    smart_timer: Option<slint::Timer>,
    track_peek_timer: Option<slint::Timer>,
    summon_auto_hide_timer: Option<slint::Timer>,
}

impl IslandController {
    pub fn new() -> Self {
        Self {
            window: None,
            native_surface: None,
            expanded: false,
            hovered: false,
            hiding: false,
            squishing: false,
            treating: false,
            hidden_by_smart: false,
            click_through_active: false,
            in_fullscreen_game: false,
            manual_summon: false,
            track_peek_until: None,
            peek_until: None,
            opened_at: None,
            current_w: COMPACT_WIDTH,
            current_h: COMPACT_HEIGHT,
            slide_offset: 0.0,
            position_mode: "top_center".to_string(),
            island_theme: "nyanko".to_string(),
            island_floating: false,
            island_scale: 1.0,
            smart_hide: true,
            window_hidden: false,
            game_mode: "hide".to_string(),
            game_click_through: false,
            blur_mode: "frosted".to_string(),
            glass_style: "frosted".to_string(),
            glass_opacity: 0.82,
            cover_url: None,
            pending_cover_url: None,
            cached_cover: None,
            cover_rgba: None,
            cover_ambient_rgb: None,
            last_track_id: String::new(),
            last_title: String::new(),
            last_artist: String::new(),
            last_lyric: String::new(),
            last_lyric_status: String::new(),
            last_lyric_progress: -1.0,
            last_progress_ratio: -1.0,
            last_elapsed_secs: None,
            last_duration_secs: None,
            last_playing: None,
            last_liked: None,
            last_dark_mode: None,
            last_dynamic_color: None,
            last_island_theme: String::new(),
            last_island_floating: None,
            last_island_position: String::new(),
            last_glass_style: String::new(),
            last_glass_opacity: -1.0,
            last_island_scale: -1.0,
            last_blur_mode: String::new(),
            last_click_through: None,
            spin_deg: 0.0,
            wave_tick: 0,
            beat_toggle: false,
            rub_wiggle: false,
            pet_combo: 0,
            last_pet_at: None,
            last_rub_x: None,
            last_rub_dir: 0,
            rub_reversals: 0,
            last_rub_at: None,
            collapse_timer: None,
            hover_guard_timer: None,
            hover_watchdog_timer: None,
            morph_timer: None,
            slide_timer: None,
            motion_timer: None,
            reaction_timer: None,
            treat_timer: None,
            smart_timer: None,
            track_peek_timer: None,
            summon_auto_hide_timer: None,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.window.is_some()
    }

    /// Returns the live logical obstacle rectangle of Lyra Island on the primary monitor
    /// so the Desktop Pet can climb onto and perch on top of it instead of hiding behind it.
    pub fn live_obstacle(&self, logical_screen_w: f32) -> Option<IslandDockObstacle> {
        self.window.as_ref()?;
        if self.hiding {
            return None;
        }
        let ui_s = crate::core::config::clamp_island_scale(self.island_scale);
        let is_bottom = !is_top_position(&self.position_mode);
        let body_w = self.current_w.max(COMPACT_WIDTH) * ui_s;
        let body_h = self.current_h.max(COMPACT_HEIGHT) * ui_s;
        let side_m = 12.0;
        let left_x = match self.position_mode.as_str() {
            "bottom_left" => side_m,
            "bottom_right" | "top_right" => (logical_screen_w - body_w - side_m).max(0.0),
            _ => ((logical_screen_w - body_w) * 0.5).max(0.0),
        };
        let bot_margin = if self.island_floating { 10.0 } else { 0.0 };
        Some(IslandDockObstacle {
            left_x,
            right_x: left_x + body_w,
            top_from_bottom: (bot_margin + body_h - self.slide_offset).max(0.0),
            is_bottom,
        })
    }

    /// Resets expand/interaction state cleanly on entering tray.
    pub fn on_entered_tray(&mut self) {
        self.expanded = false;
        self.hovered = false;
        self.hiding = false;
        self.squishing = false;
        self.treating = false;
        self.hidden_by_smart = false;
        self.click_through_active = false;
        self.manual_summon = false;
        self.track_peek_until = None;
        self.track_peek_timer = None;
        self.summon_auto_hide_timer = None;
        self.hover_guard_timer = None;
        self.hover_watchdog_timer = None;
        self.slide_timer = None;
        self.peek_until = None;
        self.opened_at = None;
        self.current_w = COMPACT_WIDTH;
        self.current_h = COMPACT_HEIGHT;
        self.slide_offset = 0.0;
    }

    fn reset_ui_diff_state(&mut self) {
        self.last_track_id.clear();
        self.last_title.clear();
        self.last_artist.clear();
        self.last_lyric.clear();
        self.last_lyric_status.clear();
        self.last_lyric_progress = -1.0;
        self.last_progress_ratio = -1.0;
        self.last_elapsed_secs = None;
        self.last_duration_secs = None;
        self.last_playing = None;
        self.last_liked = None;
        self.last_dark_mode = None;
        self.last_dynamic_color = None;
        self.last_island_theme.clear();
        self.last_island_floating = None;
        self.last_island_position.clear();
        self.last_glass_style.clear();
        self.last_glass_opacity = -1.0;
        self.last_island_scale = -1.0;
        self.last_blur_mode.clear();
        self.last_click_through = None;
    }

    /// Destroys only the floating window & framebuffer (keeping `smart_timer` alive when
    /// Smart Auto-Hide temporarily hides the Island behind an app or fullscreen game).
    fn destroy_window_only(&mut self) {
        self.collapse_timer = None;
        self.hover_guard_timer = None;
        self.hover_watchdog_timer = None;
        self.morph_timer = None;
        self.slide_timer = None;
        self.motion_timer = None;
        self.reaction_timer = None;
        self.treat_timer = None;
        self.expanded = false;
        self.hovered = false;
        self.hiding = false;
        self.squishing = false;
        self.treating = false;
        self.opened_at = None;
        self.current_w = COMPACT_WIDTH;
        self.current_h = COMPACT_HEIGHT;
        self.slide_offset = 0.0;
        self.pet_combo = 0;
        self.rub_reversals = 0;
        self.last_rub_x = None;
        self.last_rub_dir = 0;
        self.cover_url = None;
        self.pending_cover_url = None;
        self.cached_cover = None;
        self.cover_rgba = None;
        self.cover_ambient_rgb = None;
        self.reset_ui_diff_state();

        if let Some(handle) = self.native_surface.take() {
            handle.teardown();
        }
        if let Some(win) = self.window.take() {
            win.set_has_cover(false);
            win.set_cover(Image::default());
            win.set_has_vinyl_cover(false);
            win.set_vinyl_cover(Image::default());
            let _ = win.hide();
            drop(win);
            crate::core::mem::trim_heap_now();
            slint::Timer::single_shot(Duration::from_millis(120), || {
                crate::core::mem::trim_heap_now();
            });
        }
    }

    /// Destroys the floating window AND stops Smart Auto-Hide polling (called when restoring
    /// the main window or quitting).
    pub fn destroy(&mut self) {
        self.smart_timer = None;
        self.track_peek_timer = None;
        self.summon_auto_hide_timer = None;
        self.hidden_by_smart = false;
        self.click_through_active = false;
        self.manual_summon = false;
        self.track_peek_until = None;
        self.peek_until = None;
        self.destroy_window_only();
    }

    /// Intercepts a `ThumbLoaded` event while hidden in tray if it matches the single tiny
    /// cover requested by the currently visible Island. Returns `true` when consumed.
    pub fn try_accept_thumb(
        &mut self,
        url: &str,
        _kind: ThumbSize,
        thumb: &DecodedThumb,
        dark_mode: bool,
        dynamic_color: bool,
        island_theme: &str,
    ) -> bool {
        let Some(win) = self.window.as_ref() else {
            return false;
        };
        if self.pending_cover_url.as_deref() != Some(url) {
            return false;
        }
        let img = thumb.to_slint_image();
        self.pending_cover_url = None;
        self.cover_url = Some(url.to_string());
        self.cached_cover = Some(img.clone());
        self.cover_rgba = if island_theme == "vinyl" {
            Some((thumb.width, thumb.height, thumb.rgba.clone()))
        } else {
            None
        };
        self.cover_ambient_rgb = Some(thumb.ambient_rgb);
        win.set_cover(img);
        win.set_has_cover(true);
        if island_theme == "vinyl" {
            let vinyl_img = render_rotated_vinyl_image(
                Some((thumb.width, thumb.height, thumb.rgba.as_slice())),
                VINYL_LABEL_PX,
                self.spin_deg,
            );
            win.set_vinyl_cover(vinyl_img);
            win.set_has_vinyl_cover(true);
        }
        apply_accent(
            win,
            Some(thumb.ambient_rgb),
            dark_mode,
            dynamic_color,
            island_theme,
        );
        true
    }

    pub fn clear_pending_thumb(&mut self, url: &str) {
        if self.pending_cover_url.as_deref() == Some(url) {
            self.pending_cover_url = None;
        }
    }

    pub fn should_monitor_smart_hide(&self, s: &ShellState) -> bool {
        if !s.config.island_enabled {
            return false;
        }
        if !s.is_window_backgrounded() {
            return self.manual_summon
                || self
                    .track_peek_until
                    .is_some_and(|deadline| Instant::now() < deadline);
        }
        let needs_game_detection = s.config.island_smart_hide
            || s.config.island_game_mode != "always"
            || s.config.island_game_click_through;
        needs_game_detection && (!s.config.island_auto_hide_paused || s.is_playing)
    }

    pub fn should_show(&self, s: &ShellState) -> bool {
        if !s.config.island_enabled {
            return false;
        }
        if self.manual_summon {
            return true;
        }
        let track_peek_active = self
            .track_peek_until
            .is_some_and(|deadline| Instant::now() < deadline);
        if !s.is_window_backgrounded() {
            return track_peek_active
                && self.in_fullscreen_game
                && s.config.island_game_mode == "summon";
        }
        if s.config.island_auto_hide_paused && !s.is_playing && !track_peek_active {
            return false;
        }
        if self.should_monitor_smart_hide(s) {
            !self.hidden_by_smart
        } else {
            true
        }
    }
}

/// Result of evaluating desktop + game-mode visibility and pointer pass-through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IslandVisibilityDecision {
    pub visible: bool,
    pub click_through: bool,
}

/// Evaluates whether the Island should be visible and whether it should pass clicks straight
/// through to the underlying game/app.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_game_visibility(
    ctx: DesktopContext,
    game_mode: &str,
    smart_hide: bool,
    window_hidden: bool,
    manual_summon: bool,
    track_peek_active: bool,
    game_click_through: bool,
    interacting: bool,
    peek_until: &mut Option<Instant>,
    now: Instant,
) -> IslandVisibilityDecision {
    if manual_summon {
        return IslandVisibilityDecision {
            visible: true,
            click_through: false,
        };
    }

    if !window_hidden {
        if track_peek_active && matches!(ctx, DesktopContext::FullscreenOrGame) && game_mode == "summon"
        {
            return IslandVisibilityDecision {
                visible: true,
                click_through: true,
            };
        }
        return IslandVisibilityDecision {
            visible: false,
            click_through: false,
        };
    }

    match ctx {
        DesktopContext::Desktop => {
            *peek_until = None;
            IslandVisibilityDecision {
                visible: true,
                click_through: false,
            }
        }
        DesktopContext::FullscreenOrGame => {
            *peek_until = None;
            match game_mode {
                "always" => IslandVisibilityDecision {
                    visible: true,
                    click_through: game_click_through,
                },
                "summon" => IslandVisibilityDecision {
                    visible: track_peek_active,
                    click_through: true,
                },
                _ => IslandVisibilityDecision {
                    visible: false,
                    click_through: false,
                },
            }
        }
        DesktopContext::NormalApp { cursor_at_edge } => {
            if !smart_hide {
                IslandVisibilityDecision {
                    visible: true,
                    click_through: false,
                }
            } else if interacting || cursor_at_edge {
                *peek_until = Some(now + Duration::from_millis(EDGE_PEEK_HOLD_MS));
                IslandVisibilityDecision {
                    visible: true,
                    click_through: false,
                }
            } else if peek_until.is_some_and(|deadline| now < deadline) {
                IslandVisibilityDecision {
                    visible: true,
                    click_through: false,
                }
            } else if track_peek_active {
                // Keep desktop track-change peeks interactive so users can immediately hover or
                // click Play/Pause; click-through is reserved for fullscreen games above.
                IslandVisibilityDecision {
                    visible: true,
                    click_through: false,
                }
            } else {
                IslandVisibilityDecision {
                    visible: false,
                    click_through: false,
                }
            }
        }
    }
}

/// Evaluates whether the Island should be visible under Smart Auto-Hide given the current
/// desktop context and active user interaction state.
#[cfg(test)]
pub fn evaluate_smart_visibility(
    ctx: DesktopContext,
    interacting: bool,
    peek_until: &mut Option<Instant>,
    now: Instant,
) -> bool {
    evaluate_game_visibility(
        ctx,
        "hide",
        true,
        true,
        false,
        false,
        false,
        interacting,
        peek_until,
        now,
    )
    .visible
}

/// Returns `true` when global cursor coordinates `(cx, cy)` touch the snapped screen edge
/// inside the Island's horizontal trigger zone (used for Smart Auto-Hide edge-peek).
pub fn cursor_near_snap_edge(cx: i32, cy: i32, work_area: ScreenRect, mode: &str) -> bool {
    const EDGE_BAND: i32 = 10;
    const CORNER_SPAN: i32 = 420;
    const CENTER_HALF_SPAN: i32 = 240;

    let near_top = cy <= work_area.y + EDGE_BAND;
    let near_bottom = cy >= work_area.y + work_area.h - EDGE_BAND;
    let center_x = work_area.x + work_area.w / 2;

    match mode {
        "top_right" => near_top && cx >= work_area.x + work_area.w - CORNER_SPAN,
        "bottom_center" => near_bottom && (cx - center_x).abs() <= CENTER_HALF_SPAN,
        "bottom_right" => near_bottom && cx >= work_area.x + work_area.w - CORNER_SPAN,
        "bottom_left" => near_bottom && cx <= work_area.x + CORNER_SPAN,
        _ => near_top && (cx - center_x).abs() <= CENTER_HALF_SPAN,
    }
}

fn ensure_smart_timer(ctrl_rc: &Rc<RefCell<IslandController>>, sink: &ActionSink) {
    if ctrl_rc.borrow().smart_timer.is_some() {
        return;
    }
    let timer = slint::Timer::default();
    let ctrl_weak = Rc::downgrade(ctrl_rc);
    let sink_clone = Rc::clone(sink);
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(SMART_POLL_MS),
        move || {
            let Some(c) = ctrl_weak.upgrade() else {
                return;
            };
            let changed = {
                let mut ctrl = c.borrow_mut();
                let now = Instant::now();
                if ctrl
                    .track_peek_until
                    .is_some_and(|deadline| now >= deadline)
                {
                    ctrl.track_peek_until = None;
                }
                let track_peek_active = ctrl.track_peek_until.is_some();
                let mode = ctrl.position_mode.clone();
                let game_mode = ctrl.game_mode.clone();
                let smart_hide = ctrl.smart_hide;
                let window_hidden = ctrl.window_hidden;
                let manual_summon = ctrl.manual_summon;
                let game_click_through = ctrl.game_click_through;
                let interacting = ctrl.hovered || ctrl.expanded || ctrl.squishing || ctrl.treating;
                let own_hwnd =
                    island_native_hwnd(ctrl.window.as_ref(), ctrl.native_surface.as_ref());
                let ctx = query_desktop_context(&mode, own_hwnd);
                ctrl.in_fullscreen_game = matches!(ctx, DesktopContext::FullscreenOrGame);
                let decision = evaluate_game_visibility(
                    ctx,
                    &game_mode,
                    smart_hide,
                    window_hidden,
                    manual_summon,
                    track_peek_active,
                    game_click_through,
                    interacting,
                    &mut ctrl.peek_until,
                    now,
                );
                let want_hidden = !decision.visible;
                let changed = ctrl.hidden_by_smart != want_hidden
                    || ctrl.click_through_active != decision.click_through;
                ctrl.hidden_by_smart = want_hidden;
                ctrl.click_through_active = decision.click_through;
                changed
            };
            if changed {
                sink_clone(IslandAction::RefreshSmartVisibility);
            }
        },
    );
    ctrl_rc.borrow_mut().smart_timer = Some(timer);
}

/// Renders a circular `out_px x out_px` (~16 KB at 64x64) pixel-rotated vinyl label image
/// in pure Rust (~0.03 ms/frame) so Slint's software renderer genuinely spins the album cover!
/// When no cover art is loaded, paints a warm vintage gold-and-plum vinyl label with asymmetric
/// edition markers so rotation is always unmistakable.
pub fn render_rotated_vinyl_image(
    src: Option<(u32, u32, &[u8])>,
    out_px: u32,
    angle_deg: f32,
) -> Image {
    let size = out_px.clamp(32, 96) as usize;
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(size as u32, size as u32);
    let dst = buf.make_mut_bytes();

    let rad = -angle_deg.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let half = (size as f32) * 0.5;
    let r_outer = half - 0.5;
    let r_outer_sq = r_outer * r_outer;

    for y in 0..size {
        let dy = (y as f32 + 0.5) - half;
        let row_off = y * size * 4;
        for x in 0..size {
            let dx = (x as f32 + 0.5) - half;
            let dist_sq = dx * dx + dy * dy;
            let idx = row_off + x * 4;
            if dist_sq > r_outer_sq {
                dst[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let rx = dx * cos_a - dy * sin_a;
            let ry = dx * sin_a + dy * cos_a;

            let (mut r, mut g, mut b) = if let Some((sw, sh, rgba)) = src
                && sw > 0
                && sh > 0
                && rgba.len() >= (sw as usize) * (sh as usize) * 4
            {
                let u = ((rx / half) * 0.5 + 0.5) * (sw as f32 - 1.0);
                let v = ((ry / half) * 0.5 + 0.5) * (sh as f32 - 1.0);
                let sx = (u.round() as i32).clamp(0, sw as i32 - 1) as usize;
                let sy = (v.round() as i32).clamp(0, sh as i32 - 1) as usize;
                let si = (sy * sw as usize + sx) * 4;
                (rgba[si], rgba[si + 1], rgba[si + 2])
            } else {
                // Procedural vintage vinyl center label with warm amber side-A stripe & gold arc
                let dist = dist_sq.sqrt();
                if ry < -3.0 && dist > half * 0.36 {
                    (238, 174, 54)
                } else if ry > 4.0 && dist > half * 0.45 && rx > 0.0 {
                    (214, 108, 86)
                } else if (dist - half * 0.68).abs() < 1.3 {
                    (251, 191, 36)
                } else {
                    (46, 29, 40)
                }
            };

            // Subtle rotating metallic marker notch near edge so even monochrome covers visibly spin
            let dist = dist_sq.sqrt();
            if dist > half * 0.72 && dist < half * 0.90 && rx > 0.0 && ry.abs() < 2.2 {
                r = r.saturating_add(48);
                g = g.saturating_add(40);
                b = b.saturating_add(16);
            }

            // Soft 1px circular edge anti-aliasing
            let alpha = ((r_outer - dist + 0.75).clamp(0.0, 1.0) * 255.0).round() as u8;
            dst[idx] = r;
            dst[idx + 1] = g;
            dst[idx + 2] = b;
            dst[idx + 3] = alpha;
        }
    }
    Image::from_rgba8(buf)
}

fn is_top_position(mode: &str) -> bool {
    matches!(mode, "top_center" | "top_right")
}

#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
fn effective_glass_alpha(glass_style: &str, opacity: f32) -> f32 {
    match glass_style {
        "solid" => 1.0,
        "clear" => (opacity * 0.72).clamp(0.28, 0.86),
        _ => opacity.clamp(0.40, 1.0),
    }
}

/// Computes docked edge-tuck `(tuck_top, tuck_bottom)` so Hyprland GPU rounding hides
/// the screen-touching rounded corners past the monitor edge (razor-flat fused base,
/// curved outer corners, real blur, ZERO black triangles!).
#[cfg(target_os = "linux")]
const DOCK_EDGE_TUCK_PX: i32 = 20;

#[cfg(target_os = "windows")]
const WIN_NOTCH_EAR_PX: f32 = 18.0;

#[cfg(target_os = "linux")]
fn compute_hyprland_edge_tuck(
    mode: &str,
    floating: bool,
    full_mon: ScreenRect,
    work_area: ScreenRect,
) -> (i32, i32) {
    if floating {
        return (0, 0);
    }
    let reserved_top = (work_area.y - full_mon.y).max(0);
    let reserved_bottom = ((full_mon.y + full_mon.h) - (work_area.y + work_area.h)).max(0);
    if is_top_position(mode) {
        if reserved_top == 0 {
            (DOCK_EDGE_TUCK_PX, 0)
        } else {
            (0, 0)
        }
    } else if reserved_bottom == 0 {
        (0, DOCK_EDGE_TUCK_PX)
    } else {
        (0, 0)
    }
}

fn sync_motion_timer(ctrl_rc: &Rc<RefCell<IslandController>>, is_playing: bool) {
    let want_motion = {
        let ctrl = ctrl_rc.borrow();
        ctrl.is_visible()
            && is_playing
            && matches!(ctrl.island_theme.as_str(), "vinyl" | "cyber")
    };
    if !want_motion {
        ctrl_rc.borrow_mut().motion_timer = None;
        return;
    }
    if ctrl_rc.borrow().motion_timer.is_some() {
        return;
    }
    let timer = slint::Timer::default();
    let ctrl_weak = Rc::downgrade(ctrl_rc);
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(MOTION_TICK_MS),
        move || {
            let Some(c) = ctrl_weak.upgrade() else {
                return;
            };
            let mut ctrl_guard = c.borrow_mut();
            let ctrl = &mut *ctrl_guard;
            let Some(win) = ctrl.window.as_ref() else {
                ctrl.motion_timer = None;
                return;
            };
            match ctrl.island_theme.as_str() {
                "vinyl" => {
                    ctrl.spin_deg = (ctrl.spin_deg + 11.0) % 360.0;
                    let deg = ctrl.spin_deg;
                    let label_px = if ctrl.expanded {
                        VINYL_LABEL_PX
                    } else {
                        VINYL_COMPACT_LABEL_PX
                    };
                    let vinyl_img = render_rotated_vinyl_image(
                        ctrl.cover_rgba
                            .as_ref()
                            .map(|(w, h, b)| (*w, *h, b.as_slice())),
                        label_px,
                        deg,
                    );
                    win.set_spin_deg(deg);
                    win.set_vinyl_cover(vinyl_img);
                    win.set_has_vinyl_cover(true);
                }
                "cyber" => {
                    ctrl.wave_tick = ctrl.wave_tick.wrapping_add(1);
                    win.set_wave_tick(ctrl.wave_tick);
                }
                _ => {
                    ctrl.motion_timer = None;
                }
            }
        },
    );
    ctrl_rc.borrow_mut().motion_timer = Some(timer);
}

fn build_surface_layout(
    mode: &str,
    floating: bool,
    body_w: f32,
    body_h: f32,
    ui_scale: f32,
    click_through: bool,
) -> IslandSurfaceLayout {
    let s = crate::core::config::clamp_island_scale(ui_scale);
    let ear = if floating { 0.0 } else { NOTCH_EAR_PX };
    IslandSurfaceLayout {
        namespace: "lyra-island".to_string(),
        position_mode: mode.to_string(),
        floating,
        logical_w: ((body_w + ear * 2.0) * s).round().max(1.0) as u32,
        logical_h: (body_h * s).round().max(1.0) as u32,
        ear_px: (ear * s).round() as u32,
        ui_scale: s,
        margin_x: 0,
        margin_y: 0,
        custom_input_rect: None,
        click_through,
    }
}

fn edge_gap_logical(floating: bool, is_top: bool) -> f32 {
    if !floating {
        0.0
    } else if is_top {
        6.0
    } else {
        10.0
    }
}

/// Computes the hidden slide-out offset (in surface logical px) needed so the Island
/// disappears completely behind its snapped screen edge with zero peeking sliver.
fn hidden_slide_offset_logical(body_h: f32, ui_scale: f32, floating: bool, is_top: bool) -> f32 {
    let s = crate::core::config::clamp_island_scale(ui_scale);
    (body_h * s).round() + edge_gap_logical(floating, is_top)
}

/// Interpolates the edge slide offset (`0.0` visible, `max_offset` tucked off-screen).
/// Slide-in uses cubic ease-out; slide-out uses cubic ease-in so it ducks briskly into the edge.
pub fn interpolate_edge_slide_offset(
    start_offset: f32,
    target_offset: f32,
    progress: f32,
    slide_in: bool,
) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    let eased = if slide_in {
        1.0 - (1.0 - t).powi(3)
    } else {
        t.powi(3)
    };
    start_offset + (target_offset - start_offset) * eased
}

fn apply_island_slide_offset(
    ctrl: &IslandController,
    win: &LyraIslandWindow,
    offset_logical: f32,
) {
    let ui_s = crate::core::config::clamp_island_scale(ctrl.island_scale);
    let ear = if ctrl.island_floating {
        0.0
    } else {
        NOTCH_EAR_PX
    };
    let is_top = is_top_position(&ctrl.position_mode);
    if let Some(handle) = ctrl.native_surface.as_ref() {
        #[cfg(target_os = "windows")]
        {
            let dpi = handle.scale_factor();
            let pw = ((ctrl.current_w + ear * 2.0) * ui_s * dpi).round() as i32;
            let ph = (ctrl.current_h * ui_s * dpi).round() as i32;
            let area = primary_work_area();
            let (ax, ay) = compute_anchor_position(
                &ctrl.position_mode,
                area,
                pw,
                ph,
                ctrl.island_floating,
            );
            let off_px = (offset_logical * dpi).round() as i32;
            let gap_px = (edge_gap_logical(ctrl.island_floating, is_top) * dpi).round() as i32;
            handle.set_position_physical(ax, ay);
            handle.set_slide_clip_physical(off_px, gap_px, is_top);
        }
        #[cfg(target_os = "linux")]
        {
            let _ = (win, ear, is_top);
            handle.set_slide_offset_logical(offset_logical.round().max(0.0) as i32);
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        let _ = (handle, win, ear, is_top, offset_logical);
    } else {
        #[cfg(target_os = "windows")]
        {
            let scale = win.window().scale_factor().max(1.0);
            let pw = ((ctrl.current_w + ear * 2.0) * ui_s * scale).round() as i32;
            let ph = (ctrl.current_h * ui_s * scale).round() as i32;
            let area = primary_work_area();
            let (ax, ay) = compute_anchor_position(
                &ctrl.position_mode,
                area,
                pw,
                ph,
                ctrl.island_floating,
            );
            let off_px = (offset_logical * scale).round() as i32;
            let cur_y = if is_top { ay - off_px } else { ay + off_px };
            win.window().set_position(PhysicalPosition::new(ax, cur_y));
        }
        #[cfg(not(target_os = "windows"))]
        let _ = (win, ear, is_top, ui_s, offset_logical);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlideFinish {
    StayVisible,
    DestroyWindowOnly,
    DestroyAll,
}

fn start_edge_slide(
    ctrl_rc: &Rc<RefCell<IslandController>>,
    win_weak: slint::Weak<LyraIslandWindow>,
    start_offset: f32,
    target_offset: f32,
    slide_in: bool,
    finish: SlideFinish,
) {
    let duration_ms = if slide_in {
        SLIDE_IN_DURATION_MS
    } else {
        SLIDE_OUT_DURATION_MS
    };
    {
        let mut ctrl = ctrl_rc.borrow_mut();
        ctrl.slide_timer = None;
        ctrl.hiding = !slide_in;
        ctrl.slide_offset = start_offset;
        if let Some(w) = win_weak.upgrade() {
            apply_island_slide_offset(&ctrl, &w, start_offset);
        }
    }
    let started = Instant::now();
    let timer = slint::Timer::default();
    let ctrl_weak = Rc::downgrade(ctrl_rc);
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(MORPH_TICK_MS),
        move || {
            let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) else {
                return;
            };
            let t = (started.elapsed().as_secs_f32() * 1000.0 / duration_ms).clamp(0.0, 1.0);
            let cur_off =
                interpolate_edge_slide_offset(start_offset, target_offset, t, slide_in);
            let done_finish = {
                let mut ctrl = c.borrow_mut();
                ctrl.slide_offset = cur_off;
                apply_island_slide_offset(&ctrl, &w, cur_off);
                if t >= 1.0 {
                    ctrl.slide_timer = None;
                    Some(finish)
                } else {
                    None
                }
            };
            match done_finish {
                Some(SlideFinish::DestroyWindowOnly) => {
                    c.borrow_mut().destroy_window_only();
                }
                Some(SlideFinish::DestroyAll) => {
                    c.borrow_mut().destroy();
                }
                Some(SlideFinish::StayVisible) | None => {}
            }
        },
    );
    ctrl_rc.borrow_mut().slide_timer = Some(timer);
}

fn arm_manual_summon_auto_hide(ctrl_rc: &Rc<RefCell<IslandController>>, sink: &ActionSink) {
    let timer = slint::Timer::default();
    let ctrl_weak = Rc::downgrade(ctrl_rc);
    let sink_clone = Rc::clone(sink);
    timer.start(
        slint::TimerMode::SingleShot,
        Duration::from_millis(MANUAL_SUMMON_IDLE_HIDE_MS),
        move || {
            let Some(c) = ctrl_weak.upgrade() else {
                return;
            };
            let should_dismiss = {
                let Ok(mut ctrl) = c.try_borrow_mut() else {
                    return;
                };
                if !ctrl.manual_summon
                    || ctrl.hovered
                    || ctrl.expanded
                    || ctrl.squishing
                    || ctrl.treating
                {
                    false
                } else {
                    ctrl.manual_summon = false;
                    ctrl.summon_auto_hide_timer = None;
                    true
                }
            };
            if should_dismiss {
                sink_clone(IslandAction::RefreshSmartVisibility);
            }
        },
    );
    if let Ok(mut ctrl) = ctrl_rc.try_borrow_mut() {
        ctrl.summon_auto_hide_timer = Some(timer);
    }
}

/// Quick Peek Hotkey handler (`Alt + ~`, `Alt + X`, custom shortcut, or `lyra --toggle-island`).
/// Works over Borderless/Wayland games AND even when the main window is open behind another app:
/// - If already summoned -> dismiss immediately back to 0 KB RAM.
/// - If hidden or click-through -> summon interactively and auto-hide 4.5 s after pointer leaves.
/// - If already visible & interactive on the desktop -> toggle compact/expanded view.
pub fn toggle_manual_summon(
    ctrl_rc: &Rc<RefCell<IslandController>>,
    s: &mut ShellState,
    cmd_tx: &UnboundedSender<AppCommand>,
    sink: &ActionSink,
) {
    if !s.config.island_enabled {
        return;
    }
    enum Mode {
        Dismiss,
        SummonInteractive,
        ToggleExpand(bool),
    }
    let action = {
        let ctrl = ctrl_rc.borrow();
        if ctrl.manual_summon {
            Mode::Dismiss
        } else if !ctrl.is_visible() || ctrl.hiding || ctrl.click_through_active {
            Mode::SummonInteractive
        } else {
            Mode::ToggleExpand(!ctrl.expanded)
        }
    };

    match action {
        Mode::Dismiss => {
            {
                let mut ctrl = ctrl_rc.borrow_mut();
                ctrl.manual_summon = false;
                ctrl.summon_auto_hide_timer = None;
                ctrl.track_peek_until = None;
                ctrl.track_peek_timer = None;
            }
            sync_island(ctrl_rc, s, cmd_tx, sink);
        }
        Mode::SummonInteractive => {
            {
                let mut ctrl = ctrl_rc.borrow_mut();
                ctrl.manual_summon = true;
                ctrl.hidden_by_smart = false;
                ctrl.click_through_active = false;
                ctrl.track_peek_until = None;
                ctrl.track_peek_timer = None;
            }
            sync_island(ctrl_rc, s, cmd_tx, sink);
            arm_manual_summon_auto_hide(ctrl_rc, sink);
        }
        Mode::ToggleExpand(expand) => {
            animate_island_expand(ctrl_rc, expand);
        }
    }
}

/// Triggers a 3-second click-through compact HUD peek on track change / media key skip
/// when Lyra Island is hidden behind an app or running in `"summon"` game mode.
pub fn trigger_track_change_peek(
    ctrl_rc: &Rc<RefCell<IslandController>>,
    s: &mut ShellState,
    cmd_tx: &UnboundedSender<AppCommand>,
    sink: &ActionSink,
) {
    if !s.config.island_enabled || !s.config.island_track_peek || s.now_track.is_none() {
        return;
    }
    let mode = s.config.island_position.clone();
    let own_hwnd = {
        let ctrl = ctrl_rc.borrow();
        island_native_hwnd(ctrl.window.as_ref(), ctrl.native_surface.as_ref())
    };
    let ctx = query_desktop_context(&mode, own_hwnd);
    let in_game = matches!(ctx, DesktopContext::FullscreenOrGame);
    if in_game && s.config.island_game_mode == "hide" {
        return;
    }
    if !s.is_window_backgrounded() && !(in_game && s.config.island_game_mode == "summon") {
        return;
    }
    {
        let mut ctrl = ctrl_rc.borrow_mut();
        ctrl.in_fullscreen_game = in_game;
        if ctrl.is_visible() && !ctrl.click_through_active {
            // Already visible & interactive; `sync_island` updates track metadata directly.
            return;
        }
        ctrl.track_peek_until = Some(Instant::now() + Duration::from_millis(TRACK_PEEK_HOLD_MS));
        ctrl.hidden_by_smart = false;
        ctrl.click_through_active = in_game;
    }

    let timer = slint::Timer::default();
    let ctrl_weak = Rc::downgrade(ctrl_rc);
    let sink_clone = Rc::clone(sink);
    timer.start(
        slint::TimerMode::SingleShot,
        Duration::from_millis(TRACK_PEEK_HOLD_MS + 80),
        move || {
            if let Some(c) = ctrl_weak.upgrade()
                && let Ok(mut ctrl) = c.try_borrow_mut()
            {
                ctrl.track_peek_until = None;
                ctrl.track_peek_timer = None;
            }
            sink_clone(IslandAction::RefreshSmartVisibility);
        },
    );
    ctrl_rc.borrow_mut().track_peek_timer = Some(timer);
    sync_island(ctrl_rc, s, cmd_tx, sink);
}

fn animate_island_expand(ctrl_rc: &Rc<RefCell<IslandController>>, target_expanded: bool) {
    let (
        target_w,
        target_h,
        mode,
        island_theme,
        floating,
        island_scale,
        blur_mode,
        glass_style,
        glass_opacity,
        start_w,
        start_h,
        has_native_surface,
        win_weak,
    ) = {
        let mut ctrl = ctrl_rc.borrow_mut();
        if ctrl.expanded == target_expanded {
            return;
        }
        let Some(win_weak) = ctrl.window.as_ref().map(|w| w.as_weak()) else {
            return;
        };
        ctrl.expanded = target_expanded;
        ctrl.morph_timer = None;
        if target_expanded {
            ctrl.last_lyric_progress = -1.0;
            ctrl.last_progress_ratio = -1.0;
        }
        let (tw, th) = if target_expanded {
            (EXPANDED_WIDTH, EXPANDED_HEIGHT)
        } else {
            (COMPACT_WIDTH, COMPACT_HEIGHT)
        };
        (
            tw,
            th,
            ctrl.position_mode.clone(),
            ctrl.island_theme.clone(),
            ctrl.island_floating,
            ctrl.island_scale,
            ctrl.blur_mode.clone(),
            ctrl.glass_style.clone(),
            ctrl.glass_opacity,
            ctrl.current_w,
            ctrl.current_h,
            ctrl.native_surface.is_some(),
            win_weak,
        )
    };

    // On Hyprland fallback (non-layer-shell XDG window), use Hyprland's native GPU spring.
    #[cfg(target_os = "linux")]
    if !has_native_surface && hyprland_socket_path().is_some() {
        {
            let mut ctrl = ctrl_rc.borrow_mut();
            ctrl.current_w = target_w;
            ctrl.current_h = target_h;
        }
        let blur_on = blur_mode != "off" && glass_style != "solid";
        let alpha = effective_glass_alpha(&glass_style, glass_opacity);
        let (tuck_top, tuck_bottom) = hyprland_apply_state(
            &mode,
            (target_w * island_scale).round() as i32,
            (target_h * island_scale).round() as i32,
            blur_on,
            &island_theme,
            floating,
            alpha,
        );
        if let Some(w) = win_weak.upgrade() {
            w.set_edge_tuck_top(tuck_top as f32);
            w.set_edge_tuck_bottom(tuck_bottom as f32);
        }
        return;
    }

    #[cfg(not(target_os = "linux"))]
    let _ = (&island_theme, &blur_mode, &glass_style, glass_opacity);

    // Run a smooth 185 ms cubic-ease-out morph anchored cleanly to the snapped screen edge.
    let started = Instant::now();
    let timer = slint::Timer::default();
    let ctrl_weak = Rc::downgrade(ctrl_rc);
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(MORPH_TICK_MS),
        move || {
            let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) else {
                return;
            };
            let elapsed_ms = started.elapsed().as_secs_f32() * 1000.0;
            let t = (elapsed_ms / MORPH_DURATION_MS).clamp(0.0, 1.0);
            let eased = 1.0 - (1.0 - t).powi(3);
            let cur_w = start_w + (target_w - start_w) * eased;
            let cur_h = start_h + (target_h - start_h) * eased;

            if has_native_surface {
                let (handle, click_through, slide_off) = {
                    let ctrl = c.borrow();
                    (
                        ctrl.native_surface.clone(),
                        ctrl.click_through_active,
                        ctrl.slide_offset,
                    )
                };
                let layout = build_surface_layout(
                    &mode,
                    floating,
                    cur_w,
                    cur_h,
                    island_scale,
                    click_through,
                );
                if let Some(handle) = handle {
                    #[cfg(target_os = "windows")]
                    {
                        let scale = handle.scale_factor();
                        let pw = (layout.logical_w as f32 * scale).round() as i32;
                        let ph = (layout.logical_h as f32 * scale).round() as i32;
                        let area = primary_work_area();
                        let (ax, ay) = compute_anchor_position(&mode, area, pw, ph, floating);
                        let is_top = is_top_position(&mode);
                        let off_px = (slide_off * scale).round() as i32;
                        let gap_px = (edge_gap_logical(floating, is_top) * scale).round() as i32;
                        handle.set_position_physical(ax, ay);
                        handle.set_slide_clip_physical(off_px, gap_px, is_top);
                    }
                    #[cfg(not(target_os = "windows"))]
                    let _ = slide_off;
                    handle.configure(&layout);
                }
            } else {
                let scale = w.window().scale_factor().max(1.0);
                #[cfg(target_os = "windows")]
                let extra_w = if floating { 0.0 } else { WIN_NOTCH_EAR_PX * 2.0 };
                #[cfg(not(target_os = "windows"))]
                let extra_w = 0.0;
                let pw = ((cur_w + extra_w) * island_scale * scale).round() as u32;
                let ph = (cur_h * island_scale * scale).round() as u32;
                let area = primary_work_area();
                let (ax, ay) =
                    compute_anchor_position(&mode, area, pw as i32, ph as i32, floating);
                w.window().set_size(PhysicalSize::new(pw, ph));
                w.window().set_position(PhysicalPosition::new(ax, ay));
                #[cfg(target_os = "windows")]
                apply_win32_notch_region(
                    w.window(),
                    pw as i32,
                    ph as i32,
                    scale * island_scale,
                    is_top_position(&mode),
                    floating,
                );
            }

            let mut collapse_after_morph = false;
            {
                let mut ctrl = c.borrow_mut();
                ctrl.current_w = cur_w;
                ctrl.current_h = cur_h;
                if t >= 1.0 {
                    ctrl.morph_timer = None;
                    if target_expanded {
                        if ctrl.hovered
                            && !ctrl.squishing
                            && !ctrl.treating
                            && is_cursor_inside_island_rect(&ctrl, 8.0) == Some(false)
                        {
                            ctrl.hovered = false;
                            collapse_after_morph = true;
                        }
                    } else {
                        drop(ctrl);
                        crate::core::mem::trim_heap();
                    }
                }
            }
            if collapse_after_morph {
                animate_island_expand(&c, false);
            }
        },
    );
    ctrl_rc.borrow_mut().morph_timer = Some(timer);
}

/// Synchronizes the lazy Island window against current `ShellState`, managing Smart Auto-Hide
/// monitoring, lazy window create/destroy, theme/glass sync, and automatic live lyrics loading.
pub fn sync_island(
    ctrl_rc: &Rc<RefCell<IslandController>>,
    s: &mut ShellState,
    cmd_tx: &UnboundedSender<AppCommand>,
    sink: &ActionSink,
) {
    // Keep config mirrors fresh for Smart Auto-Hide, Game Mode & Hyprland IPC
    {
        let mut ctrl = ctrl_rc.borrow_mut();
        ctrl.position_mode = s.config.island_position.clone();
        ctrl.island_theme = s.config.island_theme.clone();
        ctrl.island_floating = s.config.island_floating;
        ctrl.island_scale = crate::core::config::clamp_island_scale(s.config.island_scale);
        ctrl.smart_hide = s.config.island_smart_hide;
        ctrl.window_hidden = s.is_window_backgrounded();
        ctrl.game_mode = s.config.island_game_mode.clone();
        ctrl.game_click_through = s.config.island_game_click_through;
        ctrl.blur_mode = s.config.island_blur_mode.clone();
        ctrl.glass_style = s.config.island_glass_style.clone();
        ctrl.glass_opacity = s.config.island_opacity;
        if ctrl
            .track_peek_until
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            ctrl.track_peek_until = None;
        }
    }

    let monitor_smart = ctrl_rc.borrow().should_monitor_smart_hide(s);
    if monitor_smart {
        // Perform immediate check before first creation so Island doesn't flash over a fullscreen game
        if ctrl_rc.borrow().smart_timer.is_none() || ctrl_rc.borrow().manual_summon {
            let mut ctrl = ctrl_rc.borrow_mut();
            let mode = ctrl.position_mode.clone();
            let game_mode = ctrl.game_mode.clone();
            let smart_hide = ctrl.smart_hide;
            let window_hidden = ctrl.window_hidden;
            let manual_summon = ctrl.manual_summon;
            let track_peek_active = ctrl
                .track_peek_until
                .is_some_and(|deadline| Instant::now() < deadline);
            let game_click_through = ctrl.game_click_through;
            let own_hwnd = island_native_hwnd(ctrl.window.as_ref(), ctrl.native_surface.as_ref());
            let ctx = query_desktop_context(&mode, own_hwnd);
            ctrl.in_fullscreen_game = matches!(ctx, DesktopContext::FullscreenOrGame);
            let decision = evaluate_game_visibility(
                ctx,
                &game_mode,
                smart_hide,
                window_hidden,
                manual_summon,
                track_peek_active,
                game_click_through,
                false,
                &mut ctrl.peek_until,
                Instant::now(),
            );
            ctrl.hidden_by_smart = !decision.visible;
            ctrl.click_through_active = decision.click_through;
        }
        ensure_smart_timer(ctrl_rc, sink);
    } else if ctrl_rc.borrow().smart_timer.is_some() {
        let mut ctrl = ctrl_rc.borrow_mut();
        ctrl.smart_timer = None;
        ctrl.hidden_by_smart = false;
        ctrl.click_through_active = false;
        ctrl.peek_until = None;
    }

    let should_show = ctrl_rc.borrow().should_show(s);
    if !should_show {
        let slide_out_info = {
            let mut ctrl = ctrl_rc.borrow_mut();
            if !ctrl.is_visible() {
                None
            } else if ctrl.hiding {
                // Already sliding back into the screen edge; let the timer finish cleanly.
                return;
            } else {
                ctrl.collapse_timer = None;
                ctrl.hover_guard_timer = None;
                ctrl.hover_watchdog_timer = None;
                ctrl.morph_timer = None;
                ctrl.hovered = false;
                let target_off = hidden_slide_offset_logical(
                    ctrl.current_h,
                    ctrl.island_scale,
                    ctrl.island_floating,
                    is_top_position(&ctrl.position_mode),
                );
                let finish = if monitor_smart {
                    SlideFinish::DestroyWindowOnly
                } else {
                    SlideFinish::DestroyAll
                };
                ctrl.window
                    .as_ref()
                    .map(|w| (w.as_weak(), ctrl.slide_offset, target_off, finish))
            }
        };
        if let Some((win_weak, start_off, target_off, finish)) = slide_out_info {
            start_edge_slide(ctrl_rc, win_weak, start_off, target_off, false, finish);
        } else if ctrl_rc.borrow().is_visible() {
            if monitor_smart {
                ctrl_rc.borrow_mut().destroy_window_only();
            } else {
                ctrl_rc.borrow_mut().destroy();
            }
        }
        return;
    }

    // Reverse smoothly back out from the screen edge if visibility flipped true mid slide-out!
    let resume_slide_in = {
        let ctrl = ctrl_rc.borrow();
        if ctrl.is_visible() && ctrl.hiding {
            ctrl.window.as_ref().map(|w| (w.as_weak(), ctrl.slide_offset))
        } else {
            None
        }
    };
    if let Some((win_weak, cur_off)) = resume_slide_in {
        start_edge_slide(ctrl_rc, win_weak, cur_off, 0.0, true, SlideFinish::StayVisible);
    }

    // Automatically request lyrics for the active track while Lyra Island is visible
    if !s.preview_enabled
        && let Some(track) = s.now_track.clone()
        && s.lyrics_loaded_video_id != track.video_id
    {
        s.lyrics_loaded_video_id = track.video_id.clone();
        s.lyrics_state = LyricsState::Loading;
        let _ = cmd_tx.send(AppCommand::LoadLyrics { track });
    }

    let needs_create = !ctrl_rc.borrow().is_visible();
    if needs_create {
        create_island_window(ctrl_rc, s, sink);
    }

    let mut ctrl_guard = ctrl_rc.borrow_mut();
    let ctrl = &mut *ctrl_guard;
    let Some(win) = ctrl.window.as_ref() else {
        return;
    };

    let dark_mode = s.config.dark_mode;
    let dynamic_color = s.config.dynamic_color;
    let island_theme = s.config.island_theme.as_str();
    let island_floating = s.config.island_floating;
    let island_pos = s.config.island_position.as_str();
    let glass_style = s.config.island_glass_style.as_str();
    let glass_opacity = s.config.island_opacity;
    let island_scale = crate::core::config::clamp_island_scale(s.config.island_scale);
    let blur_mode = s.config.island_blur_mode.as_str();

    let mut pending_native_configure: Option<(
        NativeIslandHandle,
        IslandSurfaceLayout,
        String,
        bool,
        bool,
        f32,
    )> = None;

    let click_through = ctrl.click_through_active;
    let theme_changed = ctrl.last_dark_mode != Some(dark_mode)
        || ctrl.last_dynamic_color != Some(dynamic_color)
        || ctrl.last_island_theme != island_theme
        || ctrl.last_island_floating != Some(island_floating)
        || ctrl.last_island_position != island_pos
        || ctrl.last_glass_style != glass_style
        || (ctrl.last_glass_opacity - glass_opacity).abs() > 0.005
        || (ctrl.last_island_scale - island_scale).abs() > 0.005
        || ctrl.last_blur_mode != blur_mode
        || ctrl.last_click_through != Some(click_through);
    if theme_changed {
        ctrl.last_dark_mode = Some(dark_mode);
        ctrl.last_dynamic_color = Some(dynamic_color);
        ctrl.last_island_theme = island_theme.to_string();
        ctrl.last_island_floating = Some(island_floating);
        ctrl.last_island_position = island_pos.to_string();
        ctrl.last_glass_style = glass_style.to_string();
        ctrl.last_glass_opacity = glass_opacity;
        ctrl.last_island_scale = island_scale;
        ctrl.last_blur_mode = blur_mode.to_string();
        ctrl.last_click_through = Some(click_through);
        win.set_dark_mode(dark_mode);
        win.set_island_theme(SharedString::from(island_theme));
        win.set_island_floating(island_floating);
        win.set_is_top_snap(is_top_position(island_pos));
        win.set_glass_style(SharedString::from(glass_style));
        win.set_glass_opacity(glass_opacity);
        win.set_blur_mode(SharedString::from(blur_mode));
        if island_theme == "vinyl" {
            let vinyl_img = render_rotated_vinyl_image(
                ctrl.cover_rgba
                    .as_ref()
                    .map(|(w, h, b)| (*w, *h, b.as_slice())),
                VINYL_LABEL_PX,
                ctrl.spin_deg,
            );
            win.set_vinyl_cover(vinyl_img);
            win.set_has_vinyl_cover(true);
        }
        apply_accent(
            win,
            ctrl.cover_ambient_rgb,
            dark_mode,
            dynamic_color,
            island_theme,
        );
        if let Some(handle) = ctrl.native_surface.clone() {
            let ear_px = if island_floating { 0.0 } else { NOTCH_EAR_PX };
            win.set_edge_pad_x(ear_px);
            win.set_edge_tuck_top(0.0);
            win.set_edge_tuck_bottom(0.0);
            let layout = build_surface_layout(
                island_pos,
                island_floating,
                ctrl.current_w,
                ctrl.current_h,
                island_scale,
                click_through,
            );
            let blur_on = blur_mode != "off" && glass_style != "solid";
            pending_native_configure = Some((
                handle,
                layout,
                island_pos.to_string(),
                island_floating,
                blur_on,
                ctrl.slide_offset,
            ));
        } else {
            apply_island_backdrop(
                win,
                dark_mode,
                blur_mode,
                glass_style,
                glass_opacity,
                island_theme,
                island_floating,
            );
            #[cfg(target_os = "windows")]
            {
                let ear_px = if island_floating { 0.0 } else { WIN_NOTCH_EAR_PX };
                win.set_edge_pad_x(ear_px);
                let scale = win.window().scale_factor().max(1.0);
                let pw = ((ctrl.current_w + ear_px * 2.0) * island_scale * scale).round() as u32;
                let ph = (ctrl.current_h * island_scale * scale).round() as u32;
                let area = primary_work_area();
                let (ax, ay) = compute_anchor_position(
                    island_pos,
                    area,
                    pw as i32,
                    ph as i32,
                    island_floating,
                );
                let off_px = (ctrl.slide_offset * scale).round() as i32;
                let cur_y = if is_top_position(island_pos) {
                    ay - off_px
                } else {
                    ay + off_px
                };
                win.window().set_size(PhysicalSize::new(pw, ph));
                win.window().set_position(PhysicalPosition::new(ax, cur_y));
                apply_win32_notch_region(
                    win.window(),
                    pw as i32,
                    ph as i32,
                    scale * island_scale,
                    is_top_position(island_pos),
                    island_floating,
                );
            }
            #[cfg(target_os = "linux")]
            if hyprland_socket_path().is_some() {
                let blur_on = blur_mode != "off" && glass_style != "solid";
                let alpha = effective_glass_alpha(glass_style, glass_opacity);
                let (tuck_top, tuck_bottom) = hyprland_apply_state(
                    island_pos,
                    (ctrl.current_w * island_scale).round() as i32,
                    (ctrl.current_h * island_scale).round() as i32,
                    blur_on,
                    island_theme,
                    island_floating,
                    alpha,
                );
                win.set_edge_tuck_top(tuck_top as f32);
                win.set_edge_tuck_bottom(tuck_bottom as f32);
            }
        }
    }

    let has_track = s.now_track.is_some();
    win.set_has_track(has_track);

    let (track_id, title, artist, thumb_url, is_liked) = match s.now_track.as_ref() {
        Some(t) => (
            t.video_id.as_str(),
            t.title.as_str(),
            t.subtitle(),
            t.thumbnail_url.as_deref(),
            s.liked_ids.contains(&t.video_id),
        ),
        None => ("", "Nothing playing", "Lyra".to_string(), None, false),
    };

    if ctrl.last_track_id != track_id {
        ctrl.last_track_id = track_id.to_string();
        if ctrl.cover_url.as_deref() != thumb_url {
            ctrl.cover_ambient_rgb = None;
            apply_accent(win, None, dark_mode, dynamic_color, island_theme);
        }
    }

    if ctrl.last_title != title {
        ctrl.last_title = title.to_string();
        win.set_track_title(SharedString::from(title));
    }

    if ctrl.last_artist != artist {
        ctrl.last_artist = artist.clone();
        win.set_track_artist(SharedString::from(artist));
    }

    if ctrl.last_playing != Some(s.is_playing) {
        ctrl.last_playing = Some(s.is_playing);
        win.set_is_playing(s.is_playing);
    }

    if ctrl.last_liked != Some(is_liked) {
        ctrl.last_liked = Some(is_liked);
        win.set_is_liked(is_liked);
    }

    let lyric_view = active_lyric_view(&s.lyrics_state, s.elapsed_ms);
    if ctrl.last_lyric != lyric_view.line {
        ctrl.last_lyric = lyric_view.line.clone();
        win.set_active_lyric(SharedString::from(&lyric_view.line));
    }
    if ctrl.last_lyric_status != lyric_view.status {
        ctrl.last_lyric_status = lyric_view.status.clone();
        win.set_lyric_status(SharedString::from(&lyric_view.status));
    }
    if ctrl.expanded
        && ((ctrl.last_lyric_progress - lyric_view.progress).abs() >= 0.004
            || (lyric_view.progress == 0.0 && ctrl.last_lyric_progress != 0.0)
            || (lyric_view.progress >= 0.999 && ctrl.last_lyric_progress < 0.999))
    {
        ctrl.last_lyric_progress = lyric_view.progress;
        win.set_lyric_progress(lyric_view.progress);
    }

    let total_secs = s
        .live_duration_secs
        .or_else(|| s.now_track.as_ref().and_then(|t| t.duration_secs));
    let elapsed_changed = ctrl.last_elapsed_secs != Some(s.elapsed_secs);
    if elapsed_changed {
        ctrl.last_elapsed_secs = Some(s.elapsed_secs);
        win.set_elapsed_label(SharedString::from(format_secs(s.elapsed_secs)));
        if s.is_playing {
            ctrl.beat_toggle = !ctrl.beat_toggle;
            win.set_beat_toggle(ctrl.beat_toggle);
        }
    }
    if ctrl.last_duration_secs != total_secs {
        ctrl.last_duration_secs = total_secs;
        let label = total_secs.map(format_secs).unwrap_or_else(|| "0:00".into());
        win.set_duration_label(SharedString::from(label));
    }
    let ratio = s.progress_ratio.clamp(0.0, 1.0);
    if (ctrl.expanded || elapsed_changed)
        && ((ctrl.last_progress_ratio - ratio).abs() >= 0.004
            || (ratio == 0.0 && ctrl.last_progress_ratio != 0.0)
            || (ratio >= 0.999 && ctrl.last_progress_ratio < 0.999))
    {
        ctrl.last_progress_ratio = ratio;
        win.set_progress_ratio(ratio);
    }

    // Fetch at most ONE tiny cover (`<= 96 px`) for the active track, or reuse cached image.
    match thumb_url {
        Some(url) if !url.is_empty() => {
            if ctrl.cover_url.as_deref() == Some(url) {
                if let Some(img) = ctrl.cached_cover.as_ref()
                    && !win.get_has_cover()
                {
                    win.set_cover(img.clone());
                    win.set_has_cover(true);
                }
            } else if ctrl.pending_cover_url.as_deref() != Some(url) {
                let scale = win.window().scale_factor().max(1.0);
                let kind = ThumbSize::list_for_scale(scale);
                ctrl.pending_cover_url = Some(url.to_string());
                ctrl.cover_url = None;
                ctrl.cached_cover = None;
                ctrl.cover_rgba = None;
                win.set_has_cover(false);
                win.set_cover(Image::default());
                let _ = cmd_tx.send(AppCommand::FetchThumb {
                    url: url.to_string(),
                    kind,
                });
            }
        }
        _ => {
            if ctrl.cover_url.is_some()
                || ctrl.pending_cover_url.is_some()
                || ctrl.cached_cover.is_some()
            {
                ctrl.cover_url = None;
                ctrl.pending_cover_url = None;
                ctrl.cached_cover = None;
                ctrl.cover_rgba = None;
                win.set_has_cover(false);
                win.set_cover(Image::default());
            }
        }
    }
    let is_playing = s.is_playing;
    drop(ctrl_guard);
    if let Some((handle, layout, island_pos, island_floating, blur_on, slide_off)) =
        pending_native_configure
    {
        #[cfg(target_os = "windows")]
        {
            let scale = handle.scale_factor();
            let pw = (layout.logical_w as f32 * scale).round() as i32;
            let ph = (layout.logical_h as f32 * scale).round() as i32;
            let area = primary_work_area();
            let (ax, ay) = compute_anchor_position(&island_pos, area, pw, ph, island_floating);
            let is_top = is_top_position(&island_pos);
            let off_px = (slide_off * scale).round() as i32;
            let gap_px = (edge_gap_logical(island_floating, is_top) * scale).round() as i32;
            handle.set_position_physical(ax, ay);
            handle.set_slide_clip_physical(off_px, gap_px, is_top);
        }
        #[cfg(not(target_os = "windows"))]
        let _ = (&island_pos, island_floating, slide_off);
        handle.configure(&layout);
        #[cfg(target_os = "linux")]
        hyprland_apply_layer_blur(blur_on);
        #[cfg(not(target_os = "linux"))]
        let _ = blur_on;
    }
    sync_motion_timer(ctrl_rc, is_playing);
}

fn set_kuro_reaction(
    ctrl_rc: &Rc<RefCell<IslandController>>,
    win: &LyraIslandWindow,
    kind: &str,
    pet_level: i32,
    duration_ms: u64,
) {
    win.set_reaction_kind(SharedString::from(kind));
    win.set_pet_level(pet_level);

    let timer = slint::Timer::default();
    let win_weak = win.as_weak();
    let ctrl_weak = Rc::downgrade(ctrl_rc);
    timer.start(
        slint::TimerMode::SingleShot,
        Duration::from_millis(duration_ms),
        move || {
            if let Some(w) = win_weak.upgrade() {
                w.set_reaction_kind(SharedString::from(""));
                w.set_pet_level(0);
            }
            if let Some(c) = ctrl_weak.upgrade() {
                let mut ctrl = c.borrow_mut();
                ctrl.rub_reversals = 0;
                ctrl.last_rub_dir = 0;
            }
        },
    );
    ctrl_rc.borrow_mut().reaction_timer = Some(timer);
}

fn start_treat_sequence(ctrl_rc: &Rc<RefCell<IslandController>>, win: &LyraIslandWindow) {
    ctrl_rc.borrow_mut().treating = true;
    win.set_reaction_kind(SharedString::from(""));
    win.set_treat_phase(1);
    schedule_treat_step(ctrl_rc, win.as_weak(), 2, 260);
}

fn schedule_treat_step(
    ctrl_rc: &Rc<RefCell<IslandController>>,
    win_weak: slint::Weak<LyraIslandWindow>,
    phase: i32,
    delay_ms: u64,
) {
    let timer = slint::Timer::default();
    let ctrl_weak = Rc::downgrade(ctrl_rc);
    timer.start(
        slint::TimerMode::SingleShot,
        Duration::from_millis(delay_ms),
        move || {
            let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) else {
                return;
            };
            w.set_treat_phase(phase);
            match phase {
                2 => schedule_treat_step(&c, w.as_weak(), 3, 300),
                3 => schedule_treat_step(&c, w.as_weak(), 4, 300),
                4 => schedule_treat_step(&c, w.as_weak(), 0, 680),
                _ => {
                    let should_collapse = {
                        let mut ctrl = c.borrow_mut();
                        ctrl.treating = false;
                        ctrl.treat_timer = None;
                        ctrl.expanded && !ctrl.hovered && !ctrl.squishing
                    };
                    if should_collapse {
                        animate_island_expand(&c, false);
                    }
                }
            }
        },
    );
    ctrl_rc.borrow_mut().treat_timer = Some(timer);
}

/// Checks whether the OS pointer currently sits inside the live Island bounds (plus a small
/// tolerance margin). Returns `None` on platforms without global cursor queries.
fn is_cursor_inside_island_rect(ctrl: &IslandController, pad_logical: f32) -> Option<bool> {
    #[cfg(target_os = "windows")]
    {
        #[repr(C)]
        struct Point {
            x: i32,
            y: i32,
        }
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetCursorPos(lp_point: *mut Point) -> i32;
        }
        let (rx, ry, rw, rh, scale) = if let Some(handle) = ctrl.native_surface.as_ref() {
            let (x, y, w, h) = handle.physical_rect()?;
            (x, y, w, h, handle.scale_factor())
        } else {
            let win = ctrl.window.as_ref()?;
            let pos = win.window().position();
            let sz = win.window().size();
            (
                pos.x,
                pos.y,
                sz.width as i32,
                sz.height as i32,
                win.window().scale_factor().max(1.0),
            )
        };
        let mut pt = Point { x: 0, y: 0 };
        // SAFETY: Stack-allocated Win32 `POINT` passed to `GetCursorPos`.
        if unsafe { GetCursorPos(&mut pt as *mut Point) } == 0 {
            return None;
        }
        let pad = (pad_logical * scale).round() as i32;
        Some(
            pt.x >= rx - pad
                && pt.x <= rx + rw + pad
                && pt.y >= ry - pad
                && pt.y <= ry + rh + pad,
        )
    }
    #[cfg(target_os = "linux")]
    {
        let (cx, cy) = global_cursor_pos_logical(1.0)?;
        let area = primary_overlay_bounds();
        let ui_s = crate::core::config::clamp_island_scale(ctrl.island_scale);
        let ear = if ctrl.island_floating {
            0.0
        } else {
            NOTCH_EAR_PX
        };
        let total_w = ((ctrl.current_w + ear * 2.0) * ui_s).round() as i32;
        let total_h = (ctrl.current_h * ui_s).round() as i32;
        let (ax, ay) = compute_anchor_position(
            &ctrl.position_mode,
            area,
            total_w,
            total_h,
            ctrl.island_floating,
        );
        Some(
            cx >= ax as f32 - pad_logical
                && cx <= (ax + total_w) as f32 + pad_logical
                && cy >= ay as f32 - pad_logical
                && cy <= (ay + total_h) as f32 + pad_logical,
        )
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = (ctrl, pad_logical);
        None
    }
}

/// Runs a lightweight 300 ms cursor watchdog ONLY while the Island is hovered or expanded
/// (0% CPU at rest) so missed `WM_MOUSELEAVE` or unmounted `TouchArea` hover flags can NEVER
/// leave Lyra Island stuck open.
fn ensure_hover_watchdog(ctrl_rc: &Rc<RefCell<IslandController>>, sink: &ActionSink) {
    if ctrl_rc
        .try_borrow()
        .is_ok_and(|c| c.hover_watchdog_timer.is_some() || (!c.expanded && !c.hovered))
    {
        return;
    }
    let timer = slint::Timer::default();
    let ctrl_weak = Rc::downgrade(ctrl_rc);
    let sink_clone = Rc::clone(sink);
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(HOVER_WATCHDOG_MS),
        move || {
            let Some(c) = ctrl_weak.upgrade() else {
                return;
            };
            let (should_collapse, arm_summon_hide) = {
                let Ok(mut ctrl) = c.try_borrow_mut() else {
                    return;
                };
                if !ctrl.is_visible() || (!ctrl.expanded && !ctrl.hovered) {
                    ctrl.hover_watchdog_timer = None;
                    return;
                }
                if ctrl.squishing || ctrl.treating || ctrl.morph_timer.is_some() {
                    return;
                }
                let cursor_outside = is_cursor_inside_island_rect(&ctrl, 8.0) == Some(false);
                if cursor_outside {
                    ctrl.hovered = false;
                    ctrl.collapse_timer = None;
                    let collapse = ctrl.expanded;
                    let arm_hide = ctrl.manual_summon && ctrl.summon_auto_hide_timer.is_none();
                    if !collapse {
                        ctrl.hover_watchdog_timer = None;
                    }
                    (collapse, arm_hide)
                } else if !ctrl.hovered && ctrl.expanded && ctrl.collapse_timer.is_none() {
                    (true, false)
                } else {
                    (false, false)
                }
            };
            if arm_summon_hide {
                arm_manual_summon_auto_hide(&c, &sink_clone);
            }
            if should_collapse {
                animate_island_expand(&c, false);
            }
        },
    );
    if let Ok(mut ctrl) = ctrl_rc.try_borrow_mut() {
        ctrl.hover_watchdog_timer = Some(timer);
    }
}

fn create_island_window(
    ctrl_rc: &Rc<RefCell<IslandController>>,
    s: &ShellState,
    sink: &ActionSink,
) {
    let initial_click_through = ctrl_rc.borrow().click_through_active;
    let island_scale = crate::core::config::clamp_island_scale(s.config.island_scale);
    let initial_layout = build_surface_layout(
        &s.config.island_position,
        s.config.island_floating,
        COMPACT_WIDTH,
        COMPACT_HEIGHT,
        island_scale,
        initial_click_through,
    );
    let start_slide_off = hidden_slide_offset_logical(
        COMPACT_HEIGHT,
        island_scale,
        s.config.island_floating,
        is_top_position(&s.config.island_position),
    );
    let Ok((win, native_surface)) =
        create_island_window_with_native_surface(&initial_layout, LyraIslandWindow::new)
    else {
        return;
    };
    let has_native_surface = native_surface.is_some();
    win.set_transparent_surface(has_native_surface);

    let (cached_cover, cached_ambient) = {
        let c = ctrl_rc.borrow();
        (c.cached_cover.clone(), c.cover_ambient_rgb)
    };

    win.set_dark_mode(s.config.dark_mode);
    win.set_island_theme(SharedString::from(&s.config.island_theme));
    win.set_island_floating(s.config.island_floating);
    win.set_is_top_snap(is_top_position(&s.config.island_position));
    win.set_glass_style(SharedString::from(&s.config.island_glass_style));
    win.set_glass_opacity(s.config.island_opacity);
    win.set_blur_mode(SharedString::from(&s.config.island_blur_mode));
    apply_accent(
        &win,
        cached_ambient,
        s.config.dark_mode,
        s.config.dynamic_color,
        &s.config.island_theme,
    );
    if let Some(img) = cached_cover {
        win.set_cover(img);
        win.set_has_cover(true);
    }

    // Smooth hover-to-expand + graceful debounced collapse + cursor watchdog on the single window
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let sink_hover = Rc::clone(sink);
        win.on_hover_changed(move |inside| {
            let Some(ctrl_rc) = ctrl_weak.upgrade() else {
                return;
            };
            if inside {
                enum HoverEnter {
                    None,
                    ExpandNow,
                    DeferAfterGuard(Duration),
                }
                let action = {
                    let Ok(mut ctrl) = ctrl_rc.try_borrow_mut() else {
                        return;
                    };
                    ctrl.hovered = true;
                    ctrl.collapse_timer = None;
                    ctrl.summon_auto_hide_timer = None;
                    let resume_slide = if ctrl.hiding {
                        ctrl.hidden_by_smart = false;
                        ctrl.peek_until =
                            Some(Instant::now() + Duration::from_millis(EDGE_PEEK_HOLD_MS));
                        ctrl.window
                            .as_ref()
                            .map(|w| (w.as_weak(), ctrl.slide_offset))
                    } else {
                        None
                    };
                    if let Some((w, off)) = resume_slide {
                        drop(ctrl);
                        start_edge_slide(
                            &ctrl_rc,
                            w,
                            off,
                            0.0,
                            true,
                            SlideFinish::StayVisible,
                        );
                        let Ok(ctrl) = ctrl_rc.try_borrow() else {
                            return;
                        };
                        if ctrl.expanded {
                            HoverEnter::None
                        } else {
                            HoverEnter::DeferAfterGuard(Duration::from_millis(200))
                        }
                    } else if ctrl.expanded {
                        HoverEnter::None
                    } else if let Some(opened) = ctrl.opened_at
                        && opened.elapsed() < Duration::from_millis(INITIAL_HOVER_GUARD_MS)
                    {
                        let guard = Duration::from_millis(INITIAL_HOVER_GUARD_MS);
                        HoverEnter::DeferAfterGuard(
                            guard.saturating_sub(opened.elapsed()) + Duration::from_millis(20),
                        )
                    } else {
                        HoverEnter::ExpandNow
                    }
                };
                match action {
                    HoverEnter::None => {}
                    HoverEnter::ExpandNow => {
                        animate_island_expand(&ctrl_rc, true);
                    }
                    HoverEnter::DeferAfterGuard(delay) => {
                        let timer = slint::Timer::default();
                        let ctrl_guard = Rc::downgrade(&ctrl_rc);
                        let sink_guard = Rc::clone(&sink_hover);
                        timer.start(slint::TimerMode::SingleShot, delay, move || {
                            let Some(c) = ctrl_guard.upgrade() else {
                                return;
                            };
                            let should_expand = {
                                let Ok(mut ctrl) = c.try_borrow_mut() else {
                                    return;
                                };
                                ctrl.hover_guard_timer = None;
                                if ctrl.hovered
                                    && !ctrl.expanded
                                    && is_cursor_inside_island_rect(&ctrl, 6.0) != Some(false)
                                {
                                    true
                                } else {
                                    if is_cursor_inside_island_rect(&ctrl, 6.0) == Some(false) {
                                        ctrl.hovered = false;
                                    }
                                    false
                                }
                            };
                            if should_expand {
                                animate_island_expand(&c, true);
                                ensure_hover_watchdog(&c, &sink_guard);
                            }
                        });
                        if let Ok(mut ctrl) = ctrl_rc.try_borrow_mut() {
                            ctrl.hover_guard_timer = Some(timer);
                        }
                    }
                }
                ensure_hover_watchdog(&ctrl_rc, &sink_hover);
            } else {
                let (should_arm, is_manual_summon) = {
                    let Ok(mut ctrl) = ctrl_rc.try_borrow_mut() else {
                        return;
                    };
                    ctrl.hovered = false;
                    ctrl.hover_guard_timer = None;
                    (ctrl.expanded, ctrl.manual_summon)
                };
                if is_manual_summon {
                    arm_manual_summon_auto_hide(&ctrl_rc, &sink_hover);
                }
                if should_arm {
                    let timer = slint::Timer::default();
                    let ctrl_timer = Rc::downgrade(&ctrl_rc);
                    timer.start(
                        slint::TimerMode::SingleShot,
                        Duration::from_millis(COLLAPSE_GRACE_MS),
                        move || {
                            if let Some(c) = ctrl_timer.upgrade() {
                                let can_collapse = c.try_borrow().is_ok_and(|ctrl| {
                                    ctrl.expanded
                                        && !ctrl.hovered
                                        && !ctrl.squishing
                                        && !ctrl.treating
                                });
                                if can_collapse {
                                    animate_island_expand(&c, false);
                                }
                            }
                        },
                    );
                    if let Ok(mut ctrl) = ctrl_rc.try_borrow_mut() {
                        ctrl.collapse_timer = Some(timer);
                    }
                    ensure_hover_watchdog(&ctrl_rc, &sink_hover);
                }
            }
        });
    }

    // Playback & cover-click restore
    {
        let sink = Rc::clone(sink);
        win.on_toggle_play(move || sink(IslandAction::TogglePlay));
    }
    {
        let sink = Rc::clone(sink);
        win.on_prev_track(move || sink(IslandAction::PrevTrack));
    }
    {
        let sink = Rc::clone(sink);
        win.on_next_track(move || sink(IslandAction::NextTrack));
    }
    {
        let sink = Rc::clone(sink);
        win.on_toggle_like(move || sink(IslandAction::ToggleLike));
    }
    {
        let sink = Rc::clone(sink);
        win.on_seek_ratio(move |ratio| {
            let scaled = (ratio.clamp(0.0, 1.0) * 10_000.0).round() as u32;
            sink(IslandAction::SeekRatio(scaled));
        });
    }
    {
        let sink = Rc::clone(sink);
        win.on_open_main(move || sink(IslandAction::OpenMain));
    }

    // Multi-zone Kuro interaction: 0 = Forehead Headpat, 1 = Nose Boop, 2 = Chin Scritch
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let win_weak = win.as_weak();
        win.on_kuro_zone_clicked(move |zone| {
            let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) else {
                return;
            };
            if c.try_borrow().map_or(true, |ctrl| ctrl.treating) {
                return;
            }
            match zone {
                1 => set_kuro_reaction(&c, &w, "boop", 0, 1050),
                2 => set_kuro_reaction(&c, &w, "chin", 1, 1250),
                _ => {
                    let now = Instant::now();
                    let level = {
                        let Ok(mut ctrl) = c.try_borrow_mut() else {
                            return;
                        };
                        let within = ctrl.last_pet_at.is_some_and(|t| {
                            now.duration_since(t) <= Duration::from_millis(PET_COMBO_WINDOW_MS)
                        });
                        ctrl.pet_combo = if within {
                            (ctrl.pet_combo + 1).min(3)
                        } else {
                            1
                        };
                        ctrl.last_pet_at = Some(now);
                        ctrl.pet_combo as i32
                    };
                    set_kuro_reaction(&c, &w, "pat", level, 1350);
                }
            }
        });
    }

    // Real back-and-forth head-scritch rub physics
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let win_weak = win.as_weak();
        win.on_kuro_rub_moved(move |nx, _ny| {
            let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) else {
                return;
            };
            let trigger = {
                let Ok(mut ctrl) = c.try_borrow_mut() else {
                    return;
                };
                if ctrl.treating {
                    None
                } else {
                    let now = Instant::now();
                    if ctrl
                        .last_rub_at
                        .is_some_and(|t| now.duration_since(t) > Duration::from_millis(RUB_WINDOW_MS))
                    {
                        ctrl.rub_reversals = 0;
                        ctrl.last_rub_dir = 0;
                    }
                    ctrl.last_rub_at = Some(now);
                    if let Some(prev_x) = ctrl.last_rub_x {
                        let dx = nx - prev_x;
                        if dx.abs() >= 0.14 {
                            let dir = if dx > 0.0 { 1 } else { -1 };
                            ctrl.last_rub_x = Some(nx);
                            if ctrl.last_rub_dir != 0 && ctrl.last_rub_dir != dir {
                                ctrl.rub_reversals = ctrl.rub_reversals.saturating_add(1);
                                ctrl.rub_wiggle = !ctrl.rub_wiggle;
                            }
                            ctrl.last_rub_dir = dir;
                        }
                    } else {
                        ctrl.last_rub_x = Some(nx);
                    }
                    if ctrl.rub_reversals >= 2 {
                        let level = if ctrl.rub_reversals >= 4 { 2 } else { 1 };
                        Some((ctrl.rub_wiggle, level))
                    } else {
                        None
                    }
                }
            };
            if let Some((wiggle, level)) = trigger {
                w.set_rub_wiggle(wiggle);
                set_kuro_reaction(&c, &w, "scritch", level, 1100);
            }
        });
    }

    // Squish & spring-back face drag on Kuro
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let win_weak = win.as_weak();
        win.on_kuro_squish_changed(move |px, py| {
            if let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) {
                {
                    let Ok(mut ctrl) = c.try_borrow_mut() else {
                        return;
                    };
                    ctrl.squishing = true;
                    ctrl.reaction_timer = None;
                }
                w.set_drag_pull_x(px);
                w.set_drag_pull_y(py);
                w.set_reaction_kind(SharedString::from("squish"));
            }
        });
    }
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let win_weak = win.as_weak();
        win.on_kuro_squish_released(move || {
            if let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) {
                let Ok(mut ctrl) = c.try_borrow_mut() else {
                    return;
                };
                ctrl.squishing = false;
                drop(ctrl);
                w.set_drag_pull_x(0.0);
                w.set_drag_pull_y(0.0);
                set_kuro_reaction(&c, &w, "pat", 1, 900);
            }
        });
    }

    // Multi-phase Fish Treat eating sequence
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let win_weak = win.as_weak();
        win.on_feed_treat(move || {
            if let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) {
                start_treat_sequence(&c, &w);
            }
        });
    }

    win.window()
        .on_close_requested(|| slint::CloseRequestResponse::KeepWindowShown);

    let win_weak_for_slide = win.as_weak();
    if let Some(handle) = native_surface.as_ref() {
        let ear_pad_x = if s.config.island_floating {
            0.0
        } else {
            NOTCH_EAR_PX
        };
        win.set_edge_pad_x(ear_pad_x);
        win.set_edge_tuck_top(0.0);
        win.set_edge_tuck_bottom(0.0);

        #[cfg(target_os = "linux")]
        {
            let blur_on =
                s.config.island_blur_mode != "off" && s.config.island_glass_style != "solid";
            hyprland_apply_layer_blur(blur_on);
            handle.set_slide_offset_logical(start_slide_off.round().max(0.0) as i32);
        }

        #[cfg(target_os = "windows")]
        {
            let scale = handle.scale_factor();
            let pw = (initial_layout.logical_w as f32 * scale).round() as i32;
            let ph = (initial_layout.logical_h as f32 * scale).round() as i32;
            let work_area = primary_work_area();
            let (ax, ay) = compute_anchor_position(
                &s.config.island_position,
                work_area,
                pw,
                ph,
                s.config.island_floating,
            );
            let is_top = is_top_position(&s.config.island_position);
            let off_px = (start_slide_off * scale).round() as i32;
            let gap_px = (edge_gap_logical(s.config.island_floating, is_top) * scale).round() as i32;
            handle.set_position_physical(ax, ay);
            handle.set_slide_clip_physical(off_px, gap_px, is_top);
        }

        let _ = win.show();
        handle.configure(&initial_layout);
    } else {
        // Fallback path (Linux X11 / GNOME Wayland without wlr-layer-shell / macOS / Win32 fallback).
        let scale = win.window().scale_factor().max(1.0);
        #[cfg(target_os = "windows")]
        let ear_pad_x = if s.config.island_floating {
            0.0
        } else {
            WIN_NOTCH_EAR_PX
        };
        #[cfg(not(target_os = "windows"))]
        let ear_pad_x = 0.0f32;
        win.set_edge_pad_x(ear_pad_x);

        #[cfg(target_os = "linux")]
        let (tuck_top, tuck_bottom) = {
            let blur_on =
                s.config.island_blur_mode != "off" && s.config.island_glass_style != "solid";
            let alpha =
                effective_glass_alpha(&s.config.island_glass_style, s.config.island_opacity);
            hyprland_prepare_spawn_rule(
                &s.config.island_position,
                (COMPACT_WIDTH * island_scale).round() as i32,
                (COMPACT_HEIGHT * island_scale).round() as i32,
                blur_on,
                &s.config.island_theme,
                s.config.island_floating,
                alpha,
            )
        };
        #[cfg(not(target_os = "linux"))]
        let (tuck_top, tuck_bottom) = (0i32, 0i32);

        win.set_edge_tuck_top(tuck_top as f32);
        win.set_edge_tuck_bottom(tuck_bottom as f32);

        let pw = ((COMPACT_WIDTH + ear_pad_x * 2.0) * island_scale * scale).round() as u32;
        let ph = ((COMPACT_HEIGHT * island_scale + (tuck_top + tuck_bottom) as f32) * scale)
            .round() as u32;
        win.window().set_size(PhysicalSize::new(pw, ph));

        let work_area = primary_work_area();
        let (ax, ay) = compute_anchor_position(
            &s.config.island_position,
            work_area,
            pw as i32,
            ph as i32,
            s.config.island_floating,
        );

        #[cfg(target_os = "windows")]
        let slide_start_y = if is_top_position(&s.config.island_position) {
            ay - (start_slide_off * scale).round() as i32
        } else {
            ay + (start_slide_off * scale).round() as i32
        };
        #[cfg(target_os = "windows")]
        win.window()
            .set_position(PhysicalPosition::new(ax, slide_start_y));
        #[cfg(not(target_os = "windows"))]
        win.window().set_position(PhysicalPosition::new(ax, ay));

        let _ = win.show();
        apply_island_backdrop(
            &win,
            s.config.dark_mode,
            &s.config.island_blur_mode,
            &s.config.island_glass_style,
            s.config.island_opacity,
            &s.config.island_theme,
            s.config.island_floating,
        );
        #[cfg(target_os = "windows")]
        {
            let real_scale = win.window().scale_factor().max(1.0);
            let rpw = ((COMPACT_WIDTH + ear_pad_x * 2.0) * island_scale * real_scale).round() as u32;
            let rph = (COMPACT_HEIGHT * island_scale * real_scale).round() as u32;
            win.window().set_size(PhysicalSize::new(rpw, rph));
            apply_win32_notch_region(
                win.window(),
                rpw as i32,
                rph as i32,
                real_scale * island_scale,
                is_top_position(&s.config.island_position),
                s.config.island_floating,
            );
        }

        schedule_hyprland_initial_snap(Rc::downgrade(ctrl_rc));
    }

    let should_run_slide_in = native_surface.is_some() || cfg!(target_os = "windows");
    {
        let mut ctrl_guard = ctrl_rc.borrow_mut();
        let ctrl = &mut *ctrl_guard;
        ctrl.position_mode = s.config.island_position.clone();
        ctrl.island_theme = s.config.island_theme.clone();
        ctrl.island_floating = s.config.island_floating;
        ctrl.island_scale = island_scale;
        ctrl.blur_mode = s.config.island_blur_mode.clone();
        ctrl.glass_style = s.config.island_glass_style.clone();
        ctrl.glass_opacity = s.config.island_opacity;
        ctrl.opened_at = Some(Instant::now());
        ctrl.current_w = COMPACT_WIDTH;
        ctrl.current_h = COMPACT_HEIGHT;
        ctrl.slide_offset = if should_run_slide_in {
            start_slide_off
        } else {
            0.0
        };
        ctrl.hiding = false;
        ctrl.expanded = false;
        ctrl.native_surface = native_surface;
        ctrl.window = Some(win);
    }
    if should_run_slide_in {
        start_edge_slide(
            ctrl_rc,
            win_weak_for_slide,
            start_slide_off,
            0.0,
            true,
            SlideFinish::StayVisible,
        );
    }
}

fn preset_accent_rgb(island_theme: &str, dark_mode: bool) -> [u8; 3] {
    match (island_theme, dark_mode) {
        ("cyber", true) => [0x38, 0xbd, 0xf8],
        ("cyber", false) => [0x02, 0x84, 0xc7],
        ("vinyl", true) => [0xfb, 0xbf, 0x24],
        ("vinyl", false) => [0xb4, 0x53, 0x09],
        ("minimal", true) => [0xf4, 0xf4, 0xf5],
        ("minimal", false) => [0x18, 0x18, 0x1b],
        (_, true) => [0xf4, 0xa7, 0x96],
        (_, false) => [0xa8, 0x35, 0x26],
    }
}

fn apply_accent(
    win: &LyraIslandWindow,
    ambient: Option<[u8; 3]>,
    dark_mode: bool,
    dynamic: bool,
    island_theme: &str,
) {
    let rgb = if dynamic && island_theme == "nyanko" && let Some(rgb) = ambient {
        derive_dynamic_palette(rgb, dark_mode, true).accent
    } else {
        preset_accent_rgb(island_theme, dark_mode)
    };
    win.set_accent_color(Color::from_rgb_u8(rgb[0], rgb[1], rgb[2]));
}

/// Computes the live synced lyric line, fallback status hint, and karaoke line progress
/// for the Island capsule.
pub fn active_lyric_view(lyrics_state: &LyricsState, elapsed_ms: u64) -> IslandLyricView {
    match lyrics_state {
        LyricsState::Loading => IslandLyricView {
            line: String::new(),
            status: "Fetching synced lyrics...".to_string(),
            progress: 0.0,
        },
        LyricsState::Synced { lines, .. } => {
            let lead_ms = elapsed_ms.saturating_add(LYRIC_TIMING_LEAD_MS);
            if let Some(idx) = active_line_index(lines, lead_ms)
                && let Some(line) = lines.get(idx)
            {
                let progress = active_line_progress(lines, idx, lead_ms).clamp(0.0, 1.0);
                if line.is_instrumental {
                    return IslandLyricView {
                        line: String::new(),
                        status: "Instrumental ♪".to_string(),
                        progress,
                    };
                }
                let text = line.text.trim();
                if !text.is_empty() {
                    return IslandLyricView {
                        line: text.to_string(),
                        status: String::new(),
                        progress,
                    };
                }
            }
            IslandLyricView {
                line: String::new(),
                status: "Waiting for vocals...".to_string(),
                progress: 0.0,
            }
        }
        LyricsState::Plain { lines, .. } => {
            let first = lines
                .iter()
                .map(|l| l.trim())
                .find(|l| !l.is_empty())
                .unwrap_or("");
            IslandLyricView {
                line: String::new(),
                status: if first.is_empty() {
                    "Plain lyrics available".to_string()
                } else {
                    first.to_string()
                },
                progress: 0.0,
            }
        }
        LyricsState::NotFound | LyricsState::Idle => IslandLyricView {
            line: String::new(),
            status: String::new(),
            progress: 0.0,
        },
    }
}

/// Computes the top-left window position for `top_center`, `top_right`, `bottom_center`,
/// `bottom_right`, or `bottom_left` snapped cleanly to the visible screen work area.
/// When `floating == false` (Docked Notch), snaps flush (`0px` edge gap) against the top/bottom edge.
pub fn compute_anchor_position(
    mode: &str,
    work_area: ScreenRect,
    win_w: i32,
    win_h: i32,
    floating: bool,
) -> (i32, i32) {
    let max_x = (work_area.x + work_area.w - win_w).max(work_area.x);
    let max_y = (work_area.y + work_area.h - win_h).max(work_area.y);
    let side_margin = 12;
    let top_margin = if floating { 6 } else { 0 };
    let bottom_margin = if floating { 10 } else { 0 };
    match mode {
        "top_right" => (
            (work_area.x + work_area.w - win_w - side_margin).clamp(work_area.x, max_x),
            (work_area.y + top_margin).clamp(work_area.y, max_y),
        ),
        "bottom_center" => (
            work_area.x + ((work_area.w - win_w) / 2).max(0),
            (work_area.y + work_area.h - win_h - bottom_margin).clamp(work_area.y, max_y),
        ),
        "bottom_right" => (
            (work_area.x + work_area.w - win_w - side_margin).clamp(work_area.x, max_x),
            (work_area.y + work_area.h - win_h - bottom_margin).clamp(work_area.y, max_y),
        ),
        "bottom_left" => (
            (work_area.x + side_margin).clamp(work_area.x, max_x),
            (work_area.y + work_area.h - win_h - bottom_margin).clamp(work_area.y, max_y),
        ),
        _ => (
            work_area.x + ((work_area.w - win_w) / 2).max(0),
            (work_area.y + top_margin).clamp(work_area.y, max_y),
        ),
    }
}

fn apply_island_backdrop(
    win: &LyraIslandWindow,
    dark_mode: bool,
    blur_mode: &str,
    glass_style: &str,
    glass_opacity: f32,
    island_theme: &str,
    floating: bool,
) {
    #[cfg(target_os = "windows")]
    apply_win32_backdrop(
        win.window(),
        dark_mode,
        blur_mode,
        glass_style,
        glass_opacity,
        island_theme,
        floating,
    );

    #[cfg(not(target_os = "windows"))]
    let _ = (
        win,
        dark_mode,
        blur_mode,
        glass_style,
        glass_opacity,
        island_theme,
        floating,
    );
}

#[cfg(target_os = "windows")]
fn island_native_hwnd(
    win: Option<&LyraIslandWindow>,
    native_surface: Option<&NativeIslandHandle>,
) -> Option<isize> {
    if let Some(h) = native_surface.map(|s| s.hwnd()).filter(|&id| id != 0) {
        return Some(h);
    }
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let w = win?;
    let handle = w.window().window_handle();
    let wh = handle.window_handle().ok()?;
    if let RawWindowHandle::Win32(h) = wh.as_raw() {
        Some(h.hwnd.get())
    } else {
        None
    }
}

#[cfg(not(target_os = "windows"))]
fn island_native_hwnd(
    _win: Option<&LyraIslandWindow>,
    _native_surface: Option<&NativeIslandHandle>,
) -> Option<isize> {
    None
}

#[cfg(target_os = "windows")]
fn apply_win32_backdrop(
    window: &slint::Window,
    dark_mode: bool,
    blur_mode: &str,
    glass_style: &str,
    glass_opacity: f32,
    island_theme: &str,
    floating: bool,
) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: isize,
            dw_attribute: u32,
            pv_attribute: *const core::ffi::c_void,
            cb_attribute: u32,
        ) -> i32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowLongW(hwnd: isize, n_index: i32) -> i32;
        fn SetWindowLongW(hwnd: isize, n_index: i32, dw_new_long: i32) -> i32;
        fn SetLayeredWindowAttributes(hwnd: isize, cr_key: u32, b_alpha: u8, dw_flags: u32) -> i32;
    }

    const DWMWA_NCRENDERING_POLICY: u32 = 2;
    const DWMNCRP_DISABLED: u32 = 1;
    const DWMNCRP_USEWINDOWSTYLE: u32 = 0;
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWA_BORDER_COLOR: u32 = 34;
    const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
    const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
    const DWMWCP_DONOTROUND: u32 = 1;
    const DWMWCP_ROUND: u32 = 2;
    const DWMWCP_ROUNDSMALL: u32 = 3;
    const DWMSBT_NONE: u32 = 1;
    const DWMSBT_MAINWINDOW: u32 = 2; // Mica
    const DWMSBT_TRANSIENTWINDOW: u32 = 3; // Acrylic
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOOLWINDOW: i32 = 0x0000_0080;
    const WS_EX_APPWINDOW: i32 = 0x0004_0000;
    const WS_EX_LAYERED: i32 = 0x0008_0000;
    const LWA_ALPHA: u32 = 0x0000_0002;

    // Docked Notch uses `SetWindowRgn` polygon clipping; DWM system backdrops ignore `SetWindowRgn`
    // and paint a full sharp rectangle behind the notch, so disable DWM backdrop + NC border when docked.
    let backdrop_val: u32 = if !floating || glass_style == "solid" || blur_mode == "off" {
        DWMSBT_NONE
    } else if blur_mode == "soft" {
        DWMSBT_MAINWINDOW
    } else {
        DWMSBT_TRANSIENTWINDOW
    };
    let ncrp_val: u32 = if !floating {
        DWMNCRP_DISABLED
    } else {
        DWMNCRP_USEWINDOWSTYLE
    };
    let corner_val: u32 = if !floating {
        DWMWCP_DONOTROUND
    } else if island_theme == "cyber" {
        DWMWCP_ROUNDSMALL
    } else {
        DWMWCP_ROUND
    };
    let alpha_u8 = (effective_glass_alpha(glass_style, glass_opacity) * 255.0)
        .round()
        .clamp(96.0, 255.0) as u8;

    let handle = window.window_handle();
    if let Ok(wh) = handle.window_handle()
        && let RawWindowHandle::Win32(h) = wh.as_raw()
    {
        let hwnd = h.hwnd.get();
        let dark_val: u32 = u32::from(dark_mode);
        let border_none: u32 = DWMWA_COLOR_NONE;
        // SAFETY: Valid Win32 HWND + stack-allocated 4-byte `u32` DWM attribute values & standard
        // layered/toolwindow extended style updates.
        unsafe {
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
            let next_ex = (ex | WS_EX_TOOLWINDOW | WS_EX_LAYERED) & !WS_EX_APPWINDOW;
            if next_ex != ex {
                let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, next_ex);
            }
            let _ = SetLayeredWindowAttributes(hwnd, 0, alpha_u8, LWA_ALPHA);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_NCRENDERING_POLICY,
                (&ncrp_val as *const u32).cast(),
                4,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&border_none as *const u32).cast(),
                4,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark_val as *const u32).cast(),
                4,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner_val as *const u32).cast(),
                4,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&backdrop_val as *const u32).cast(),
                4,
            );
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn query_desktop_context(mode: &str, own_hwnd: Option<isize>) -> DesktopContext {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHQueryUserNotificationState(pquns: *mut i32) -> i32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> isize;
        fn GetClassNameW(hwnd: isize, lp_class_name: *mut u16, n_max_count: i32) -> i32;
        fn GetWindowRect(hwnd: isize, lp_rect: *mut Rect) -> i32;
        fn GetWindowLongW(hwnd: isize, n_index: i32) -> i32;
        fn IsZoomed(hwnd: isize) -> i32;
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn GetCursorPos(lp_point: *mut Point) -> i32;
    }

    const QUNS_BUSY: i32 = 2;
    const QUNS_RUNNING_D3D_FULL_SCREEN: i32 = 3;
    const QUNS_PRESENTATION_MODE: i32 = 4;
    const GWL_STYLE: i32 = -16;
    const WS_CAPTION: i32 = 0x00C0_0000;
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;

    // 1. Official Windows fullscreen / D3D game detector
    let mut quns: i32 = 0;
    // SAFETY: Stack-allocated `i32` output pointer passed to Win32 `SHQueryUserNotificationState`.
    let hr = unsafe { SHQueryUserNotificationState(&mut quns as *mut i32) };
    if hr == 0 && matches!(quns, QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE) {
        return DesktopContext::FullscreenOrGame;
    }

    // 2. Check foreground window (Desktop vs Island itself vs Borderless Fullscreen vs App)
    // SAFETY: Standard Win32 user32 queries with stack-allocated buffers.
    let fg = unsafe { GetForegroundWindow() };
    if fg == 0 || own_hwnd == Some(fg) {
        return DesktopContext::Desktop;
    }

    let mut class_buf = [0u16; 64];
    // SAFETY: `class_buf` has capacity 64 `u16` elements.
    let len = unsafe { GetClassNameW(fg, class_buf.as_mut_ptr(), class_buf.len() as i32) };
    if len > 0 {
        let cls = String::from_utf16_lossy(&class_buf[..len as usize]);
        if matches!(
            cls.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            return DesktopContext::Desktop;
        }
    }

    // Borderless fullscreen game/video heuristic (covers entire primary screen rect, excluding
    // normal maximized desktop windows with `WS_CAPTION` on auto-hide taskbars).
    let mut r = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: Stack-allocated `Rect` pointer + standard system metric / style queries.
    let (got_rect, scr_w, scr_h, style, zoomed) = unsafe {
        (
            GetWindowRect(fg, &mut r as *mut Rect),
            GetSystemMetrics(SM_CXSCREEN),
            GetSystemMetrics(SM_CYSCREEN),
            GetWindowLongW(fg, GWL_STYLE),
            IsZoomed(fg) != 0,
        )
    };
    let normal_maximized_app = zoomed && (style & WS_CAPTION) == WS_CAPTION;
    if !normal_maximized_app
        && got_rect != 0
        && scr_w > 0
        && scr_h > 0
        && r.left <= 0
        && r.top <= 0
        && r.right >= scr_w
        && r.bottom >= scr_h
    {
        return DesktopContext::FullscreenOrGame;
    }

    // 3. Normal app focused -> check if cursor touches snapped screen edge for edge-peek
    let mut pt = Point { x: -1, y: -1 };
    // SAFETY: Stack-allocated `Point` pointer.
    let got_pt = unsafe { GetCursorPos(&mut pt as *mut Point) };
    let work_area = primary_work_area();
    let cursor_at_edge = got_pt != 0 && cursor_near_snap_edge(pt.x, pt.y, work_area, mode);
    DesktopContext::NormalApp { cursor_at_edge }
}

#[cfg(target_os = "linux")]
pub(crate) fn query_desktop_context(mode: &str, _own_hwnd: Option<isize>) -> DesktopContext {
    let Some(sock) = hyprland_socket_path() else {
        return DesktopContext::Desktop;
    };

    // 1. Check active window for fullscreen (game / fullscreen browser video) or Island focus
    if let Some(raw_win) = hyprland_ipc_query(&sock, "j/activewindow")
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw_win)
    {
        let fs = val
            .get("fullscreen")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let fs_client = val
            .get("fullscreenClient")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if fs > 0 || fs_client > 0 {
            return DesktopContext::FullscreenOrGame;
        }
        if val.get("title").and_then(|v| v.as_str()) == Some("Lyra Island") {
            return DesktopContext::Desktop;
        }
    }

    // 2. Check if active workspace is empty desktop vs has visible non-Island app windows
    let active_ws_id = hyprland_ipc_query(&sock, "j/activeworkspace")
        .and_then(|r| serde_json::from_str::<serde_json::Value>(&r).ok())
        .and_then(|v| v.get("id").and_then(|id| id.as_i64()));

    if let (Some(ws_id), Some(raw_clients)) = (active_ws_id, hyprland_ipc_query(&sock, "j/clients"))
        && let Ok(clients) = serde_json::from_str::<serde_json::Value>(&raw_clients)
        && let Some(list) = clients.as_array()
    {
        let has_other_window = list.iter().any(|c| {
            let mapped = c.get("mapped").and_then(|v| v.as_bool()).unwrap_or(false);
            let hidden = c.get("hidden").and_then(|v| v.as_bool()).unwrap_or(false);
            let title = c.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let c_ws = c
                .get("workspace")
                .and_then(|w| w.get("id"))
                .and_then(|id| id.as_i64());
            mapped && !hidden && title != "Lyra Island" && c_ws == Some(ws_id)
        });
        if !has_other_window {
            return DesktopContext::Desktop;
        }
    } else {
        return DesktopContext::Desktop;
    }

    // 3. Normal app on active workspace -> check cursor edge-peek via `j/cursorpos`
    let work_area = hyprland_focused_work_area(&sock).unwrap_or(ScreenRect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    });
    let cursor_at_edge = hyprland_ipc_query(&sock, "j/cursorpos")
        .and_then(|r| serde_json::from_str::<serde_json::Value>(&r).ok())
        .and_then(|v| {
            Some((
                v.get("x")?.as_i64()? as i32,
                v.get("y")?.as_i64()? as i32,
            ))
        })
        .is_some_and(|(cx, cy)| cursor_near_snap_edge(cx, cy, work_area, mode));

    DesktopContext::NormalApp { cursor_at_edge }
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub(crate) fn query_desktop_context(_mode: &str, _own_hwnd: Option<isize>) -> DesktopContext {
    DesktopContext::Desktop
}

#[cfg(target_os = "linux")]
fn hyprland_socket_path() -> Option<std::path::PathBuf> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    if sig.trim().is_empty() {
        return None;
    }
    if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
        let p = std::path::PathBuf::from(rt)
            .join("hypr")
            .join(&sig)
            .join(".socket.sock");
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(entries) = std::fs::read_dir("/run/user") {
        for entry in entries.flatten() {
            let p = entry.path().join("hypr").join(&sig).join(".socket.sock");
            if p.exists() {
                return Some(p);
            }
        }
    }
    let tmp = std::path::PathBuf::from("/tmp")
        .join("hypr")
        .join(&sig)
        .join(".socket.sock");
    if tmp.exists() {
        return Some(tmp);
    }
    None
}

#[cfg(target_os = "linux")]
fn hyprland_ipc_query(sock_path: &std::path::Path, cmd: &str) -> Option<String> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    let mut stream = UnixStream::connect(sock_path).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    stream.write_all(cmd.as_bytes()).ok()?;
    let mut out = String::new();
    let _ = stream.read_to_string(&mut out);
    Some(out)
}

#[cfg(target_os = "windows")]
fn apply_win32_notch_region(
    window: &slint::Window,
    w: i32,
    h: i32,
    scale: f32,
    is_top: bool,
    floating: bool,
) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreatePolygonRgn(pptl: *const Point, c_point: i32, i_mode: i32) -> isize;
        fn CreateRoundRectRgn(x1: i32, y1: i32, x2: i32, y2: i32, w: i32, h: i32) -> isize;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowRgn(hwnd: isize, hrgn: isize, b_redraw: i32) -> i32;
    }

    const ALTERNATE: i32 = 1;

    let handle = window.window_handle();
    let Ok(wh) = handle.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(hwin) = wh.as_raw() else {
        return;
    };
    let hwnd = hwin.hwnd.get();

    if w <= 40 || h <= 20 {
        unsafe {
            let _ = SetWindowRgn(hwnd, 0, 1);
        }
        return;
    }

    if floating {
        let diam = (40.0 * scale).round().clamp(16.0, h as f32) as i32;
        // SAFETY: Valid Win32 HWND; applies smooth rounded pill region (works on Windows 10 & 11).
        unsafe {
            let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, diam, diam);
            if rgn != 0 {
                let _ = SetWindowRgn(hwnd, rgn, 1);
            }
        }
        return;
    }

    let ear = (WIN_NOTCH_EAR_PX * scale).round().clamp(10.0, (w as f32) * 0.20);
    let r = (20.0 * scale).round().min((h as f32) * 0.48).min(((w as f32) - ear * 2.0) * 0.35);
    let wf = w as f32;
    let hf = h as f32;
    let segs = 28usize;
    let mut pts: Vec<Point> = Vec::with_capacity(segs * 4 + 8);
    let push_pt = |pts: &mut Vec<Point>, x: f32, y: f32| {
        pts.push(Point {
            x: x.round() as i32,
            y: y.round() as i32,
        });
    };

    if is_top {
        // Top-docked notch with concave S-curve outward flare ears along y = 0
        push_pt(&mut pts, 0.0, 0.0);
        push_pt(&mut pts, wf, 0.0);
        // Right concave ear: (wf, 0) -> (wf - ear, ear), center (wf, ear), angle 270 -> 180 deg
        for i in 0..=segs {
            let a = std::f32::consts::FRAC_PI_2 * 3.0 - (i as f32 / segs as f32) * std::f32::consts::FRAC_PI_2;
            push_pt(&mut pts, wf + ear * a.cos(), ear + ear * a.sin());
        }
        // Bottom-right convex corner: center (wf - ear - r, hf - r), angle 0 -> 90 deg
        for i in 0..=segs {
            let a = (i as f32 / segs as f32) * std::f32::consts::FRAC_PI_2;
            push_pt(&mut pts, (wf - ear - r) + r * a.cos(), (hf - r) + r * a.sin());
        }
        // Bottom-left convex corner: center (ear + r, hf - r), angle 90 -> 180 deg
        for i in 0..=segs {
            let a = std::f32::consts::FRAC_PI_2 + (i as f32 / segs as f32) * std::f32::consts::FRAC_PI_2;
            push_pt(&mut pts, (ear + r) + r * a.cos(), (hf - r) + r * a.sin());
        }
        // Left concave ear: (ear, ear) -> (0, 0), center (0, ear), angle 0 -> -90 deg
        for i in 0..=segs {
            let a = -(i as f32 / segs as f32) * std::f32::consts::FRAC_PI_2;
            push_pt(&mut pts, ear * a.cos(), ear + ear * a.sin());
        }
    } else {
        // Bottom-docked notch with concave S-curve outward flare ears along y = hf
        push_pt(&mut pts, wf, hf);
        push_pt(&mut pts, 0.0, hf);
        // Left concave ear: (0, hf) -> (ear, hf - ear), center (0, hf - ear), angle 90 -> 0 deg
        for i in 0..=segs {
            let a = std::f32::consts::FRAC_PI_2 * (1.0 - i as f32 / segs as f32);
            push_pt(&mut pts, ear * a.cos(), (hf - ear) + ear * a.sin());
        }
        // Top-left convex corner: center (ear + r, r), angle 180 -> 270 deg
        for i in 0..=segs {
            let a = std::f32::consts::PI + (i as f32 / segs as f32) * std::f32::consts::FRAC_PI_2;
            push_pt(&mut pts, (ear + r) + r * a.cos(), r + r * a.sin());
        }
        // Top-right convex corner: center (wf - ear - r, r), angle 270 -> 360 deg
        for i in 0..=segs {
            let a = std::f32::consts::FRAC_PI_2 * 3.0 + (i as f32 / segs as f32) * std::f32::consts::FRAC_PI_2;
            push_pt(&mut pts, (wf - ear - r) + r * a.cos(), r + r * a.sin());
        }
        // Right concave ear: (wf - ear, hf - ear) -> (wf, hf), center (wf, hf - ear), angle 180 -> 90 deg
        for i in 0..=segs {
            let a = std::f32::consts::PI - (i as f32 / segs as f32) * std::f32::consts::FRAC_PI_2;
            push_pt(&mut pts, wf + ear * a.cos(), (hf - ear) + ear * a.sin());
        }
    }

    // SAFETY: `pts` is a valid contiguous slice of `Point` structs; Windows takes ownership of
    // the returned `HRGN` upon successful `SetWindowRgn`.
    unsafe {
        let rgn = CreatePolygonRgn(pts.as_ptr(), pts.len() as i32, ALTERNATE);
        if rgn != 0 {
            let _ = SetWindowRgn(hwnd, rgn, 1);
        }
    }
}

#[cfg(target_os = "linux")]
fn hyprland_focused_monitor_bounds(sock_path: &std::path::Path) -> Option<(ScreenRect, ScreenRect)> {
    let raw = hyprland_ipc_query(sock_path, "j/monitors")?;
    let arr: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let list = arr.as_array()?;
    let mon = list
        .iter()
        .find(|m| m.get("focused").and_then(|v| v.as_bool()) == Some(true))
        .or_else(|| list.first())?;
    let scale = mon
        .get("scale")
        .and_then(|v| v.as_f64())
        .filter(|&s| s > 0.2)
        .unwrap_or(1.0);
    let x = mon.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let y = mon.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let phys_w = mon.get("width").and_then(|v| v.as_i64()).unwrap_or(1920) as f64;
    let phys_h = mon.get("height").and_then(|v| v.as_i64()).unwrap_or(1080) as f64;
    let log_w = (phys_w / scale).round() as i32;
    let log_h = (phys_h / scale).round() as i32;

    let reserved = mon
        .get("reserved")
        .and_then(|v| v.as_array())
        .map(|a| {
            let get = |i: usize| a.get(i).and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            (get(0), get(1), get(2), get(3))
        })
        .unwrap_or((0, 0, 0, 0));

    let full = ScreenRect {
        x,
        y,
        w: log_w.max(480),
        h: log_h.max(320),
    };
    let work = ScreenRect {
        x: x + reserved.0,
        y: y + reserved.1,
        w: (log_w - reserved.0 - reserved.2).max(480),
        h: (log_h - reserved.1 - reserved.3).max(320),
    };
    Some((full, work))
}

#[cfg(target_os = "linux")]
fn hyprland_focused_work_area(sock_path: &std::path::Path) -> Option<ScreenRect> {
    hyprland_focused_monitor_bounds(sock_path).map(|(_, work)| work)
}

#[cfg(target_os = "linux")]
fn hyprland_theme_rounding(island_theme: &str) -> i32 {
    match island_theme {
        "cyber" => 16,
        "minimal" => 18,
        "vinyl" => 22,
        _ => 20,
    }
}

#[cfg(target_os = "linux")]
fn hyprland_docked_pos_and_size(
    mode: &str,
    content_w: i32,
    content_h: i32,
    floating: bool,
    full_mon: ScreenRect,
    work_area: ScreenRect,
) -> (i32, i32, i32, i32, i32, i32) {
    let (tuck_top, tuck_bottom) = compute_hyprland_edge_tuck(mode, floating, full_mon, work_area);
    let total_h = content_h + tuck_top + tuck_bottom;
    let (tx, base_y) = compute_anchor_position(mode, work_area, content_w, content_h, floating);
    let ty = if tuck_top > 0 {
        full_mon.y - tuck_top
    } else {
        base_y
    };
    (tx, ty, content_w, total_h, tuck_top, tuck_bottom)
}

/// Applies Hyprland GPU blur specifically to the `lyra-island` `zwlr_layer_shell_v1` surface
/// with `ignore_alpha = 0.05` so Hyprland blurs ONLY the non-transparent concave notch pixels
/// (zero rectangular blur bleed outside the curved ears!).
#[cfg(target_os = "linux")]
fn hyprland_apply_layer_blur(blur_on: bool) {
    let Some(sock) = hyprland_socket_path() else {
        return;
    };
    let clear_old = "if _G.__lyra_island_lrule then pcall(function() _G.__lyra_island_lrule:remove() end); _G.__lyra_island_lrule = nil end";
    let lua_cmd = if blur_on {
        format!(
            "/eval {clear_old}; _G.__lyra_island_lrule = hl.layer_rule({{ name = \"lyra-island-blur\", match = {{ namespace = \"^lyra-island$\" }}, blur = true, ignore_alpha = 0.05 }})"
        )
    } else {
        format!(
            "/eval {clear_old}; _G.__lyra_island_lrule = hl.layer_rule({{ name = \"lyra-island-blur\", match = {{ namespace = \"^lyra-island$\" }}, blur = false }})"
        )
    };
    if hyprland_ipc_query(&sock, &lua_cmd)
        .unwrap_or_default()
        .trim()
        == "ok"
    {
        return;
    }
    let legacy = if blur_on {
        "[[BATCH]]/keyword layerrule blur,lyra-island;/keyword layerrule ignorealpha 0.05,lyra-island"
    } else {
        "/keyword layerrule unset,lyra-island"
    };
    let _ = hyprland_ipc_query(&sock, legacy);
}

/// Registers a runtime Hyprland window rule for `^Lyra Island$` right BEFORE `win.show()`,
/// placing the newly mapped surface directly at `(tx, ty)` with `slide top`/`slide bottom`
/// edge animation, `no_initial_focus = true`, smooth GPU rounding, and real opacity!
#[cfg(target_os = "linux")]
fn hyprland_prepare_spawn_rule(
    mode: &str,
    content_w: i32,
    content_h: i32,
    blur_on: bool,
    island_theme: &str,
    floating: bool,
    alpha: f32,
) -> (i32, i32) {
    let Some(sock) = hyprland_socket_path() else {
        return (0, 0);
    };
    let Some((full_mon, work_area)) = hyprland_focused_monitor_bounds(&sock) else {
        return (0, 0);
    };
    let (tx, ty, win_w, win_h, tuck_top, tuck_bottom) =
        hyprland_docked_pos_and_size(mode, content_w, content_h, floating, full_mon, work_area);
    let rounding = hyprland_theme_rounding(island_theme);
    let no_blur_bool = if blur_on { "false" } else { "true" };
    let slide_dir = if is_top_position(mode) { "top" } else { "bottom" };

    let clear_old = "if _G.__lyra_island_rule then pcall(function() _G.__lyra_island_rule:remove() end); _G.__lyra_island_rule = nil end";
    let with_anim_alpha = format!(
        "/eval {clear_old}; _G.__lyra_island_rule = hl.window_rule({{ name = \"lyra-island\", match = {{ title = \"^Lyra Island$\" }}, float = true, pin = true, move = \"{tx} {ty}\", size = \"{win_w} {win_h}\", border_size = 0, no_border = true, rounding = {rounding}, no_blur = {no_blur_bool}, opacity = \"{alpha:.2} override {alpha:.2} override\", no_initial_focus = true, animation = \"slide {slide_dir}\" }})"
    );
    if hyprland_ipc_query(&sock, &with_anim_alpha)
        .unwrap_or_default()
        .trim()
        == "ok"
    {
        return (tuck_top, tuck_bottom);
    }

    let without_anim = format!(
        "/eval {clear_old}; _G.__lyra_island_rule = hl.window_rule({{ name = \"lyra-island\", match = {{ title = \"^Lyra Island$\" }}, float = true, pin = true, move = \"{tx} {ty}\", size = \"{win_w} {win_h}\", border_size = 0, no_border = true, rounding = {rounding}, no_blur = {no_blur_bool}, no_initial_focus = true }})"
    );
    if hyprland_ipc_query(&sock, &without_anim)
        .unwrap_or_default()
        .trim()
        == "ok"
    {
        return (tuck_top, tuck_bottom);
    }

    let legacy = format!(
        "[[BATCH]]/keyword windowrulev2 float,title:^Lyra Island$;\
         /keyword windowrulev2 pin,title:^Lyra Island$;\
         /keyword windowrulev2 noborder,title:^Lyra Island$;\
         /keyword windowrulev2 noinitialfocus,title:^Lyra Island$;\
         /keyword windowrulev2 opacity {alpha:.2} override {alpha:.2} override,title:^Lyra Island$;\
         /keyword windowrulev2 move {tx} {ty},title:^Lyra Island$;\
         /keyword windowrulev2 size {win_w} {win_h},title:^Lyra Island$;\
         /keyword windowrulev2 animation slide {slide_dir},title:^Lyra Island$"
    );
    let _ = hyprland_ipc_query(&sock, &legacy);
    (tuck_top, tuck_bottom)
}

/// Applies float, pin, borderless (`no_border = 1`), GPU rounding + docked edge-tuck (zero black
/// corner pixels!), optional blur (`no_blur`), exact size, exact screen-edge snap, and top z-order.
#[cfg(target_os = "linux")]
fn hyprland_apply_state(
    mode: &str,
    content_w: i32,
    content_h: i32,
    blur_on: bool,
    island_theme: &str,
    floating: bool,
    alpha: f32,
) -> (i32, i32) {
    let Some(sock) = hyprland_socket_path() else {
        return (0, 0);
    };
    let Some((full_mon, work_area)) = hyprland_focused_monitor_bounds(&sock) else {
        return (0, 0);
    };
    let (tx, ty, win_w, win_h, tuck_top, tuck_bottom) =
        hyprland_docked_pos_and_size(mode, content_w, content_h, floating, full_mon, work_area);
    let Some(raw) = hyprland_ipc_query(&sock, "j/clients") else {
        return (tuck_top, tuck_bottom);
    };
    let Ok(clients) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return (tuck_top, tuck_bottom);
    };
    let Some(list) = clients.as_array() else {
        return (tuck_top, tuck_bottom);
    };
    let Some(win) = list
        .iter()
        .find(|c| c.get("title").and_then(|v| v.as_str()) == Some("Lyra Island"))
    else {
        return (tuck_top, tuck_bottom);
    };
    let Some(addr) = win.get("address").and_then(|v| v.as_str()) else {
        return (tuck_top, tuck_bottom);
    };
    let cur_floating = win
        .get("floating")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let pinned = win
        .get("pinned")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let cur_at = win.get("at").and_then(|v| v.as_array()).map(|a| {
        (
            a.first().and_then(|v| v.as_i64()).unwrap_or(i64::MIN) as i32,
            a.get(1).and_then(|v| v.as_i64()).unwrap_or(i64::MIN) as i32,
        )
    });
    let cur_size = win.get("size").and_then(|v| v.as_array()).map(|a| {
        (
            a.first().and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            a.get(1).and_then(|v| v.as_i64()).unwrap_or(0) as i32,
        )
    });

    let target = format!("address:{addr}");
    let no_blur = i32::from(!blur_on);
    let rounding = hyprland_theme_rounding(island_theme);
    let mut lua_stmts: Vec<String> = Vec::new();
    if !cur_floating {
        lua_stmts.push(format!(
            "hl.dispatch(hl.dsp.window.float({{ action = \"float\", window = \"{target}\" }}))"
        ));
    }
    if !pinned {
        lua_stmts.push(format!(
            "hl.dispatch(hl.dsp.window.pin({{ window = \"{target}\" }}))"
        ));
    }
    lua_stmts.push(format!(
        "hl.dispatch(hl.dsp.window.set_prop({{ prop = \"no_border\", value = 1, window = \"{target}\" }}))"
    ));
    lua_stmts.push(format!(
        "hl.dispatch(hl.dsp.window.set_prop({{ prop = \"border_size\", value = 0, window = \"{target}\" }}))"
    ));
    lua_stmts.push(format!(
        "hl.dispatch(hl.dsp.window.set_prop({{ prop = \"no_blur\", value = {no_blur}, window = \"{target}\" }}))"
    ));
    lua_stmts.push(format!(
        "hl.dispatch(hl.dsp.window.set_prop({{ prop = \"rounding\", value = {rounding}, window = \"{target}\" }}))"
    ));
    lua_stmts.push(format!(
        "hl.dispatch(hl.dsp.window.alter_zorder({{ mode = \"top\", window = \"{target}\" }}))"
    ));
    if cur_size != Some((win_w, win_h)) {
        lua_stmts.push(format!(
            "hl.dispatch(hl.dsp.window.resize({{ x = {win_w}, y = {win_h}, relative = false, window = \"{target}\" }}))"
        ));
    }
    if cur_at != Some((tx, ty)) {
        lua_stmts.push(format!(
            "hl.dispatch(hl.dsp.window.move({{ x = {tx}, y = {ty}, relative = false, window = \"{target}\" }}))"
        ));
    }

    let lua_cmd = format!("/eval {}", lua_stmts.join("; "));
    let lua_reply = hyprland_ipc_query(&sock, &lua_cmd).unwrap_or_default();
    if lua_reply.trim() == "ok" {
        // Apply live window opacity best-effort so Transparency slider works on Xrgb8888 Wayland
        let _ = hyprland_ipc_query(
            &sock,
            &format!(
                "/eval hl.dispatch(hl.dsp.window.set_prop({{ prop = \"opacity\", value = {alpha:.2}, window = \"{target}\" }})); hl.dispatch(hl.dsp.window.set_prop({{ prop = \"opacity_inactive\", value = {alpha:.2}, window = \"{target}\" }}))"
            ),
        );
        return (tuck_top, tuck_bottom);
    }

    // Legacy Hyprland <= 0.56 fallback
    let mut legacy: Vec<String> = Vec::new();
    if !cur_floating {
        legacy.push(format!("/dispatch setfloating {target}"));
    }
    if !pinned {
        legacy.push(format!("/dispatch pin {target}"));
    }
    legacy.push(format!("/setprop {target} noborder 1 lock"));
    legacy.push(format!("/setprop {target} bordersize 0 lock"));
    legacy.push(format!("/setprop {target} noblur {no_blur} lock"));
    legacy.push(format!("/setprop {target} rounding {rounding} lock"));
    legacy.push(format!("/setprop {target} alpha {alpha:.2} lock"));
    legacy.push(format!("/setprop {target} alphainactive {alpha:.2} lock"));
    if cur_size != Some((win_w, win_h)) {
        legacy.push(format!(
            "/dispatch resizewindowpixel exact {win_w} {win_h},{target}"
        ));
    }
    if cur_at != Some((tx, ty)) {
        legacy.push(format!(
            "/dispatch movewindowpixel exact {tx} {ty},{target}"
        ));
    }
    if !legacy.is_empty() {
        let batch = format!("[[BATCH]]{}", legacy.join(";"));
        let _ = hyprland_ipc_query(&sock, &batch);
    }
    (tuck_top, tuck_bottom)
}

#[cfg(target_os = "linux")]
fn schedule_hyprland_initial_snap(ctrl_weak: std::rc::Weak<RefCell<IslandController>>) {
    if hyprland_socket_path().is_none() {
        return;
    }
    for delay_ms in [15u64, 65u64, 160u64, 320u64] {
        let weak = ctrl_weak.clone();
        slint::Timer::single_shot(Duration::from_millis(delay_ms), move || {
            let Some(c) = weak.upgrade() else {
                return;
            };
            let (visible, mode, w, h, ui_s, blur_on, theme, floating, alpha) = {
                let ctrl = c.borrow();
                (
                    ctrl.is_visible(),
                    ctrl.position_mode.clone(),
                    ctrl.current_w,
                    ctrl.current_h,
                    ctrl.island_scale,
                    ctrl.blur_mode != "off" && ctrl.glass_style != "solid",
                    ctrl.island_theme.clone(),
                    ctrl.island_floating,
                    effective_glass_alpha(&ctrl.glass_style, ctrl.glass_opacity),
                )
            };
            if visible {
                let (tuck_top, tuck_bottom) = hyprland_apply_state(
                    &mode,
                    (w * ui_s).round() as i32,
                    (h * ui_s).round() as i32,
                    blur_on,
                    &theme,
                    floating,
                    alpha,
                );
                if let Some(win) = c.borrow().window.as_ref() {
                    win.set_edge_tuck_top(tuck_top as f32);
                    win.set_edge_tuck_bottom(tuck_bottom as f32);
                }
            }
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn schedule_hyprland_initial_snap(_ctrl_weak: std::rc::Weak<RefCell<IslandController>>) {}

#[cfg(target_os = "windows")]
pub(crate) fn primary_work_area() -> ScreenRect {
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    const SPI_GETWORKAREA: u32 = 0x0030;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SystemParametersInfoW(
            ui_action: u32,
            ui_param: u32,
            pv_param: *mut Rect,
            f_win_ini: u32,
        ) -> i32;
    }
    let mut r = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    // SAFETY: `SystemParametersInfoW(SPI_GETWORKAREA)` writes a standard 16-byte Win32 `RECT`
    // into the stack-allocated `r` pointer.
    let ok = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut r as *mut Rect, 0) };
    if ok != 0 && r.right > r.left && r.bottom > r.top {
        ScreenRect {
            x: r.left,
            y: r.top,
            w: r.right - r.left,
            h: r.bottom - r.top,
        }
    } else {
        ScreenRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn primary_work_area() -> ScreenRect {
    #[cfg(target_os = "linux")]
    if let Some(sock) = hyprland_socket_path()
        && let Some(rect) = hyprland_focused_work_area(&sock)
    {
        return rect;
    }
    ScreenRect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    }
}

/// Returns the full monitor logical bounds (matching `zwlr_layer_shell_v1` `exclusive_zone = -1`
/// coordinate space on Wayland, or work area on Windows/macOS).
pub(crate) fn primary_overlay_bounds() -> ScreenRect {
    #[cfg(target_os = "linux")]
    if let Some(sock) = hyprland_socket_path()
        && let Some((full, _work)) = hyprland_focused_monitor_bounds(&sock)
    {
        return full;
    }
    primary_work_area()
}

/// Zero-allocation numeric JSON field reader for tiny flat Hyprland IPC payloads
/// (`j/activewindow`, `j/cursorpos`), avoiding repeated `serde_json::Value` heap trees.
#[cfg(target_os = "linux")]
fn extract_json_f32(raw: &str, key: &str) -> Option<f32> {
    let mut needle = [0u8; 40];
    let kb = key.as_bytes();
    if kb.len() + 2 > needle.len() {
        return None;
    }
    needle[0] = b'"';
    needle[1..1 + kb.len()].copy_from_slice(kb);
    needle[1 + kb.len()] = b'"';
    let pat = std::str::from_utf8(&needle[..kb.len() + 2]).ok()?;
    let idx = raw.find(pat)?;
    let rest = raw[idx + pat.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let end = rest
        .find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.'))
        .unwrap_or(rest.len());
    rest[..end].parse::<f32>().ok()
}

/// Ultra-lightweight single-query fullscreen game detector for the Desktop Pet
/// (1 IPC call + zero JSON DOM allocations on Hyprland!).
pub(crate) fn is_fullscreen_game_active(own_hwnd: Option<isize>) -> bool {
    #[cfg(target_os = "linux")]
    {
        let _ = own_hwnd;
        let Some(sock) = hyprland_socket_path() else {
            return false;
        };
        let Some(raw_win) = hyprland_ipc_query(&sock, "j/activewindow") else {
            return false;
        };
        let fs = extract_json_f32(&raw_win, "fullscreen").unwrap_or(0.0);
        let fs_client = extract_json_f32(&raw_win, "fullscreenClient").unwrap_or(0.0);
        fs > 0.5 || fs_client > 0.5
    }
    #[cfg(target_os = "windows")]
    {
        matches!(
            query_desktop_context("bottom_right", own_hwnd),
            DesktopContext::FullscreenOrGame
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = own_hwnd;
        false
    }
}

/// Queries global pointer coordinates in logical screen coordinates (Hyprland `j/cursorpos`
/// on Linux with zero JSON DOM allocation, Win32 `GetCursorPos` divided by `scale` on Windows).
pub(crate) fn global_cursor_pos_logical(scale: f32) -> Option<(f32, f32)> {
    #[cfg(target_os = "linux")]
    {
        let _ = scale;
        let sock = hyprland_socket_path()?;
        let raw = hyprland_ipc_query(&sock, "j/cursorpos")?;
        let cx = extract_json_f32(&raw, "x")?;
        let cy = extract_json_f32(&raw, "y")?;
        Some((cx, cy))
    }
    #[cfg(target_os = "windows")]
    {
        #[repr(C)]
        struct Point {
            x: i32,
            y: i32,
        }
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetCursorPos(lp_point: *mut Point) -> i32;
        }
        let mut pt = Point { x: 0, y: 0 };
        // SAFETY: Stack-allocated `Point` struct passed to standard Win32 `GetCursorPos`.
        if unsafe { GetCursorPos(&mut pt as *mut Point) } != 0 {
            let s = scale.max(1.0);
            Some((pt.x as f32 / s, pt.y as f32 / s))
        } else {
            None
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = scale;
        None
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        DesktopContext, ScreenRect, active_lyric_view, compute_anchor_position,
        cursor_near_snap_edge, evaluate_game_visibility, evaluate_smart_visibility,
        render_rotated_vinyl_image,
    };
    use crate::lyrics::LyricsState;
    use crate::lyrics::lrc::LyricLine;

    #[test]
    fn anchor_positions_snap_both_docked_notch_and_floating_modes() {
        let area = ScreenRect {
            x: 0,
            y: 30,
            w: 1920,
            h: 1050,
        };
        // Floating mode (detached margins)
        assert_eq!(
            compute_anchor_position("top_center", area, 364, 46, true),
            (778, 36)
        );
        assert_eq!(
            compute_anchor_position("top_right", area, 364, 46, true),
            (1544, 36)
        );
        assert_eq!(
            compute_anchor_position("bottom_center", area, 476, 176, true),
            (722, 894)
        );
        assert_eq!(
            compute_anchor_position("bottom_right", area, 476, 176, true),
            (1432, 894)
        );
        assert_eq!(
            compute_anchor_position("bottom_left", area, 476, 176, true),
            (12, 894)
        );
        // Docked Notch mode (flush 0px top/bottom edges)
        assert_eq!(
            compute_anchor_position("top_center", area, 364, 46, false),
            (778, 30)
        );
        assert_eq!(
            compute_anchor_position("bottom_center", area, 476, 176, false),
            (722, 904)
        );
        // Spinning vinyl label generator produces crisp bounded circular image
        let img = render_rotated_vinyl_image(None, 64, 45.0);
        assert_eq!(img.size().width, 64);
        assert_eq!(img.size().height, 64);
    }

    #[test]
    fn smart_auto_hide_shows_on_desktop_peeks_on_app_edge_and_suppresses_fullscreen_games() {
        let area = ScreenRect {
            x: 0,
            y: 30,
            w: 1920,
            h: 1050,
        };
        assert!(cursor_near_snap_edge(960, 0, area, "top_center"));
        assert!(!cursor_near_snap_edge(960, 300, area, "top_center"));
        assert!(cursor_near_snap_edge(1880, 1078, area, "bottom_right"));
        assert!(!cursor_near_snap_edge(200, 1078, area, "bottom_right"));

        let t0 = Instant::now();
        let mut peek = None;
        assert!(evaluate_smart_visibility(DesktopContext::Desktop, false, &mut peek, t0));
        assert!(!evaluate_smart_visibility(
            DesktopContext::NormalApp { cursor_at_edge: false },
            false,
            &mut peek,
            t0
        ));
        assert!(evaluate_smart_visibility(
            DesktopContext::NormalApp { cursor_at_edge: true },
            false,
            &mut peek,
            t0
        ));
        // Stays visible during edge-peek grace hold, then hides after expiry
        assert!(evaluate_smart_visibility(
            DesktopContext::NormalApp { cursor_at_edge: false },
            false,
            &mut peek,
            t0 + Duration::from_millis(900)
        ));
        assert!(!evaluate_smart_visibility(
            DesktopContext::NormalApp { cursor_at_edge: false },
            false,
            &mut peek,
            t0 + Duration::from_millis(2100)
        ));
        // Fullscreen game ALWAYS suppresses in `"hide"` mode even when cursor hits edge
        peek = Some(t0 + Duration::from_secs(5));
        assert!(!evaluate_smart_visibility(
            DesktopContext::FullscreenOrGame,
            true,
            &mut peek,
            t0
        ));
        assert!(peek.is_none());

        // Game Mode `"summon"`: hidden during gameplay, shows 3s click-through on track peek,
        // and becomes interactive when manually summoned via Quick Peek hotkey!
        let d_idle = evaluate_game_visibility(
            DesktopContext::FullscreenOrGame,
            "summon",
            true,
            true,
            false,
            false,
            false,
            false,
            &mut peek,
            t0,
        );
        assert!(!d_idle.visible);

        let d_toast = evaluate_game_visibility(
            DesktopContext::FullscreenOrGame,
            "summon",
            true,
            true,
            false,
            true,
            false,
            false,
            &mut peek,
            t0,
        );
        assert!(d_toast.visible && d_toast.click_through);

        let d_hotkey = evaluate_game_visibility(
            DesktopContext::FullscreenOrGame,
            "summon",
            true,
            false, // works even if main window was not minimized to tray!
            true,
            false,
            false,
            false,
            &mut peek,
            t0,
        );
        assert!(d_hotkey.visible && !d_hotkey.click_through);

        // Game Mode `"always"`: stays visible over Borderless/Wayland games with optional click-through
        let d_always_ct = evaluate_game_visibility(
            DesktopContext::FullscreenOrGame,
            "always",
            true,
            true,
            false,
            false,
            true,
            false,
            &mut peek,
            t0,
        );
        assert!(d_always_ct.visible && d_always_ct.click_through);

        // Desktop track-change peek (NormalApp, not a game) stays interactive so Play/hover work!
        peek = None;
        let d_desktop_peek = evaluate_game_visibility(
            DesktopContext::NormalApp {
                cursor_at_edge: false,
            },
            "hide",
            true,
            true,
            false,
            true,
            false,
            false,
            &mut peek,
            t0,
        );
        assert!(d_desktop_peek.visible && !d_desktop_peek.click_through);
    }

    #[test]
    fn active_lyric_view_handles_loading_instrumental_and_synced_lines() {
        assert_eq!(
            active_lyric_view(&LyricsState::Loading, 0).status,
            "Fetching synced lyrics..."
        );

        let state = LyricsState::Synced {
            lines: vec![
                LyricLine {
                    timestamp_ms: Some(0),
                    text: "...".to_string(),
                    words: Vec::new(),
                    is_instrumental: true,
                },
                LyricLine {
                    timestamp_ms: Some(5_000),
                    text: "Starlight over Tokyo".to_string(),
                    words: Vec::new(),
                    is_instrumental: false,
                },
            ],
            source: "lrclib",
        };
        let intro = active_lyric_view(&state, 1_000);
        assert_eq!(intro.line, "");
        assert_eq!(intro.status, "Instrumental ♪");

        let vocal = active_lyric_view(&state, 5_100);
        assert_eq!(vocal.line, "Starlight over Tokyo");
        assert_eq!(vocal.status, "");
        assert!(vocal.progress >= 0.0);

        let idle = active_lyric_view(&LyricsState::Idle, 5_100);
        assert_eq!(idle.line, "");
        assert_eq!(idle.status, "");
    }

    #[test]
    fn island_scale_and_edge_slide_offset_behave_cleanly() {
        let small = super::build_surface_layout("bottom_center", false, 364.0, 46.0, 0.75, false);
        assert_eq!(small.logical_w, 300); // (364 + 36) * 0.75 = 300
        assert_eq!(small.logical_h, 35);  // 46 * 0.75 = 34.5 -> 35
        assert_eq!(small.ear_px, 14);     // 18 * 0.75 = 13.5 -> 14
        assert!((small.ui_scale - 0.75).abs() < 0.001);

        let big = super::build_surface_layout("top_center", true, 364.0, 46.0, 1.5, false);
        assert!((big.ui_scale - 1.30).abs() < 0.001); // clamped to 130%
        assert_eq!(big.ear_px, 0);

        let hide_off = super::hidden_slide_offset_logical(46.0, 1.0, false, false);
        assert_eq!(hide_off, 46.0);
        let float_bot_off = super::hidden_slide_offset_logical(46.0, 1.0, true, false);
        assert_eq!(float_bot_off, 56.0);
        let float_top_off = super::hidden_slide_offset_logical(46.0, 1.0, true, true);
        assert_eq!(float_top_off, 52.0);
        // Slide-in eases out rapidly from edge (offset > half-way covered by t=0.5)
        let mid_in = super::interpolate_edge_slide_offset(hide_off, 0.0, 0.5, true);
        assert!(mid_in < 10.0, "slide-in should ease out quickly (got {mid_in})");
        assert_eq!(
            super::interpolate_edge_slide_offset(hide_off, 0.0, 1.0, true),
            0.0
        );
        // Slide-out eases in gently before tucking cleanly back into screen edge
        let mid_out = super::interpolate_edge_slide_offset(0.0, hide_off, 0.5, false);
        assert!(mid_out < 10.0, "slide-out should accelerate into edge (got {mid_out})");
        assert_eq!(
            super::interpolate_edge_slide_offset(0.0, hide_off, 1.0, false),
            hide_off
        );
    }
}
