//! Zero-dependency pure-Rust ISO/IEC 18004 QR Code encoder (Byte mode, EC Level M, Versions 1..6).
//!
//! Encodes up to 106 UTF-8 bytes (plenty for `http://192.168.xxx.xxx:39472/?t=xxxxxxxxxx`)
//! into a scannable monochrome matrix and renders a crisp `slint::Image` with a 4-module
//! quiet zone. Zero external crates and 0 KB resident RAM when Settings > Phone Remote is closed.

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

#[derive(Clone, Copy)]
struct VersionSpec {
    version: usize,
    size: usize,
    blocks: usize,
    data_per_block: usize,
    ec_per_block: usize,
    align_center: Option<usize>,
}

/// Exact ISO/IEC 18004 EC Level M parameters for Versions 1..6.
/// All blocks in each version have equal data codeword count (no Group 2 split).
const SPECS_M: [VersionSpec; 6] = [
    VersionSpec {
        version: 1,
        size: 21,
        blocks: 1,
        data_per_block: 16,
        ec_per_block: 10,
        align_center: None,
    },
    VersionSpec {
        version: 2,
        size: 25,
        blocks: 1,
        data_per_block: 28,
        ec_per_block: 16,
        align_center: Some(18),
    },
    VersionSpec {
        version: 3,
        size: 29,
        blocks: 1,
        data_per_block: 44,
        ec_per_block: 26,
        align_center: Some(22),
    },
    VersionSpec {
        version: 4,
        size: 33,
        blocks: 2,
        data_per_block: 32,
        ec_per_block: 18,
        align_center: Some(26),
    },
    VersionSpec {
        version: 5,
        size: 37,
        blocks: 2,
        data_per_block: 43,
        ec_per_block: 24,
        align_center: Some(30),
    },
    VersionSpec {
        version: 6,
        size: 41,
        blocks: 4,
        data_per_block: 27,
        ec_per_block: 16,
        align_center: Some(34),
    },
];

/// Encoded monochrome QR matrix (`true` = dark module, `false` = light module).
#[derive(Debug, Clone)]
pub struct QrMatrix {
    #[cfg_attr(not(test), allow(dead_code))]
    pub version: usize,
    pub size: usize,
    modules: Vec<bool>,
}

impl QrMatrix {
    pub fn get(&self, row: usize, col: usize) -> bool {
        self.modules[row * self.size + col]
    }
}

/// Encodes `payload` bytes using QR Byte mode with EC Level M (15% recovery).
pub fn encode_qr(payload: &str) -> Option<QrMatrix> {
    let bytes = payload.as_bytes();
    let spec = SPECS_M.iter().copied().find(|s| {
        let total_data = s.blocks * s.data_per_block;
        // 4-bit Byte mode indicator + 8-bit char count = 12 bits -> max payload bytes = total_data - 2
        bytes.len() + 2 <= total_data
    })?;

    let total_data = spec.blocks * spec.data_per_block;
    let data_codewords = build_byte_mode_codewords(bytes, total_data);
    let interleaved = add_reed_solomon_and_interleave(&data_codewords, spec);

    let mut base = vec![false; spec.size * spec.size];
    let mut is_func = vec![false; spec.size * spec.size];

    place_function_patterns(spec, &mut base, &mut is_func);
    place_data_bits(spec.size, &interleaved, &mut base, &is_func);

    let mut best_mask = 0u8;
    let mut best_penalty = u32::MAX;
    let mut best_modules = Vec::new();

    for mask in 0u8..8 {
        let mut candidate = base.clone();
        apply_mask(spec.size, &mut candidate, &is_func, mask);
        write_format_bits(spec.size, &mut candidate, 0b00, mask); // 0b00 = EC Level M
        let penalty = mask_penalty(spec.size, &candidate);
        if penalty < best_penalty {
            best_penalty = penalty;
            best_mask = mask;
            best_modules = candidate;
        }
    }
    let _ = best_mask;

    Some(QrMatrix {
        version: spec.version,
        size: spec.size,
        modules: best_modules,
    })
}

/// Renders `payload` as a crisp nearest-neighbor RGBA bitmap with a 4-module white quiet zone.
pub fn render_qr_rgba(payload: &str, min_px: u32) -> Option<(u32, u32, Vec<u8>)> {
    let qr = encode_qr(payload)?;
    let quiet = 4usize;
    let full_modules = qr.size + quiet * 2;
    let scale = (min_px as usize).div_ceil(full_modules).max(2);
    let dim = full_modules * scale;

    // Warm dark ink modules on pure white paper for high camera contrast on dark or light themes.
    let dark = [20u8, 17, 24, 255];
    let light = [255u8, 255, 255, 255];
    let mut rgba = vec![255u8; dim * dim * 4];

    for mr in 0..qr.size {
        for mc in 0..qr.size {
            let color = if qr.get(mr, mc) { dark } else { light };
            let y0 = (mr + quiet) * scale;
            let x0 = (mc + quiet) * scale;
            for dy in 0..scale {
                let row_off = (y0 + dy) * dim;
                for dx in 0..scale {
                    let off = (row_off + x0 + dx) * 4;
                    rgba[off..off + 4].copy_from_slice(&color);
                }
            }
        }
    }

    Some((dim as u32, dim as u32, rgba))
}

/// Renders `payload` directly into a sharp `slint::Image` for Settings > Phone Remote.
pub fn render_qr_slint_image(payload: &str, min_px: u32) -> Option<Image> {
    let (w, h, rgba) = render_qr_rgba(payload, min_px)?;
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h);
    Some(Image::from_rgba8(buf))
}

fn push_bits(bits: &mut Vec<bool>, val: u32, count: usize) {
    for i in (0..count).rev() {
        bits.push(((val >> i) & 1) != 0);
    }
}

fn build_byte_mode_codewords(payload: &[u8], total_data_codewords: usize) -> Vec<u8> {
    let total_bits = total_data_codewords * 8;
    let mut bits = Vec::with_capacity(total_bits);

    // Byte mode indicator (0100) + 8-bit character count (Versions 1..9)
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, payload.len() as u32, 8);
    for &b in payload {
        push_bits(&mut bits, b as u32, 8);
    }

    // Up to 4 terminator zero bits
    let term = (total_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);

    // Pad to byte boundary
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }

    let mut out = Vec::with_capacity(total_data_codewords);
    for chunk in bits.as_chunks::<8>().0 {
        let mut byte = 0u8;
        for &b in chunk {
            byte = (byte << 1) | u8::from(b);
        }
        out.push(byte);
    }

    // Standard alternating pad codewords: 0xEC, 0x11
    let mut pad_idx = 0usize;
    while out.len() < total_data_codewords {
        out.push(if pad_idx.is_multiple_of(2) { 0xEC } else { 0x11 });
        pad_idx += 1;
    }
    out
}

/// GF(2^8) multiplication modulo primitive polynomial `x^8 + x^4 + x^3 + x^2 + 1` (0x11D).
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    res
}

fn rs_generator_poly(degree: usize) -> Vec<u8> {
    let mut poly = vec![0u8; degree];
    poly[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            poly[j] = gf_mul(poly[j], root);
            if j + 1 < degree {
                poly[j] ^= poly[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    poly
}

fn rs_compute_ec(data: &[u8], ec_len: usize) -> Vec<u8> {
    let generator = rs_generator_poly(ec_len);
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        for (r, &g) in rem.iter_mut().zip(generator.iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}

fn add_reed_solomon_and_interleave(data: &[u8], spec: VersionSpec) -> Vec<u8> {
    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(spec.blocks);
    let mut ec_blocks: Vec<Vec<u8>> = Vec::with_capacity(spec.blocks);

    for b in 0..spec.blocks {
        let start = b * spec.data_per_block;
        let slice = &data[start..start + spec.data_per_block];
        data_blocks.push(slice);
        ec_blocks.push(rs_compute_ec(slice, spec.ec_per_block));
    }

    let mut out = Vec::with_capacity(spec.blocks * (spec.data_per_block + spec.ec_per_block));
    for i in 0..spec.data_per_block {
        for blk in &data_blocks {
            out.push(blk[i]);
        }
    }
    for i in 0..spec.ec_per_block {
        for blk in &ec_blocks {
            out.push(blk[i]);
        }
    }
    out
}

fn set_func(
    size: usize,
    modules: &mut [bool],
    is_func: &mut [bool],
    row: usize,
    col: usize,
    dark: bool,
) {
    let idx = row * size + col;
    modules[idx] = dark;
    is_func[idx] = true;
}

fn draw_finder(size: usize, modules: &mut [bool], is_func: &mut [bool], top: usize, left: usize) {
    for dr in -1i32..=7 {
        for dc in -1i32..=7 {
            let r = top as i32 + dr;
            let c = left as i32 + dc;
            if r < 0 || c < 0 || r >= size as i32 || c >= size as i32 {
                continue;
            }
            let dark = (0..=6).contains(&dr)
                && (0..=6).contains(&dc)
                && (dr == 0
                    || dr == 6
                    || dc == 0
                    || dc == 6
                    || ((2..=4).contains(&dr) && (2..=4).contains(&dc)));
            set_func(size, modules, is_func, r as usize, c as usize, dark);
        }
    }
}

fn draw_alignment(size: usize, modules: &mut [bool], is_func: &mut [bool], center: usize) {
    for dr in -2i32..=2 {
        for dc in -2i32..=2 {
            let r = (center as i32 + dr) as usize;
            let c = (center as i32 + dc) as usize;
            let dist = dr.abs().max(dc.abs());
            let dark = dist == 2 || dist == 0;
            set_func(size, modules, is_func, r, c, dark);
        }
    }
}

fn place_function_patterns(spec: VersionSpec, modules: &mut [bool], is_func: &mut [bool]) {
    let n = spec.size;

    // 1. Timing patterns (row 6 and col 6)
    for i in 0..n {
        let dark = i.is_multiple_of(2);
        set_func(n, modules, is_func, 6, i, dark);
        set_func(n, modules, is_func, i, 6, dark);
    }

    // 2. Three 7x7 finder patterns + 1-module separators
    draw_finder(n, modules, is_func, 0, 0);
    draw_finder(n, modules, is_func, 0, n - 7);
    draw_finder(n, modules, is_func, n - 7, 0);

    // 3. Single alignment pattern for Versions 2..6
    if let Some(center) = spec.align_center {
        draw_alignment(n, modules, is_func, center);
    }

    // 4. Reserve format information modules + dark module (4*v + 9, 8)
    for i in 0..=8 {
        if i != 6 {
            set_func(n, modules, is_func, 8, i, false);
            set_func(n, modules, is_func, i, 8, false);
        }
    }
    for i in (n - 8)..n {
        set_func(n, modules, is_func, 8, i, false);
    }
    for i in (n - 7)..n {
        set_func(n, modules, is_func, i, 8, false);
    }
    set_func(n, modules, is_func, 4 * spec.version + 9, 8, true);
}

fn place_data_bits(size: usize, codewords: &[u8], modules: &mut [bool], is_func: &[bool]) {
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut upward = true;
    let mut right = size as i32 - 1;

    while right >= 1 {
        if right == 6 {
            right -= 1; // Skip vertical timing column
        }
        for step in 0..size {
            let row = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let col = (right - dx) as usize;
                let idx = row * size + col;
                if is_func[idx] {
                    continue;
                }
                let dark = if bit_idx < total_bits {
                    let cw = codewords[bit_idx / 8];
                    ((cw >> (7 - (bit_idx % 8))) & 1) != 0
                } else {
                    false
                };
                modules[idx] = dark;
                bit_idx += 1;
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn mask_bit(mask: u8, r: usize, c: usize) -> bool {
    match mask {
        0 => (r + c).is_multiple_of(2),
        1 => r.is_multiple_of(2),
        2 => c.is_multiple_of(3),
        3 => (r + c).is_multiple_of(3),
        4 => (r / 2 + c / 3).is_multiple_of(2),
        5 => (r * c).is_multiple_of(2) && (r * c).is_multiple_of(3),
        6 => ((r * c) % 2 + (r * c) % 3).is_multiple_of(2),
        7 => ((r + c) % 2 + (r * c) % 3).is_multiple_of(2),
        _ => false,
    }
}

fn apply_mask(size: usize, modules: &mut [bool], is_func: &[bool], mask: u8) {
    for r in 0..size {
        for c in 0..size {
            let idx = r * size + c;
            if !is_func[idx] && mask_bit(mask, r, c) {
                modules[idx] = !modules[idx];
            }
        }
    }
}

fn format_info_bits(ec_bits: u16, mask: u8) -> u16 {
    let data = ((ec_bits & 0x3) << 3) | ((mask as u16) & 0x7);
    let mut rem = data << 10;
    for bit in (10..15).rev() {
        if (rem & (1 << bit)) != 0 {
            rem ^= 0x537 << (bit - 10);
        }
    }
    ((data << 10) | rem) ^ 0x5412
}

fn write_format_bits(size: usize, modules: &mut [bool], ec_bits: u16, mask: u8) {
    let bits = format_info_bits(ec_bits, mask);
    let bit_at = |i: usize| ((bits >> i) & 1) != 0;

    // Copy 1 around top-left finder (bit 14 -> (8,0) .. bit 0 -> (0,8))
    let tl_coords: [(usize, usize); 15] = [
        (0, 8),
        (1, 8),
        (2, 8),
        (3, 8),
        (4, 8),
        (5, 8),
        (7, 8),
        (8, 8),
        (8, 7),
        (8, 5),
        (8, 4),
        (8, 3),
        (8, 2),
        (8, 1),
        (8, 0),
    ];
    for (i, &(r, c)) in tl_coords.iter().enumerate() {
        modules[r * size + c] = bit_at(i);
    }

    // Copy 2: bottom-left vertical (bits 14..8) + top-right horizontal (bits 7..0)
    for i in 0..8 {
        modules[8 * size + (size - 1 - i)] = bit_at(i);
    }
    for i in 0..7 {
        modules[(size - 1 - i) * size + 8] = bit_at(14 - i);
    }
}

fn mask_penalty(size: usize, modules: &[bool]) -> u32 {
    let mut penalty = 0u32;
    let at = |r: usize, c: usize| modules[r * size + c];

    // Rule 1: runs of 5+ same-color modules in rows and columns
    for r in 0..size {
        let mut run = 1u32;
        for c in 1..size {
            if at(r, c) == at(r, c - 1) {
                run += 1;
                if run == 5 {
                    penalty += 3;
                } else if run > 5 {
                    penalty += 1;
                }
            } else {
                run = 1;
            }
        }
    }
    for c in 0..size {
        let mut run = 1u32;
        for r in 1..size {
            if at(r, c) == at(r - 1, c) {
                run += 1;
                if run == 5 {
                    penalty += 3;
                } else if run > 5 {
                    penalty += 1;
                }
            } else {
                run = 1;
            }
        }
    }

    // Rule 2: 2x2 uniform blocks
    for r in 0..(size - 1) {
        for c in 0..(size - 1) {
            let v = at(r, c);
            if at(r, c + 1) == v && at(r + 1, c) == v && at(r + 1, c + 1) == v {
                penalty += 3;
            }
        }
    }

    // Rule 3: finder-like 1:1:3:1:1 patterns with 4-light guard
    const PAT_A: [bool; 11] = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    const PAT_B: [bool; 11] = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    for r in 0..size {
        for c in 0..=size.saturating_sub(11) {
            let mut m_a = true;
            let mut m_b = true;
            for k in 0..11 {
                let v = at(r, c + k);
                if v != PAT_A[k] {
                    m_a = false;
                }
                if v != PAT_B[k] {
                    m_b = false;
                }
            }
            if m_a || m_b {
                penalty += 40;
            }
        }
    }
    for c in 0..size {
        for r in 0..=size.saturating_sub(11) {
            let mut m_a = true;
            let mut m_b = true;
            for k in 0..11 {
                let v = at(r + k, c);
                if v != PAT_A[k] {
                    m_a = false;
                }
                if v != PAT_B[k] {
                    m_b = false;
                }
            }
            if m_a || m_b {
                penalty += 40;
            }
        }
    }

    // Rule 4: dark module balance around 50%
    let dark = modules.iter().filter(|&&b| b).count();
    let total = size * size;
    let pct = (dark * 100) / total;
    let diff = pct.abs_diff(50) / 5;
    penalty += (diff as u32) * 10;

    penalty
}

#[cfg(test)]
mod tests {
    use super::{encode_qr, format_info_bits, render_qr_rgba};

    #[test]
    fn format_info_matches_iso_18004_annex_c() {
        assert_eq!(format_info_bits(0b00, 0), 0x5412);
        assert_eq!(format_info_bits(0b00, 1), 0x5125);
        assert_eq!(format_info_bits(0b00, 2), 0x5E7C);
        assert_eq!(format_info_bits(0b00, 3), 0x5B4B);
        assert_eq!(format_info_bits(0b00, 7), 0x4AA0);
    }

    #[test]
    fn encodes_versions_1_through_6_and_renders_crisp_rgba() {
        let cases = [
            ("http://1.2.3.4", 1, 21),
            ("http://192.168.1.9:39472", 2, 25),
            ("http://192.168.1.42:39472/?t=a1b2c3d4e5", 3, 29),
            ("http://192.168.100.200:39472/?t=abcdef0123456789&mode=lyra", 4, 33),
            (&"a".repeat(80), 5, 37),
            (&"b".repeat(100), 6, 41),
        ];
        for (payload, expected_v, expected_sz) in cases {
            let qr = encode_qr(payload).expect("payload should fit in V1..V6");
            assert_eq!(qr.version, expected_v);
            assert_eq!(qr.size, expected_sz);
            // Top-left finder center (3,3) is always dark; separator (7,7) is always light.
            assert!(qr.get(3, 3));
            assert!(!qr.get(7, 7));

            let (w, h, rgba) = render_qr_rgba(payload, 192).expect("rgba render");
            assert_eq!(w, h);
            assert!(w >= 192);
            assert_eq!(rgba.len(), (w * h * 4) as usize);
            // Top-left quiet-zone pixel must be pure white.
            assert_eq!(&rgba[0..4], &[255, 255, 255, 255]);
        }
    }

    #[test]
    fn generated_qr_decodes_cleanly_with_zbarimg_if_installed() {
        let Ok(check) = std::process::Command::new("zbarimg").arg("--version").output() else {
            return;
        };
        if !check.status.success() {
            return;
        }
        let samples = [
            "http://192.168.1.12:39472/?t=9f4a2b8c10",
            "http://10.0.0.5:39472/?t=deadbeef42&from=lyra-phone-remote-v2",
            "http://192.168.18.204:39472/?t=0123456789abcdef0123456789abcdef0123456789",
        ];
        for (idx, url) in samples.iter().enumerate() {
            let (w, h, rgba) = render_qr_rgba(url, 220).expect("render qr");
            let img = image::RgbaImage::from_raw(w, h, rgba).expect("valid rgba");
            let path = std::env::temp_dir().join(format!("lyra_qr_test_{idx}.png"));
            img.save(&path).expect("save png");
            let out = std::process::Command::new("zbarimg")
                .args(["--quiet", "--raw"])
                .arg(&path)
                .output()
                .expect("run zbarimg");
            let _ = std::fs::remove_file(&path);
            let decoded = String::from_utf8_lossy(&out.stdout).trim().to_string();
            assert_eq!(decoded, *url, "zbarimg must decode our pure-Rust QR cleanly");
        }
    }
}
