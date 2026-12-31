use std::collections::HashSet;
use std::sync::Mutex;

use image::imageops::FilterType;

pub const LIST_THUMB_MAX_PX: u32 = 96;
/// Standard compact shelf card decode dimension (96x96 px, ~36 KB/card).
pub const CARD_THUMB_MAX_PX: u32 = 96;
/// Standard Lyrics cover decode dimension when HD covers are disabled (128x128 px, ~64 KB).
pub const COVER_THUMB_STD_PX: u32 = 128;
/// Optional HD shelf card decode dimension (200x200 px, 1:1 sharp for square album/playlist cards;
/// ~160 KB/card, fully evicted on view switch and tray hide).
pub const CARD_THUMB_HQ_MAX_PX: u32 = 200;
/// Lyrics stage HD cover decode dimension (strictly capped at 256x256 px per RAM budget, ~256 KB).
pub const COVER_THUMB_MAX_PX: u32 = 256;
pub const THUMB_CACHE_CAP: usize = 32;
const MAX_DOWNLOAD_BYTES: usize = 4 * 1024 * 1024;
/// Limit concurrent thumbnail HTTP + decode jobs to bound peak image-decode scratch RAM.
const MAX_CONCURRENT_THUMBS: usize = 2;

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

    /// Exact physical pixel size for square album card slots (strictly <= 96 px in standard mode).
    pub fn card_for_scale(scale: f32) -> Self {
        let px = (96.0 * scale.max(1.0)).round().clamp(96.0, CARD_THUMB_MAX_PX as f32) as u32;
        Self::Cover(px)
    }

    /// Physical pixel size for square album/playlist cards respecting the Sharp HD Covers toggle.
    pub fn card_for_scale_hq(scale: f32, hq: bool) -> Self {
        if hq {
            let px = (196.0 * scale.max(1.0))
                .round()
                .clamp(196.0, CARD_THUMB_HQ_MAX_PX as f32) as u32;
            Self::Cover(px)
        } else {
            Self::card_for_scale(scale)
        }
    }

    /// Physical pixel size for the Lyrics stage cover respecting the Sharp HD Covers toggle.
    pub fn lyrics_cover_hq(hq: bool) -> Self {
        if hq {
            Self::Cover(COVER_THUMB_MAX_PX)
        } else {
            Self::Cover(COVER_THUMB_STD_PX)
        }
    }

    /// Returns `true` when this slot is a Spicy Lyrics stage cover (eligible for ambient backdrop
    /// generation and evicted when leaving the Lyrics view).
    pub fn is_lyrics_cover(self) -> bool {
        matches!(self, Self::Cover(COVER_THUMB_MAX_PX | COVER_THUMB_STD_PX))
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

/// Samples the hero cover mood RGB color from decoded RGBA pixels with zero allocations.
/// Uses quadratic saturation weighting so colorful artwork over dark/black backgrounds
/// (e.g. gold star on midnight blue, red album text on charcoal) pulls its true vibrant hue,
/// while monochrome B&W covers cleanly stay near-neutral.
fn extract_ambient_rgb(rgba: &[u8]) -> [u8; 3] {
    let mut sat_r: u64 = 0;
    let mut sat_g: u64 = 0;
    let mut sat_b: u64 = 0;
    let mut sat_w: u64 = 0;

    let mut all_r: u64 = 0;
    let mut all_g: u64 = 0;
    let mut all_b: u64 = 0;
    let mut all_w: u64 = 0;

    // Stride by 4 pixels (16 bytes) to capture fine accents while staying < 0.05 ms.
    for px in rgba.as_chunks::<4>().0.iter().step_by(4) {
        let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
        if a < 128 {
            continue;
        }
        let max_c = r.max(g).max(b);
        let min_c = r.min(g).min(b);
        let sat = u64::from(max_c - min_c);
        let lum = (u64::from(r) + u64::from(g) + u64::from(b)) / 3;

        all_r += u64::from(r);
        all_g += u64::from(g);
        all_b += u64::from(b);
        all_w += 1;

        // Strongly prefer visibly colorful pixels that aren't clipped pure-black or pure-white.
        if sat >= 24 && max_c >= 36 && min_c <= 228 {
            let mid_bonus = if (32..=215).contains(&lum) { 2 } else { 1 };
            let weight = ((sat * sat) / 16).max(1) * mid_bonus;
            sat_r += u64::from(r) * weight;
            sat_g += u64::from(g) * weight;
            sat_b += u64::from(b) * weight;
            sat_w += weight;
        }
    }

    if let (Some(r), Some(g), Some(b)) = (
        sat_r.checked_div(sat_w),
        sat_g.checked_div(sat_w),
        sat_b.checked_div(sat_w),
    ) {
        return [
            r.clamp(18, 235) as u8,
            g.clamp(16, 225) as u8,
            b.clamp(18, 235) as u8,
        ];
    }
    if let (Some(r), Some(g), Some(b)) = (
        all_r.checked_div(all_w),
        all_g.checked_div(all_w),
        all_b.checked_div(all_w),
    ) {
        return [
            r.clamp(24, 210) as u8,
            g.clamp(24, 210) as u8,
            b.clamp(24, 210) as u8,
        ];
    }
    [48, 44, 54]
}

/// Cover-adaptive dynamic palette computed with zero heap allocations and clamped to
/// WCAG AA contrast ranges on both Dark and Light themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DynamicPalette {
    pub accent: [u8; 3],
    pub accent_warm: [u8; 3],
    pub window_bg: [u8; 4],
    pub active_surface: [u8; 4],
}

fn rgb_to_hsl(rgb: [u8; 3]) -> (f32, f32, f32) {
    let r = f32::from(rgb[0]) / 255.0;
    let g = f32::from(rgb[1]) / 255.0;
    let b = f32::from(rgb[2]) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d < 1e-5 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - r).abs() < 1e-5 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() < 1e-5 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;
    (h, s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [u8; 3] {
    if s < 1e-5 {
        let v = (l * 255.0).round().clamp(0.0, 255.0) as u8;
        return [v, v, v];
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue2rgb = |mut t: f32| -> f32 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            return p + (q - p) * 6.0 * t;
        }
        if t < 0.5 {
            return q;
        }
        if t < 2.0 / 3.0 {
            return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
        }
        p
    };
    [
        (hue2rgb(h + 1.0 / 3.0) * 255.0).round().clamp(0.0, 255.0) as u8,
        (hue2rgb(h) * 255.0).round().clamp(0.0, 255.0) as u8,
        (hue2rgb(h - 1.0 / 3.0) * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// Derives a cover-adaptive theme palette (accent, warm hover, full-window translucent tint,
/// active pill tint) from an album cover's sampled `ambient_rgb`, perceptually adjusted so
/// EVERY hue (including high-luminance greens/yellows) meets WCAG AA contrast on both Dark
/// and Light themes.
pub fn derive_dynamic_palette(rgb: [u8; 3], dark_mode: bool, glass_mode: bool) -> DynamicPalette {
    let (raw_h, raw_s, _) = rgb_to_hsl(rgb);
    let is_monochrome = raw_s < 0.08;
    // Monochrome/B&W covers stay sleek cool-slate for the background while adopting a soft
    // warm peach accent so controls remain lively.
    let (accent_h, accent_s) = if is_monochrome {
        (14.0 / 360.0, 0.50)
    } else {
        (raw_h, raw_s)
    };

    if dark_mode {
        let sat = accent_s.clamp(0.45, 0.78);
        let mut bg_l = if is_monochrome { 0.145f32 } else { 0.195f32 };
        let bg_s = if is_monochrome {
            0.12
        } else {
            (raw_s * 0.80).clamp(0.38, 0.68)
        };
        let bg_h = if is_monochrome { 232.0 / 360.0 } else { raw_h };
        let dark_text = [0xf8, 0xf1, 0xea];
        let mut bg_rgb = hsl_to_rgb(bg_h, bg_s, bg_l);
        // Ensure white primary text always keeps >= 8.5:1 contrast even on bright yellow/green hues.
        for _ in 0..8 {
            if wcag_contrast(dark_text, bg_rgb) >= 8.5 {
                break;
            }
            bg_l = (bg_l - 0.015).max(0.11);
            bg_rgb = hsl_to_rgb(bg_h, bg_s, bg_l);
        }

        let mut l = 0.74f32;
        let dark_canvas = [0x19, 0x15, 0x1c];
        let dark_btn_fg = [0x17, 0x11, 0x15];
        let mut accent = hsl_to_rgb(accent_h, sat, l);
        for _ in 0..8 {
            if wcag_contrast(accent, dark_canvas) >= 5.0
                && wcag_contrast(accent, bg_rgb) >= 4.7
                && wcag_contrast(accent, dark_btn_fg) >= 5.0
            {
                break;
            }
            l = (l + 0.03).min(0.90);
            accent = hsl_to_rgb(accent_h, sat, l);
        }
        let accent_warm = hsl_to_rgb(accent_h, accent_s.clamp(0.48, 0.82), (l + 0.06).min(0.93));
        let bg_alpha = if glass_mode { 226 } else { 255 };
        let surf_rgb = hsl_to_rgb(bg_h, (bg_s * 0.85).clamp(0.16, 0.56), (bg_l + 0.10).min(0.32));
        DynamicPalette {
            accent,
            accent_warm,
            window_bg: [bg_rgb[0], bg_rgb[1], bg_rgb[2], bg_alpha],
            active_surface: [surf_rgb[0], surf_rgb[1], surf_rgb[2], 224],
        }
    } else {
        let sat = accent_s.clamp(0.46, 0.72);
        let bg_h = if is_monochrome { 32.0 / 360.0 } else { raw_h };
        let bg_s = if is_monochrome {
            0.14
        } else {
            (raw_s * 0.48).clamp(0.22, 0.44)
        };
        let mut bg_l = 0.90f32;
        let light_text = [0x23, 0x1a, 0x18];
        let mut bg_rgb = hsl_to_rgb(bg_h, bg_s, bg_l);
        for _ in 0..6 {
            if wcag_contrast(light_text, bg_rgb) >= 9.0 {
                break;
            }
            bg_l = (bg_l + 0.015).min(0.95);
            bg_rgb = hsl_to_rgb(bg_h, bg_s, bg_l);
        }

        let mut l = 0.36f32;
        let light_canvas = [0xfb, 0xf5, 0xed];
        let light_btn_fg = [0xff, 0xfa, 0xf5];
        let mut accent = hsl_to_rgb(accent_h, sat, l);
        for _ in 0..10 {
            if wcag_contrast(accent, light_canvas) >= 4.7
                && wcag_contrast(accent, bg_rgb) >= 4.7
                && wcag_contrast(accent, light_btn_fg) >= 4.7
            {
                break;
            }
            l = (l - 0.03).max(0.16);
            accent = hsl_to_rgb(accent_h, sat, l);
        }
        let accent_warm = hsl_to_rgb(accent_h, accent_s.clamp(0.48, 0.74), (l + 0.05).min(0.46));
        let bg_alpha = if glass_mode { 232 } else { 255 };
        let surf_rgb = hsl_to_rgb(bg_h, (bg_s * 0.90).clamp(0.16, 0.44), (bg_l - 0.05).max(0.82));
        DynamicPalette {
            accent,
            accent_warm,
            window_bg: [bg_rgb[0], bg_rgb[1], bg_rgb[2], bg_alpha],
            active_surface: [surf_rgb[0], surf_rgb[1], surf_rgb[2], 234],
        }
    }
}

fn rel_luma(rgb: [u8; 3]) -> f32 {
    let ch = |v: u8| {
        let s = f32::from(v) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(rgb[0]) + 0.7152 * ch(rgb[1]) + 0.0722 * ch(rgb[2])
}

fn wcag_contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
    let la = rel_luma(a);
    let lb = rel_luma(b);
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Decodes JPEG/PNG/WebP bytes, center-crops to square, and Lanczos3-resizes to exact
/// physical slot dimensions (<= 96 or <= 256 px) so Slint software renderer blits 1:1
/// with zero nearest-neighbor stair-stepping.
pub fn decode_and_downscale(encoded: &[u8], kind: ThumbSize) -> Result<DecodedThumb, String> {
    let img = image::load_from_memory(encoded).map_err(|e| e.to_string())?;
    let backdrop_rgba = if kind.is_lyrics_cover() {
        Some(build_blurred_backdrop(&img))
    } else {
        None
    };
    let px = kind.target_px();
    let resized = if img.width() != px || img.height() != px {
        let filter = if px >= 148 {
            FilterType::CatmullRom
        } else {
            FilterType::Triangle
        };
        img.resize_to_fill(px, px, filter)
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
            crate::core::mem::trim_heap_now();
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
        assert_eq!(card_1x.target_px(), 96);
    }

    #[test]
    fn thumb_cache_cap_is_32_and_size_helpers_bound_dimensions() {
        assert_eq!(THUMB_CACHE_CAP, 32);
        assert_eq!(ThumbSize::list_for_scale(2.5).target_px(), LIST_THUMB_MAX_PX);
        assert_eq!(ThumbSize::card_for_scale(2.5).target_px(), CARD_THUMB_MAX_PX);
        assert_eq!(ThumbSize::card_for_scale_hq(1.0, false).target_px(), CARD_THUMB_MAX_PX);
        assert_eq!(ThumbSize::card_for_scale_hq(1.0, true).target_px(), 196);
        assert_eq!(
            ThumbSize::card_for_scale_hq(1.5, true).target_px(),
            CARD_THUMB_HQ_MAX_PX
        );
        assert_eq!(ThumbSize::lyrics_cover_hq(true).target_px(), COVER_THUMB_MAX_PX);
        assert_eq!(ThumbSize::lyrics_cover_hq(false).target_px(), COVER_THUMB_STD_PX);
        assert!(ThumbSize::lyrics_cover_hq(true).is_lyrics_cover());
        assert!(ThumbSize::lyrics_cover_hq(false).is_lyrics_cover());
        assert!(!ThumbSize::card_for_scale_hq(1.0, true).is_lyrics_cover());
        assert!(!ThumbSize::card_for_scale_hq(1.0, false).is_lyrics_cover());
    }

    #[test]
    fn dynamic_palette_keeps_wcag_aa_contrast_across_extreme_covers() {
        let samples = [
            [0, 0, 0],
            [255, 255, 255],
            [24, 88, 220],
            [220, 42, 78],
            [40, 190, 120],
            [245, 210, 40],
        ];
        let dark_canvas = [0x19, 0x15, 0x1c];
        let dark_btn_fg = [0x17, 0x11, 0x15];
        let light_canvas = [0xfb, 0xf5, 0xed];
        let light_btn_fg = [0xff, 0xfa, 0xf5];

        for rgb in samples {
            let dark = derive_dynamic_palette(rgb, true, true);
            assert_eq!(dark.window_bg[3], 226);
            assert_eq!(derive_dynamic_palette(rgb, true, false).window_bg[3], 255);
            assert!(
                wcag_contrast(dark.accent, dark_canvas) >= 4.5,
                "dark accent contrast too low for {rgb:?}: {:?}",
                dark.accent
            );
            assert!(
                wcag_contrast(dark.accent, dark_btn_fg) >= 4.5,
                "dark play button contrast too low for {rgb:?}: {:?}",
                dark.accent
            );

            let light = derive_dynamic_palette(rgb, false, true);
            assert_eq!(light.window_bg[3], 232);
            assert_eq!(derive_dynamic_palette(rgb, false, false).window_bg[3], 255);
            assert!(
                wcag_contrast(light.accent, light_canvas) >= 4.5,
                "light accent contrast too low for {rgb:?}: {:?}",
                light.accent
            );
            assert!(
                wcag_contrast(light.accent, light_btn_fg) >= 4.5,
                "light play button contrast too low for {rgb:?}: {:?}",
                light.accent
            );
        }
    }
}
