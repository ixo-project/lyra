use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use image::imageops::FilterType;

pub const LIST_THUMB_MAX_PX: u32 = 96;
pub const COVER_THUMB_MAX_PX: u32 = 256;
pub const THUMB_CACHE_CAP: usize = 32;
const MAX_DOWNLOAD_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThumbSize {
    /// Square list/bar slot thumbnail strictly capped at 96x96 px.
    List(u32),
    /// Square album card/cover slot thumbnail strictly capped at 256x256 px.
    Cover(u32),
}

impl ThumbSize {
    /// Exact physical pixel size for 48x48 logical list/player slots (<= 96 px).
    pub fn list_for_scale(scale: f32) -> Self {
        let px = (48.0 * scale.max(1.0)).round().clamp(48.0, LIST_THUMB_MAX_PX as f32) as u32;
        Self::List(px)
    }

    /// Exact physical pixel size for 128x128 logical album card slots (<= 256 px).
    pub fn card_for_scale(scale: f32) -> Self {
        let px = (128.0 * scale.max(1.0)).round().clamp(128.0, COVER_THUMB_MAX_PX as f32) as u32;
        Self::Cover(px)
    }

    pub fn target_px(self) -> u32 {
        match self {
            Self::List(px) => px.clamp(48, LIST_THUMB_MAX_PX),
            Self::Cover(px) => px.clamp(96, COVER_THUMB_MAX_PX),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DecodedThumb {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    /// Dominant warm/saturated RGB sampled once during decode for static Spicy Lyrics tint (0 extra RAM).
    pub ambient_rgb: [u8; 3],
}

impl DecodedThumb {
    pub fn to_slint_image(&self) -> slint::Image {
        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            &self.rgba,
            self.width,
            self.height,
        );
        slint::Image::from_rgba8(buf)
    }
}

/// Samples a single pleasant ambient RGB color from decoded RGBA pixels with zero allocations.
fn extract_ambient_rgb(rgba: &[u8]) -> [u8; 3] {
    let mut r_sum: u64 = 0;
    let mut g_sum: u64 = 0;
    let mut b_sum: u64 = 0;
    let mut w_sum: u64 = 0;

    // Stride by 8 pixels (32 bytes) to stay instantaneous even on 256x256 covers.
    for px in rgba.as_chunks::<4>().0.iter().step_by(8) {
        let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
        if a < 128 {
            continue;
        }
        let max_c = r.max(g).max(b);
        let min_c = r.min(g).min(b);
        let sat = u64::from(max_c - min_c);
        // Weight colorful mid-tones higher than near-black or pure-white pixels.
        let lum = (u64::from(r) + u64::from(g) + u64::from(b)) / 3;
        let mid_bonus = if (28..=220).contains(&lum) { 2 } else { 1 };
        let weight = (sat + 16) * mid_bonus;
        r_sum += u64::from(r) * weight;
        g_sum += u64::from(g) * weight;
        b_sum += u64::from(b) * weight;
        w_sum += weight;
    }

    if w_sum == 0 {
        return [84, 52, 58];
    }
    [
        (r_sum / w_sum).clamp(24, 215) as u8,
        (g_sum / w_sum).clamp(20, 200) as u8,
        (b_sum / w_sum).clamp(24, 215) as u8,
    ]
}

/// Decodes JPEG/PNG/WebP bytes, center-crops to square, and Lanczos3-resizes to exact
/// physical slot dimensions (<= 96 or <= 256 px) so Slint software renderer blits 1:1
/// with zero nearest-neighbor stair-stepping.
pub fn decode_and_downscale(encoded: &[u8], kind: ThumbSize) -> Result<DecodedThumb, String> {
    let img = image::load_from_memory(encoded).map_err(|e| e.to_string())?;
    let px = kind.target_px();
    let resized = if img.width() != px || img.height() != px {
        img.resize_to_fill(px, px, FilterType::Lanczos3)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let (width, height) = rgba.dimensions();
    let raw = rgba.into_raw();
    let ambient_rgb = extract_ambient_rgb(&raw);
    Ok(DecodedThumb {
        width,
        height,
        rgba: Arc::from(raw),
        ambient_rgb,
    })
}

/// Async off-thread thumbnail downloader and exact-pixel Lanczos3 downscaler.
/// Decoded image caching lives solely in `UiImageCache` (max 32 entries) to avoid
/// storing two RGBA copies in memory.
pub struct ThumbnailLoader {
    http: reqwest::Client,
    in_flight: Mutex<HashSet<(String, ThumbSize)>>,
}

impl ThumbnailLoader {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            in_flight: Mutex::new(HashSet::new()),
        }
    }

    pub async fn fetch(&self, url: String, kind: ThumbSize) -> Option<DecodedThumb> {
        let key = (url.clone(), kind);
        {
            let mut inflight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            if !inflight.insert(key.clone()) {
                return None;
            }
        }

        let result = async {
            let resp = self
                .http
                .get(&url)
                .timeout(std::time::Duration::from_secs(12))
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            if let Some(len) = resp.content_length()
                && len as usize > MAX_DOWNLOAD_BYTES
            {
                return None;
            }
            let bytes = resp.bytes().await.ok()?;
            if bytes.len() > MAX_DOWNLOAD_BYTES {
                return None;
            }
            let decoded = tokio::task::spawn_blocking(move || decode_and_downscale(&bytes, kind))
                .await
                .ok()?
                .ok();
            crate::core::mem::trim_heap();
            decoded
        }
        .await;

        {
            let mut inflight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            inflight.remove(&key);
        }

        result
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ImageFormat, Rgba, RgbaImage};

    use super::*;

    #[test]
    fn downscales_large_image_to_96_and_256_bounds() {
        let img = RgbaImage::from_pixel(400, 300, Rgba([200, 80, 90, 255]));
        let mut png_bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .expect("png encode");

        let list_thumb =
            decode_and_downscale(&png_bytes, ThumbSize::List(96)).expect("list decode");
        assert!(list_thumb.width <= LIST_THUMB_MAX_PX);
        assert!(list_thumb.height <= LIST_THUMB_MAX_PX);
        assert_eq!(list_thumb.width, 96);
        assert_eq!(list_thumb.height, 96);
        assert_eq!(list_thumb.rgba.len(), (96 * 96 * 4) as usize);

        let cover_thumb =
            decode_and_downscale(&png_bytes, ThumbSize::Cover(256)).expect("cover decode");
        assert!(cover_thumb.width <= COVER_THUMB_MAX_PX);
        assert!(cover_thumb.height <= COVER_THUMB_MAX_PX);
        assert_eq!(cover_thumb.width, 256);
        assert_eq!(cover_thumb.height, 256);

        let list_1x = ThumbSize::list_for_scale(1.0);
        assert_eq!(list_1x.target_px(), 48);
        let card_1x = ThumbSize::card_for_scale(1.0);
        assert_eq!(card_1x.target_px(), 128);
    }

    #[test]
    fn thumb_cache_cap_is_32_and_size_helpers_bound_dimensions() {
        assert_eq!(THUMB_CACHE_CAP, 32);
        assert_eq!(ThumbSize::list_for_scale(2.5).target_px(), LIST_THUMB_MAX_PX);
        assert_eq!(ThumbSize::card_for_scale(2.5).target_px(), COVER_THUMB_MAX_PX);
    }
}
