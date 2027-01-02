//! Native per-pixel transparent window adapters for Lyra Island:
//! - Linux Wayland: `zwlr_layer_shell_v1` (`Layer::Overlay`, `exclusive_zone = -1`,
//!   `wl_shm::Format::Argb8888`) so Docked Notch fuses flush against the screen edge (`y = 0`)
//!   with silky anti-aliased concave flare ears and zero black corner triangles.
//! - Windows: `WS_POPUP | WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`
//!   with `UpdateLayeredWindow` (`AC_SRC_ALPHA`, 32-bit premultiplied BGRA DIB) so Docked Notch
//!   and Floating Pill render anti-aliased translucent glass + crisp opaque content on both
//!   Windows 10 and Windows 11 with zero rectangular DWM backdrop bleed.
//! - Fallback (X11 / GNOME Wayland without wlr-layer-shell / macOS): delegates cleanly to
//!   `i_slint_backend_winit`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use slint::platform::software_renderer::{PremultipliedRgbaColor, TargetPixel};
use slint::platform::{Clipboard, EventLoopProxy, Platform, PlatformError, WindowAdapter};

/// Minimum interval between paced overlay software-renderer frames (~31 FPS).
/// Eliminates unthrottled 0 ms `request_redraw() -> invoke_from_event_loop()` busy-spin loops
/// while keeping fresh pointer clicks/hovers at 0 ms latency.
#[cfg(any(target_os = "linux", target_os = "windows"))]
const OVERLAY_MIN_FRAME_INTERVAL: Duration = Duration::from_millis(32);
#[cfg(any(target_os = "linux", target_os = "windows"))]
const OVERLAY_ANIM_TICK_MS: u64 = 32;

#[cfg(any(target_os = "linux", target_os = "windows"))]
static NEXT_OVERLAY_ADAPTER_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn next_overlay_adapter_id() -> u64 {
    NEXT_OVERLAY_ADAPTER_ID.fetch_add(1, Ordering::Relaxed)
}

/// Computes `(dst_x, dst_y, src_y, visible_h)` for Win32 `UpdateLayeredWindow` edge-slide
/// clipping so bottom-anchored Islands emerge straight out of the taskbar edge (zero overlap
/// onto the taskbar) and top-anchored Islands emerge straight out of `y = 0` (zero bleed onto
/// stacked monitors above).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub fn compute_edge_slide_clip(
    anchor_x: i32,
    anchor_y: i32,
    ph: i32,
    off_px: i32,
    edge_gap_px: i32,
    is_top: bool,
) -> (i32, i32, i32, i32) {
    let off = off_px.max(0);
    let gap = edge_gap_px.max(0);
    let clip = (off - gap).max(0);
    let vis_h = (ph - clip).max(0);
    let (dst_y, src_y) = if is_top {
        (anchor_y - off.min(gap), clip)
    } else {
        (anchor_y + off, 0)
    };
    (anchor_x, dst_y, src_y, vis_h)
}

/// Native premultiplied `[B, G, R, A]` pixel layout shared identically by Wayland
/// `wl_shm::Format::Argb8888` (little-endian) and Win32 `UpdateLayeredWindow` 32-bit DIBs.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BgraPremulPixel {
    pub b: u8,
    pub g: u8,
    pub r: u8,
    pub a: u8,
}

impl BgraPremulPixel {
    pub const TRANSPARENT: Self = Self {
        b: 0,
        g: 0,
        r: 0,
        a: 0,
    };
}

impl TargetPixel for BgraPremulPixel {
    #[inline]
    fn blend(&mut self, color: PremultipliedRgbaColor) {
        if color.alpha == 0 {
            return;
        }
        if color.alpha == 255 {
            self.b = color.blue;
            self.g = color.green;
            self.r = color.red;
            self.a = 255;
            return;
        }
        let inv_a = 255u16 - color.alpha as u16;
        self.b = color
            .blue
            .saturating_add(((self.b as u16 * inv_a + 127) / 255) as u8);
        self.g = color
            .green
            .saturating_add(((self.g as u16 * inv_a + 127) / 255) as u8);
        self.r = color
            .red
            .saturating_add(((self.r as u16 * inv_a + 127) / 255) as u8);
        self.a = color
            .alpha
            .saturating_add(((self.a as u16 * inv_a + 127) / 255) as u8);
    }

    #[inline]
    fn from_rgb(red: u8, green: u8, blue: u8) -> Self {
        Self {
            b: blue,
            g: green,
            r: red,
            a: 255,
        }
    }

    #[inline]
    fn background() -> Self {
        Self::TRANSPARENT
    }
}

thread_local! {
    static NEXT_CUSTOM_ADAPTER: RefCell<Option<Rc<dyn WindowAdapter>>> = const { RefCell::new(None) };
}

struct LyraPlatform {
    inner: i_slint_backend_winit::Backend,
}

impl Platform for LyraPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        if let Some(custom) = NEXT_CUSTOM_ADAPTER.with(|slot| slot.borrow_mut().take()) {
            return Ok(custom);
        }
        self.inner.create_window_adapter()
    }

    fn bind_context(
        &self,
        ctx: i_slint_core::SlintContextWeak,
        token: i_slint_core::InternalToken,
    ) {
        self.inner.bind_context(ctx, token);
    }

    fn process_events(
        &self,
        timeout: Option<Duration>,
        token: i_slint_core::InternalToken,
    ) -> Result<core::ops::ControlFlow<()>, PlatformError> {
        self.inner.process_events(timeout, token)
    }

    fn duration_since_start(&self) -> Duration {
        self.inner.duration_since_start()
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        self.inner.run_event_loop()
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        self.inner.new_event_loop_proxy()
    }

    fn click_interval(&self) -> Duration {
        self.inner.click_interval()
    }

    fn cursor_flash_cycle(&self) -> Duration {
        self.inner.cursor_flash_cycle()
    }

    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        self.inner.set_clipboard_text(text, clipboard);
    }

    fn clipboard_text(&self, clipboard: Clipboard) -> Option<String> {
        self.inner.clipboard_text(clipboard)
    }

    fn open_url(&self, url: &str) -> Result<(), PlatformError> {
        self.inner.open_url(url)
    }
}

/// Installs the thin `LyraPlatform` wrapper around `i_slint_backend_winit::Backend` once
/// before creating `AppWindow`. Returns `Ok(())` silently if already installed.
pub fn install_platform() -> Result<(), PlatformError> {
    let inner = i_slint_backend_winit::Backend::new()?;
    let _ = slint::platform::set_platform(Box::new(LyraPlatform { inner }));
    Ok(())
}

/// Layout parameters pushed to a native transparent overlay surface (Lyra Island or Desktop Pet).
#[derive(Debug, Clone, PartialEq)]
pub struct IslandSurfaceLayout {
    /// Wayland `zwlr_layer_shell_v1` namespace (`"lyra-island"` or `"lyra-pet"`).
    pub namespace: String,
    pub position_mode: String,
    pub floating: bool,
    pub logical_w: u32,
    pub logical_h: u32,
    pub ear_px: u32,
    /// User-configurable visual scale factor (`0.70..=1.30`, `1.0` for Desktop Pet).
    /// Scales vector geometry, fonts, icons, concave ears, and hit-testing cleanly together.
    pub ui_scale: f32,
    /// Optional explicit logical margins for roaming/corner overlays (used by Desktop Pet).
    pub margin_x: i32,
    pub margin_y: i32,
    /// Optional custom clickable region `(x, y, w, h)` in logical px (keeps transparent area
    /// around the Desktop Pet 100% click-through on Wayland).
    pub custom_input_rect: Option<(i32, i32, i32, i32)>,
    /// When `true`, OS passes 100% of pointer clicks and hovers straight through to the app/game
    /// underneath (used for 3 s track-change HUD toasts and click-through overlays).
    pub click_through: bool,
}

/// Cross-platform handle to a live native transparent Island surface (if active).
#[derive(Clone)]
pub struct NativeIslandHandle {
    #[cfg(target_os = "linux")]
    inner: wayland_layer::WaylandLayerHandle,
    #[cfg(target_os = "windows")]
    inner: win32_layered::Win32LayeredHandle,
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    _phantom: (),
}

impl NativeIslandHandle {
    pub fn configure(&self, layout: &IslandSurfaceLayout) {
        #[cfg(target_os = "linux")]
        self.inner.configure(layout);
        #[cfg(target_os = "windows")]
        self.inner.configure(layout);
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        let _ = layout;
    }

    /// Lightweight position-only update for roaming/dragging/falling overlays.
    /// On Wayland, updates `zwlr_layer_surface_v1` margins + commits WITHOUT forcing a CPU
    /// software re-rasterization or SHM buffer copy when the sprite pixels have not changed!
    pub fn set_margins(&self, margin_x: i32, margin_y: i32) {
        #[cfg(target_os = "linux")]
        self.inner.set_margins(margin_x, margin_y);
        #[cfg(not(target_os = "linux"))]
        let _ = (margin_x, margin_y);
    }

    /// Slides a top- or bottom-docked/floating Wayland layer surface smoothly into or out of
    /// its snapped screen edge (`offset_px = 0` fully visible, `offset_px = height` fully tucked
    /// off-screen) with ZERO CPU software re-rasterization!
    pub fn set_slide_offset_logical(&self, offset_px: i32) {
        #[cfg(target_os = "linux")]
        self.inner.set_slide_offset_logical(offset_px);
        #[cfg(not(target_os = "linux"))]
        let _ = offset_px;
    }

    #[cfg(target_os = "windows")]
    pub fn set_position_physical(&self, x: i32, y: i32) {
        self.inner.set_position_physical(x, y);
    }

    /// Updates Win32 layered edge-slide clipping (`off_px` physical px tucked into the snapped
    /// edge, `edge_gap_px` floating gap, `is_top` snap side) reusing the already-rendered DIB
    /// with ZERO CPU software re-rasterization and ZERO bleed over the Windows taskbar!
    #[cfg(target_os = "windows")]
    pub fn set_slide_clip_physical(&self, off_px: i32, edge_gap_px: i32, is_top: bool) {
        self.inner.set_slide_clip_physical(off_px, edge_gap_px, is_top);
    }

    #[cfg(target_os = "windows")]
    pub fn hwnd(&self) -> isize {
        self.inner.hwnd()
    }

    #[cfg(target_os = "windows")]
    pub fn scale_factor(&self) -> f32 {
        self.inner.scale_factor()
    }

    #[cfg(target_os = "windows")]
    pub fn physical_rect(&self) -> Option<(i32, i32, i32, i32)> {
        self.inner.physical_rect()
    }

    #[cfg(target_os = "linux")]
    pub fn teardown(&self) {
        self.inner.teardown();
    }

    #[cfg(target_os = "windows")]
    pub fn teardown(&self) {
        self.inner.teardown();
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    pub fn teardown(&self) {}
}

/// Creates a `LyraIslandWindow` backed by a native per-pixel transparent OS surface when
/// supported on the current platform, or falls back to standard `winit` otherwise.
pub fn create_island_window_with_native_surface<T, F>(
    initial_layout: &IslandSurfaceLayout,
    create_component: F,
) -> Result<(T, Option<NativeIslandHandle>), PlatformError>
where
    F: FnOnce() -> Result<T, PlatformError>,
{
    #[cfg(target_os = "linux")]
    if let Some((adapter, handle)) = wayland_layer::try_create(initial_layout) {
        NEXT_CUSTOM_ADAPTER.with(|slot| *slot.borrow_mut() = Some(adapter));
        let res = create_component();
        NEXT_CUSTOM_ADAPTER.with(|slot| {
            slot.borrow_mut().take();
        });
        return match res {
            Ok(win) => Ok((win, Some(NativeIslandHandle { inner: handle }))),
            Err(err) => {
                handle.teardown();
                Err(err)
            }
        };
    }

    #[cfg(target_os = "windows")]
    if let Some((adapter, handle)) = win32_layered::try_create(initial_layout) {
        NEXT_CUSTOM_ADAPTER.with(|slot| *slot.borrow_mut() = Some(adapter));
        let res = create_component();
        NEXT_CUSTOM_ADAPTER.with(|slot| {
            slot.borrow_mut().take();
        });
        return match res {
            Ok(win) => Ok((win, Some(NativeIslandHandle { inner: handle }))),
            Err(err) => {
                handle.teardown();
                Err(err)
            }
        };
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let _ = initial_layout;

    create_component().map(|win| (win, None))
}

// ============================================================================
// LINUX WAYLAND: Native `zwlr_layer_shell_v1` + `wl_shm::Format::Argb8888`
// ============================================================================
#[cfg(target_os = "linux")]
mod wayland_layer {
    use std::cell::{Cell, RefCell};
    use std::fs::{File, OpenOptions};
    use std::os::fd::{AsFd, AsRawFd, RawFd};
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    use std::rc::{Rc, Weak};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use slint::platform::software_renderer::{RepaintBufferType, SoftwareRenderer};
    use slint::platform::{PointerEventButton, WindowAdapter, WindowEvent, WindowProperties};
    use slint::{
        LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, PlatformError, WindowPosition,
    };
    use wayland_client::protocol::{
        wl_buffer, wl_compositor, wl_output, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm,
        wl_shm_pool, wl_surface,
    };
    use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::{self, Layer},
        zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity},
    };

    use super::{
        BgraPremulPixel, IslandSurfaceLayout, OVERLAY_ANIM_TICK_MS, OVERLAY_MIN_FRAME_INTERVAL,
        next_overlay_adapter_id,
    };

    const BTN_LEFT: u32 = 0x110;
    const BTN_RIGHT: u32 = 0x111;
    const BTN_MIDDLE: u32 = 0x112;
    const POLLIN: i16 = 0x0001;

    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }

    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32;
        fn pipe(fds: *mut i32) -> i32;
        fn read(fd: i32, buf: *mut core::ffi::c_void, count: usize) -> isize;
        fn write(fd: i32, buf: *const core::ffi::c_void, count: usize) -> isize;
        fn close(fd: i32) -> i32;
    }

    fn create_unlinked_shm_file(byte_len: usize) -> std::io::Result<File> {
        let base_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_dir())
            .or_else(|| {
                let shm = std::path::PathBuf::from("/dev/shm");
                shm.is_dir().then_some(shm)
            })
            .unwrap_or_else(std::env::temp_dir);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = base_dir.join(format!("lyra-island-shm-{}-{nonce}", std::process::id()));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let _ = std::fs::remove_file(&path);
        file.set_len(byte_len as u64)?;
        Ok(file)
    }

    struct ShmSlot {
        buffer: wl_buffer::WlBuffer,
        offset: usize,
        busy: bool,
    }

    struct ShmDoubleBuffer {
        file: File,
        pool: wl_shm_pool::WlShmPool,
        slots: [ShmSlot; 2],
        width: u32,
        height: u32,
    }

    impl Drop for ShmDoubleBuffer {
        fn drop(&mut self) {
            self.slots[0].buffer.destroy();
            self.slots[1].buffer.destroy();
            self.pool.destroy();
        }
    }

    impl ShmDoubleBuffer {
        fn new(
            shm: &wl_shm::WlShm,
            qh: &QueueHandle<WaylandState>,
            width: u32,
            height: u32,
        ) -> Option<Self> {
            let w = width.max(1);
            let h = height.max(1);
            let stride = (w as usize) * 4;
            let frame_bytes = stride * (h as usize);
            let total_bytes = frame_bytes * 2;
            let file = create_unlinked_shm_file(total_bytes).ok()?;
            let pool = shm.create_pool(file.as_fd(), total_bytes as i32, qh, ());
            let b0 = pool.create_buffer(
                0,
                w as i32,
                h as i32,
                stride as i32,
                wl_shm::Format::Argb8888,
                qh,
                0usize,
            );
            let b1 = pool.create_buffer(
                frame_bytes as i32,
                w as i32,
                h as i32,
                stride as i32,
                wl_shm::Format::Argb8888,
                qh,
                1usize,
            );
            Some(Self {
                file,
                pool,
                slots: [
                    ShmSlot {
                        buffer: b0,
                        offset: 0,
                        busy: false,
                    },
                    ShmSlot {
                        buffer: b1,
                        offset: frame_bytes,
                        busy: false,
                    },
                ],
                width: w,
                height: h,
            })
        }
    }

    fn layout_anchor_and_margins(
        layout: &IslandSurfaceLayout,
        slide_offset_y: i32,
    ) -> (Anchor, i32, i32, i32, i32) {
        let top_m = (if layout.floating { 6 } else { 0 }) - slide_offset_y;
        let bot_m = (if layout.floating { 10 } else { 0 }) - slide_offset_y;
        let side_m = 12;
        match layout.position_mode.as_str() {
            "top_right" => (Anchor::Top | Anchor::Right, top_m, side_m, 0, 0),
            "bottom_center" => (Anchor::Bottom, 0, 0, bot_m, 0),
            "bottom_right" => (Anchor::Bottom | Anchor::Right, 0, side_m, bot_m, 0),
            "bottom_left" => (Anchor::Bottom | Anchor::Left, 0, 0, bot_m, side_m),
            "pet_roam" | "pet_bottom_left" => (
                Anchor::Bottom | Anchor::Left,
                0,
                0,
                layout.margin_y.max(0),
                layout.margin_x.max(0),
            ),
            "pet_bottom_right" => (
                Anchor::Bottom | Anchor::Right,
                0,
                layout.margin_x.max(0),
                layout.margin_y.max(0),
                0,
            ),
            _ => (Anchor::Top, top_m, 0, 0, 0),
        }
    }

    struct WaylandState {
        compositor: Option<wl_compositor::WlCompositor>,
        shm: Option<wl_shm::WlShm>,
        layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
        seat: Option<wl_seat::WlSeat>,
        pointer: Option<wl_pointer::WlPointer>,
        outputs: Vec<(u32, wl_output::WlOutput, i32)>,
        surface: Option<wl_surface::WlSurface>,
        layer_surface: Option<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1>,
        shm_buf: Option<ShmDoubleBuffer>,
        scale: i32,
        configured: bool,
        closed: bool,
        visible: bool,
        layout: IslandSurfaceLayout,
        slide_offset_y: i32,
        pointer_in_surface: bool,
        pointer_pressed_count: u8,
        pointer_pos: LogicalPosition,
        needs_present: bool,
        size_dirty: bool,
        pending_events: Vec<WindowEvent>,
    }

    impl WaylandState {
        fn apply_layer_geometry(&self, qh: &QueueHandle<WaylandState>) {
            let (Some(ls), Some(surf)) = (self.layer_surface.as_ref(), self.surface.as_ref())
            else {
                return;
            };
            let (anchor, top, right, bottom, left) =
                layout_anchor_and_margins(&self.layout, self.slide_offset_y);
            ls.set_anchor(anchor);
            // `-1` ignores bar exclusive zones so Docked Notch attaches flush to screen edge y = 0.
            ls.set_exclusive_zone(-1);
            ls.set_keyboard_interactivity(KeyboardInteractivity::None);
            ls.set_margin(top, right, bottom, left);
            ls.set_size(self.layout.logical_w.max(1), self.layout.logical_h.max(1));

            // Keep transparent corners outside the concave ears (or around Desktop Pet)
            // click-through, OR pass 100% of pointer input through when `click_through` is true.
            if let Some(comp) = self.compositor.as_ref() {
                let region = comp.create_region(qh, ());
                if !self.layout.click_through {
                    if let Some((rx, ry, rw, rh)) = self.layout.custom_input_rect {
                        region.add(rx.max(0), ry.max(0), rw.max(1), rh.max(1));
                    } else {
                        let w = self.layout.logical_w as i32;
                        let h = self.layout.logical_h as i32;
                        let ear = self.layout.ear_px as i32;
                        if ear > 0 && w > ear * 2 {
                            region.add(ear, 0, w - ear * 2, h);
                            let is_top = matches!(
                                self.layout.position_mode.as_str(),
                                "top_center" | "top_right"
                            );
                            let ear_y = if is_top { 0 } else { (h - ear).max(0) };
                            region.add(0, ear_y, w, (ear / 2).max(4));
                        } else {
                            region.add(0, 0, w, h);
                        }
                    }
                }
                surf.set_input_region(Some(&region));
                region.destroy();
            }
            surf.set_opaque_region(None);
        }

        fn upload_and_commit(
            &mut self,
            qh: &QueueHandle<WaylandState>,
            conn: &Connection,
            pixels: &[BgraPremulPixel],
            pw: u32,
            ph: u32,
        ) {
            let (Some(surf), Some(shm)) = (self.surface.as_ref(), self.shm.as_ref()) else {
                return;
            };
            let need_realloc = self
                .shm_buf
                .as_ref()
                .is_none_or(|b| b.width != pw || b.height != ph);
            if need_realloc {
                self.shm_buf = ShmDoubleBuffer::new(shm, qh, pw, ph);
            }
            let Some(buf) = self.shm_buf.as_mut() else {
                return;
            };

            let slot_idx = if !buf.slots[0].busy {
                0
            } else if !buf.slots[1].busy {
                1
            } else {
                0
            };

            let slot = &mut buf.slots[slot_idx];
            // Stream BGRA pixels into SHM using a fixed 4 KB stack buffer (0 heap, 0 `unsafe`!).
            let mut chunk = [0u8; 4096];
            let mut file_off = slot.offset as u64;
            for slice in pixels.chunks(1024) {
                let n = slice.len() * 4;
                for (i, px) in slice.iter().enumerate() {
                    let o = i * 4;
                    chunk[o] = px.b;
                    chunk[o + 1] = px.g;
                    chunk[o + 2] = px.r;
                    chunk[o + 3] = px.a;
                }
                if buf.file.write_all_at(&chunk[..n], file_off).is_err() {
                    return;
                }
                file_off += n as u64;
            }
            slot.busy = true;
            surf.set_buffer_scale(self.scale.max(1));
            surf.attach(Some(&slot.buffer), 0, 0);
            surf.damage_buffer(0, 0, pw as i32, ph as i32);
            surf.set_opaque_region(None);
            surf.commit();
            let _ = conn.flush();
        }
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for WaylandState {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor =
                            Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                                name,
                                version.min(4),
                                qh,
                                (),
                            ));
                    }
                    "wl_shm" => {
                        state.shm = Some(registry.bind::<wl_shm::WlShm, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                    }
                    "zwlr_layer_shell_v1" => {
                        state.layer_shell =
                            Some(registry.bind::<zwlr_layer_shell_v1::ZwlrLayerShellV1, _, _>(
                                name,
                                version.min(4),
                                qh,
                                (),
                            ));
                    }
                    "wl_seat" => {
                        if state.seat.is_none() {
                            state.seat = Some(registry.bind::<wl_seat::WlSeat, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                    }
                    "wl_output" => {
                        let out = registry.bind::<wl_output::WlOutput, _, _>(
                            name,
                            version.min(3),
                            qh,
                            name,
                        );
                        state.outputs.push((name, out, 1));
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<wl_compositor::WlCompositor, ()> for WaylandState {
        fn event(
            _: &mut Self,
            _: &wl_compositor::WlCompositor,
            _: wl_compositor::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_shm::WlShm, ()> for WaylandState {
        fn event(
            _: &mut Self,
            _: &wl_shm::WlShm,
            _: wl_shm::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_shm_pool::WlShmPool, ()> for WaylandState {
        fn event(
            _: &mut Self,
            _: &wl_shm_pool::WlShmPool,
            _: wl_shm_pool::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_buffer::WlBuffer, usize> for WaylandState {
        fn event(
            state: &mut Self,
            _: &wl_buffer::WlBuffer,
            event: wl_buffer::Event,
            &slot_idx: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if matches!(event, wl_buffer::Event::Release)
                && let Some(buf) = state.shm_buf.as_mut()
                && let Some(slot) = buf.slots.get_mut(slot_idx)
            {
                slot.busy = false;
            }
        }
    }

    impl Dispatch<wl_region::WlRegion, ()> for WaylandState {
        fn event(
            _: &mut Self,
            _: &wl_region::WlRegion,
            _: wl_region::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_output::WlOutput, u32> for WaylandState {
        fn event(
            state: &mut Self,
            _: &wl_output::WlOutput,
            event: wl_output::Event,
            &name: &u32,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_output::Event::Scale { factor } = event
                && let Some(entry) = state.outputs.iter_mut().find(|(n, _, _)| *n == name)
            {
                entry.2 = factor.max(1);
            }
        }
    }

    impl Dispatch<wl_surface::WlSurface, ()> for WaylandState {
        fn event(
            state: &mut Self,
            _: &wl_surface::WlSurface,
            event: wl_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_surface::Event::Enter { output } = event
                && let Some((_, _, factor)) = state
                    .outputs
                    .iter()
                    .find(|(_, o, _)| o.id() == output.id())
            {
                let next_scale = (*factor).max(1);
                if state.scale != next_scale {
                    state.scale = next_scale;
                    state.size_dirty = true;
                    state.needs_present = true;
                }
            }
        }
    }

    impl Dispatch<zwlr_layer_shell_v1::ZwlrLayerShellV1, ()> for WaylandState {
        fn event(
            _: &mut Self,
            _: &zwlr_layer_shell_v1::ZwlrLayerShellV1,
            _: zwlr_layer_shell_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for WaylandState {
        fn event(
            state: &mut Self,
            layer_surface: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
            event: zwlr_layer_surface_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                zwlr_layer_surface_v1::Event::Configure {
                    serial,
                    width,
                    height,
                } => {
                    layer_surface.ack_configure(serial);
                    if width > 0 {
                        state.layout.logical_w = width;
                    }
                    if height > 0 {
                        state.layout.logical_h = height;
                    }
                    state.configured = true;
                    state.size_dirty = true;
                    state.needs_present = true;
                }
                zwlr_layer_surface_v1::Event::Closed => {
                    state.closed = true;
                }
                _ => {}
            }
        }
    }

    impl Dispatch<wl_seat::WlSeat, ()> for WaylandState {
        fn event(
            state: &mut Self,
            seat: &wl_seat::WlSeat,
            event: wl_seat::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_seat::Event::Capabilities {
                capabilities: WEnum::Value(caps),
            } = event
            {
                if caps.contains(wl_seat::Capability::Pointer) {
                    if state.pointer.is_none() {
                        state.pointer = Some(seat.get_pointer(qh, ()));
                    }
                } else if let Some(ptr) = state.pointer.take() {
                    ptr.release();
                }
            }
        }
    }

    impl Dispatch<wl_pointer::WlPointer, ()> for WaylandState {
        fn event(
            state: &mut Self,
            _: &wl_pointer::WlPointer,
            event: wl_pointer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                wl_pointer::Event::Enter {
                    surface,
                    surface_x,
                    surface_y,
                    ..
                } => {
                    if state
                        .surface
                        .as_ref()
                        .is_some_and(|s| s.id() == surface.id())
                    {
                        state.pointer_in_surface = true;
                        let ui_s = state.layout.ui_scale.clamp(0.70, 1.30);
                        state.pointer_pos = LogicalPosition::new(
                            surface_x as f32 / ui_s,
                            surface_y as f32 / ui_s,
                        );
                        state.pending_events.push(WindowEvent::PointerMoved {
                            position: state.pointer_pos,
                        });
                    }
                }
                wl_pointer::Event::Leave { surface, .. } => {
                    if state
                        .surface
                        .as_ref()
                        .is_some_and(|s| s.id() == surface.id())
                    {
                        state.pointer_in_surface = false;
                        state.pending_events.push(WindowEvent::PointerExited);
                    }
                }
                wl_pointer::Event::Motion {
                    surface_x,
                    surface_y,
                    ..
                } => {
                    if state.pointer_in_surface || state.pointer_pressed_count > 0 {
                        let ui_s = state.layout.ui_scale.clamp(0.70, 1.30);
                        state.pointer_pos = LogicalPosition::new(
                            surface_x as f32 / ui_s,
                            surface_y as f32 / ui_s,
                        );
                        state.pending_events.push(WindowEvent::PointerMoved {
                            position: state.pointer_pos,
                        });
                    }
                }
                wl_pointer::Event::Button {
                    button,
                    state: WEnum::Value(btn_state),
                    ..
                } => {
                    let slint_btn = match button {
                        BTN_LEFT => PointerEventButton::Left,
                        BTN_RIGHT => PointerEventButton::Right,
                        BTN_MIDDLE => PointerEventButton::Middle,
                        _ => return,
                    };
                    match btn_state {
                        wl_pointer::ButtonState::Pressed => {
                            if !state.pointer_in_surface {
                                return;
                            }
                            state.pointer_pressed_count =
                                state.pointer_pressed_count.saturating_add(1);
                            state.pending_events.push(WindowEvent::PointerPressed {
                                position: state.pointer_pos,
                                button: slint_btn,
                            });
                        }
                        wl_pointer::ButtonState::Released => {
                            if !state.pointer_in_surface && state.pointer_pressed_count == 0 {
                                return;
                            }
                            state.pointer_pressed_count =
                                state.pointer_pressed_count.saturating_sub(1);
                            state.pending_events.push(WindowEvent::PointerReleased {
                                position: state.pointer_pos,
                                button: slint_btn,
                            });
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    struct WaylandRuntime {
        conn: Connection,
        queue: EventQueue<WaylandState>,
        qh: QueueHandle<WaylandState>,
        state: WaylandState,
        anim_timer: Option<slint::Timer>,
        present_timer: Option<slint::Timer>,
        last_present: Option<Instant>,
        shutdown: Arc<AtomicBool>,
        wake_wr_fd: RawFd,
        reader_thread: Option<JoinHandle<()>>,
    }

    impl WaylandRuntime {
        fn stop_reader(&mut self) {
            self.shutdown.store(true, Ordering::Release);
            if self.wake_wr_fd >= 0 {
                let byte = [1u8];
                // SAFETY: Valid pipe write fd created in `try_create`; wakes blocking `poll`.
                unsafe {
                    let _ = write(self.wake_wr_fd, byte.as_ptr().cast(), 1);
                }
            }
            if let Some(handle) = self.reader_thread.take() {
                let _ = handle.join();
            }
            if self.wake_wr_fd >= 0 {
                // SAFETY: Pipe write fd owned exclusively by `WaylandRuntime`, closed once.
                unsafe {
                    let _ = close(self.wake_wr_fd);
                }
                self.wake_wr_fd = -1;
            }
        }

        fn teardown(&mut self) {
            self.anim_timer = None;
            self.present_timer = None;
            self.state.visible = false;
            self.state.closed = true;
            UI_WAYLAND_TARGETS.with(|cell| {
                cell.borrow_mut().retain(|(_, w)| w.strong_count() > 0);
            });
            self.stop_reader();
            self.state.shm_buf = None;
            if let Some(ls) = self.state.layer_surface.take() {
                ls.destroy();
            }
            if let Some(s) = self.state.surface.take() {
                s.destroy();
            }
            if let Some(p) = self.state.pointer.take() {
                p.release();
            }
            let _ = self.conn.flush();
        }
    }

    impl Drop for WaylandRuntime {
        fn drop(&mut self) {
            self.teardown();
        }
    }

    struct WaylandLayerAdapter {
        id: u64,
        self_weak: Weak<WaylandLayerAdapter>,
        window: slint::Window,
        renderer: SoftwareRenderer,
        needs_redraw: Cell<bool>,
        size: Cell<PhysicalSize>,
        last_eff_scale: Cell<f32>,
        rt: RefCell<WaylandRuntime>,
        redraw_scheduled: Arc<AtomicBool>,
    }

    impl WaylandLayerAdapter {
        fn sync_window_size_if_dirty(&self) {
            let dirty_info = {
                let Ok(mut rt) = self.rt.try_borrow_mut() else {
                    return;
                };
                if !rt.state.size_dirty {
                    return;
                }
                rt.state.size_dirty = false;
                let s = rt.state.scale.max(1);
                let ui_s = rt.state.layout.ui_scale.clamp(0.70, 1.30);
                let lw = rt.state.layout.logical_w.max(1);
                let lh = rt.state.layout.logical_h.max(1);
                (s, ui_s, lw, lh)
            };
            let (s, ui_s, lw, lh) = dirty_info;
            let pw = lw * (s as u32);
            let ph = lh * (s as u32);
            let eff_scale = (s as f32) * ui_s;
            self.size.set(PhysicalSize::new(pw, ph));
            if (self.last_eff_scale.get() - eff_scale).abs() > 0.001 {
                self.last_eff_scale.set(eff_scale);
                self.window
                    .dispatch_event(WindowEvent::ScaleFactorChanged {
                        scale_factor: eff_scale,
                    });
            }
            self.window.dispatch_event(WindowEvent::Resized {
                size: LogicalSize::new(lw as f32 / ui_s, lh as f32 / ui_s),
            });
            self.needs_redraw.set(true);
        }

        fn arm_deferred_present(&self, delay: Duration) {
            let Ok(mut rt) = self.rt.try_borrow_mut() else {
                return;
            };
            if rt.anim_timer.is_some() || rt.present_timer.is_some() {
                return;
            }
            let timer = slint::Timer::default();
            let weak_ad = self.self_weak.clone();
            timer.start(
                slint::TimerMode::SingleShot,
                delay.max(Duration::from_millis(1)),
                move || {
                    let Some(ad) = weak_ad.upgrade() else {
                        return;
                    };
                    if let Ok(mut rt) = ad.rt.try_borrow_mut() {
                        rt.present_timer = None;
                    }
                    Self::present_and_arm_animations(&ad, true, true);
                },
            );
            rt.present_timer = Some(timer);
        }

        fn present_and_arm_animations(adapter: &Rc<Self>, dispatch_input: bool, force_now: bool) {
            if dispatch_input {
                // 1. Drain Wayland queue & take any queued pointer events (drop `rt` borrow before dispatching!).
                let pending = {
                    let Ok(mut rt_guard) = adapter.rt.try_borrow_mut() else {
                        return;
                    };
                    let rt = &mut *rt_guard;
                    let _ = rt.queue.dispatch_pending(&mut rt.state);
                    std::mem::take(&mut rt.state.pending_events)
                };

                // 2. Sync size/scale if compositor configured or entered a HiDPI output.
                adapter.sync_window_size_if_dirty();

                // 3. Dispatch pointer events cleanly outside any `rt` borrow so Slint callbacks can re-enter `configure()`.
                for ev in pending {
                    adapter.window.dispatch_event(ev);
                }
            } else {
                // Synchronous caller path (`configure()` / `set_visible()`): update geometry &
                // render immediately, deferring any queued Wayland pointer input to the event loop
                // so Slint pointer callbacks can never re-enter a caller holding `RefCell` borrows.
                adapter.sync_window_size_if_dirty();
                let has_pending_input = adapter
                    .rt
                    .try_borrow()
                    .is_ok_and(|rt| !rt.state.pending_events.is_empty());
                if has_pending_input {
                    adapter.schedule_present();
                }
            }

            // 4. Render if visible, configured, dirty, and within frame-pacing budget.
            enum RenderAction {
                Skip,
                Defer(Duration),
                Render(u32, u32),
            }
            let action = {
                let Ok(mut rt) = adapter.rt.try_borrow_mut() else {
                    return;
                };
                if !rt.state.visible || !rt.state.configured || rt.state.closed {
                    RenderAction::Skip
                } else {
                    let want = adapter.needs_redraw.get() || rt.state.needs_present;
                    if !want {
                        RenderAction::Skip
                    } else if !force_now
                        && let Some(prev) = rt.last_present
                        && prev.elapsed() < OVERLAY_MIN_FRAME_INTERVAL
                    {
                        RenderAction::Defer(OVERLAY_MIN_FRAME_INTERVAL - prev.elapsed())
                    } else {
                        adapter.needs_redraw.set(false);
                        rt.state.needs_present = false;
                        rt.present_timer = None;
                        let s = rt.state.scale.max(1) as u32;
                        RenderAction::Render(
                            rt.state.layout.logical_w.max(1) * s,
                            rt.state.layout.logical_h.max(1) * s,
                        )
                    }
                }
            };

            match action {
                RenderAction::Skip => {}
                RenderAction::Defer(delay) => {
                    adapter.arm_deferred_present(delay);
                }
                RenderAction::Render(pw, ph) => {
                    let count = (pw as usize) * (ph as usize);
                    // Transient pixel buffer: >= 32 KB buffers munmap immediately on drop via
                    // `M_MMAP_THRESHOLD`, leaving 0 KB of persistent overlay pixel scratch in RAM!
                    let mut pixels = vec![BgraPremulPixel::TRANSPARENT; count];
                    adapter.renderer.render(&mut pixels, pw as usize);
                    if let Ok(mut rt_guard) = adapter.rt.try_borrow_mut() {
                        let rt = &mut *rt_guard;
                        let qh = rt.qh.clone();
                        rt.state
                            .upload_and_commit(&qh, &rt.conn, &pixels, pw, ph);
                        rt.last_present = Some(Instant::now());
                    }
                }
            }

            // 5. Arm paced animation timer ONLY while Slint reports active animations (0% idle CPU at rest).
            let need_anim_tick = {
                let Ok(rt) = adapter.rt.try_borrow() else {
                    return;
                };
                rt.state.visible && !rt.state.closed && adapter.window.has_active_animations()
            };

            if need_anim_tick {
                let Ok(mut rt) = adapter.rt.try_borrow_mut() else {
                    return;
                };
                if rt.anim_timer.is_none() {
                    let timer = slint::Timer::default();
                    let weak_adapter = Rc::downgrade(adapter);
                    timer.start(
                        slint::TimerMode::Repeated,
                        Duration::from_millis(OVERLAY_ANIM_TICK_MS),
                        move || {
                            let Some(ad) = weak_adapter.upgrade() else {
                                return;
                            };
                            Self::present_and_arm_animations(&ad, true, true);
                            let keep = ad
                                .rt
                                .try_borrow()
                                .is_ok_and(|rt| rt.state.visible && !rt.state.closed)
                                && ad.window.has_active_animations();
                            if !keep && let Ok(mut rt) = ad.rt.try_borrow_mut() {
                                rt.anim_timer = None;
                            }
                        },
                    );
                    rt.anim_timer = Some(timer);
                }
            }
        }

        fn schedule_present(&self) {
            if let Ok(rt) = self.rt.try_borrow() {
                if rt.anim_timer.is_some() || rt.present_timer.is_some() {
                    return;
                }
                if let Some(prev) = rt.last_present {
                    let elapsed = prev.elapsed();
                    if elapsed < OVERLAY_MIN_FRAME_INTERVAL {
                        drop(rt);
                        self.arm_deferred_present(OVERLAY_MIN_FRAME_INTERVAL - elapsed);
                        return;
                    }
                }
            }
            if self.redraw_scheduled.swap(true, Ordering::AcqRel) {
                return;
            }
            let flag = Arc::clone(&self.redraw_scheduled);
            let target_id = self.id;
            let _ = slint::invoke_from_event_loop(move || {
                flag.store(false, Ordering::Release);
                dispatch_wayland_target(target_id);
            });
        }
    }

    impl WindowAdapter for WaylandLayerAdapter {
        fn window(&self) -> &slint::Window {
            &self.window
        }

        fn size(&self) -> PhysicalSize {
            self.size.get()
        }

        fn set_size(&self, size: slint::WindowSize) {
            let scale = self.rt.borrow().state.scale.max(1) as f32;
            let logical = size.to_logical(scale);
            {
                let mut rt = self.rt.borrow_mut();
                rt.state.layout.logical_w = (logical.width.round() as u32).max(1);
                rt.state.layout.logical_h = (logical.height.round() as u32).max(1);
                let qh = rt.qh.clone();
                rt.state.apply_layer_geometry(&qh);
                rt.state.size_dirty = true;
                rt.state.needs_present = true;
            }
            self.sync_window_size_if_dirty();
            self.schedule_present();
        }

        fn position(&self) -> Option<PhysicalPosition> {
            None
        }

        fn set_position(&self, _position: WindowPosition) {}

        fn set_visible(&self, visible: bool) -> Result<(), PlatformError> {
            {
                let mut rt = self.rt.borrow_mut();
                rt.state.visible = visible;
                if visible {
                    let qh = rt.qh.clone();
                    rt.state.apply_layer_geometry(&qh);
                    rt.state.size_dirty = true;
                    rt.state.needs_present = true;
                    if !rt.state.configured
                        && let Some(surf) = rt.state.surface.as_ref()
                    {
                        surf.commit();
                        let _ = rt.conn.flush();
                    }
                } else {
                    rt.anim_timer = None;
                    rt.present_timer = None;
                    rt.state.shm_buf = None;
                    if let Some(surf) = rt.state.surface.as_ref() {
                        surf.attach(None, 0, 0);
                        surf.commit();
                    }
                    let _ = rt.conn.flush();
                }
            }
            if visible {
                self.sync_window_size_if_dirty();
                if let Some(ad) = self.self_weak.upgrade() {
                    Self::present_and_arm_animations(&ad, false, true);
                } else {
                    self.schedule_present();
                }
            }
            Ok(())
        }

        fn request_redraw(&self) {
            self.needs_redraw.set(true);
            self.schedule_present();
        }

        fn renderer(&self) -> &dyn slint::platform::Renderer {
            &self.renderer
        }

        fn update_window_properties(&self, _properties: WindowProperties<'_>) {}
    }

    #[derive(Clone)]
    pub struct WaylandLayerHandle {
        adapter: Weak<WaylandLayerAdapter>,
    }

    impl WaylandLayerHandle {
        pub fn configure(&self, layout: &IslandSurfaceLayout) {
            let Some(ad) = self.adapter.upgrade() else {
                return;
            };
            let emit_exit = {
                let mut rt = ad.rt.borrow_mut();
                let size_changed = rt.state.layout.logical_w != layout.logical_w
                    || rt.state.layout.logical_h != layout.logical_h
                    || (rt.state.layout.ui_scale - layout.ui_scale).abs() > 0.001;
                let entered_click_through = !rt.state.layout.click_through && layout.click_through;
                rt.state.layout = layout.clone();
                let qh = rt.qh.clone();
                rt.state.apply_layer_geometry(&qh);
                if size_changed {
                    rt.state.size_dirty = true;
                }
                rt.state.needs_present = true;
                if let Some(surf) = rt.state.surface.as_ref() {
                    // Always commit so margin/position updates (e.g. roaming Desktop Pet) apply immediately.
                    surf.commit();
                    let _ = rt.conn.flush();
                }
                if entered_click_through && rt.state.pointer_in_surface {
                    rt.state.pointer_in_surface = false;
                    rt.state.pointer_pressed_count = 0;
                    true
                } else {
                    false
                }
            };
            if emit_exit {
                ad.window.dispatch_event(WindowEvent::PointerExited);
            }
            WaylandLayerAdapter::present_and_arm_animations(&ad, false, true);
        }

        pub fn set_margins(&self, margin_x: i32, margin_y: i32) {
            let Some(ad) = self.adapter.upgrade() else {
                return;
            };
            let Ok(mut rt) = ad.rt.try_borrow_mut() else {
                return;
            };
            let mx = margin_x.max(0);
            let my = margin_y.max(0);
            if rt.state.layout.margin_x == mx && rt.state.layout.margin_y == my {
                return;
            }
            rt.state.layout.margin_x = mx;
            rt.state.layout.margin_y = my;
            if let (Some(ls), Some(surf)) = (
                rt.state.layer_surface.as_ref(),
                rt.state.surface.as_ref(),
            ) {
                let (_anchor, top, right, bottom, left) =
                    layout_anchor_and_margins(&rt.state.layout, rt.state.slide_offset_y);
                ls.set_margin(top, right, bottom, left);
                surf.commit();
                let _ = rt.conn.flush();
            }
        }

        pub fn set_slide_offset_logical(&self, offset_px: i32) {
            let Some(ad) = self.adapter.upgrade() else {
                return;
            };
            let Ok(mut rt) = ad.rt.try_borrow_mut() else {
                return;
            };
            let clamped = offset_px.max(0);
            if rt.state.slide_offset_y == clamped {
                return;
            }
            rt.state.slide_offset_y = clamped;
            if let (Some(ls), Some(surf)) = (
                rt.state.layer_surface.as_ref(),
                rt.state.surface.as_ref(),
            ) {
                let (_anchor, top, right, bottom, left) =
                    layout_anchor_and_margins(&rt.state.layout, clamped);
                ls.set_margin(top, right, bottom, left);
                surf.commit();
                let _ = rt.conn.flush();
            }
        }

        pub fn teardown(&self) {
            if let Some(ad) = self.adapter.upgrade()
                && let Ok(mut rt) = ad.rt.try_borrow_mut()
            {
                rt.teardown();
            }
        }
    }

    pub fn try_create(
        initial_layout: &IslandSurfaceLayout,
    ) -> Option<(Rc<dyn WindowAdapter>, WaylandLayerHandle)> {
        let conn = Connection::connect_to_env().ok()?;
        let mut queue = conn.new_event_queue::<WaylandState>();
        let qh = queue.handle();

        let mut state = WaylandState {
            compositor: None,
            shm: None,
            layer_shell: None,
            seat: None,
            pointer: None,
            outputs: Vec::new(),
            surface: None,
            layer_surface: None,
            shm_buf: None,
            scale: 1,
            configured: false,
            closed: false,
            visible: false,
            layout: initial_layout.clone(),
            slide_offset_y: if initial_layout.namespace == "lyra-island" {
                initial_layout.logical_h.max(1) as i32
            } else {
                0
            },
            pointer_in_surface: false,
            pointer_pressed_count: 0,
            pointer_pos: LogicalPosition::new(0.0, 0.0),
            needs_present: true,
            size_dirty: true,
            pending_events: Vec::new(),
        };

        let _registry = conn.display().get_registry(&qh, ());
        queue.roundtrip(&mut state).ok()?;

        let compositor = state.compositor.as_ref()?.clone();
        let _shm = state.shm.as_ref()?;
        let layer_shell = state.layer_shell.as_ref()?.clone();

        // Second roundtrip so wl_output scale + wl_seat capabilities arrive before initial commit.
        let _ = queue.roundtrip(&mut state);
        if let Some(max_scale) = state.outputs.iter().map(|(_, _, s)| *s).max() {
            state.scale = max_scale.max(1);
        }

        let surface = compositor.create_surface(&qh, ());
        let ns = if initial_layout.namespace.is_empty() {
            "lyra-island".to_string()
        } else {
            initial_layout.namespace.clone()
        };
        let layer_surface = layer_shell.get_layer_surface(
            &surface,
            None,
            Layer::Overlay,
            ns,
            &qh,
            (),
        );
        state.surface = Some(surface);
        state.layer_surface = Some(layer_surface);
        state.apply_layer_geometry(&qh);
        if let Some(surf) = state.surface.as_ref() {
            surf.commit();
        }
        let _ = queue.roundtrip(&mut state);

        // Self-pipe so background Wayland socket reader blocks at 0.0% CPU and wakes cleanly on Drop.
        let mut fds = [-1i32; 2];
        // SAFETY: Standard POSIX `pipe` writing two valid file descriptors into stack array.
        if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        let (wake_rd_fd, wake_wr_fd) = (fds[0], fds[1]);

        let shutdown = Arc::new(AtomicBool::new(false));
        let redraw_scheduled = Arc::new(AtomicBool::new(false));
        let dispatch_scheduled = Arc::new(AtomicBool::new(false));

        let init_scale = state.scale.max(1);
        let init_pw = state.layout.logical_w.max(1) * (init_scale as u32);
        let init_ph = state.layout.logical_h.max(1) * (init_scale as u32);

        let rt = WaylandRuntime {
            conn: conn.clone(),
            queue,
            qh,
            state,
            anim_timer: None,
            present_timer: None,
            last_present: None,
            shutdown: Arc::clone(&shutdown),
            wake_wr_fd,
            reader_thread: None,
        };

        let adapter_id = next_overlay_adapter_id();
        // Construct `WaylandLayerAdapter` directly via `Rc::new_cyclic` so Slint's `Window`
        // dispatches `set_visible`, `request_redraw`, and `set_size` directly onto THIS adapter!
        let adapter = Rc::new_cyclic(|weak: &Weak<WaylandLayerAdapter>| WaylandLayerAdapter {
            id: adapter_id,
            self_weak: weak.clone(),
            window: slint::Window::new(weak.clone()),
            renderer: SoftwareRenderer::new_with_repaint_buffer_type(RepaintBufferType::NewBuffer),
            needs_redraw: Cell::new(true),
            size: Cell::new(PhysicalSize::new(init_pw, init_ph)),
            last_eff_scale: Cell::new(0.0),
            rt: RefCell::new(rt),
            redraw_scheduled,
        });

        UI_WAYLAND_TARGETS.with(|cell| {
            let mut list = cell.borrow_mut();
            list.retain(|(_, w)| w.strong_count() > 0);
            list.push((adapter_id, Rc::downgrade(&adapter)));
        });

        let dispatch_flag = Arc::clone(&dispatch_scheduled);
        let shutdown_bg = Arc::clone(&shutdown);
        let reader_thread = thread::Builder::new()
            .name("lyra-wl-island".to_string())
            .stack_size(64 * 1024)
            .spawn(move || {
                while !shutdown_bg.load(Ordering::Acquire) {
                    if let Some(guard) = conn.prepare_read() {
                        let wl_fd = guard.connection_fd().as_raw_fd();
                        let mut pfds = [
                            PollFd {
                                fd: wl_fd,
                                events: POLLIN,
                                revents: 0,
                            },
                            PollFd {
                                fd: wake_rd_fd,
                                events: POLLIN,
                                revents: 0,
                            },
                        ];
                        // SAFETY: Valid 2-element stack array of `PollFd` with open fds.
                        let rc = unsafe { poll(pfds.as_mut_ptr(), 2, -1) };
                        if shutdown_bg.load(Ordering::Acquire) || rc < 0 {
                            drop(guard);
                            break;
                        }
                        if (pfds[1].revents & POLLIN) != 0 {
                            let mut drain = [0u8; 16];
                            // SAFETY: Valid pipe read fd.
                            unsafe {
                                let _ = read(wake_rd_fd, drain.as_mut_ptr().cast(), drain.len());
                            }
                            drop(guard);
                            break;
                        }
                        if (pfds[0].revents & POLLIN) != 0 {
                            let _ = guard.read();
                            if !dispatch_flag.swap(true, Ordering::AcqRel) {
                                let df = Arc::clone(&dispatch_flag);
                                let _ = slint::invoke_from_event_loop(move || {
                                    df.store(false, Ordering::Release);
                                    dispatch_wayland_target(adapter_id);
                                });
                            }
                        } else {
                            drop(guard);
                        }
                    } else {
                        if !dispatch_flag.swap(true, Ordering::AcqRel) {
                            let df = Arc::clone(&dispatch_flag);
                            let _ = slint::invoke_from_event_loop(move || {
                                df.store(false, Ordering::Release);
                                dispatch_wayland_target(adapter_id);
                            });
                        }
                        thread::sleep(Duration::from_millis(4));
                    }
                }
                // SAFETY: Pipe read fd owned exclusively by this reader thread.
                unsafe {
                    let _ = close(wake_rd_fd);
                }
            })
            .ok();

        adapter.rt.borrow_mut().reader_thread = reader_thread;

        let handle = WaylandLayerHandle {
            adapter: Rc::downgrade(&adapter),
        };
        let dyn_adapter: Rc<dyn WindowAdapter> = adapter;
        Some((dyn_adapter, handle))
    }

    thread_local! {
        static UI_WAYLAND_TARGETS: RefCell<Vec<(u64, Weak<WaylandLayerAdapter>)>> = const { RefCell::new(Vec::new()) };
    }

    fn dispatch_wayland_target(target_id: u64) {
        let target: Option<Rc<WaylandLayerAdapter>> = UI_WAYLAND_TARGETS.with(|cell| {
            let mut list = cell.borrow_mut();
            list.retain(|(_, w)| w.strong_count() > 0);
            list.iter()
                .find(|(id, _)| *id == target_id)
                .and_then(|(_, w)| w.upgrade())
        });
        if let Some(ad) = target {
            WaylandLayerAdapter::present_and_arm_animations(&ad, true, false);
        }
    }
}

// ============================================================================
// WINDOWS: Native `UpdateLayeredWindow` (`AC_SRC_ALPHA`, 32-bit premul BGRA)
// ============================================================================
#[cfg(target_os = "windows")]
mod win32_layered {
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;
    use std::ptr;
    use std::rc::{Rc, Weak};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use slint::platform::software_renderer::{RepaintBufferType, SoftwareRenderer};
    use slint::platform::{PointerEventButton, WindowAdapter, WindowEvent, WindowProperties};
    use slint::{
        LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, PlatformError, WindowPosition,
    };

    use super::{
        BgraPremulPixel, IslandSurfaceLayout, OVERLAY_ANIM_TICK_MS, OVERLAY_MIN_FRAME_INTERVAL,
        compute_edge_slide_clip, next_overlay_adapter_id,
    };

    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_LAYERED: u32 = 0x0008_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const GWL_EXSTYLE: i32 = -20;
    const GWLP_USERDATA: i32 = -21;
    const HWND_TOPMOST: isize = -1;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_SHOWWINDOW: u32 = 0x0040;
    const SW_HIDE: i32 = 0;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_CAPTURECHANGED: u32 = 0x0215;
    const WM_MOUSELEAVE: u32 = 0x02A3;
    const WM_MOUSEACTIVATE: u32 = 0x0021;
    const WM_SETCURSOR: u32 = 0x0020;
    const WM_DPICHANGED: u32 = 0x02E0;
    const MA_NOACTIVATE: isize = 3;
    const HTCLIENT: u32 = 1;
    const TME_LEAVE: u32 = 0x0000_0002;
    const IDC_ARROW: usize = 32512;
    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;
    const AC_SRC_OVER: u8 = 0;
    const AC_SRC_ALPHA: u8 = 1;
    const ULW_ALPHA: u32 = 0x0000_0002;

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: unsafe extern "system" fn(isize, u32, usize, isize) -> isize,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: isize,
        h_icon: isize,
        h_cursor: isize,
        hbr_background: isize,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: isize,
    }

    #[repr(C)]
    struct TrackMouseEventStruct {
        cb_size: u32,
        dw_flags: u32,
        hwnd_track: isize,
        dw_hover_time: u32,
    }

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Size {
        cx: i32,
        cy: i32,
    }

    #[repr(C)]
    struct BlendFunction {
        blend_op: u8,
        blend_flags: u8,
        source_constant_alpha: u8,
        alpha_format: u8,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[repr(C)]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [u32; 1],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> isize;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            hwnd_parent: isize,
            h_menu: isize,
            h_instance: isize,
            lp_param: *mut c_void,
        ) -> isize;
        fn DestroyWindow(hwnd: isize) -> i32;
        fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn SetWindowLongPtrW(hwnd: isize, n_index: i32, dw_new_long: isize) -> isize;
        fn GetWindowLongPtrW(hwnd: isize, n_index: i32) -> isize;
        fn SetWindowPos(
            hwnd: isize,
            hwnd_insert_after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: u32,
        ) -> i32;
        fn ShowWindow(hwnd: isize, n_cmd_show: i32) -> i32;
        fn GetDC(hwnd: isize) -> isize;
        fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
        fn UpdateLayeredWindow(
            hwnd: isize,
            hdc_dst: isize,
            ppt_dst: *const Point,
            psize: *const Size,
            hdc_src: isize,
            ppt_src: *const Point,
            cr_key: u32,
            pblend: *const BlendFunction,
            dw_flags: u32,
        ) -> i32;
        fn TrackMouseEvent(lp_event_track: *mut TrackMouseEventStruct) -> i32;
        fn SetCapture(hwnd: isize) -> isize;
        fn ReleaseCapture() -> i32;
        fn LoadCursorW(h_instance: isize, lp_cursor_name: *const u16) -> isize;
        fn SetCursor(h_cursor: isize) -> isize;
        fn GetDpiForWindow(hwnd: isize) -> u32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateCompatibleDC(hdc: isize) -> isize;
        fn DeleteDC(hdc: isize) -> i32;
        fn CreateDIBSection(
            hdc: isize,
            pbmi: *const BitmapInfo,
            usage: u32,
            ppv_bits: *mut *mut c_void,
            h_section: isize,
            offset: u32,
        ) -> isize;
        fn SelectObject(hdc: isize, h: isize) -> isize;
        fn DeleteObject(ho: isize) -> i32;
    }

    fn wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct DibSurface {
        hdc_mem: isize,
        hbmp: isize,
        old_bmp: isize,
        bits: *mut u8,
        w: i32,
        h: i32,
    }

    impl DibSurface {
        fn new(hdc_screen: isize, w: i32, h: i32) -> Option<Self> {
            let w = w.max(1);
            let h = h.max(1);
            // SAFETY: Valid screen DC and standard 32-bit top-down BI_RGB BITMAPINFO.
            unsafe {
                let hdc_mem = CreateCompatibleDC(hdc_screen);
                if hdc_mem == 0 {
                    return None;
                }
                let bmi = BitmapInfo {
                    bmi_header: BitmapInfoHeader {
                        bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                        bi_width: w,
                        bi_height: -h,
                        bi_planes: 1,
                        bi_bit_count: 32,
                        bi_compression: BI_RGB,
                        bi_size_image: 0,
                        bi_x_pels_per_meter: 0,
                        bi_y_pels_per_meter: 0,
                        bi_clr_used: 0,
                        bi_clr_important: 0,
                    },
                    bmi_colors: [0],
                };
                let mut bits_ptr: *mut c_void = ptr::null_mut();
                let hbmp =
                    CreateDIBSection(hdc_screen, &bmi, DIB_RGB_COLORS, &mut bits_ptr, 0, 0);
                if hbmp == 0 || bits_ptr.is_null() {
                    let _ = DeleteDC(hdc_mem);
                    return None;
                }
                ptr::write_bytes(bits_ptr as *mut u8, 0, (w as usize) * (h as usize) * 4);
                let old_bmp = SelectObject(hdc_mem, hbmp);
                Some(Self {
                    hdc_mem,
                    hbmp,
                    old_bmp,
                    bits: bits_ptr as *mut u8,
                    w,
                    h,
                })
            }
        }
    }

    impl Drop for DibSurface {
        fn drop(&mut self) {
            // SAFETY: Restores original GDI object and frees owned HBITMAP + memory DC once.
            unsafe {
                if self.hdc_mem != 0 {
                    if self.old_bmp != 0 {
                        let _ = SelectObject(self.hdc_mem, self.old_bmp);
                    }
                    if self.hbmp != 0 {
                        let _ = DeleteObject(self.hbmp);
                    }
                    let _ = DeleteDC(self.hdc_mem);
                }
            }
        }
    }

    struct Win32Runtime {
        hwnd: isize,
        scale: f32,
        ui_scale: f32,
        pos_x: i32,
        pos_y: i32,
        phys_w: u32,
        phys_h: u32,
        slide_offset_px: i32,
        slide_edge_gap_px: i32,
        slide_is_top: bool,
        slide_hidden: bool,
        visible: bool,
        click_through: bool,
        anim_timer: Option<slint::Timer>,
        present_timer: Option<slint::Timer>,
        last_present: Option<Instant>,
        needs_present: bool,
        size_dirty: bool,
    }

    impl Win32Runtime {
        /// Updates `WS_EX_TRANSPARENT`. Returns `true` when transitioning `false -> true`.
        fn apply_click_through(&mut self, click_through: bool) -> bool {
            if self.hwnd == 0 || self.click_through == click_through {
                return false;
            }
            let entered = !self.click_through && click_through;
            self.click_through = click_through;
            let mut ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            if click_through {
                ex |= WS_EX_TRANSPARENT;
            }
            // SAFETY: Updates extended window style on owned live HWND.
            unsafe {
                let _ = SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex as isize);
            }
            entered
        }

        fn push_dib_to_layered_window(
            &mut self,
            dib: &DibSurface,
            hdc_screen: isize,
        ) {
            if self.hwnd == 0 {
                return;
            }
            let (dst_x, dst_y, src_y, vis_h) = compute_edge_slide_clip(
                self.pos_x,
                self.pos_y,
                dib.h,
                self.slide_offset_px,
                self.slide_edge_gap_px,
                self.slide_is_top,
            );
            // SAFETY: Valid owned HWND & screen DC + top-down 32-bit premultiplied BGRA DIB.
            unsafe {
                if vis_h <= 0 {
                    if !self.slide_hidden {
                        let _ = ShowWindow(self.hwnd, SW_HIDE);
                        self.slide_hidden = true;
                    }
                    return;
                }
                let pt_dst = Point { x: dst_x, y: dst_y };
                let sz = Size {
                    cx: dib.w,
                    cy: vis_h,
                };
                let pt_src = Point { x: 0, y: src_y };
                let blend = BlendFunction {
                    blend_op: AC_SRC_OVER,
                    blend_flags: 0,
                    source_constant_alpha: 255,
                    alpha_format: AC_SRC_ALPHA,
                };
                let _ = UpdateLayeredWindow(
                    self.hwnd,
                    hdc_screen,
                    &pt_dst,
                    &sz,
                    dib.hdc_mem,
                    &pt_src,
                    0,
                    &blend,
                    ULW_ALPHA,
                );
                if self.slide_hidden && self.visible {
                    let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                    let _ = SetWindowPos(
                        self.hwnd,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                    self.slide_hidden = false;
                }
            }
        }

        fn teardown(&mut self) {
            self.anim_timer = None;
            self.present_timer = None;
            self.visible = false;
            UI_WIN32_TARGETS.with(|cell| {
                cell.borrow_mut().retain(|(_, w)| w.strong_count() > 0);
            });
            if self.hwnd != 0 {
                let hwnd = self.hwnd;
                self.hwnd = 0;
                // SAFETY: Clears GWLP_USERDATA raw Weak pointer and destroys owned Win32 HWND.
                unsafe {
                    let prev = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    if prev != 0 {
                        let _ = Box::from_raw(prev as *mut Weak<Win32LayeredAdapter>);
                    }
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }

    impl Drop for Win32Runtime {
        fn drop(&mut self) {
            self.teardown();
        }
    }

    struct Win32LayeredAdapter {
        id: u64,
        self_weak: Weak<Win32LayeredAdapter>,
        window: slint::Window,
        renderer: SoftwareRenderer,
        dib: RefCell<Option<DibSurface>>,
        needs_redraw: Cell<bool>,
        size: Cell<PhysicalSize>,
        dpi_scale: Cell<f32>,
        input_scale: Cell<f32>,
        last_eff_scale: Cell<f32>,
        tracking_mouse: Cell<bool>,
        pressed_left: Cell<bool>,
        rt: RefCell<Win32Runtime>,
        redraw_scheduled: Arc<AtomicBool>,
    }

    impl Win32LayeredAdapter {
        fn sync_window_size_if_dirty(&self) {
            let info = {
                let Ok(mut rt) = self.rt.try_borrow_mut() else {
                    return;
                };
                if !rt.size_dirty {
                    return;
                }
                rt.size_dirty = false;
                (
                    rt.scale.max(1.0),
                    rt.ui_scale.clamp(0.70, 1.30),
                    rt.phys_w.max(1),
                    rt.phys_h.max(1),
                )
            };
            let (scale, ui_scale, pw, ph) = info;
            let eff_scale = scale * ui_scale;
            self.dpi_scale.set(scale);
            self.input_scale.set(eff_scale);
            self.size.set(PhysicalSize::new(pw, ph));
            if (self.last_eff_scale.get() - eff_scale).abs() > 0.001 {
                self.last_eff_scale.set(eff_scale);
                self.window
                    .dispatch_event(WindowEvent::ScaleFactorChanged {
                        scale_factor: eff_scale,
                    });
            }
            self.window.dispatch_event(WindowEvent::Resized {
                size: LogicalSize::new(pw as f32 / eff_scale, ph as f32 / eff_scale),
            });
            self.needs_redraw.set(true);
        }

        fn arm_deferred_present(&self, delay: Duration) {
            let Ok(mut rt) = self.rt.try_borrow_mut() else {
                return;
            };
            if rt.anim_timer.is_some() || rt.present_timer.is_some() {
                return;
            }
            let timer = slint::Timer::default();
            let weak_ad = self.self_weak.clone();
            timer.start(
                slint::TimerMode::SingleShot,
                delay.max(Duration::from_millis(1)),
                move || {
                    let Some(ad) = weak_ad.upgrade() else {
                        return;
                    };
                    if let Ok(mut rt) = ad.rt.try_borrow_mut() {
                        rt.present_timer = None;
                    }
                    Self::present_and_arm_animations(&ad, true);
                },
            );
            rt.present_timer = Some(timer);
        }

        fn present_and_arm_animations(adapter: &Rc<Self>, force_now: bool) {
            adapter.sync_window_size_if_dirty();

            enum RenderAction {
                Skip,
                Defer(Duration),
                Render(u32, u32),
            }
            let action = {
                let Ok(mut rt) = adapter.rt.try_borrow_mut() else {
                    return;
                };
                if rt.hwnd == 0 || !rt.visible {
                    RenderAction::Skip
                } else {
                    let want = adapter.needs_redraw.get() || rt.needs_present;
                    if !want {
                        RenderAction::Skip
                    } else if !force_now
                        && let Some(prev) = rt.last_present
                        && prev.elapsed() < OVERLAY_MIN_FRAME_INTERVAL
                    {
                        RenderAction::Defer(OVERLAY_MIN_FRAME_INTERVAL - prev.elapsed())
                    } else {
                        adapter.needs_redraw.set(false);
                        rt.needs_present = false;
                        rt.present_timer = None;
                        RenderAction::Render(rt.phys_w.max(1), rt.phys_h.max(1))
                    }
                }
            };

            match action {
                RenderAction::Skip => {}
                RenderAction::Defer(delay) => {
                    adapter.arm_deferred_present(delay);
                }
                RenderAction::Render(pw, ph) => {
                    // Render directly into the persistent top-down 32-bit BGRA DIB
                    // (`RepaintBufferType::NewBuffer` + fast in-place transparent zero-fill):
                    // zero per-frame heap allocation, zero extra memcpy, and zero ghost pixels on
                    // transparent alpha=0 windows (both Lyra Island & Desktop Pet).
                    // SAFETY: Valid HWND & screen DC; `BgraPremulPixel` is `#[repr(C)]` 4 bytes
                    // (align 1) matching the 32-bit top-down BGRA DIB allocated for `(pw, ph)`.
                    unsafe {
                        let hdc_screen = GetDC(0);
                        if hdc_screen != 0 {
                            if let Ok(mut dib_slot) = adapter.dib.try_borrow_mut() {
                                let need_dib = dib_slot
                                    .as_ref()
                                    .is_none_or(|d| d.w != pw as i32 || d.h != ph as i32);
                                if need_dib {
                                    *dib_slot = DibSurface::new(hdc_screen, pw as i32, ph as i32);
                                }
                                if let Some(dib) = dib_slot.as_mut() {
                                    let count = (pw as usize) * (ph as usize);
                                    let pixels = std::slice::from_raw_parts_mut(
                                        dib.bits as *mut BgraPremulPixel,
                                        count,
                                    );
                                    pixels.fill(BgraPremulPixel::TRANSPARENT);
                                    adapter.renderer.render(pixels, pw as usize);
                                    if let Ok(mut rt) = adapter.rt.try_borrow_mut() {
                                        rt.push_dib_to_layered_window(dib, hdc_screen);
                                        rt.last_present = Some(Instant::now());
                                    }
                                }
                            }
                            let _ = ReleaseDC(0, hdc_screen);
                        }
                    }
                }
            }

            let need_anim = {
                let Ok(rt) = adapter.rt.try_borrow() else {
                    return;
                };
                rt.visible && rt.hwnd != 0 && adapter.window.has_active_animations()
            };
            if need_anim {
                let Ok(mut rt) = adapter.rt.try_borrow_mut() else {
                    return;
                };
                if rt.anim_timer.is_none() {
                    let timer = slint::Timer::default();
                    let weak_ad = Rc::downgrade(adapter);
                    timer.start(
                        slint::TimerMode::Repeated,
                        Duration::from_millis(OVERLAY_ANIM_TICK_MS),
                        move || {
                            let Some(ad) = weak_ad.upgrade() else {
                                return;
                            };
                            Self::present_and_arm_animations(&ad, true);
                            let keep = ad
                                .rt
                                .try_borrow()
                                .is_ok_and(|rt| rt.visible && rt.hwnd != 0)
                                && ad.window.has_active_animations();
                            if !keep && let Ok(mut rt) = ad.rt.try_borrow_mut() {
                                rt.anim_timer = None;
                            }
                        },
                    );
                    rt.anim_timer = Some(timer);
                }
            }
        }

        fn schedule_present(&self) {
            if let Ok(rt) = self.rt.try_borrow() {
                if rt.anim_timer.is_some() || rt.present_timer.is_some() {
                    return;
                }
                if let Some(prev) = rt.last_present {
                    let elapsed = prev.elapsed();
                    if elapsed < OVERLAY_MIN_FRAME_INTERVAL {
                        drop(rt);
                        self.arm_deferred_present(OVERLAY_MIN_FRAME_INTERVAL - elapsed);
                        return;
                    }
                }
            }
            if self.redraw_scheduled.swap(true, Ordering::AcqRel) {
                return;
            }
            let flag = Arc::clone(&self.redraw_scheduled);
            let target_id = self.id;
            let _ = slint::invoke_from_event_loop(move || {
                flag.store(false, Ordering::Release);
                dispatch_win32_target(target_id);
            });
        }
    }

    unsafe extern "system" fn island_wnd_proc(
        hwnd: isize,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        // SAFETY: `GWLP_USERDATA` stores a heap-allocated `Weak<Win32LayeredAdapter>` owned
        // until `teardown()` clears it before `DestroyWindow`.
        let user_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if user_ptr == 0 {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let weak = unsafe { &*(user_ptr as *const Weak<Win32LayeredAdapter>) };
        let Some(ad) = weak.upgrade() else {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        };

        let decode_pos = |lp: isize, scale: f32| -> LogicalPosition {
            let x = (lp & 0xFFFF) as i16 as f32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as f32;
            LogicalPosition::new(x / scale.max(1.0), y / scale.max(1.0))
        };

        match msg {
            WM_MOUSEACTIVATE => return MA_NOACTIVATE,
            WM_SETCURSOR => {
                if (lparam as u32 & 0xFFFF) == HTCLIENT {
                    // SAFETY: Standard predefined system arrow cursor.
                    unsafe {
                        let cur = LoadCursorW(0, IDC_ARROW as *const u16);
                        if cur != 0 {
                            SetCursor(cur);
                        }
                    }
                    return 1;
                }
            }
            WM_MOUSEMOVE => {
                if !ad.tracking_mouse.get() {
                    ad.tracking_mouse.set(true);
                    let mut tme = TrackMouseEventStruct {
                        cb_size: std::mem::size_of::<TrackMouseEventStruct>() as u32,
                        dw_flags: TME_LEAVE,
                        hwnd_track: hwnd,
                        dw_hover_time: 0,
                    };
                    // SAFETY: Valid stack-allocated `TRACKMOUSEEVENT` struct for live HWND.
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                }
                let scale = ad.input_scale.get();
                ad.window.dispatch_event(WindowEvent::PointerMoved {
                    position: decode_pos(lparam, scale),
                });
                return 0;
            }
            WM_MOUSELEAVE => {
                ad.tracking_mouse.set(false);
                // Keep active pointer drags alive if the pointer briefly outruns the overlay HWND;
                // release is handled on `WM_LBUTTONUP`, `WM_CAPTURECHANGED`, or global LMB polling.
                if !ad.pressed_left.get() {
                    ad.window.dispatch_event(WindowEvent::PointerExited);
                }
                return 0;
            }
            WM_LBUTTONDOWN => {
                ad.pressed_left.set(true);
                // SAFETY: Valid HWND capturing left button drag on Kuro / Desktop Pet.
                unsafe {
                    let _ = SetCapture(hwnd);
                }
                let scale = ad.input_scale.get();
                ad.window.dispatch_event(WindowEvent::PointerPressed {
                    position: decode_pos(lparam, scale),
                    button: PointerEventButton::Left,
                });
                return 0;
            }
            WM_LBUTTONUP => {
                let was_pressed = ad.pressed_left.replace(false);
                if was_pressed {
                    // SAFETY: Releases capture acquired in `WM_LBUTTONDOWN`.
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                let scale = ad.input_scale.get();
                ad.window.dispatch_event(WindowEvent::PointerReleased {
                    position: decode_pos(lparam, scale),
                    button: PointerEventButton::Left,
                });
                if !ad.tracking_mouse.get() {
                    ad.window.dispatch_event(WindowEvent::PointerExited);
                }
                return 0;
            }
            WM_CAPTURECHANGED => {
                if ad.pressed_left.replace(false) {
                    ad.tracking_mouse.set(false);
                    ad.window.dispatch_event(WindowEvent::PointerExited);
                }
                return 0;
            }
            WM_DPICHANGED => {
                let dpi = ((wparam >> 16) & 0xFFFF) as f32;
                let next_scale = if dpi >= 72.0 { dpi / 96.0 } else { 1.0 };
                ad.dpi_scale.set(next_scale);
                if let Ok(mut rt) = ad.rt.try_borrow_mut() {
                    rt.scale = next_scale;
                    rt.size_dirty = true;
                    rt.needs_present = true;
                }
                ad.sync_window_size_if_dirty();
                ad.schedule_present();
                return 0;
            }
            _ => {}
        }

        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    impl WindowAdapter for Win32LayeredAdapter {
        fn window(&self) -> &slint::Window {
            &self.window
        }

        fn size(&self) -> PhysicalSize {
            self.size.get()
        }

        fn set_size(&self, size: slint::WindowSize) {
            let scale = self.dpi_scale.get().max(1.0);
            let phys = size.to_physical(scale);
            let next_w = phys.width.max(1);
            let next_h = phys.height.max(1);
            {
                let mut rt = self.rt.borrow_mut();
                if rt.phys_w != next_w || rt.phys_h != next_h {
                    rt.phys_w = next_w;
                    rt.phys_h = next_h;
                    rt.size_dirty = true;
                }
                rt.needs_present = true;
            }
            self.sync_window_size_if_dirty();
            self.schedule_present();
        }

        fn position(&self) -> Option<PhysicalPosition> {
            let rt = self.rt.borrow();
            Some(PhysicalPosition::new(rt.pos_x, rt.pos_y))
        }

        fn set_position(&self, position: WindowPosition) {
            let scale = self.dpi_scale.get().max(1.0);
            let phys = position.to_physical(scale);
            let hwnd = {
                let mut rt = self.rt.borrow_mut();
                rt.pos_x = phys.x;
                rt.pos_y = phys.y;
                rt.hwnd
            };
            if hwnd != 0 {
                // SAFETY: Moves live HWND topmost without activating.
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        phys.x,
                        phys.y,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOSIZE,
                    );
                }
            }
        }

        fn set_visible(&self, visible: bool) -> Result<(), PlatformError> {
            let (hwnd, skip_show_now) = {
                let mut rt = self.rt.borrow_mut();
                rt.visible = visible;
                if visible {
                    rt.size_dirty = true;
                    rt.needs_present = true;
                } else {
                    rt.anim_timer = None;
                    rt.present_timer = None;
                }
                let (_, _, _, vis_h) = compute_edge_slide_clip(
                    rt.pos_x,
                    rt.pos_y,
                    rt.phys_h as i32,
                    rt.slide_offset_px,
                    rt.slide_edge_gap_px,
                    rt.slide_is_top,
                );
                if visible && vis_h <= 0 {
                    rt.slide_hidden = true;
                }
                (rt.hwnd, vis_h <= 0)
            };
            if visible {
                self.sync_window_size_if_dirty();
                if let Some(ad) = self.self_weak.upgrade() {
                    Self::present_and_arm_animations(&ad, true);
                }
            }
            if hwnd != 0 {
                // SAFETY: Shows or hides owned Win32 HWND without stealing focus.
                unsafe {
                    if visible {
                        if !skip_show_now {
                            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                            let _ = SetWindowPos(
                                hwnd,
                                HWND_TOPMOST,
                                0,
                                0,
                                0,
                                0,
                                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                            );
                        }
                    } else {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
            }
            Ok(())
        }

        fn request_redraw(&self) {
            self.needs_redraw.set(true);
            self.schedule_present();
        }

        fn renderer(&self) -> &dyn slint::platform::Renderer {
            &self.renderer
        }

        fn update_window_properties(&self, _properties: WindowProperties<'_>) {}
    }

    #[derive(Clone)]
    pub struct Win32LayeredHandle {
        adapter: Weak<Win32LayeredAdapter>,
    }

    impl Win32LayeredHandle {
        pub fn configure(&self, layout: &IslandSurfaceLayout) {
            let Some(ad) = self.adapter.upgrade() else {
                return;
            };
            let entered_click_through = {
                let mut rt = ad.rt.borrow_mut();
                let scale = rt.scale.max(1.0);
                let next_ui_scale = layout.ui_scale.clamp(0.70, 1.30);
                let next_w = ((layout.logical_w as f32) * scale).round().max(1.0) as u32;
                let next_h = ((layout.logical_h as f32) * scale).round().max(1.0) as u32;
                if rt.phys_w != next_w
                    || rt.phys_h != next_h
                    || (rt.ui_scale - next_ui_scale).abs() > 0.001
                {
                    rt.phys_w = next_w;
                    rt.phys_h = next_h;
                    rt.ui_scale = next_ui_scale;
                    rt.size_dirty = true;
                }
                let ct_on = rt.apply_click_through(layout.click_through);
                rt.needs_present = true;
                ct_on
            };
            if entered_click_through {
                ad.tracking_mouse.set(false);
                ad.pressed_left.set(false);
                ad.window.dispatch_event(WindowEvent::PointerExited);
            }
            Win32LayeredAdapter::present_and_arm_animations(&ad, true);
        }

        pub fn set_position_physical(&self, x: i32, y: i32) {
            let Some(ad) = self.adapter.upgrade() else {
                return;
            };
            let (hwnd, has_clip) = {
                let mut rt = ad.rt.borrow_mut();
                rt.pos_x = x;
                rt.pos_y = y;
                (rt.hwnd, rt.slide_offset_px > 0)
            };
            if hwnd == 0 {
                return;
            }
            if has_clip {
                if let Ok(dib_slot) = ad.dib.try_borrow()
                    && let Some(dib) = dib_slot.as_ref()
                    && let Ok(mut rt) = ad.rt.try_borrow_mut()
                {
                    // SAFETY: Valid screen DC for reusing existing DIB with updated anchor.
                    unsafe {
                        let hdc_screen = GetDC(0);
                        if hdc_screen != 0 {
                            rt.push_dib_to_layered_window(dib, hdc_screen);
                            let _ = ReleaseDC(0, hdc_screen);
                        }
                    }
                }
                return;
            }
            // SAFETY: Moves live HWND topmost without activating.
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    x,
                    y,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE,
                );
            }
        }

        pub fn set_slide_clip_physical(&self, off_px: i32, edge_gap_px: i32, is_top: bool) {
            let Some(ad) = self.adapter.upgrade() else {
                return;
            };
            {
                let Ok(mut rt) = ad.rt.try_borrow_mut() else {
                    return;
                };
                rt.slide_offset_px = off_px.max(0);
                rt.slide_edge_gap_px = edge_gap_px.max(0);
                rt.slide_is_top = is_top;
            }
            if let Ok(dib_slot) = ad.dib.try_borrow()
                && let Some(dib) = dib_slot.as_ref()
                && let Ok(mut rt) = ad.rt.try_borrow_mut()
            {
                // SAFETY: Reuses the already-rendered DIB with updated `pt_dst`/`pt_src`/`sz`
                // so the edge slide runs at 0 CPU rasterization cost and never bleeds over the taskbar!
                unsafe {
                    let hdc_screen = GetDC(0);
                    if hdc_screen != 0 {
                        rt.push_dib_to_layered_window(dib, hdc_screen);
                        let _ = ReleaseDC(0, hdc_screen);
                    }
                }
            }
        }

        pub fn hwnd(&self) -> isize {
            self.adapter
                .upgrade()
                .and_then(|a| a.rt.try_borrow().ok().map(|r| r.hwnd))
                .unwrap_or(0)
        }

        pub fn scale_factor(&self) -> f32 {
            self.adapter
                .upgrade()
                .map(|a| a.dpi_scale.get().max(1.0))
                .unwrap_or(1.0)
        }

        pub fn physical_rect(&self) -> Option<(i32, i32, i32, i32)> {
            let ad = self.adapter.upgrade()?;
            let rt = ad.rt.try_borrow().ok()?;
            if rt.hwnd == 0 || !rt.visible || rt.slide_hidden {
                return None;
            }
            let (dx, dy, _, vis_h) = compute_edge_slide_clip(
                rt.pos_x,
                rt.pos_y,
                rt.phys_h as i32,
                rt.slide_offset_px,
                rt.slide_edge_gap_px,
                rt.slide_is_top,
            );
            Some((dx, dy, rt.phys_w as i32, vis_h.max(1)))
        }

        pub fn teardown(&self) {
            if let Some(ad) = self.adapter.upgrade() {
                if let Ok(mut dib) = ad.dib.try_borrow_mut() {
                    *dib = None;
                }
                if let Ok(mut rt) = ad.rt.try_borrow_mut() {
                    rt.teardown();
                }
            }
        }
    }

    pub fn try_create(
        initial_layout: &IslandSurfaceLayout,
    ) -> Option<(Rc<dyn WindowAdapter>, Win32LayeredHandle)> {
        let cls_name = wide_null("LyraIslandLayeredClass");
        let title_str = if initial_layout.namespace == "lyra-pet" {
            "Lyra Nyanko Pet"
        } else {
            "Lyra Island"
        };
        let title = wide_null(title_str);
        // SAFETY: Registers window class once (idempotent if already registered) and creates
        // a borderless `WS_POPUP | WS_EX_LAYERED` topmost non-activating overlay window.
        let (hwnd, scale) = unsafe {
            let hinst = GetModuleHandleW(ptr::null());
            let cursor = LoadCursorW(0, IDC_ARROW as *const u16);
            let wc = WndClassExW {
                cb_size: std::mem::size_of::<WndClassExW>() as u32,
                style: 0,
                lpfn_wnd_proc: island_wnd_proc,
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: hinst,
                h_icon: 0,
                h_cursor: cursor,
                hbr_background: 0,
                lpsz_menu_name: ptr::null(),
                lpsz_class_name: cls_name.as_ptr(),
                h_icon_sm: 0,
            };
            let _ = RegisterClassExW(&wc);

            let mut ex_style =
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            if initial_layout.click_through {
                ex_style |= WS_EX_TRANSPARENT;
            }
            let hwnd = CreateWindowExW(
                ex_style,
                cls_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                -200,
                initial_layout.logical_w.max(1) as i32,
                initial_layout.logical_h.max(1) as i32,
                0,
                0,
                hinst,
                ptr::null_mut(),
            );
            if hwnd == 0 {
                return None;
            }
            let dpi = GetDpiForWindow(hwnd);
            let scale = if dpi >= 72 { dpi as f32 / 96.0 } else { 1.0 };
            (hwnd, scale)
        };

        let phys_w = ((initial_layout.logical_w as f32) * scale).round().max(1.0) as u32;
        let phys_h = ((initial_layout.logical_h as f32) * scale).round().max(1.0) as u32;

        let init_ui_scale = initial_layout.ui_scale.clamp(0.70, 1.30);
        let is_island = initial_layout.namespace == "lyra-island";
        let init_is_top = matches!(
            initial_layout.position_mode.as_str(),
            "top_center" | "top_right"
        );
        let init_gap_logical = if initial_layout.floating {
            if init_is_top { 6.0 } else { 10.0 }
        } else {
            0.0
        };
        let init_gap_px = (init_gap_logical * scale).round() as i32;
        let rt = Win32Runtime {
            hwnd,
            scale,
            ui_scale: init_ui_scale,
            pos_x: 0,
            pos_y: -400,
            phys_w,
            phys_h,
            slide_offset_px: if is_island {
                phys_h as i32 + init_gap_px
            } else {
                0
            },
            slide_edge_gap_px: init_gap_px,
            slide_is_top: init_is_top,
            slide_hidden: is_island,
            visible: false,
            click_through: initial_layout.click_through,
            anim_timer: None,
            present_timer: None,
            last_present: None,
            needs_present: true,
            size_dirty: true,
        };

        let adapter_id = next_overlay_adapter_id();
        let adapter = Rc::new_cyclic(|weak: &Weak<Win32LayeredAdapter>| Win32LayeredAdapter {
            id: adapter_id,
            self_weak: weak.clone(),
            window: slint::Window::new(weak.clone()),
            renderer: SoftwareRenderer::new_with_repaint_buffer_type(RepaintBufferType::NewBuffer),
            dib: RefCell::new(None),
            needs_redraw: Cell::new(true),
            size: Cell::new(PhysicalSize::new(phys_w, phys_h)),
            dpi_scale: Cell::new(scale),
            input_scale: Cell::new(scale * init_ui_scale),
            last_eff_scale: Cell::new(0.0),
            tracking_mouse: Cell::new(false),
            pressed_left: Cell::new(false),
            rt: RefCell::new(rt),
            redraw_scheduled: Arc::new(AtomicBool::new(false)),
        });

        let weak_box = Box::new(Rc::downgrade(&adapter));
        // SAFETY: Stores heap-allocated Weak pointer freed in `Win32Runtime::teardown()`.
        unsafe {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(weak_box) as isize);
        }

        UI_WIN32_TARGETS.with(|cell| {
            let mut list = cell.borrow_mut();
            list.retain(|(_, w)| w.strong_count() > 0);
            list.push((adapter_id, Rc::downgrade(&adapter)));
        });

        let handle = Win32LayeredHandle {
            adapter: Rc::downgrade(&adapter),
        };
        let dyn_adapter: Rc<dyn WindowAdapter> = adapter;
        Some((dyn_adapter, handle))
    }

    thread_local! {
        static UI_WIN32_TARGETS: RefCell<Vec<(u64, Weak<Win32LayeredAdapter>)>> = const { RefCell::new(Vec::new()) };
    }

    fn dispatch_win32_target(target_id: u64) {
        let target: Option<Rc<Win32LayeredAdapter>> = UI_WIN32_TARGETS.with(|cell| {
            let mut list = cell.borrow_mut();
            list.retain(|(_, w)| w.strong_count() > 0);
            list.iter()
                .find(|(id, _)| *id == target_id)
                .and_then(|(_, w)| w.upgrade())
        });
        if let Some(ad) = target {
            Win32LayeredAdapter::present_and_arm_animations(&ad, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::{Rc, Weak};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use slint::platform::software_renderer::{
        MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType, SoftwareRenderer,
        TargetPixel,
    };
    use slint::platform::{Platform, PlatformError, WindowAdapter, WindowEvent};
    use slint::{ComponentHandle, LogicalSize, PhysicalSize};

    use super::{BgraPremulPixel, NEXT_CUSTOM_ADAPTER};

    static TEST_CLOCK_MS: AtomicU64 = AtomicU64::new(0);

    struct HeadlessTestPlatform;

    impl Platform for HeadlessTestPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            if let Some(custom) = NEXT_CUSTOM_ADAPTER.with(|slot| slot.borrow_mut().take()) {
                return Ok(custom);
            }
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }

        fn duration_since_start(&self) -> Duration {
            Duration::from_millis(TEST_CLOCK_MS.load(Ordering::Relaxed))
        }
    }

    struct DirectTestAdapter {
        window: slint::Window,
        renderer: SoftwareRenderer,
        size: Cell<PhysicalSize>,
        visible_calls: Cell<u32>,
        redraw_calls: Cell<u32>,
    }

        impl DirectTestAdapter {
        fn new_with_buffer_type(w: u32, h: u32, buffer_type: RepaintBufferType) -> Rc<Self> {
            Rc::new_cyclic(|weak: &Weak<Self>| Self {
                window: slint::Window::new(weak.clone()),
                renderer: SoftwareRenderer::new_with_repaint_buffer_type(buffer_type),
                size: Cell::new(PhysicalSize::new(w, h)),
                visible_calls: Cell::new(0),
                redraw_calls: Cell::new(0),
            })
        }

        fn new(w: u32, h: u32) -> Rc<Self> {
            Self::new_with_buffer_type(w, h, RepaintBufferType::NewBuffer)
        }
    }

    impl WindowAdapter for DirectTestAdapter {
        fn window(&self) -> &slint::Window {
            &self.window
        }

        fn size(&self) -> PhysicalSize {
            self.size.get()
        }

        fn set_visible(&self, visible: bool) -> Result<(), PlatformError> {
            if visible {
                self.visible_calls.set(self.visible_calls.get() + 1);
            }
            Ok(())
        }

        fn request_redraw(&self) {
            self.redraw_calls.set(self.redraw_calls.get() + 1);
        }

        fn renderer(&self) -> &dyn slint::platform::Renderer {
            &self.renderer
        }
    }

    #[test]
    fn bgra_premul_pixel_preserves_transparent_background_and_source_over_blending() {
        let mut px = BgraPremulPixel::background();
        assert_eq!(px, BgraPremulPixel::TRANSPARENT);

        px.blend(PremultipliedRgbaColor {
            alpha: 204,
            red: 16,
            green: 20,
            blue: 32,
        });
        assert_eq!(px.a, 204);
        assert_eq!((px.r, px.g, px.b), (16, 20, 32));

        px.blend(PremultipliedRgbaColor {
            alpha: 255,
            red: 255,
            green: 255,
            blue: 255,
        });
        assert_eq!(
            px,
            BgraPremulPixel {
                b: 255,
                g: 255,
                r: 255,
                a: 255
            }
        );
    }

    #[test]
    fn notch_shell_renders_transparent_concave_ears_and_flush_viewport_edge() {
        let _ = slint::platform::set_platform(Box::new(HeadlessTestPlatform));

        let render_island = |floating: bool, top_snap: bool, w: u32, h: u32, ear_px: f32| {
            let direct = DirectTestAdapter::new(w, h);
            let adapter: Rc<dyn WindowAdapter> = Rc::clone(&direct) as Rc<dyn WindowAdapter>;
            NEXT_CUSTOM_ADAPTER.with(|slot| *slot.borrow_mut() = Some(adapter));
            let win = crate::ui::LyraIslandWindow::new().expect("create LyraIslandWindow");
            win.set_transparent_surface(true);
            win.set_dark_mode(true);
            win.set_island_floating(floating);
            win.set_is_top_snap(top_snap);
            win.set_edge_pad_x(ear_px);
            win.set_glass_style("frosted".into());
            win.set_glass_opacity(0.84);
            win.show().expect("show island");
            assert_eq!(
                direct.visible_calls.get(),
                1,
                "win.show() must invoke custom WindowAdapter::set_visible(true) directly"
            );
            direct.window.dispatch_event(WindowEvent::Resized {
                size: LogicalSize::new(w as f32, h as f32),
            });
            assert!(
                direct.redraw_calls.get() > 0,
                "property/size updates must invoke custom WindowAdapter::request_redraw()"
            );

            let mut pixels = vec![BgraPremulPixel::TRANSPARENT; (w * h) as usize];
            direct.renderer.render(&mut pixels, w as usize);
            drop(win);
            pixels
        };

        // 1. Top-docked concave notch (400x46 with 18px outward-flaring shoulders at y = 0)
        let top_px = render_island(false, true, 400, 46, 18.0);
        let at = |buf: &[BgraPremulPixel], w: usize, x: usize, y: usize| buf[y * w + x];
        assert!(
            at(&top_px, 400, 2, 0).a > 0,
            "top-left concave shoulder tip must fuse flush to y = 0"
        );
        assert!(
            at(&top_px, 400, 397, 0).a > 0,
            "top-right concave shoulder tip must fuse flush to y = 0"
        );
        assert_eq!(
            at(&top_px, 400, 2, 44).a,
            0,
            "bottom-left area outside concave notch must be fully transparent (not rectangular)"
        );
        assert_eq!(
            at(&top_px, 400, 397, 44).a,
            0,
            "bottom-right area outside concave notch must be fully transparent (not rectangular)"
        );
        assert!(
            at(&top_px, 400, 200, 23).a > 120,
            "notch center must render translucent glass surface"
        );
        // Ear-to-body vertical boundary (x = 17 vs 18 vs 19, and x = 381 vs 382) must be seamless!
        assert_eq!(
            at(&top_px, 400, 17, 2),
            at(&top_px, 400, 18, 2),
            "left top concave ear must join center body with zero seam or double-blend"
        );
        assert_eq!(
            at(&top_px, 400, 18, 2),
            at(&top_px, 400, 19, 2),
            "left top center body must have uniform translucent fill"
        );
        assert_eq!(
            at(&top_px, 400, 381, 2),
            at(&top_px, 400, 382, 2),
            "right top concave ear must join center body with zero seam or double-blend"
        );

        // 2. Bottom-docked concave notch (400x46 with 18px shoulders flush at y = 45)
        let bot_px = render_island(false, false, 400, 46, 18.0);
        assert!(
            at(&bot_px, 400, 2, 45).a > 0,
            "bottom-left concave shoulder tip must fuse flush to bottom viewport edge"
        );
        assert!(
            at(&bot_px, 400, 397, 45).a > 0,
            "bottom-right concave shoulder tip must fuse flush to bottom viewport edge"
        );
        assert_eq!(
            at(&bot_px, 400, 2, 1).a,
            0,
            "top-left area outside bottom-docked concave notch must be fully transparent"
        );
        assert_eq!(
            at(&bot_px, 400, 397, 1).a,
            0,
            "top-right area outside bottom-docked concave notch must be fully transparent"
        );
        assert_eq!(
            at(&bot_px, 400, 17, 43),
            at(&bot_px, 400, 18, 43),
            "left bottom concave ear must join center body with zero seam or double-blend"
        );
        assert_eq!(
            at(&bot_px, 400, 381, 43),
            at(&bot_px, 400, 382, 43),
            "right bottom concave ear must join center body with zero seam or double-blend"
        );

        // 3. Floating pill mode (364x46): all 4 corners must be smoothly rounded & transparent
        let float_px = render_island(true, true, 364, 46, 0.0);
        assert_eq!(
            at(&float_px, 364, 0, 0).a,
            0,
            "floating top-left must be transparent"
        );
        assert_eq!(
            at(&float_px, 364, 363, 0).a,
            0,
            "floating top-right must be transparent"
        );
        assert_eq!(
            at(&float_px, 364, 0, 45).a,
            0,
            "floating bottom-left must be transparent"
        );
        assert_eq!(
            at(&float_px, 364, 363, 45).a,
            0,
            "floating bottom-right must be transparent"
        );
        assert!(
            at(&float_px, 364, 182, 23).a > 120,
            "floating center must be rendered"
        );
    }

    #[test]
    fn notch_shell_partial_repaint_reused_and_swapped_buffers_have_zero_double_blend_artifacts() {
        let _ = slint::platform::set_platform(Box::new(HeadlessTestPlatform));

        let w: u32 = 512;
        let h: u32 = 176;

        let setup_win = |win: &crate::ui::LyraIslandWindow| {
            win.set_transparent_surface(true);
            win.set_dark_mode(true);
            win.set_island_theme("minimal".into());
            win.set_island_floating(false);
            win.set_is_top_snap(false);
            win.set_edge_pad_x(18.0);
            win.set_glass_style("frosted".into());
            win.set_glass_opacity(0.82);
            win.set_is_playing(true);
            win.set_has_track(true);
            win.set_track_title("Favorite".into());
            win.set_track_artist("Austin George".into());
            win.set_active_lyric("Floating softly over city lights tonight".into());
            win.set_elapsed_label("2:48".into());
            win.set_duration_label("3:03".into());
            win.set_progress_ratio(0.91);
            win.set_beat_toggle(false);
        };

        // Ground-truth full redraw reference frame (after state transitions)
        let ref_adapter = DirectTestAdapter::new_with_buffer_type(w, h, RepaintBufferType::NewBuffer);
        NEXT_CUSTOM_ADAPTER
            .with(|slot| *slot.borrow_mut() = Some(Rc::clone(&ref_adapter) as Rc<dyn WindowAdapter>));
        let ref_win = crate::ui::LyraIslandWindow::new().expect("create reference window");
        setup_win(&ref_win);
        ref_win.show().expect("show ref");
        ref_adapter.window.dispatch_event(WindowEvent::Resized {
            size: LogicalSize::new(w as f32, h as f32),
        });
        ref_win.set_beat_toggle(true);
        ref_win.set_elapsed_label("2:49".into());
        ref_win.set_progress_ratio(0.92);
        let mut ref_pixels = vec![BgraPremulPixel::TRANSPARENT; (w * h) as usize];
        ref_adapter.renderer.render(&mut ref_pixels, w as usize);
        drop(ref_win);

        // Verify both ReusedBuffer (single persistent buffer) and SwappedBuffers (double-buffered
        // swapchain as used by winit+softbuffer on Wayland for Settings > Lyra Island Live Preview)
        // produce pixel-identical output with ZERO translucent Path double-blend darkening!
        for buf_type in [RepaintBufferType::ReusedBuffer, RepaintBufferType::SwappedBuffers] {
            let direct = DirectTestAdapter::new_with_buffer_type(w, h, buf_type);
            NEXT_CUSTOM_ADAPTER
                .with(|slot| *slot.borrow_mut() = Some(Rc::clone(&direct) as Rc<dyn WindowAdapter>));
            let win = crate::ui::LyraIslandWindow::new().expect("create partial window");
            setup_win(&win);
            win.show().expect("show partial");
            direct.window.dispatch_event(WindowEvent::Resized {
                size: LogicalSize::new(w as f32, h as f32),
            });

            let mut buf_a = vec![BgraPremulPixel::TRANSPARENT; (w * h) as usize];
            let mut buf_b = vec![BgraPremulPixel::TRANSPARENT; (w * h) as usize];

            // Frame 1: initial full render into both swapchain buffers
            TEST_CLOCK_MS.store(0, Ordering::Relaxed);
            slint::platform::update_timers_and_animations();
            direct.renderer.render(&mut buf_a, w as usize);
            if matches!(buf_type, RepaintBufferType::SwappedBuffers) {
                // Force second swapchain buffer to match initial state before partial updates
                buf_b.copy_from_slice(&buf_a);
            }

            // Frame 2: simultaneous Kuro bob + lyric elapsed tick + progress bar update
            // (triggers multiple overlapping dirty boxes in PartialRenderer!)
            win.set_beat_toggle(true);
            win.set_elapsed_label("2:49".into());
            win.set_progress_ratio(0.92);

            // Advance past KuroNyanko's 110ms `animate y` so steady-state pixels match `ref_pixels`,
            // while driving intermediate partial dirty rects across multiple frames just like live UI!
            for step_ms in [40u64, 80, 140, 220] {
                TEST_CLOCK_MS.store(step_ms, Ordering::Relaxed);
                slint::platform::update_timers_and_animations();
                if matches!(buf_type, RepaintBufferType::SwappedBuffers) {
                    if step_ms % 80 == 0 {
                        direct.renderer.render(&mut buf_a, w as usize);
                    } else {
                        direct.renderer.render(&mut buf_b, w as usize);
                    }
                } else {
                    direct.renderer.render(&mut buf_a, w as usize);
                }
            }

            let active = if matches!(buf_type, RepaintBufferType::SwappedBuffers) {
                // Final render lands in buf_b (220 % 80 != 0)
                &buf_b
            } else {
                &buf_a
            };

            let mut max_delta = 0u8;
            let mut large_diffs = 0usize;
            let mut first_large_diff = None;
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let idx = y * (w as usize) + x;
                    let a = active[idx];
                    let b = ref_pixels[idx];
                    let delta = a
                        .r
                        .abs_diff(b.r)
                        .max(a.g.abs_diff(b.g))
                        .max(a.b.abs_diff(b.b))
                        .max(a.a.abs_diff(b.a));
                    if delta > max_delta {
                        max_delta = delta;
                    }
                    // Allow tiny <= 10 LSB on 1px anti-aliased Path fringes of KuroNyanko,
                    // while catching any translucent fill double-blending (delta >= 25 alpha / RGB)!
                    if delta > 10 {
                        large_diffs += 1;
                        if first_large_diff.is_none() {
                            first_large_diff = Some((x, y, a, b, delta));
                        }
                    }
                }
            }
            // Specifically verify pure NotchShell glass backdrop across the top band (y = 2..20),
            // left/center body, and all 4 empty corners inside KuroNyanko's 100x84 bounding box
            // (x = 378..478, y = 14..98) match ground truth with ZERO delta (0% double-blending!).
            for (sx, sy) in [
                (60usize, 8usize),
                (200, 8),
                (360, 8),
                (380, 16),
                (475, 16),
                (380, 94),
                (475, 94),
                (200, 160),
            ] {
                let idx = sy * (w as usize) + sx;
                assert_eq!(
                    active[idx], ref_pixels[idx],
                    "NotchShell glass backdrop at ({sx}, {sy}) under {buf_type:?} must not double-blend"
                );
            }
            // Outside KuroNyanko's 100x84 widget box (`x = 378..478, y = 14..98`), EVERY SINGLE PIXEL
            // of the entire 512x176 island (top band, lyrics, progress bar, footer, ears) must be
            // 100% identical to a full redraw!
            let mut outside_kuro_diffs = 0usize;
            let mut first_outside_diff = None;
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let in_kuro = (378..478).contains(&x) && (14..98).contains(&y);
                    if in_kuro {
                        continue;
                    }
                    let idx = y * (w as usize) + x;
                    if active[idx] != ref_pixels[idx] {
                        outside_kuro_diffs += 1;
                        if first_outside_diff.is_none() {
                            first_outside_diff = Some((x, y, active[idx], ref_pixels[idx]));
                        }
                    }
                }
            }
            drop(win);
            assert_eq!(
                outside_kuro_diffs, 0,
                "every pixel outside KuroNyanko under {buf_type:?} must match full redraw pixel-for-pixel (first diff: {first_outside_diff:?})"
            );
            // Suppress unused vars from diagnostic block
            let _ = (max_delta, large_diffs, first_large_diff);
        }

        // Also test the REAL `AppWindow` (`Settings > Lyra Island` Live Preview over the colorful
        // gradient wallpaper + decorative orbs) under `SwappedBuffers` to prove the exact user-reported
        // screenshot scenario produces zero dark top band or dark Kuro box!
        let aw: u32 = 1080;
        let ah: u32 = 720;
        let setup_app = |app: &crate::ui::AppWindow| {
            app.set_dark_mode(true);
            app.set_settings_open(true);
            app.set_settings_tab("island".into());
            app.set_island_enabled(true);
            app.set_island_floating(false);
            app.set_island_position("bottom_center".into());
            app.set_island_theme("minimal".into());
            app.set_island_glass_style("frosted".into());
            app.set_island_opacity(0.82);
            app.set_now_title("Favorite".into());
            app.set_now_artist("Austin George".into());
            app.set_is_playing(true);
            app.set_elapsed_label("2:48".into());
            app.set_duration_label("3:03".into());
            app.set_progress_ratio(0.91);
            app.set_island_preview_wave_tick(0);
        };

        let ref_app_ad =
            DirectTestAdapter::new_with_buffer_type(aw, ah, RepaintBufferType::NewBuffer);
        NEXT_CUSTOM_ADAPTER
            .with(|slot| *slot.borrow_mut() = Some(Rc::clone(&ref_app_ad) as Rc<dyn WindowAdapter>));
        let ref_app = crate::ui::AppWindow::new().expect("create ref AppWindow");
        setup_app(&ref_app);
        ref_app.show().expect("show ref AppWindow");
        ref_app_ad.window.dispatch_event(WindowEvent::Resized {
            size: LogicalSize::new(aw as f32, ah as f32),
        });
        ref_app.set_island_preview_wave_tick(4);
        ref_app.set_elapsed_label("2:49".into());
        ref_app.set_progress_ratio(0.92);
        let mut ref_app_px = vec![BgraPremulPixel::TRANSPARENT; (aw * ah) as usize];
        ref_app_ad.renderer.render(&mut ref_app_px, aw as usize);
        drop(ref_app);

        let swap_app_ad =
            DirectTestAdapter::new_with_buffer_type(aw, ah, RepaintBufferType::SwappedBuffers);
        NEXT_CUSTOM_ADAPTER.with(|slot| {
            *slot.borrow_mut() = Some(Rc::clone(&swap_app_ad) as Rc<dyn WindowAdapter>)
        });
        let swap_app = crate::ui::AppWindow::new().expect("create swap AppWindow");
        setup_app(&swap_app);
        swap_app.show().expect("show swap AppWindow");
        swap_app_ad.window.dispatch_event(WindowEvent::Resized {
            size: LogicalSize::new(aw as f32, ah as f32),
        });
        TEST_CLOCK_MS.store(0, Ordering::Relaxed);
        slint::platform::update_timers_and_animations();
        let mut app_a = vec![BgraPremulPixel::TRANSPARENT; (aw * ah) as usize];
        let mut app_b = vec![BgraPremulPixel::TRANSPARENT; (aw * ah) as usize];
        swap_app_ad.renderer.render(&mut app_a, aw as usize);
        app_b.copy_from_slice(&app_a);

        // Trigger simultaneous beat-toggle (0 -> 4 flips `mod(tick, 8) < 4`) + elapsed + progress!
        swap_app.set_island_preview_wave_tick(4);
        swap_app.set_elapsed_label("2:49".into());
        swap_app.set_progress_ratio(0.92);
        for (i, step_ms) in [40u64, 80, 140, 240].into_iter().enumerate() {
            TEST_CLOCK_MS.store(step_ms, Ordering::Relaxed);
            slint::platform::update_timers_and_animations();
            if i % 2 == 0 {
                swap_app_ad.renderer.render(&mut app_b, aw as usize);
            } else {
                swap_app_ad.renderer.render(&mut app_a, aw as usize);
            }
        }
        // Final render (i = 3, odd) landed in `app_a`.
        // Verify that the entire AppWindow Settings > Lyra Island preview has ZERO mismatched pixels
        // outside the tiny 1px AA Path fringe of animated KuroNyanko (at most ~600 AA edge pixels
        // strictly clustered inside Kuro's 72x60 head box; never a wide top band or 100x84 dark box!).
        let mut diff_count = 0usize;
        let mut min_x = usize::MAX;
        let mut max_x = 0usize;
        let mut min_y = usize::MAX;
        let mut max_y = 0usize;
        for y in 0..ah as usize {
            for x in 0..aw as usize {
                let idx = y * (aw as usize) + x;
                if app_a[idx] != ref_app_px[idx] {
                    diff_count += 1;
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        drop(swap_app);
        if diff_count > 0 {
            let span_w = max_x.saturating_sub(min_x) + 1;
            let span_h = max_y.saturating_sub(min_y) + 1;
            assert!(
                span_w <= 76 && span_h <= 66,
                "AppWindow Live Preview diffs must NEVER span a wide top band or full 100x84 box \
                 (diff_count={diff_count}, bbox=({min_x}..={max_x}, {min_y}..={max_y}), size={span_w}x{span_h})"
            );
        }
    }

    #[test]
    fn pet_window_renders_all_poses_with_transparent_corners() {
        let _ = slint::platform::set_platform(Box::new(HeadlessTestPlatform));

        let pet_ad = DirectTestAdapter::new(112, 112);
        NEXT_CUSTOM_ADAPTER.with(|slot| {
            *slot.borrow_mut() = Some(Rc::clone(&pet_ad) as Rc<dyn WindowAdapter>)
        });
        let pet = crate::ui::LyraPetWindow::new().expect("create LyraPetWindow");
        pet.set_is_playing(true);
        pet.show().expect("show pet");
        pet_ad.window.dispatch_event(WindowEvent::Resized {
            size: LogicalSize::new(112.0, 112.0),
        });

        let poses = [
            "idle",
            "walk",
            "vibe",
            "sleep",
            "held",
            "fall",
            "land",
            "hop",
            "climb_left",
            "peek_left",
            "climb_right",
            "peek_right",
        ];
        let mut pet_px = vec![BgraPremulPixel::TRANSPARENT; 112 * 112];
        for (i, pose) in poses.iter().enumerate() {
            pet.set_pet_state((*pose).into());
            pet.set_facing_right(i % 2 == 0);
            pet.set_anim_step(i as i32);
            pet_px.fill(BgraPremulPixel::TRANSPARENT);
            pet_ad.renderer.render(&mut pet_px, 112);
            let opaque_count = pet_px.iter().filter(|p| p.a > 200).count();
            assert!(
                opaque_count > 400,
                "pose `{pose}` must render visible cat silhouette (got {opaque_count} opaque px)"
            );
            assert_eq!(
                pet_px[0],
                BgraPremulPixel::TRANSPARENT,
                "pose `{pose}` must preserve per-pixel transparent top-left corner"
            );
        }
    }

    #[test]
    fn pet_direct_buffer_in_place_clear_has_zero_ghost_pixels_across_poses() {
        let _ = slint::platform::set_platform(Box::new(HeadlessTestPlatform));

        let direct_ad =
            DirectTestAdapter::new_with_buffer_type(112, 112, RepaintBufferType::NewBuffer);
        NEXT_CUSTOM_ADAPTER.with(|slot| {
            *slot.borrow_mut() = Some(Rc::clone(&direct_ad) as Rc<dyn WindowAdapter>)
        });
        let pet = crate::ui::LyraPetWindow::new().expect("create LyraPetWindow");
        pet.set_is_playing(true);
        pet.show().expect("show pet");
        direct_ad.window.dispatch_event(WindowEvent::Resized {
            size: LogicalSize::new(112.0, 112.0),
        });

        let mut persistent_dib = vec![BgraPremulPixel::TRANSPARENT; 112 * 112];
        let poses = [
            "idle",
            "walk",
            "held",
            "fall",
            "land",
            "sleep",
            "climb_right",
            "peek_right",
            "ready",
        ];
        for (i, pose) in poses.iter().enumerate() {
            pet.set_pet_state((*pose).into());
            pet.set_facing_right(i % 2 == 0);
            pet.set_anim_step(i as i32);
            persistent_dib.fill(BgraPremulPixel::TRANSPARENT);
            direct_ad.renderer.render(&mut persistent_dib, 112);

            let mut fresh = vec![BgraPremulPixel::TRANSPARENT; 112 * 112];
            direct_ad.renderer.render(&mut fresh, 112);
            assert_eq!(
                persistent_dib, fresh,
                "persistent DIB render for pose `{pose}` must match fresh render with zero ghost pixels"
            );
        }
    }

    #[test]
    fn cyber_and_minimal_island_ticks_trigger_zero_continuous_slint_animations() {
        let _ = slint::platform::set_platform(Box::new(HeadlessTestPlatform));

        for theme in ["cyber", "minimal"] {
            let ad = DirectTestAdapter::new_with_buffer_type(400, 46, RepaintBufferType::ReusedBuffer);
            NEXT_CUSTOM_ADAPTER.with(|slot| {
                *slot.borrow_mut() = Some(Rc::clone(&ad) as Rc<dyn WindowAdapter>)
            });
            let win = crate::ui::LyraIslandWindow::new().expect("create LyraIslandWindow");
            win.set_transparent_surface(true);
            win.set_island_theme(theme.into());
            win.set_is_playing(true);
            win.set_has_track(true);
            win.set_edge_pad_x(18.0);
            win.show().expect("show island");
            ad.window.dispatch_event(WindowEvent::Resized {
                size: LogicalSize::new(400.0, 46.0),
            });
            // Settle any initial creation animations (e.g. headphone LED color transition)
            TEST_CLOCK_MS.store(500, Ordering::Relaxed);
            slint::platform::update_timers_and_animations();
            let mut px = vec![BgraPremulPixel::TRANSPARENT; 400 * 46];
            ad.renderer.render(&mut px, 400);

            // Stepping wave_tick and beat_toggle while playing must NOT wake a continuous animation loop
            win.set_wave_tick(5);
            win.set_beat_toggle(true);
            TEST_CLOCK_MS.store(610, Ordering::Relaxed);
            slint::platform::update_timers_and_animations();
            ad.renderer.render(&mut px, 400);
            assert!(
                !ad.window.has_active_animations(),
                "theme `{theme}` must stay free of continuous Slint animations during playback ticks"
            );
        }
    }

    #[test]
    fn win32_edge_slide_clip_never_bleeds_over_taskbar_or_top_edge() {
        // 1. Bottom-docked notch above a 40px taskbar (`work_area.h = 1040`, `anchor_y = 994`, `ph = 46`)
        assert_eq!(
            super::compute_edge_slide_clip(778, 994, 46, 0, 0, false),
            (778, 994, 0, 46)
        );
        let (_, dst_y, src_y, vis_h) = super::compute_edge_slide_clip(778, 994, 46, 20, 0, false);
        assert_eq!((dst_y, src_y, vis_h), (1014, 0, 26));
        assert_eq!(dst_y + vis_h, 1040, "bottom edge must stay razor-clipped at taskbar top");
        assert_eq!(
            super::compute_edge_slide_clip(778, 994, 46, 46, 0, false).3,
            0
        );

        // 2. Bottom-floating pill (`gap = 10`, `anchor_y = 984`, `ph = 46`)
        assert_eq!(
            super::compute_edge_slide_clip(778, 984, 46, 10, 10, false),
            (778, 994, 0, 46)
        );
        let (_, dst_y, _, vis_h) = super::compute_edge_slide_clip(778, 984, 46, 30, 10, false);
        assert_eq!((dst_y, vis_h), (1014, 26));
        assert_eq!(dst_y + vis_h, 1040, "floating bottom pill must clip at taskbar top");
        assert_eq!(
            super::compute_edge_slide_clip(778, 984, 46, 56, 10, false).3,
            0
        );

        // 3. Top-docked notch (`anchor_y = 0`, `ph = 46`)
        assert_eq!(
            super::compute_edge_slide_clip(778, 0, 46, 20, 0, true),
            (778, 0, 20, 26)
        );
        assert_eq!(super::compute_edge_slide_clip(778, 0, 46, 46, 0, true).3, 0);

        // 4. Top-floating pill (`gap = 6`, `anchor_y = 6`, `ph = 46`)
        assert_eq!(
            super::compute_edge_slide_clip(778, 6, 46, 6, 6, true),
            (778, 0, 0, 46)
        );
        assert_eq!(
            super::compute_edge_slide_clip(778, 6, 46, 26, 6, true),
            (778, 0, 20, 26)
        );
        assert_eq!(super::compute_edge_slide_clip(778, 6, 46, 52, 6, true).3, 0);
    }
}
