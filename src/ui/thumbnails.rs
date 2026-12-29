use std::collections::HashSet;
use std::sync::Mutex;

use image::imageops::FilterType;

pub const LIST_THUMB_MAX_PX: u32 = 96;
pub const COVER_THUMB_MAX_PX: u32 = 256;
pub const THUMB_CACHE_CAP: usize = 32;
const MAX_DOWNLOAD_BYTES: usize = 4 * 1024 * 1024;
/// Limit concurrent thumbnail HTTP + decode jobs to bound peak image-decode scratch RAM.
const MAX_CONCURRENT_THUMBS: usize = 4;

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
    pub rgba: Vec<u8>,
    /// Dominant warm/saturated RGB sampled once during decode for static Spicy Lyrics tint (0 extra RAM).
    pub ambient_rgb: [u8; 3],
    /// Pre-blurred 64x36 multi-color ambient backdrop (~9 KB) generated ONLY for 256px Lyrics covers
    /// so Spicy Lyrics renders a lush blurred mesh background at 0.0% idle CPU.
    pub backdrop_rgba: Option<(u32, u32, Vec<u8>)>,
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

    pub fn to_backdrop_image(&self) -> Option<slint::Image> {
        let (w, h, rgba) = self.backdrop_rgba.as_ref()?;
        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(rgba, *w, *h);
        Some(slint::Image::from_rgba8(buf))
    }
}

const BACKDROP_W: u32 = 64;
const BACKDROP_H: u32 = 36;

/// Builds a tiny 64x36 Gaussian-blurred, gently saturated multi-color backdrop (~9 KB RGBA)
/// once per track off the UI thread so Slint renders an atmospheric Lyrics backdrop at 0% CPU.
fn build_blurred_backdrop(src: &image::DynamicImage) -> (u32, u32, Vec<u8>) {
    let small = src
        .resize_to_fill(BACKDROP_W, BACKDROP_H, FilterType::Triangle)
        .to_rgba8();
    let w = BACKDROP_W as usize;
    let h = BACKDROP_H as usize;
    let mut buf: Vec<[f32; 3]> = small
        .as_raw()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| [f32::from(px[0]), f32::from(px[1]), f32::from(px[2])])
        .collect();
    let mut tmp = vec![[0.0f32; 3]; w * h];

    // 3 separable box-blur passes (radius 5) approximate a wide smooth Gaussian mesh.
    let radius = 5isize;
    for _ in 0..3 {
        // Horizontal pass
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                let mut acc = [0.0f32; 3];
                let mut count = 0.0f32;
                let x0 = (x as isize - radius).max(0) as usize;
                let x1 = (x as isize + radius).min(w as isize - 1) as usize;
                for nx in x0..=x1 {
                    let p = buf[row + nx];
                    acc[0] += p[0];
                    acc[1] += p[1];
                    acc[2] += p[2];
                    count += 1.0;
                }
                tmp[row + x] = [acc[0] / count, acc[1] / count, acc[2] / count];
            }
        }
        // Vertical pass
        for x in 0..w {
            for y in 0..h {
                let mut acc = [0.0f32; 3];
                let mut count = 0.0f32;
                let y0 = (y as isize - radius).max(0) as usize;
                let y1 = (y as isize + radius).min(h as isize - 1) as usize;
                for ny in y0..=y1 {
                    let p = tmp[ny * w + x];
                    acc[0] += p[0];
                    acc[1] += p[1];
                    acc[2] += p[2];
                    count += 1.0;
                }
                buf[y * w + x] = [acc[0] / count, acc[1] / count, acc[2] / count];
            }
        }
    }

    // Gentle saturation lift (+30%) and soft radial vignette for depth without dark banding.
    let mut out = Vec::with_capacity(w * h * 4);
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;
    for y in 0..h {
        for x in 0..w {
            let [r, g, b] = buf[y * w + x];
            let luma = 0.299 * r + 0.587 * g + 0.114 * b;
            let sat = 1.30;
            let dx = (x as f32 - cx) / cx.max(1.0);
            let dy = (y as f32 - cy) / cy.max(1.0);
            let vignette = (1.0 - 0.18 * (dx * dx + dy * dy).min(1.5)).clamp(0.72, 1.0);
            let rr = ((luma + (r - luma) * sat) * vignette).clamp(0.0, 255.0) as u8;
            let gg = ((luma + (g - luma) * sat) * vignette).clamp(0.0, 255.0) as u8;
            let bb = ((luma + (b - luma) * sat) * vignette).clamp(0.0, 255.0) as u8;
            out.extend_from_slice(&[rr, gg, bb, 255]);
        }
    }
    (BACKDROP_W, BACKDROP_H, out)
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
    let backdrop_rgba = if kind == ThumbSize::Cover(COVER_THUMB_MAX_PX) {
        Some(build_blurred_backdrop(&img))
    } else {
        None
    };
    let px = kind.target_px();
    let resized = if img.width() != px || img.height() != px {
        img.resize_to_fill(px, px, FilterType::CatmullRom)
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
        rgba: raw,
        ambient_rgb,
        backdrop_rgba,
    })
}

/// Async off-thread thumbnail downloader and exact-pixel bicubic downscaler.
/// Decoded image caching lives solely in `UiImageCache` (max 32 entries) to avoid
/// storing two RGBA copies in memory.
pub struct ThumbnailLoader {
    http: reqwest::Client,
    in_flight: Mutex<HashSet<(String, ThumbSize)>>,
    semaphore: tokio::sync::Semaphore,
}

impl ThumbnailLoader {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            in_flight: Mutex::new(HashSet::new()),
            semaphore: tokio::sync::Semaphore::new(MAX_CONCURRENT_THUMBS),
        }
    }

    async fn download_bytes_once(&self, url: &str) -> Option<Vec<u8>> {
        let resp = self
            .http
            .get(url)
            .header(
                reqwest::header::USER_AGENT,
                "Mozilla/5.0 (X11; Linux x86_64; rv:134.0) Gecko/20100101 Firefox/134.0",
            )
            .timeout(std::time::Duration::from_secs(10))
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
        if bytes.is_empty() || bytes.len() > MAX_DOWNLOAD_BYTES {
            return None;
        }
        Some(bytes.to_vec())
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
            let _permit = self.semaphore.acquire().await.ok()?;
            let mut encoded = self.download_bytes_once(&url).await;
            if encoded.is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                encoded = self.download_bytes_once(&url).await;
            }
            let bytes = encoded?;
            tokio::task::spawn_blocking(move || decode_and_downscale(&bytes, kind))
                .await
                .ok()?
                .ok()
        }
        .await;

        let batch_finished = {
            let mut inflight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            inflight.remove(&key);
            inflight.is_empty()
        };
        if batch_finished {
            crate::core::mem::trim_heap();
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
        assert!(list_thumb.backdrop_rgba.is_none());

        let cover_thumb =
            decode_and_downscale(&png_bytes, ThumbSize::Cover(256)).expect("cover decode");
        assert!(cover_thumb.width <= COVER_THUMB_MAX_PX);
        assert!(cover_thumb.height <= COVER_THUMB_MAX_PX);
        assert_eq!(cover_thumb.width, 256);
        assert_eq!(cover_thumb.height, 256);
        let (bw, bh, brgba) = cover_thumb.backdrop_rgba.expect("256px cover builds backdrop");
        assert_eq!((bw, bh), (BACKDROP_W, BACKDROP_H));
        assert_eq!(brgba.len(), (BACKDROP_W * BACKDROP_H * 4) as usize);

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
