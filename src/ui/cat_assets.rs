use image::imageops::FilterType;

use crate::ui::AppWindow;

const CAT_MASCOT_PNG: &[u8] = include_bytes!("../../ui/assets/cat_mascot.png");
const CAT_SLEEPING_PNG: &[u8] = include_bytes!("../../ui/assets/cat_sleeping.png");
const CAT_VIBING_PNG: &[u8] = include_bytes!("../../ui/assets/cat_vibing.png");
const CAT_EMPTY_PNG: &[u8] = include_bytes!("../../ui/assets/cat_empty.png");
const CAT_ERROR_PNG: &[u8] = include_bytes!("../../ui/assets/cat_error.png");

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

/// Decodes the 5 tiny embedded cat PNG illustrations once at startup to exact physical
/// display pixel dimensions (~52 KB total RAM at 1x, ~200 KB at 2x) so Slint's software
/// renderer blits them 1:1 with zero nearest-neighbor distortion.
pub fn load_cat_assets(app: &AppWindow, scale_factor: f32) {
    let scale = scale_factor.max(1.0);
    let mascot_px = (64.0 * scale).round().clamp(64.0, 128.0) as u32;
    let companion_px = (40.0 * scale).round().clamp(40.0, 120.0) as u32;
    let banner_px = (68.0 * scale).round().clamp(68.0, 144.0) as u32;

    if let Some(img) = decode_cat_png(CAT_MASCOT_PNG, mascot_px) {
        app.set_cat_mascot(img);
    }
    if let Some(img) = decode_cat_png(CAT_SLEEPING_PNG, companion_px) {
        app.set_cat_sleeping(img);
    }
    if let Some(img) = decode_cat_png(CAT_VIBING_PNG, companion_px) {
        app.set_cat_vibing(img);
    }
    if let Some(img) = decode_cat_png(CAT_EMPTY_PNG, banner_px) {
        app.set_cat_empty(img);
    }
    if let Some(img) = decode_cat_png(CAT_ERROR_PNG, banner_px) {
        app.set_cat_error(img);
    }
}
