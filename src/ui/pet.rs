//! Lazy, ultra-low-CPU controller for the Standalone Nyanko Desktop Pet companion.
//!
//! Runs completely independently of Lyra Island on a tiny per-pixel transparent overlay
//! (`zwlr_layer_shell_v1` namespace `"lyra-pet"` on Linux Wayland, `UpdateLayeredWindow`
//! `AC_SRC_ALPHA` on Windows, borderless fallback elsewhere).
//!
//! Capabilities:
//! - Full-width goal-directed roaming across the entire desktop edge (never camps on one side).
//! - Live Lyra Island awareness: detects a bottom-docked/floating Island and hops/climbs onto its
//!   roof to walk, vibe, or nap on top instead of hiding behind it, then drops back down cleanly.
//! - Pick-up, drag & expressive falling physics: grab Nyanko anywhere, lift it by the scruff,
//!   move it across the screen, and release for classic falling-cat righting + cushioned landing.
//! - Mischievous partial edge climbing: randomly scrambles partway up the left or right monitor
//!   edge, peeks inward playfully, then leaps back down.
//!
//! Performance & memory invariants:
//! - Disabled (`pet_enabled == false`) -> 0 windows, 0 timers, 0 KB RAM, 0.0% CPU.
//! - Enabled & hidden in fullscreen game -> destroys window & framebuffer immediately.
//! - Zero continuous Slint `animate x/y` -> Slint's 60 FPS animation loop stays asleep.
//! - Zero-redraw compositor moves (`set_margins` on Wayland / `SetWindowPos` on Windows)
//!   decouple smooth 20-30 Hz motion from sparse sprite frame renders (~1-7 Hz).
//! - Monitor bounds cached (refreshed every 4 s) and game check uses 1 lightweight IPC call.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use slint::{Color, ComponentHandle, PhysicalPosition, PhysicalSize, SharedString};

use crate::ui::LyraPetWindow;
use crate::ui::island::{
    IslandController, IslandDockObstacle, ScreenRect, global_cursor_pos_logical,
    is_fullscreen_game_active, primary_overlay_bounds,
};
use crate::ui::island_platform::{
    IslandSurfaceLayout, NativeIslandHandle, create_island_window_with_native_surface,
};
use crate::ui::state::ShellState;

const ACTIVE_PHYSICS_MS: u64 = 33;
const WALK_TICK_MS: u64 = 50;
const REACTION_TICK_MS: u64 = 180;
const IDLE_VIBE_TICK_MS: u64 = 380;
const SLEEP_TICK_MS: u64 = 900;

const PET_SMART_POLL_MS: u64 = 1200;
const BOUNDS_CACHE_TTL: Duration = Duration::from_secs(4);
const SLEEP_IDLE_SECS: u64 = 24;
const CONTROLS_IDLE_TIMEOUT_SECS: f32 = 4.2;
const WAVE_AFTER_DISMISS_SECS: f32 = 1.8;
const OUTSIDE_DISMISS_DIST_PX: f32 = 105.0;

const PET_EDGE_MARGIN_X: f32 = 14.0;
const PET_FLOOR_Y: f32 = 2.0;

const GRAVITY_PX_S2: f32 = 1950.0;
const TERMINAL_FALL_VY: f32 = -1050.0;
const WALL_CLIMB_SPEED_PX_S: f32 = 92.0;
const HOP_CLIMB_SPEED_PX_S: f32 = 215.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PetAction {
    TogglePlay,
    NextTrack,
    RefreshVisibility,
}

pub type PetActionSink = Rc<dyn Fn(PetAction)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PetMotionState {
    Idle,
    Ready,
    WalkLeft,
    WalkRight,
    Vibe,
    Sleep,
    Held,
    Falling,
    Land,
    HopToIsland,
    ClimbLeft,
    ClimbRight,
    WallPeekLeft,
    WallPeekRight,
}

impl PetMotionState {
    pub fn ui_name(self, climb_tall_island: bool, facing_right: bool) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Ready => "ready",
            Self::WalkLeft | Self::WalkRight => "walk",
            Self::Vibe => "vibe",
            Self::Sleep => "sleep",
            Self::Held => "held",
            Self::Falling => "fall",
            Self::Land => "land",
            Self::HopToIsland => {
                if climb_tall_island {
                    if facing_right {
                        "climb_right"
                    } else {
                        "climb_left"
                    }
                } else {
                    "hop"
                }
            }
            Self::ClimbLeft => "climb_left",
            Self::ClimbRight => "climb_right",
            Self::WallPeekLeft => "peek_left",
            Self::WallPeekRight => "peek_right",
        }
    }

    pub fn desired_tick_ms(self, has_reaction: bool) -> u64 {
        match self {
            Self::Held
            | Self::Falling
            | Self::Land
            | Self::HopToIsland
            | Self::ClimbLeft
            | Self::ClimbRight => ACTIVE_PHYSICS_MS,
            Self::WalkLeft | Self::WalkRight => WALK_TICK_MS,
            Self::Ready | Self::WallPeekLeft | Self::WallPeekRight => REACTION_TICK_MS,
            Self::Vibe | Self::Idle => {
                if has_reaction {
                    REACTION_TICK_MS
                } else {
                    IDLE_VIBE_TICK_MS
                }
            }
            Self::Sleep => {
                if has_reaction {
                    REACTION_TICK_MS
                } else {
                    SLEEP_TICK_MS
                }
            }
        }
    }

    fn anim_frame_interval_secs(self, has_reaction: bool) -> f32 {
        if has_reaction {
            return 0.18;
        }
        match self {
            Self::Held | Self::Falling | Self::ClimbLeft | Self::ClimbRight => 0.13,
            Self::WalkLeft | Self::WalkRight | Self::HopToIsland => 0.16,
            Self::Land => 0.12,
            Self::Ready => 0.24,
            Self::Vibe | Self::WallPeekLeft | Self::WallPeekRight => 0.36,
            Self::Idle => 0.45,
            Self::Sleep => 0.90,
        }
    }
}

/// Environment snapshot fed to the pure `PetBehaviorEngine` every tick.
#[derive(Debug, Clone, Copy)]
pub struct PetStepInput {
    pub roam: bool,
    pub corner_left: bool,
    pub is_playing: bool,
    pub hovered: bool,
    pub waving_active: bool,
    pub has_reaction: bool,
    pub screen_w: f32,
    pub screen_h: f32,
    pub size_px: f32,
    pub obstacle: Option<IslandDockObstacle>,
    pub dt_secs: f32,
    pub now: Instant,
}

/// Pure, deterministic physics & behavior state machine for the Desktop Pet.
#[derive(Debug, Clone)]
pub struct PetBehaviorEngine {
    pub state: PetMotionState,
    pub facing_right: bool,
    pub pos_x: f32,
    pub pos_y: f32,
    pub vx: f32,
    pub vy: f32,
    pub anim_step: i32,
    pub target_x: Option<f32>,
    pub phase_secs_left: f32,
    pub land_secs_left: f32,
    pub climb_target_y: f32,
    pub hop_target_x: f32,
    pub hop_target_y: f32,
    pub hop_is_tall: bool,
    pub wall_climb_cooldown_secs: f32,
    pub grab_offset: (f32, f32),
    pub idle_since: Instant,
    anim_accum_secs: f32,
    rng_state: u32,
}

impl PetBehaviorEngine {
    pub fn new(initial_x: f32, now: Instant) -> Self {
        Self {
            state: PetMotionState::Idle,
            facing_right: false,
            pos_x: initial_x,
            pos_y: PET_FLOOR_Y,
            vx: 0.0,
            vy: 0.0,
            anim_step: 0,
            target_x: None,
            // Start exploring shortly after appearing so roaming feels immediately alive!
            phase_secs_left: 2.2,
            land_secs_left: 0.0,
            climb_target_y: 0.0,
            hop_target_x: initial_x,
            hop_target_y: PET_FLOOR_Y,
            hop_is_tall: false,
            wall_climb_cooldown_secs: 7.0,
            grab_offset: (56.0, 38.0),
            idle_since: now,
            anim_accum_secs: 0.0,
            rng_state: 0x5EED_CAFE,
        }
    }

    pub fn next_rand(&mut self) -> u32 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng_state = x;
        x
    }

    fn rand_range_f32(&mut self, lo: f32, hi: f32) -> f32 {
        if hi <= lo {
            return lo;
        }
        let unit = (self.next_rand() % 10_000) as f32 / 10_000.0;
        lo + (hi - lo) * unit
    }

    pub fn wake(&mut self, now: Instant, is_playing: bool) {
        self.idle_since = now;
        if self.state == PetMotionState::Sleep {
            self.state = if is_playing {
                PetMotionState::Vibe
            } else {
                PetMotionState::Idle
            };
            self.phase_secs_left = 3.2;
        }
    }

    pub fn begin_drag(&mut self, grab_ox: f32, grab_oy: f32, now: Instant) {
        self.idle_since = now;
        self.state = PetMotionState::Held;
        self.vx = 0.0;
        self.vy = 0.0;
        self.target_x = None;
        self.grab_offset = (grab_ox, grab_oy);
        self.anim_accum_secs = 0.0;
    }

    pub fn update_drag_position(
        &mut self,
        next_x: f32,
        next_y: f32,
        dt_secs: f32,
        screen_w: f32,
        screen_h: f32,
        size_px: f32,
    ) -> bool {
        if self.state != PetMotionState::Held {
            return false;
        }
        let max_x = (screen_w - size_px).max(0.0);
        let max_y = (screen_h - size_px - 6.0).max(PET_FLOOR_Y);
        let clamped_x = next_x.clamp(0.0, max_x);
        let clamped_y = next_y.clamp(PET_FLOOR_Y, max_y);
        let dx = clamped_x - self.pos_x;
        let dy = clamped_y - self.pos_y;
        if dx.abs() > 1.5 {
            self.facing_right = dx > 0.0;
        }
        let dt = dt_secs.max(0.016);
        let inst_vx = (dx / dt).clamp(-560.0, 560.0);
        let inst_vy = (dy / dt).clamp(-220.0, 820.0);
        self.vx = self.vx * 0.50 + inst_vx * 0.50;
        self.vy = self.vy * 0.50 + inst_vy * 0.50;
        self.pos_x = clamped_x;
        self.pos_y = clamped_y;
        dx.abs() >= 0.5 || dy.abs() >= 0.5
    }

    pub fn end_drag(&mut self, size_px: f32, obstacle: Option<IslandDockObstacle>, now: Instant) {
        if self.state != PetMotionState::Held {
            return;
        }
        self.idle_since = now;
        let landing = Self::support_y_at(self.pos_x, self.pos_y, size_px, obstacle);
        let upward_toss = (self.vy * 0.72).clamp(0.0, 480.0);
        if self.pos_y > landing + 8.0 || upward_toss > 120.0 {
            self.state = PetMotionState::Falling;
            self.vy = upward_toss;
        } else {
            self.pos_y = landing;
            self.vx = 0.0;
            self.vy = 0.0;
            self.state = PetMotionState::Land;
            self.land_secs_left = 0.22;
        }
    }

    /// Computes the vertical Y coordinate (measured upward from monitor bottom) where Nyanko's
    /// paws rest cleanly on top of a bottom-docked Island.
    pub fn island_roof_y(obs: IslandDockObstacle, size_px: f32) -> f32 {
        let paw_pad = 8.0 * (size_px / 112.0);
        (obs.top_from_bottom - paw_pad).max(PET_FLOOR_Y)
    }

    fn is_over_island(pos_x: f32, size_px: f32, obs: IslandDockObstacle) -> bool {
        if !obs.is_bottom {
            return false;
        }
        let center_x = pos_x + size_px * 0.5;
        center_x >= obs.left_x + 4.0 && center_x <= obs.right_x - 4.0
    }

    /// Returns the surface height (`roof_y` or `PET_FLOOR_Y`) that can catch Nyanko at `(pos_x, pos_y)`.
    pub fn support_y_at(
        pos_x: f32,
        cur_y: f32,
        size_px: f32,
        obstacle: Option<IslandDockObstacle>,
    ) -> f32 {
        if let Some(obs) = obstacle
            && Self::is_over_island(pos_x, size_px, obs)
        {
            let roof = Self::island_roof_y(obs, size_px);
            if cur_y >= roof - 14.0 {
                return roof;
            }
        }
        PET_FLOOR_Y
    }

    /// Picks a goal-directed destination across the FULL monitor width, strongly preferring the
    /// opposite half of the screen, occasional far edges, or the Lyra Island roof!
    pub fn pick_roam_target(
        &mut self,
        min_x: f32,
        max_x: f32,
        size_px: f32,
        obstacle: Option<IslandDockObstacle>,
    ) -> f32 {
        let span = (max_x - min_x).max(1.0);
        let mid_x = min_x + span * 0.5;
        let roll = self.next_rand() % 100;

        if roll < 26 {
            // Visit the opposite monitor edge (full-width sweep + wall-climb opportunity!)
            if self.pos_x >= mid_x {
                min_x
            } else {
                max_x
            }
        } else if roll < 78 {
            // Strongly bias toward the opposite half of the screen
            if self.pos_x >= mid_x {
                self.rand_range_f32(min_x, min_x + span * 0.44)
            } else {
                self.rand_range_f32(min_x + span * 0.56, max_x)
            }
        } else if let Some(obs) = obstacle
            && obs.is_bottom
            && !Self::is_over_island(self.pos_x, size_px, obs)
        {
            // Playfully choose to walk over and climb onto Lyra Island!
            let lo = (obs.left_x + 20.0 - size_px * 0.5).clamp(min_x, max_x);
            let hi = (obs.right_x - 20.0 - size_px * 0.5).clamp(lo, max_x);
            self.rand_range_f32(lo, hi)
        } else {
            // Pick anywhere across the full screen, ensuring meaningful travel distance
            let candidate = self.rand_range_f32(min_x, max_x);
            if (candidate - self.pos_x).abs() < span * 0.22 {
                if self.pos_x >= mid_x {
                    self.rand_range_f32(min_x, mid_x - span * 0.15)
                } else {
                    self.rand_range_f32(mid_x + span * 0.15, max_x)
                }
            } else {
                candidate
            }
        }
    }

    fn maybe_start_wall_climb(
        &mut self,
        min_x: f32,
        max_x: f32,
        screen_w: f32,
        screen_h: f32,
        size_px: f32,
    ) -> bool {
        if self.wall_climb_cooldown_secs > 0.0 || self.pos_y > PET_FLOOR_Y + 6.0 {
            return false;
        }
        let near_left = self.pos_x <= min_x + 16.0;
        let near_right = self.pos_x >= max_x - 16.0;
        if !near_left && !near_right {
            return false;
        }
        // ~45% chance when arriving at a screen edge after cooldown -> delightfully random!
        if self.next_rand() % 100 >= 45 {
            return false;
        }
        let max_climb = (screen_h * 0.28).clamp(120.0, 245.0);
        let min_climb = (max_climb * 0.52).max(95.0);
        self.climb_target_y = self.rand_range_f32(min_climb, max_climb);
        self.target_x = None;
        if near_left {
            self.pos_x = 0.0;
            self.facing_right = true;
            self.state = PetMotionState::ClimbLeft;
        } else {
            self.pos_x = (screen_w - size_px).max(0.0);
            self.facing_right = false;
            self.state = PetMotionState::ClimbRight;
        }
        true
    }

    fn start_island_climb(
        &mut self,
        obs: IslandDockObstacle,
        from_left: bool,
        min_x: f32,
        max_x: f32,
        size_px: f32,
    ) {
        let roof_y = Self::island_roof_y(obs, size_px);
        let inset_x = if from_left {
            (obs.left_x + 16.0 - size_px * 0.5).clamp(min_x, max_x)
        } else {
            (obs.right_x - 16.0 - size_px * 0.5).clamp(min_x, max_x)
        };
        self.hop_target_x = inset_x;
        self.hop_target_y = roof_y;
        self.hop_is_tall = (roof_y - self.pos_y) > 72.0;
        self.facing_right = from_left;
        self.state = PetMotionState::HopToIsland;
    }

    /// Advances physics, roaming, Island climbing, wall climbing, and animation cadence.
    /// Returns `true` when `(pos_x, pos_y)` moved and the OS surface should shift.
    pub fn step(&mut self, inp: PetStepInput) -> bool {
        let dt = inp.dt_secs.clamp(0.012, 1.0);
        let prev_x = self.pos_x;
        let prev_y = self.pos_y;

        let min_x = PET_EDGE_MARGIN_X;
        let max_x = (inp.screen_w - inp.size_px - PET_EDGE_MARGIN_X).max(min_x);
        let full_max_x = (inp.screen_w - inp.size_px).max(0.0);

        if inp.is_playing
            || inp.hovered
            || inp.waving_active
            || inp.has_reaction
            || self.state == PetMotionState::Held
        {
            self.idle_since = inp.now;
        }
        if self.wall_climb_cooldown_secs > 0.0 {
            self.wall_climb_cooldown_secs = (self.wall_climb_cooldown_secs - dt).max(0.0);
        }

        // Advance discrete sprite frame ONLY at this state's calm target animation Hz!
        self.anim_accum_secs += dt;
        let frame_interval = self.state.anim_frame_interval_secs(inp.has_reaction);
        if self.anim_accum_secs >= frame_interval {
            self.anim_accum_secs = (self.anim_accum_secs - frame_interval).min(frame_interval);
            self.anim_step = self.anim_step.wrapping_add(1);
        }

        // 1. HELD BY USER: position driven by drag callbacks/global cursor; only kick paws!
        if self.state == PetMotionState::Held {
            return false;
        }

        // 2. FALLING PHYSICS: gravity + gentle air drift -> catch on Island roof or screen floor!
        if self.state == PetMotionState::Falling {
            let phys_dt = dt.min(0.05);
            let old_y = self.pos_y;
            self.vy = (self.vy - GRAVITY_PX_S2 * phys_dt).max(TERMINAL_FALL_VY);
            self.pos_y += self.vy * phys_dt;
            self.pos_x = (self.pos_x + self.vx * phys_dt).clamp(0.0, full_max_x);
            self.vx *= 0.94;

            let landing_y = Self::support_y_at(self.pos_x, old_y, inp.size_px, inp.obstacle);
            if self.pos_y <= landing_y {
                self.pos_y = landing_y;
                self.vy = 0.0;
                self.vx = 0.0;
                self.state = PetMotionState::Land;
                self.land_secs_left = 0.23;
            }
            return (self.pos_x - prev_x).abs() >= 0.5 || (self.pos_y - prev_y).abs() >= 0.5;
        }

        // 3. CUSHIONED LANDING SQUASH
        if self.state == PetMotionState::Land {
            self.land_secs_left -= dt;
            if self.land_secs_left <= 0.0 {
                if let Some(tx) = self.target_x
                    && inp.roam
                    && (tx - self.pos_x).abs() > 28.0
                {
                    let go_right = tx > self.pos_x;
                    self.facing_right = go_right;
                    self.state = if go_right {
                        PetMotionState::WalkRight
                    } else {
                        PetMotionState::WalkLeft
                    };
                } else {
                    self.state = if inp.is_playing {
                        PetMotionState::Vibe
                    } else {
                        PetMotionState::Idle
                    };
                    self.phase_secs_left = self.rand_range_f32(2.0, 4.2);
                }
            }
            return false;
        }

        // 4. HOPPING / CLIMBING UP ONTO LYRA ISLAND ROOF
        if self.state == PetMotionState::HopToIsland {
            if let Some(obs) = inp.obstacle
                && obs.is_bottom
            {
                self.hop_target_y = Self::island_roof_y(obs, inp.size_px);
            } else {
                // Island vanished mid-hop -> gracefully drop back down!
                self.state = PetMotionState::Falling;
                self.vy = 0.0;
                return false;
            }
            let phys_dt = dt.min(0.05);
            let step_y = HOP_CLIMB_SPEED_PX_S * phys_dt;
            let rem_y = self.hop_target_y - self.pos_y;
            if rem_y <= step_y {
                self.pos_y = self.hop_target_y;
                self.pos_x = self.hop_target_x;
                // Keep walking toward target if it lies across the Island, otherwise chill on roof!
                if let Some(tx) = self.target_x
                    && (tx - self.pos_x).abs() > 24.0
                {
                    let go_right = tx > self.pos_x;
                    self.facing_right = go_right;
                    self.state = if go_right {
                        PetMotionState::WalkRight
                    } else {
                        PetMotionState::WalkLeft
                    };
                } else {
                    self.target_x = None;
                    self.state = if inp.is_playing {
                        PetMotionState::Vibe
                    } else {
                        PetMotionState::Idle
                    };
                    self.phase_secs_left = self.rand_range_f32(2.6, 5.2);
                }
            } else {
                self.pos_y += step_y;
                let frac = (step_y / rem_y.max(1.0)).clamp(0.0, 1.0);
                self.pos_x += (self.hop_target_x - self.pos_x) * frac;
            }
            return (self.pos_x - prev_x).abs() >= 0.5 || (self.pos_y - prev_y).abs() >= 0.5;
        }

        // 5. MISCHIEVOUS PARTIAL WALL-EDGE CLIMBING & PEEKING
        if matches!(
            self.state,
            PetMotionState::ClimbLeft | PetMotionState::ClimbRight
        ) {
            let phys_dt = dt.min(0.05);
            self.pos_y += WALL_CLIMB_SPEED_PX_S * phys_dt;
            if self.pos_y >= self.climb_target_y {
                self.pos_y = self.climb_target_y;
                self.state = if self.state == PetMotionState::ClimbLeft {
                    PetMotionState::WallPeekLeft
                } else {
                    PetMotionState::WallPeekRight
                };
                self.phase_secs_left = self.rand_range_f32(1.8, 3.4);
            }
            return (self.pos_y - prev_y).abs() >= 0.5;
        }

        if matches!(
            self.state,
            PetMotionState::WallPeekLeft | PetMotionState::WallPeekRight
        ) {
            self.phase_secs_left -= dt;
            if self.phase_secs_left <= 0.0 {
                let from_left = self.state == PetMotionState::WallPeekLeft;
                self.wall_climb_cooldown_secs = self.rand_range_f32(20.0, 36.0);
                self.vx = if from_left { 150.0 } else { -150.0 };
                self.vy = 165.0;
                self.facing_right = from_left;
                self.state = PetMotionState::Falling;
                self.target_x =
                    Some(self.pick_roam_target(min_x, max_x, inp.size_px, inp.obstacle));
            }
            return false;
        }

        // 6. ISLAND SUPPORT SYNC (tracks expanding/collapsing/disappearing Island while perched!)
        if self.pos_y > PET_FLOOR_Y + 4.0 {
            if let Some(obs) = inp.obstacle
                && Self::is_over_island(self.pos_x, inp.size_px, obs)
            {
                let roof = Self::island_roof_y(obs, inp.size_px);
                if roof < self.pos_y - 10.0 {
                    // Island collapsed from expanded -> compact!
                    self.state = PetMotionState::Falling;
                    self.vy = 0.0;
                    return false;
                }
                self.pos_y = roof;
            } else {
                // Walked off Island roof edge OR Island hid -> graceful playful hop down!
                self.vx = if self.facing_right { 72.0 } else { -72.0 };
                self.vy = 95.0;
                self.state = PetMotionState::Falling;
                return false;
            }
        } else if let Some(obs) = inp.obstacle
            && Self::is_over_island(self.pos_x, inp.size_px, obs)
        {
            // Island appeared directly under Nyanko on the floor -> hop right onto its roof!
            let center_x = self.pos_x + inp.size_px * 0.5;
            let mid_obs = (obs.left_x + obs.right_x) * 0.5;
            self.start_island_climb(obs, center_x < mid_obs, min_x, max_x, inp.size_px);
            return false;
        }

        // 7. CLICK-ATTENTIVE WAVING OR PAT/TREAT PAUSE
        if inp.waving_active {
            self.state = PetMotionState::Ready;
            return (self.pos_y - prev_y).abs() >= 0.5;
        }
        if self.state == PetMotionState::Ready {
            // Waving finished -> seamlessly resume roaming or vibing!
            self.state = if inp.is_playing {
                PetMotionState::Vibe
            } else {
                PetMotionState::Idle
            };
            self.phase_secs_left = 1.1;
        }
        if inp.has_reaction {
            if matches!(
                self.state,
                PetMotionState::WalkLeft | PetMotionState::WalkRight
            ) {
                self.state = if inp.is_playing {
                    PetMotionState::Vibe
                } else {
                    PetMotionState::Idle
                };
            }
            return (self.pos_y - prev_y).abs() >= 0.5;
        }

        // 8. SLEEP AFTER SUSTAINED IDLE SILENCE
        if !inp.is_playing
            && inp.now.duration_since(self.idle_since) >= Duration::from_secs(SLEEP_IDLE_SECS)
        {
            self.state = PetMotionState::Sleep;
            self.target_x = None;
            return (self.pos_y - prev_y).abs() >= 0.5;
        }

        // 9. CORNER MODE: trot back gently to home corner if user dragged & dropped elsewhere!
        if !inp.roam {
            let home_x = if inp.corner_left { min_x } else { max_x };
            if (self.pos_x - home_x).abs() > 14.0 {
                let speed = 90.0 * dt.min(0.08);
                let go_right = home_x > self.pos_x;
                self.facing_right = go_right;
                self.state = if go_right {
                    PetMotionState::WalkRight
                } else {
                    PetMotionState::WalkLeft
                };
                if go_right {
                    self.pos_x = (self.pos_x + speed).min(home_x);
                } else {
                    self.pos_x = (self.pos_x - speed).max(home_x);
                }
            } else {
                self.pos_x = home_x;
                self.state = if inp.is_playing {
                    PetMotionState::Vibe
                } else {
                    PetMotionState::Idle
                };
            }
            return (self.pos_x - prev_x).abs() >= 0.5 || (self.pos_y - prev_y).abs() >= 0.5;
        }

        // 10. FULL-WIDTH GOAL-DIRECTED ROAMING!
        match self.state {
            PetMotionState::WalkRight | PetMotionState::WalkLeft => {
                let target = self
                    .target_x
                    .unwrap_or_else(|| self.pick_roam_target(min_x, max_x, inp.size_px, inp.obstacle));
                self.target_x = Some(target);
                let speed = (if inp.is_playing { 98.0 } else { 78.0 }) * dt.min(0.08);
                let going_right = target >= self.pos_x;
                self.facing_right = going_right;
                self.state = if going_right {
                    PetMotionState::WalkRight
                } else {
                    PetMotionState::WalkLeft
                };

                // Detect bottom-docked Island ahead on the floor and climb/hop onto its roof!
                if self.pos_y <= PET_FLOOR_Y + 4.0
                    && let Some(obs) = inp.obstacle
                    && obs.is_bottom
                {
                    let next_x = if going_right {
                        (self.pos_x + speed).min(max_x)
                    } else {
                        (self.pos_x - speed).max(min_x)
                    };
                    let next_center = next_x + inp.size_px * 0.5;
                    let hit_left_side = going_right
                        && next_center >= obs.left_x - 10.0
                        && next_center <= obs.left_x + 30.0;
                    let hit_right_side = !going_right
                        && next_center <= obs.right_x + 10.0
                        && next_center >= obs.right_x - 30.0;
                    if hit_left_side || hit_right_side {
                        self.start_island_climb(obs, hit_left_side, min_x, max_x, inp.size_px);
                        return false;
                    }
                }

                let dist = (target - self.pos_x).abs();
                if dist <= speed + 1.0 {
                    self.pos_x = target.clamp(min_x, max_x);
                    self.target_x = None;
                    if !self.maybe_start_wall_climb(
                        min_x,
                        max_x,
                        inp.screen_w,
                        inp.screen_h,
                        inp.size_px,
                    ) {
                        self.state = if inp.is_playing {
                            PetMotionState::Vibe
                        } else {
                            PetMotionState::Idle
                        };
                        self.phase_secs_left = self.rand_range_f32(2.6, 5.4);
                    }
                } else if going_right {
                    self.pos_x = (self.pos_x + speed).min(max_x);
                } else {
                    self.pos_x = (self.pos_x - speed).max(min_x);
                }
            }
            _ => {
                // Sitting / Vibing pause before choosing next cross-screen walk target
                self.state = if inp.is_playing {
                    PetMotionState::Vibe
                } else {
                    PetMotionState::Idle
                };
                self.phase_secs_left -= dt;
                if self.phase_secs_left <= 0.0 {
                    let next_target =
                        self.pick_roam_target(min_x, max_x, inp.size_px, inp.obstacle);
                    let go_right = next_target >= self.pos_x;
                    self.target_x = Some(next_target);
                    self.facing_right = go_right;
                    self.state = if go_right {
                        PetMotionState::WalkRight
                    } else {
                        PetMotionState::WalkLeft
                    };
                }
            }
        }

        (self.pos_x - prev_x).abs() >= 0.5 || (self.pos_y - prev_y).abs() >= 0.5
    }
}

pub fn pet_logical_size(size_key: &str) -> u32 {
    match size_key.trim() {
        "small" => 88,
        "large" => 136,
        _ => 112,
    }
}

fn build_pet_layout(
    size_px: u32,
    pos_x: i32,
    pos_y: i32,
    click_through: bool,
) -> IslandSurfaceLayout {
    IslandSurfaceLayout {
        namespace: "lyra-pet".to_string(),
        position_mode: "pet_roam".to_string(),
        floating: true,
        logical_w: size_px,
        logical_h: size_px,
        ear_px: 0,
        ui_scale: 1.0,
        margin_x: pos_x.max(0),
        margin_y: pos_y.max(0),
        custom_input_rect: Some((4, 2, (size_px as i32 - 8).max(24), size_px as i32 - 2)),
        click_through,
    }
}

fn pet_physical_position(
    bounds: ScreenRect,
    size_px: u32,
    pos_x: f32,
    pos_y: f32,
    scale: f32,
) -> (i32, i32) {
    let pw = (size_px as f32 * scale).round() as i32;
    let ph = pw;
    let max_x = (bounds.x + bounds.w - pw).max(bounds.x);
    let max_y = (bounds.y + bounds.h - ph).max(bounds.y);
    let x = (bounds.x + (pos_x * scale).round() as i32).clamp(bounds.x, max_x);
    let y = (bounds.y + bounds.h - ph - (pos_y * scale).round() as i32).clamp(bounds.y, max_y);
    (x, y)
}

pub struct DesktopPetController {
    window: Option<LyraPetWindow>,
    native_surface: Option<NativeIslandHandle>,
    island_ref: Weak<RefCell<IslandController>>,
    engine: PetBehaviorEngine,
    hovered: bool,
    controls_open: bool,
    controls_secs_left: f32,
    wave_secs_left: f32,
    reaction: String,
    hidden_by_game: bool,
    is_playing: bool,
    pet_mode: String,
    pet_corner: String,
    pet_size: String,
    pet_coat: String,
    pet_hide_in_games: bool,
    pet_click_through: bool,
    cached_bounds: ScreenRect,
    bounds_fetched_at: Instant,
    last_tick_at: Instant,
    tick_interval_ms: u64,
    last_layout_key: String,
    last_ui_state: &'static str,
    last_ui_facing: bool,
    last_ui_step: i32,
    last_ui_controls: bool,
    tick_timer: Option<slint::Timer>,
    smart_timer: Option<slint::Timer>,
    reaction_timer: Option<slint::Timer>,
}

impl DesktopPetController {
    pub fn new(island_ref: Weak<RefCell<IslandController>>) -> Self {
        let now = Instant::now();
        let bounds = primary_overlay_bounds();
        let start_x = ((bounds.w as f32) * 0.58).clamp(40.0, (bounds.w - 140).max(40) as f32);
        Self {
            window: None,
            native_surface: None,
            island_ref,
            engine: PetBehaviorEngine::new(start_x, now),
            hovered: false,
            controls_open: false,
            controls_secs_left: 0.0,
            wave_secs_left: 0.0,
            reaction: String::new(),
            hidden_by_game: false,
            is_playing: false,
            pet_mode: "roam".to_string(),
            pet_corner: "bottom_right".to_string(),
            pet_size: "medium".to_string(),
            pet_coat: "kuro".to_string(),
            pet_hide_in_games: true,
            pet_click_through: false,
            cached_bounds: bounds,
            bounds_fetched_at: now,
            last_tick_at: now,
            tick_interval_ms: 0,
            last_layout_key: String::new(),
            last_ui_state: "",
            last_ui_facing: true,
            last_ui_step: -1,
            last_ui_controls: false,
            tick_timer: None,
            smart_timer: None,
            reaction_timer: None,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.window.is_some()
    }

    fn refresh_bounds_if_stale(&mut self, now: Instant) -> ScreenRect {
        if now.duration_since(self.bounds_fetched_at) >= BOUNDS_CACHE_TTL {
            self.cached_bounds = primary_overlay_bounds();
            self.bounds_fetched_at = now;
        }
        self.cached_bounds
    }

    fn logical_screen_size(&mut self, now: Instant, size_px: u32) -> (ScreenRect, f32, f32, f32) {
        let bounds = self.refresh_bounds_if_stale(now);
        #[cfg(target_os = "linux")]
        let (scale, log_w, log_h) = (
            1.0f32,
            (bounds.w as f32).max((size_px + 64) as f32),
            (bounds.h as f32).max((size_px + 64) as f32),
        );
        #[cfg(not(target_os = "linux"))]
        let (scale, log_w, log_h) = {
            let sc = self
                .window
                .as_ref()
                .map(|w| w.window().scale_factor().max(1.0))
                .unwrap_or(1.0);
            (
                sc,
                (bounds.w as f32 / sc).max((size_px + 64) as f32),
                (bounds.h as f32 / sc).max((size_px + 64) as f32),
            )
        };
        (bounds, scale, log_w, log_h)
    }

    fn query_live_island_obstacle(&self, logical_screen_w: f32) -> Option<IslandDockObstacle> {
        let island_rc = self.island_ref.upgrade()?;
        let island = island_rc.try_borrow().ok()?;
        island.live_obstacle(logical_screen_w)
    }

    fn destroy_window_only(&mut self) {
        self.tick_timer = None;
        self.tick_interval_ms = 0;
        self.reaction_timer = None;
        self.hovered = false;
        self.controls_open = false;
        self.controls_secs_left = 0.0;
        self.wave_secs_left = 0.0;
        self.reaction.clear();
        self.last_layout_key.clear();
        self.last_ui_state = "";
        self.last_ui_step = -1;
        self.last_ui_controls = false;

        if let Some(handle) = self.native_surface.take() {
            handle.teardown();
        }
        if let Some(win) = self.window.take() {
            let _ = win.hide();
            drop(win);
            crate::core::mem::trim_heap_now();
        }
    }

    pub fn destroy(&mut self) {
        self.smart_timer = None;
        self.hidden_by_game = false;
        self.destroy_window_only();
    }
}

fn apply_surface_position(
    handle: Option<&NativeIslandHandle>,
    win: Option<&LyraPetWindow>,
    bounds: ScreenRect,
    size_px: u32,
    pos_x: f32,
    pos_y: f32,
) {
    if let Some(h) = handle {
        #[cfg(target_os = "windows")]
        {
            let sc = h.scale_factor();
            let (ax, ay) = pet_physical_position(bounds, size_px, pos_x, pos_y, sc);
            h.set_position_physical(ax, ay);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (bounds, size_px);
            h.set_margins(pos_x.round() as i32, pos_y.round() as i32);
        }
    } else if let Some(w) = win {
        let sc = w.window().scale_factor().max(1.0);
        let (ax, ay) = pet_physical_position(bounds, size_px, pos_x, pos_y, sc);
        w.window().set_position(PhysicalPosition::new(ax, ay));
    }
}

fn pet_native_hwnd(
    _win: Option<&LyraPetWindow>,
    _native: Option<&NativeIslandHandle>,
) -> Option<isize> {
    #[cfg(target_os = "windows")]
    {
        if let Some(h) = _native {
            let hwnd = h.hwnd();
            if hwnd != 0 {
                return Some(hwnd);
            }
        }
        if let Some(w) = _win {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let handle = w.window().window_handle();
            if let Ok(wh) = handle.window_handle()
                && let RawWindowHandle::Win32(h) = wh.as_raw()
            {
                return Some(h.hwnd.get());
            }
        }
    }
    None
}

fn set_pet_reaction(
    ctrl_rc: &Rc<RefCell<DesktopPetController>>,
    win: &LyraPetWindow,
    kind: &str,
    duration_ms: u64,
) {
    let now = Instant::now();
    let desired_ms = if let Ok(mut ctrl) = ctrl_rc.try_borrow_mut() {
        ctrl.reaction = kind.to_string();
        let playing = ctrl.is_playing;
        ctrl.engine.wake(now, playing);
        Some(ctrl.engine.state.desired_tick_ms(true))
    } else {
        None
    };
    win.set_reaction(SharedString::from(kind));
    if let Some(ms) = desired_ms {
        ensure_pet_tick_cadence(ctrl_rc, ms);
    }

    let timer = slint::Timer::default();
    let ctrl_weak = Rc::downgrade(ctrl_rc);
    let win_weak = win.as_weak();
    timer.start(
        slint::TimerMode::SingleShot,
        Duration::from_millis(duration_ms),
        move || {
            let next_ms = if let Some(c) = ctrl_weak.upgrade()
                && let Ok(mut ctrl) = c.try_borrow_mut()
            {
                ctrl.reaction.clear();
                ctrl.reaction_timer = None;
                Some((Rc::clone(&c), ctrl.engine.state.desired_tick_ms(false)))
            } else {
                None
            };
            if let Some(w) = win_weak.upgrade() {
                w.set_reaction(SharedString::from(""));
            }
            if let Some((c, ms)) = next_ms {
                ensure_pet_tick_cadence(&c, ms);
            }
        },
    );
    if let Ok(mut ctrl) = ctrl_rc.try_borrow_mut() {
        ctrl.reaction_timer = Some(timer);
    }
}

fn ensure_pet_smart_timer(
    ctrl_rc: &Rc<RefCell<DesktopPetController>>,
    sink: &PetActionSink,
) {
    if ctrl_rc.borrow().smart_timer.is_some() {
        return;
    }
    let timer = slint::Timer::default();
    let ctrl_weak = Rc::downgrade(ctrl_rc);
    let sink_clone = Rc::clone(sink);
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(PET_SMART_POLL_MS),
        move || {
            let Some(c) = ctrl_weak.upgrade() else {
                return;
            };
            let changed = {
                let Ok(mut ctrl) = c.try_borrow_mut() else {
                    return;
                };
                if !ctrl.pet_hide_in_games {
                    let prev = ctrl.hidden_by_game;
                    ctrl.hidden_by_game = false;
                    prev
                } else {
                    let own_hwnd =
                        pet_native_hwnd(ctrl.window.as_ref(), ctrl.native_surface.as_ref());
                    let want_hidden = is_fullscreen_game_active(own_hwnd);
                    if ctrl.hidden_by_game != want_hidden {
                        ctrl.hidden_by_game = want_hidden;
                        true
                    } else {
                        false
                    }
                }
            };
            if changed {
                sink_clone(PetAction::RefreshVisibility);
            }
        },
    );
    ctrl_rc.borrow_mut().smart_timer = Some(timer);
}

/// Polls global primary mouse button state on Windows so releasing LMB outside the Pet's
/// `WS_EX_NOACTIVATE` overlay HWND still ends drags cleanly without waiting for `WM_LBUTTONUP`.
fn is_primary_mouse_button_down() -> Option<bool> {
    #[cfg(target_os = "windows")]
    {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetAsyncKeyState(v_key: i32) -> i16;
        }
        const VK_LBUTTON: i32 = 0x01;
        // SAFETY: Win32 `GetAsyncKeyState` is a pure virtual-key state query.
        Some(unsafe { (GetAsyncKeyState(VK_LBUTTON) & (0x8000u16 as i16)) != 0 })
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// Returns `true` when the user interacted outside Nyanko (clicked elsewhere on Windows, or
/// moved the pointer noticeably away from Nyanko's bounds on Wayland/Hyprland/Windows).
fn pointer_interacted_outside_pet(
    pos_x: f32,
    pos_y: f32,
    size_px: f32,
    bounds: ScreenRect,
    scale: f32,
    log_h: f32,
) -> bool {
    #[cfg(target_os = "windows")]
    {
        unsafe extern "system" {
            fn GetAsyncKeyState(v_key: i32) -> i16;
        }
        const VK_LBUTTON: i32 = 0x01;
        const VK_RBUTTON: i32 = 0x02;
        // SAFETY: Win32 `GetAsyncKeyState` is a pure query on virtual key state.
        let clicked_outside = unsafe {
            (GetAsyncKeyState(VK_LBUTTON) & (0x8000u16 as i16)) != 0
                || (GetAsyncKeyState(VK_RBUTTON) & (0x8000u16 as i16)) != 0
        };
        if clicked_outside {
            return true;
        }
    }

    if let Some((cx, cy)) = global_cursor_pos_logical(scale) {
        let origin_x = bounds.x as f32 / scale;
        let origin_y = bounds.y as f32 / scale;
        let left = origin_x + pos_x;
        let right = left + size_px;
        let bottom = origin_y + log_h - pos_y;
        let top = bottom - size_px;
        let dx = if cx < left {
            left - cx
        } else if cx > right {
            cx - right
        } else {
            0.0
        };
        let dy = if cy < top {
            top - cy
        } else if cy > bottom {
            cy - bottom
        } else {
            0.0
        };
        return (dx * dx + dy * dy) >= OUTSIDE_DISMISS_DIST_PX * OUTSIDE_DISMISS_DIST_PX;
    }
    false
}

fn ensure_pet_tick_cadence(ctrl_rc: &Rc<RefCell<DesktopPetController>>, interval_ms: u64) {
    {
        let Ok(ctrl) = ctrl_rc.try_borrow() else {
            return;
        };
        if ctrl.window.is_none() || (ctrl.tick_timer.is_some() && ctrl.tick_interval_ms == interval_ms)
        {
            return;
        }
    }

    let timer = slint::Timer::default();
    let ctrl_weak = Rc::downgrade(ctrl_rc);
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(interval_ms),
        move || {
            let Some(c) = ctrl_weak.upgrade() else {
                return;
            };
            let now = Instant::now();
            let tick_result = {
                let Ok(mut ctrl) = c.try_borrow_mut() else {
                    return;
                };
                let Some(win_weak) = ctrl.window.as_ref().map(|w| w.as_weak()) else {
                    ctrl.tick_timer = None;
                    ctrl.tick_interval_ms = 0;
                    return;
                };
                let dt_secs = now
                    .duration_since(ctrl.last_tick_at)
                    .as_secs_f32()
                    .clamp(0.012, 1.0);
                ctrl.last_tick_at = now;

                let size_px = pet_logical_size(&ctrl.pet_size);
                let size_f = size_px as f32;
                let (bounds, scale, log_w, log_h) = ctrl.logical_screen_size(now, size_px);
                let obstacle = ctrl.query_live_island_obstacle(log_w);

                // While held, also track global cursor position so super-fast drags across the
                // monitor never lose sync with the pointer, and detect LMB release outside the
                // non-activating overlay HWND on Windows!
                let mut drag_moved_pos = false;
                if ctrl.engine.state == PetMotionState::Held {
                    if is_primary_mouse_button_down() == Some(false) {
                        ctrl.engine.end_drag(size_f, obstacle, now);
                    } else if let Some((cx, cy)) = global_cursor_pos_logical(scale) {
                        let (gx, gy) = ctrl.engine.grab_offset;
                        let origin_x = bounds.x as f32 / scale;
                        let origin_y = bounds.y as f32 / scale;
                        let target_x = (cx - origin_x) - gx;
                        let target_y = (origin_y + log_h) - (cy + (size_f - gy));
                        drag_moved_pos = ctrl.engine.update_drag_position(
                            target_x, target_y, dt_secs, log_w, log_h, size_f,
                        );
                    }
                }

                // Dismiss quick-control buttons immediately on outside interaction or idle timeout,
                // while allowing Nyanko's cute waving animation to finish smoothly on its own!
                if ctrl.controls_open {
                    if ctrl.hovered {
                        ctrl.controls_secs_left = CONTROLS_IDLE_TIMEOUT_SECS;
                        ctrl.wave_secs_left = ctrl.wave_secs_left.max(CONTROLS_IDLE_TIMEOUT_SECS);
                    } else if pointer_interacted_outside_pet(
                        ctrl.engine.pos_x,
                        ctrl.engine.pos_y,
                        size_f,
                        bounds,
                        scale,
                        log_h,
                    ) {
                        ctrl.controls_open = false;
                        ctrl.controls_secs_left = 0.0;
                        ctrl.wave_secs_left = ctrl.wave_secs_left.min(WAVE_AFTER_DISMISS_SECS);
                    } else {
                        ctrl.controls_secs_left -= dt_secs;
                        if ctrl.controls_secs_left <= 0.0 {
                            ctrl.controls_open = false;
                            ctrl.controls_secs_left = 0.0;
                            ctrl.wave_secs_left = ctrl.wave_secs_left.min(1.0);
                        }
                    }
                } else if ctrl.wave_secs_left > 0.0 {
                    ctrl.wave_secs_left = (ctrl.wave_secs_left - dt_secs).max(0.0);
                }

                let inp = PetStepInput {
                    roam: ctrl.pet_mode == "roam",
                    corner_left: ctrl.pet_corner == "bottom_left",
                    is_playing: ctrl.is_playing,
                    hovered: ctrl.hovered,
                    waving_active: ctrl.controls_open || ctrl.wave_secs_left > 0.0,
                    has_reaction: !ctrl.reaction.is_empty(),
                    screen_w: log_w,
                    screen_h: log_h,
                    size_px: size_f,
                    obstacle,
                    dt_secs,
                    now,
                };
                let step_moved = ctrl.engine.step(inp);

                let state_str = ctrl
                    .engine
                    .state
                    .ui_name(ctrl.engine.hop_is_tall, ctrl.engine.facing_right);
                let facing = ctrl.engine.facing_right;
                let step = ctrl.engine.anim_step;
                let controls = ctrl.controls_open;
                let push_state = ctrl.last_ui_state != state_str;
                let push_facing = ctrl.last_ui_facing != facing;
                let push_step = ctrl.last_ui_step != step;
                let push_controls = ctrl.last_ui_controls != controls;
                if push_state {
                    ctrl.last_ui_state = state_str;
                }
                if push_facing {
                    ctrl.last_ui_facing = facing;
                }
                if push_step {
                    ctrl.last_ui_step = step;
                }
                if push_controls {
                    ctrl.last_ui_controls = controls;
                }

                let next_ms = ctrl.engine.state.desired_tick_ms(!ctrl.reaction.is_empty());
                let need_reschedule = next_ms != ctrl.tick_interval_ms;
                let moved = step_moved || drag_moved_pos;

                (
                    win_weak,
                    ctrl.native_surface.clone(),
                    bounds,
                    size_px,
                    moved,
                    ctrl.engine.pos_x,
                    ctrl.engine.pos_y,
                    push_state.then_some(state_str),
                    push_facing.then_some(facing),
                    push_step.then_some(step),
                    push_controls.then_some(controls),
                    need_reschedule.then_some(next_ms),
                )
            };

            let (
                win_weak,
                handle,
                bounds,
                size_px,
                moved,
                pos_x,
                pos_y,
                state_opt,
                facing_opt,
                step_opt,
                controls_opt,
                reschedule_ms,
            ) = tick_result;

            let Some(win) = win_weak.upgrade() else {
                return;
            };
            if let Some(st) = state_opt {
                win.set_pet_state(SharedString::from(st));
            }
            if let Some(f) = facing_opt {
                win.set_facing_right(f);
            }
            if let Some(st) = step_opt {
                win.set_anim_step(st);
            }
            if let Some(co) = controls_opt {
                win.set_controls_open(co);
            }
            if moved {
                apply_surface_position(handle.as_ref(), Some(&win), bounds, size_px, pos_x, pos_y);
            }
            if let Some(ms) = reschedule_ms {
                ensure_pet_tick_cadence(&c, ms);
                if ms >= IDLE_VIBE_TICK_MS {
                    crate::core::mem::trim_heap();
                }
            }
        },
    );
    if let Ok(mut ctrl) = ctrl_rc.try_borrow_mut() {
        ctrl.tick_timer = Some(timer);
        ctrl.tick_interval_ms = interval_ms;
    }
}

fn create_pet_window(
    ctrl_rc: &Rc<RefCell<DesktopPetController>>,
    s: &ShellState,
    sink: &PetActionSink,
) {
    let size_px = pet_logical_size(&s.config.pet_size);
    let (init_x, init_y, bounds) = {
        let mut ctrl = ctrl_rc.borrow_mut();
        let now = Instant::now();
        let (bounds, _scale, log_w, _log_h) = ctrl.logical_screen_size(now, size_px);
        if s.config.pet_mode != "roam" {
            ctrl.engine.pos_x = if s.config.pet_corner == "bottom_left" {
                PET_EDGE_MARGIN_X
            } else {
                (log_w - size_px as f32 - PET_EDGE_MARGIN_X).max(PET_EDGE_MARGIN_X)
            };
        }
        (ctrl.engine.pos_x, ctrl.engine.pos_y, bounds)
    };
    let initial_layout = build_pet_layout(
        size_px,
        init_x.round() as i32,
        init_y.round() as i32,
        s.config.pet_click_through,
    );

    let Ok((win, native_surface)) =
        create_island_window_with_native_surface(&initial_layout, LyraPetWindow::new)
    else {
        return;
    };

    win.set_coat_style(SharedString::from(&s.config.pet_coat));
    win.set_is_playing(s.is_playing);
    win.set_click_through(s.config.pet_click_through);
    let accent = if s.config.dark_mode {
        Color::from_rgb_u8(244, 167, 150)
    } else {
        Color::from_rgb_u8(194, 98, 72)
    };
    win.set_accent_color(accent);

    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let win_weak = win.as_weak();
        win.on_pet_clicked(move || {
            let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) else {
                return;
            };
            let now_open = if let Ok(mut ctrl) = c.try_borrow_mut() {
                let now = Instant::now();
                let playing = ctrl.is_playing;
                ctrl.engine.wake(now, playing);
                if ctrl.controls_open {
                    // Second click hides the button bar immediately while keeping the cute waving
                    // animation going briefly before Nyanko resumes roaming!
                    ctrl.controls_open = false;
                    ctrl.controls_secs_left = 0.0;
                    ctrl.wave_secs_left = WAVE_AFTER_DISMISS_SECS;
                    ctrl.last_ui_controls = false;
                    false
                } else {
                    ctrl.controls_open = true;
                    ctrl.controls_secs_left = CONTROLS_IDLE_TIMEOUT_SECS;
                    ctrl.wave_secs_left = CONTROLS_IDLE_TIMEOUT_SECS;
                    ctrl.last_ui_controls = true;
                    if !matches!(
                        ctrl.engine.state,
                        PetMotionState::Held
                            | PetMotionState::Falling
                            | PetMotionState::ClimbLeft
                            | PetMotionState::ClimbRight
                            | PetMotionState::WallPeekLeft
                            | PetMotionState::WallPeekRight
                    ) {
                        ctrl.engine.state = PetMotionState::Ready;
                        ctrl.last_ui_state = "ready";
                    }
                    true
                }
            } else {
                false
            };
            w.set_controls_open(now_open);
            if now_open {
                w.set_pet_state(SharedString::from("ready"));
            }
            ensure_pet_tick_cadence(&c, REACTION_TICK_MS);
        });
    }
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let win_weak = win.as_weak();
        win.on_feed_treat(move || {
            if let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) {
                if let Ok(mut ctrl) = c.try_borrow_mut()
                    && ctrl.controls_open
                {
                    ctrl.controls_secs_left = CONTROLS_IDLE_TIMEOUT_SECS;
                    ctrl.wave_secs_left = CONTROLS_IDLE_TIMEOUT_SECS;
                }
                set_pet_reaction(&c, &w, "treat", 1800);
            }
        });
    }
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let sink = Rc::clone(sink);
        win.on_toggle_play(move || {
            if let Some(c) = ctrl_weak.upgrade()
                && let Ok(mut ctrl) = c.try_borrow_mut()
                && ctrl.controls_open
            {
                ctrl.controls_secs_left = CONTROLS_IDLE_TIMEOUT_SECS;
                ctrl.wave_secs_left = CONTROLS_IDLE_TIMEOUT_SECS;
            }
            sink(PetAction::TogglePlay);
        });
    }
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let sink = Rc::clone(sink);
        win.on_next_track(move || {
            if let Some(c) = ctrl_weak.upgrade()
                && let Ok(mut ctrl) = c.try_borrow_mut()
                && ctrl.controls_open
            {
                ctrl.controls_secs_left = CONTROLS_IDLE_TIMEOUT_SECS;
                ctrl.wave_secs_left = CONTROLS_IDLE_TIMEOUT_SECS;
            }
            sink(PetAction::NextTrack);
        });
    }
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        win.on_hover_changed(move |hovered| {
            if let Some(c) = ctrl_weak.upgrade()
                && let Ok(mut ctrl) = c.try_borrow_mut()
            {
                ctrl.hovered = hovered;
                if hovered && ctrl.controls_open {
                    ctrl.controls_secs_left = CONTROLS_IDLE_TIMEOUT_SECS;
                    ctrl.wave_secs_left = ctrl.wave_secs_left.max(CONTROLS_IDLE_TIMEOUT_SECS);
                }
            }
        });
    }
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let win_weak = win.as_weak();
        win.on_drag_started(move |gx, gy| {
            let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) else {
                return;
            };
            let now = Instant::now();
            if let Ok(mut ctrl) = c.try_borrow_mut() {
                ctrl.controls_open = false;
                ctrl.controls_secs_left = 0.0;
                ctrl.wave_secs_left = 0.0;
                ctrl.last_ui_controls = false;
                ctrl.reaction.clear();
                ctrl.reaction_timer = None;
                ctrl.engine.begin_drag(gx, gy, now);
                ctrl.last_ui_state = "held";
            }
            w.set_controls_open(false);
            w.set_reaction(SharedString::from(""));
            w.set_pet_state(SharedString::from("held"));
            ensure_pet_tick_cadence(&c, ACTIVE_PHYSICS_MS);
        });
    }
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let win_weak = win.as_weak();
        win.on_drag_moved(move |dx, dy| {
            let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) else {
                return;
            };
            let move_info = {
                let Ok(mut ctrl) = c.try_borrow_mut() else {
                    return;
                };
                if ctrl.engine.state != PetMotionState::Held {
                    return;
                }
                let now = Instant::now();
                let size_px = pet_logical_size(&ctrl.pet_size);
                let size_f = size_px as f32;
                let (bounds, scale, log_w, log_h) = ctrl.logical_screen_size(now, size_px);
                let (target_x, target_y) = if let Some((cx, cy)) = global_cursor_pos_logical(scale) {
                    let (gx, gy) = ctrl.engine.grab_offset;
                    let origin_x = bounds.x as f32 / scale;
                    let origin_y = bounds.y as f32 / scale;
                    ((cx - origin_x) - gx, (origin_y + log_h) - (cy + (size_f - gy)))
                } else {
                    (ctrl.engine.pos_x + dx, ctrl.engine.pos_y - dy)
                };
                let moved = ctrl.engine.update_drag_position(
                    target_x, target_y, 0.033, log_w, log_h, size_f,
                );
                let facing_changed = ctrl.last_ui_facing != ctrl.engine.facing_right;
                if facing_changed {
                    ctrl.last_ui_facing = ctrl.engine.facing_right;
                }
                (
                    moved,
                    ctrl.native_surface.clone(),
                    bounds,
                    size_px,
                    ctrl.engine.pos_x,
                    ctrl.engine.pos_y,
                    facing_changed.then_some(ctrl.engine.facing_right),
                )
            };
            let (moved, handle, bounds, size_px, px, py, facing_opt) = move_info;
            if let Some(f) = facing_opt {
                w.set_facing_right(f);
            }
            if moved {
                apply_surface_position(handle.as_ref(), Some(&w), bounds, size_px, px, py);
            }
        });
    }
    {
        let ctrl_weak = Rc::downgrade(ctrl_rc);
        let win_weak = win.as_weak();
        win.on_drag_ended(move || {
            let (Some(c), Some(w)) = (ctrl_weak.upgrade(), win_weak.upgrade()) else {
                return;
            };
            let now = Instant::now();
            let next_state = {
                let Ok(mut ctrl) = c.try_borrow_mut() else {
                    return;
                };
                let size_px = pet_logical_size(&ctrl.pet_size);
                let (_bounds, _scale, log_w, _log_h) = ctrl.logical_screen_size(now, size_px);
                let obstacle = ctrl.query_live_island_obstacle(log_w);
                ctrl.engine.end_drag(size_px as f32, obstacle, now);
                let st = ctrl
                    .engine
                    .state
                    .ui_name(ctrl.engine.hop_is_tall, ctrl.engine.facing_right);
                ctrl.last_ui_state = st;
                st
            };
            w.set_pet_state(SharedString::from(next_state));
            ensure_pet_tick_cadence(&c, ACTIVE_PHYSICS_MS);
        });
    }

    win.window()
        .on_close_requested(|| slint::CloseRequestResponse::KeepWindowShown);

    if let Some(handle) = native_surface.as_ref() {
        #[cfg(target_os = "windows")]
        {
            let sc = handle.scale_factor();
            let (ax, ay) = pet_physical_position(bounds, size_px, init_x, init_y, sc);
            handle.set_position_physical(ax, ay);
        }
        #[cfg(not(target_os = "windows"))]
        let _ = bounds;
        let _ = win.show();
        handle.configure(&initial_layout);
    } else {
        let sc = win.window().scale_factor().max(1.0);
        let pw = (size_px as f32 * sc).round() as u32;
        let (ax, ay) = pet_physical_position(bounds, size_px, init_x, init_y, sc);
        win.window().set_size(PhysicalSize::new(pw, pw));
        win.window().set_position(PhysicalPosition::new(ax, ay));
        let _ = win.show();
    }

    let init_cadence = {
        let mut ctrl = ctrl_rc.borrow_mut();
        ctrl.window = Some(win);
        ctrl.native_surface = native_surface;
        ctrl.last_tick_at = Instant::now();
        ctrl.last_layout_key = format!(
            "{}:{}:{}:{}",
            s.config.pet_mode, s.config.pet_corner, size_px, s.config.pet_click_through
        );
        ctrl.engine.state.desired_tick_ms(false)
    };
    ensure_pet_tick_cadence(ctrl_rc, init_cadence);
    slint::Timer::single_shot(Duration::from_millis(200), || {
        crate::core::mem::trim_heap();
    });
}

/// Triggers a live headpat or fish-treat reaction (e.g. from the Phone Remote) if the pet is visible.
pub fn trigger_pet_reaction(
    ctrl_rc: &Rc<RefCell<DesktopPetController>>,
    kind: &str,
    duration_ms: u64,
) {
    let win_opt = ctrl_rc
        .try_borrow()
        .ok()
        .and_then(|c| c.window.as_ref().map(|w| w.as_weak()));
    if let Some(weak) = win_opt
        && let Some(win) = weak.upgrade()
    {
        set_pet_reaction(ctrl_rc, &win, kind, duration_ms);
    }
}

/// Synchronizes the Standalone Desktop Pet against `ShellState`.
pub fn sync_desktop_pet(
    ctrl_rc: &Rc<RefCell<DesktopPetController>>,
    s: &ShellState,
    sink: &PetActionSink,
) {
    {
        let mut ctrl = ctrl_rc.borrow_mut();
        ctrl.is_playing = s.is_playing;
        ctrl.pet_mode = s.config.pet_mode.clone();
        ctrl.pet_corner = s.config.pet_corner.clone();
        ctrl.pet_size = s.config.pet_size.clone();
        ctrl.pet_coat = s.config.pet_coat.clone();
        ctrl.pet_hide_in_games = s.config.pet_hide_in_games;
        ctrl.pet_click_through = s.config.pet_click_through;
    }

    if !s.config.pet_enabled {
        if ctrl_rc.borrow().is_visible() || ctrl_rc.borrow().smart_timer.is_some() {
            ctrl_rc.borrow_mut().destroy();
        }
        return;
    }

    if s.config.pet_hide_in_games {
        if ctrl_rc.borrow().smart_timer.is_none() {
            let mut ctrl = ctrl_rc.borrow_mut();
            let own_hwnd = pet_native_hwnd(ctrl.window.as_ref(), ctrl.native_surface.as_ref());
            ctrl.hidden_by_game = is_fullscreen_game_active(own_hwnd);
        }
        ensure_pet_smart_timer(ctrl_rc, sink);
    } else if ctrl_rc.borrow().smart_timer.is_some() {
        let mut ctrl = ctrl_rc.borrow_mut();
        ctrl.smart_timer = None;
        ctrl.hidden_by_game = false;
    }

    if ctrl_rc.borrow().hidden_by_game {
        if ctrl_rc.borrow().is_visible() {
            ctrl_rc.borrow_mut().destroy_window_only();
        }
        return;
    }

    if !ctrl_rc.borrow().is_visible() {
        create_pet_window(ctrl_rc, s, sink);
    }

    let size_px = pet_logical_size(&s.config.pet_size);
    let layout_key = format!(
        "{}:{}:{}:{}",
        s.config.pet_mode, s.config.pet_corner, size_px, s.config.pet_click_through
    );
    let pending_cfg = {
        let mut ctrl = ctrl_rc.borrow_mut();
        let win_weak = {
            let Some(win) = ctrl.window.as_ref() else {
                return;
            };
            win.set_coat_style(SharedString::from(&s.config.pet_coat));
            win.set_is_playing(s.is_playing);
            win.set_click_through(s.config.pet_click_through);
            win.as_weak()
        };
        if s.is_playing {
            ctrl.engine.wake(Instant::now(), true);
        }
        if ctrl.last_layout_key != layout_key {
            ctrl.last_layout_key = layout_key;
            let now = Instant::now();
            let (bounds, _scale, log_w, _log_h) = ctrl.logical_screen_size(now, size_px);
            if s.config.pet_mode != "roam" {
                ctrl.engine.pos_x = if s.config.pet_corner == "bottom_left" {
                    PET_EDGE_MARGIN_X
                } else {
                    (log_w - size_px as f32 - PET_EDGE_MARGIN_X).max(PET_EDGE_MARGIN_X)
                };
            }
            let px = ctrl.engine.pos_x;
            let py = ctrl.engine.pos_y;
            let layout = build_pet_layout(
                size_px,
                px.round() as i32,
                py.round() as i32,
                s.config.pet_click_through,
            );
            Some((ctrl.native_surface.clone(), win_weak, layout, bounds, px, py))
        } else {
            None
        }
    };

    if let Some((handle_opt, win_weak, layout, bounds, px, py)) = pending_cfg {
        if let Some(handle) = handle_opt {
            #[cfg(target_os = "windows")]
            {
                let sc = handle.scale_factor();
                let (ax, ay) = pet_physical_position(bounds, size_px, px, py, sc);
                handle.set_position_physical(ax, ay);
            }
            #[cfg(not(target_os = "windows"))]
            let _ = (bounds, px, py);
            handle.configure(&layout);
        } else if let Some(win) = win_weak.upgrade() {
            let sc = win.window().scale_factor().max(1.0);
            let pw = (size_px as f32 * sc).round() as u32;
            let (ax, ay) = pet_physical_position(bounds, size_px, px, py, sc);
            win.window().set_size(PhysicalSize::new(pw, pw));
            win.window().set_position(PhysicalPosition::new(ax, ay));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        PET_FLOOR_Y, PetBehaviorEngine, PetMotionState, PetStepInput, SLEEP_IDLE_SECS,
        pet_logical_size,
    };
    use crate::ui::island::IslandDockObstacle;

    fn base_input(now: Instant) -> PetStepInput {
        PetStepInput {
            roam: true,
            corner_left: false,
            is_playing: false,
            hovered: false,
            waving_active: false,
            has_reaction: false,
            screen_w: 1920.0,
            screen_h: 1080.0,
            size_px: 112.0,
            obstacle: None,
            dt_secs: 0.05,
            now,
        }
    }

    #[test]
    fn pet_click_controls_holds_ready_pose_then_resumes_roaming_on_dismiss() {
        let t0 = Instant::now();
        let mut eng = PetBehaviorEngine::new(900.0, t0);
        eng.state = PetMotionState::WalkRight;
        eng.target_x = Some(1500.0);

        let mut inp = base_input(t0);
        inp.waving_active = true;
        let moved = eng.step(inp);
        assert!(!moved, "pet must hold position while waving / controls active");
        assert_eq!(eng.state, PetMotionState::Ready);

        // Once waving timer finishes after buttons hide, pet leaves Ready and resumes roaming.
        let mut resumed_walk = false;
        for i in 1..60 {
            let mut dismiss_inp = base_input(t0 + Duration::from_millis(i * 50));
            dismiss_inp.waving_active = false;
            eng.step(dismiss_inp);
            if matches!(eng.state, PetMotionState::WalkLeft | PetMotionState::WalkRight) {
                resumed_walk = true;
                break;
            }
        }
        assert!(resumed_walk, "pet should resume roaming after waving finishes");
    }

    #[test]
    fn pet_roams_across_both_halves_of_screen_not_trapped_on_right() {
        let t0 = Instant::now();
        let mut eng = PetBehaviorEngine::new(1500.0, t0);
        let mut visited_left_half = false;
        let mut visited_right_half = false;

        for i in 0..800 {
            let mut inp = base_input(t0 + Duration::from_millis(i * 50));
            inp.is_playing = true;
            eng.step(inp);
            if eng.pos_x < 600.0 {
                visited_left_half = true;
            }
            if eng.pos_x > 1300.0 {
                visited_right_half = true;
            }
        }
        assert!(visited_left_half, "pet should explore well into left half (pos_x < 600)");
        assert!(visited_right_half, "pet should also explore right half (pos_x > 1300)");
    }

    #[test]
    fn pet_detects_bottom_island_climbs_onto_roof_and_falls_off_edge() {
        let t0 = Instant::now();
        let island = IslandDockObstacle {
            left_x: 778.0,
            right_x: 1142.0,
            top_from_bottom: 46.0,
            is_bottom: true,
        };
        let mut eng = PetBehaviorEngine::new(700.0, t0);
        eng.state = PetMotionState::WalkRight;
        eng.target_x = Some(1400.0);

        // Walk into the left edge of the bottom-docked Island -> hops up onto Island roof!
        let mut reached_roof = false;
        let mut fell_after_island = false;
        let expected_roof = PetBehaviorEngine::island_roof_y(island, 112.0);
        for i in 0..320 {
            let mut inp = base_input(t0 + Duration::from_millis(i * 33));
            inp.dt_secs = 0.033;
            inp.is_playing = true;
            inp.obstacle = Some(island);
            eng.step(inp);
            if (eng.pos_y - expected_roof).abs() < 1.5 && eng.pos_x > 750.0 && eng.pos_x < 1100.0 {
                reached_roof = true;
            }
            if reached_roof && eng.state == PetMotionState::Falling {
                fell_after_island = true;
                break;
            }
        }
        assert!(reached_roof, "pet must hop onto top of bottom-docked Island instead of walking behind it");
        assert!(fell_after_island, "pet must drop off the Island edge naturally when leaving its span");
    }

    #[test]
    fn pet_drag_drop_falls_with_gravity_and_lands_on_island_or_floor() {
        let t0 = Instant::now();
        let island = IslandDockObstacle {
            left_x: 778.0,
            right_x: 1142.0,
            top_from_bottom: 176.0,
            is_bottom: true,
        };
        let roof_y = PetBehaviorEngine::island_roof_y(island, 112.0);
        let mut eng = PetBehaviorEngine::new(900.0, t0);

        // Pick up and lift high above the expanded Island, then drop!
        eng.begin_drag(56.0, 40.0, t0);
        assert_eq!(eng.state, PetMotionState::Held);
        eng.update_drag_position(900.0, 520.0, 0.033, 1920.0, 1080.0, 112.0);
        eng.vx = 0.0;
        eng.end_drag(112.0, Some(island), t0);
        assert_eq!(eng.state, PetMotionState::Falling);

        for i in 1..60 {
            let mut inp = base_input(t0 + Duration::from_millis(i * 33));
            inp.dt_secs = 0.033;
            inp.obstacle = Some(island);
            eng.step(inp);
            if eng.state == PetMotionState::Land {
                break;
            }
        }
        assert_eq!(eng.state, PetMotionState::Land);
        assert!((eng.pos_y - roof_y).abs() < 1.5, "dropped pet should land on Island roof");

        // Now drop over empty floor far to the left -> lands on PET_FLOOR_Y!
        eng.begin_drag(56.0, 40.0, t0);
        eng.update_drag_position(200.0, 460.0, 0.033, 1920.0, 1080.0, 112.0);
        eng.vx = 0.0;
        eng.end_drag(112.0, Some(island), t0);
        for i in 1..80 {
            let mut inp = base_input(t0 + Duration::from_millis(i * 33));
            inp.dt_secs = 0.033;
            inp.obstacle = Some(island);
            eng.step(inp);
            if eng.state == PetMotionState::Land {
                break;
            }
        }
        assert_eq!(eng.state, PetMotionState::Land);
        assert!((eng.pos_y - PET_FLOOR_Y).abs() < 1.5);
    }

    #[test]
    fn pet_randomly_climbs_partway_up_wall_never_to_top_then_jumps_down() {
        let t0 = Instant::now();
        let mut eng = PetBehaviorEngine::new(20.0, t0);
        eng.wall_climb_cooldown_secs = 0.0;
        let mut climbed = false;
        let mut peeked = false;
        let mut max_y = 0.0f32;
        let mut jumped_down = false;

        // Try a few RNG rolls until a wall climb triggers at the left edge
        for _ in 0..20 {
            eng.pos_x = 14.0;
            eng.pos_y = PET_FLOOR_Y;
            eng.wall_climb_cooldown_secs = 0.0;
            if eng.maybe_start_wall_climb(14.0, 1794.0, 1920.0, 1080.0, 112.0) {
                climbed = true;
                break;
            }
        }
        assert!(climbed, "wall climb should trigger randomly at screen edges");
        assert_eq!(eng.state, PetMotionState::ClimbLeft);

        for i in 1..260 {
            let mut inp = base_input(t0 + Duration::from_millis(i * 33));
            inp.dt_secs = 0.033;
            inp.is_playing = true;
            eng.step(inp);
            max_y = max_y.max(eng.pos_y);
            if eng.state == PetMotionState::WallPeekLeft {
                peeked = true;
            }
            if peeked && eng.state == PetMotionState::Falling {
                jumped_down = true;
                break;
            }
        }
        assert!(peeked, "pet should pause mischievously to peek inward");
        assert!(jumped_down, "pet should leap back down into Falling state");
        assert!(
            (95.0..=320.0).contains(&max_y),
            "partial wall climb must stay partway up the screen edge (got {max_y})"
        );
    }

    #[test]
    fn pet_sleeps_when_idle_and_adaptive_cadence_slows_at_rest() {
        let t0 = Instant::now();
        let mut eng = PetBehaviorEngine::new(900.0, t0);
        let mut inp = base_input(t0 + Duration::from_secs(SLEEP_IDLE_SECS + 1));
        inp.roam = false;
        eng.step(inp);
        assert_eq!(eng.state, PetMotionState::Sleep);
        assert!(PetMotionState::Sleep.desired_tick_ms(false) >= 800);
        assert!(PetMotionState::Vibe.desired_tick_ms(false) >= 350);
        assert!(PetMotionState::Falling.desired_tick_ms(false) <= 40);

        eng.wake(t0 + Duration::from_secs(SLEEP_IDLE_SECS + 2), false);
        assert_eq!(eng.state, PetMotionState::Idle);

        assert_eq!(pet_logical_size("small"), 88);
        assert_eq!(pet_logical_size("medium"), 112);
        assert_eq!(pet_logical_size("large"), 136);
        assert_eq!(pet_logical_size("unknown"), 112);
    }

    #[test]
    fn pet_flick_upward_toss_launches_from_floor_with_arc_and_lands() {
        let t0 = Instant::now();
        let mut eng = PetBehaviorEngine::new(400.0, t0);
        eng.begin_drag(56.0, 40.0, t0);
        eng.update_drag_position(418.0, 12.0, 0.025, 1920.0, 1080.0, 112.0);
        eng.update_drag_position(436.0, 26.0, 0.025, 1920.0, 1080.0, 112.0);
        eng.end_drag(112.0, None, t0);
        assert_eq!(eng.state, PetMotionState::Falling);
        assert!(eng.vx > 100.0, "horizontal throw momentum should carry forward");
        assert!(eng.vy > 100.0, "upward flick should impart upward arc velocity");

        let mut peak_y = eng.pos_y;
        let mut landed = false;
        for i in 1..120 {
            let mut inp = base_input(t0 + Duration::from_millis(i * 33));
            inp.dt_secs = 0.033;
            eng.step(inp);
            peak_y = peak_y.max(eng.pos_y);
            if eng.state == PetMotionState::Land {
                landed = true;
                break;
            }
        }
        assert!(peak_y > 32.0, "upward toss should rise above release height");
        assert!(landed, "tossed pet should land cleanly on floor");
    }
}
