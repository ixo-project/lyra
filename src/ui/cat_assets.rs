use image::imageops::FilterType;

use crate::core::config::normalize_app_icon_pack;
use crate::ui::AppWindow;

// Pack 1: IXO Kuro (default sleek black cat with headphones)
const KURO_MASCOT_PNG: &[u8] = include_bytes!("../../ui/assets/cat_mascot.png");
const KURO_SLEEPING_PNG: &[u8] = include_bytes!("../../ui/assets/cat_sleeping.png");
const KURO_VIBING_PNG: &[u8] = include_bytes!("../../ui/assets/cat_vibing.png");
const KURO_EMPTY_PNG: &[u8] = include_bytes!("../../ui/assets/cat_empty.png");
const KURO_ERROR_PNG: &[u8] = include_bytes!("../../ui/assets/cat_error.png");

// Pack 2: IXO Ginger (warm café ginger tabby cat)
const GINGER_MASCOT_PNG: &[u8] = include_bytes!("../../ui/assets/ixo_ginger/cat_mascot.png");
const GINGER_SLEEPING_PNG: &[u8] = include_bytes!("../../ui/assets/ixo_ginger/cat_sleeping.png");
const GINGER_VIBING_PNG: &[u8] = include_bytes!("../../ui/assets/ixo_ginger/cat_vibing.png");
const GINGER_EMPTY_PNG: &[u8] = include_bytes!("../../ui/assets/ixo_ginger/cat_empty.png");
const GINGER_ERROR_PNG: &[u8] = include_bytes!("../../ui/assets/ixo_ginger/cat_error.png");

// Pack 3: Classic Lyra cat icon pack
const CLASSIC_MASCOT_PNG: &[u8] = include_bytes!("../../ui/assets/classic/cat_mascot.png");
const CLASSIC_SLEEPING_PNG: &[u8] = include_bytes!("../../ui/assets/classic/cat_sleeping.png");
const CLASSIC_VIBING_PNG: &[u8] = include_bytes!("../../ui/assets/classic/cat_vibing.png");
const CLASSIC_EMPTY_PNG: &[u8] = include_bytes!("../../ui/assets/classic/cat_empty.png");
const CLASSIC_ERROR_PNG: &[u8] = include_bytes!("../../ui/assets/classic/cat_error.png");

struct PackBytes {
    mascot: &'static [u8],
    sleeping: &'static [u8],
    vibing: &'static [u8],
    empty: &'static [u8],
    error: &'static [u8],
}

fn pack_bytes(pack: &str) -> PackBytes {
    match normalize_app_icon_pack(pack).as_str() {
        "ginger" => PackBytes {
            mascot: GINGER_MASCOT_PNG,
            sleeping: GINGER_SLEEPING_PNG,
            vibing: GINGER_VIBING_PNG,
            empty: GINGER_EMPTY_PNG,
            error: GINGER_ERROR_PNG,
        },
        "classic" => PackBytes {
            mascot: CLASSIC_MASCOT_PNG,
            sleeping: CLASSIC_SLEEPING_PNG,
            vibing: CLASSIC_VIBING_PNG,
            empty: CLASSIC_EMPTY_PNG,
            error: CLASSIC_ERROR_PNG,
        },
        _ => PackBytes {
            mascot: KURO_MASCOT_PNG,
            sleeping: KURO_SLEEPING_PNG,
            vibing: KURO_VIBING_PNG,
            empty: KURO_EMPTY_PNG,
            error: KURO_ERROR_PNG,
        },
    }
}

/// Returns the compressed PNG bytes for the selected app icon pack (used by tray & window icon).
pub fn icon_png_bytes(pack: &str) -> &'static [u8] {
    pack_bytes(pack).mascot
}

fn decode_cat_png(bytes: &[u8], target_px: u32) -> Option<slint::Image> {
    let img = image::load_from_memory(bytes).ok()?;
    let resized = if img.width() != target_px || img.height() != target_px {
        img.resize_exact(target_px, target_px, FilterType::Lanczos3)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        rgba.as_raw(),
        w,
        h,
    );
    Some(slint::Image::from_rgba8(buf))
}

/// Decodes ONLY the active icon pack's 5 tiny embedded cat PNG illustrations to exact physical
/// display pixel dimensions (~52 KB total RAM at 1x, ~200 KB at 2x) so Slint's software
/// renderer blits them 1:1 with zero nearest-neighbor distortion and updates `AppWindow.icon`.
pub fn load_cat_assets(app: &AppWindow, scale_factor: f32, pack: &str) {
    let scale = scale_factor.max(1.0);
    let mascot_px = (64.0 * scale).round().clamp(64.0, 128.0) as u32;
    let companion_px = (40.0 * scale).round().clamp(40.0, 120.0) as u32;
    let banner_px = (68.0 * scale).round().clamp(68.0, 144.0) as u32;
    let bytes = pack_bytes(pack);

    if let Some(img) = decode_cat_png(bytes.mascot, mascot_px) {
        app.set_cat_mascot(img);
    }
    if let Some(img) = decode_cat_png(bytes.sleeping, companion_px) {
        app.set_cat_sleeping(img);
    }
    if let Some(img) = decode_cat_png(bytes.vibing, companion_px) {
        app.set_cat_vibing(img);
    }
    if let Some(img) = decode_cat_png(bytes.empty, banner_px) {
        app.set_cat_empty(img);
    }
    if let Some(img) = decode_cat_png(bytes.error, banner_px) {
        app.set_cat_error(img);
    }
}

/// Lazily decodes 3 tiny `44px` preview thumbnails (~23 KB total) ONLY while the Settings modal
/// is open so users can preview IXO Kuro, IXO Ginger, and Classic side by side.
pub fn load_icon_pack_previews(app: &AppWindow, scale_factor: f32) {
    if app.get_has_icon_previews() {
        return;
    }
    let px = (44.0 * scale_factor.max(1.0)).round().clamp(44.0, 88.0) as u32;
    if let Some(kuro) = decode_cat_png(KURO_MASCOT_PNG, px) {
        app.set_icon_preview_kuro(kuro);
    }
    if let Some(ginger) = decode_cat_png(GINGER_MASCOT_PNG, px) {
        app.set_icon_preview_ginger(ginger);
    }
    if let Some(classic) = decode_cat_png(CLASSIC_MASCOT_PNG, px) {
        app.set_icon_preview_classic(classic);
    }
    app.set_has_icon_previews(true);
}

/// Frees the 3 preview thumbnails immediately when Settings closes or Lyra hides to tray.
pub fn clear_icon_pack_previews(app: &AppWindow) {
    if !app.get_has_icon_previews() {
        return;
    }
    app.set_has_icon_previews(false);
    app.set_icon_preview_kuro(slint::Image::default());
    app.set_icon_preview_ginger(slint::Image::default());
    app.set_icon_preview_classic(slint::Image::default());
}
