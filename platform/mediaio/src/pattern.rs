//! Deterministic test video pattern generator with OCR-readable 5x7 digit frame index.
//!
//! Draws moving 75%/100% color bars, a smooth horizontal+temporal gradient strip, and a high-contrast
//! white-on-black decimal frame index using thick cells so lossy codecs (JPEG / H.264) preserve
//! `read_index` accurately.

use crate::video::VideoFrame;
use crate::yuv::rgb_to_yuv_bt709_limited;

const CELL: usize = 6;
const DIGIT_GAP: usize = 1;
const DIGITS_MAX: usize = 4;
const BOX_PAD: usize = 4;

// 5 columns x 7 rows bitmap for '0'..'9', row-major top-to-bottom.
const FONT_5X7: [[u8; 7]; 10] = [
    [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110], // 0
    [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110], // 1
    [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111], // 2
    [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110], // 3
    [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010], // 4
    [0b11111, 0b10000, 0b10000, 0b11110, 0b00001, 0b00001, 0b11110], // 5
    [0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110], // 6
    [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000], // 7
    [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110], // 8
    [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110], // 9
];

const BARS_RGB: [[u8; 3]; 8] = [
    [191, 191, 191], // 75% White
    [191, 191, 0],   // Yellow
    [0, 191, 191],   // Cyan
    [0, 191, 0],     // Green
    [191, 0, 191],   // Magenta
    [191, 0, 0],     // Red
    [0, 0, 191],     // Blue
    [16, 16, 16],    // Black
];

/// Generates frame `index` directly in limited-range BT.709 YUV 4:2:0 (fast O(W*H)).
#[must_use]
pub fn generate_yuv420_frame(width: u32, height: u32, index: u32) -> VideoFrame {
    let w = width as usize;
    let h = height as usize;
    let (cw_u, ch_u) = VideoFrame::chroma_dimensions(width, height);
    let cw = cw_u as usize;
    let ch = ch_u as usize;

    let mut y_plane = vec![16_u8; w * h];
    let mut u_plane = vec![128_u8; cw * ch];
    let mut v_plane = vec![128_u8; cw * ch];

    // Precompute the 8 bar Y/Cb/Cr values for fast horizontal fill.
    let mut bar_yuv = [(16_u8, 128_u8, 128_u8); 8];
    for i in 0..8 {
        bar_yuv[i] = rgb_to_yuv_bt709_limited(BARS_RGB[i][0], BARS_RGB[i][1], BARS_RGB[i][2]);
    }

    let shift = ((index as usize) * 8) % w.max(1);
    let split_y = (h * 2) / 3;

    for row in 0..h {
        let dst_y = &mut y_plane[row * w..(row + 1) * w];
        let cy = row / 2;
        let is_chroma_row = row.is_multiple_of(2);
        if row < split_y {
            for (col, y_out) in dst_y.iter_mut().enumerate().take(w) {
                let bar = (((col + shift) * 8) / w.max(1)) & 7;
                let (yv, cb, cr) = bar_yuv[bar];
                *y_out = yv;
                if is_chroma_row && col.is_multiple_of(2) {
                    let cidx = cy * cw + (col / 2);
                    u_plane[cidx] = cb;
                    v_plane[cidx] = cr;
                }
            }
        } else {
            let gy = ((row - split_y) * 255) / (h - split_y).max(1);
            for (col, y_out) in dst_y.iter_mut().enumerate().take(w) {
                let r = (((col * 255) / w.max(1)) + (index as usize) * 5) as u8;
                let g = gy as u8;
                let b = ((255_usize.saturating_sub((col * 255) / w.max(1))) ^ ((index as usize) & 63)) as u8;
                let (yv, cb, cr) = rgb_to_yuv_bt709_limited(r, g, b);
                *y_out = yv;
                if is_chroma_row && col.is_multiple_of(2) {
                    let cidx = cy * cw + (col / 2);
                    u_plane[cidx] = cb;
                    v_plane[cidx] = cr;
                }
            }
        }
    }

    // Stamp bold 4-digit black box + white foreground digits in top-left corner at (16, 16) (aligned to 2x2 chroma).
    let origin_x = 16_usize.min(w.saturating_sub(digit_box_w() + 1));
    let origin_y = 16_usize.min(h.saturating_sub(digit_box_h() + 1));
    let box_w = digit_box_w().min(w.saturating_sub(origin_x));
    let box_h = digit_box_h().min(h.saturating_sub(origin_y));

    for by in origin_y..origin_y + box_h {
        for bx in origin_x..origin_x + box_w {
            y_plane[by * w + bx] = 16;
            u_plane[(by / 2) * cw + (bx / 2)] = 128;
            v_plane[(by / 2) * cw + (bx / 2)] = 128;
        }
    }

    let digits = [
        ((index / 1000) % 10) as usize,
        ((index / 100) % 10) as usize,
        ((index / 10) % 10) as usize,
        (index % 10) as usize,
    ];
    for (d_idx, &digit) in digits.iter().enumerate() {
        let gx0 = origin_x + BOX_PAD + d_idx * ((5 + DIGIT_GAP) * CELL);
        let gy0 = origin_y + BOX_PAD;
        let glyph = &FONT_5X7[digit];
        for (gr, &bits) in glyph.iter().enumerate() {
            for gc in 0..5 {
                if (bits >> (4 - gc)) & 1 == 1 {
                    let x0 = gx0 + gc * CELL;
                    let y0 = gy0 + gr * CELL;
                    for dy in 0..CELL {
                        for dx in 0..CELL {
                            let py = y0 + dy;
                            let px = x0 + dx;
                            if px < w && py < h {
                                y_plane[py * w + px] = 235;
                            }
                        }
                    }
                }
            }
        }
    }

    VideoFrame {
        width,
        height,
        y: y_plane,
        u: u_plane,
        v: v_plane,
        pts: i64::from(index),
    }
}

const fn digit_box_w() -> usize {
    BOX_PAD * 2 + DIGITS_MAX * 5 * CELL + (DIGITS_MAX - 1) * DIGIT_GAP * CELL
}

const fn digit_box_h() -> usize {
    BOX_PAD * 2 + 7 * CELL
}

/// Reads the 4-digit decimal frame number back from decoded tightly packed RGBA8 pixels.
pub fn read_index(rgba: &[u8], width: u32, height: u32) -> Result<u32, String> {
    let w = width as usize;
    let h = height as usize;
    if w < digit_box_w() + 16 || h < digit_box_h() + 16 || rgba.len() < w * h * 4 {
        return Err("image too small to hold pattern index box".into());
    }
    let origin_x = 16;
    let origin_y = 16;

    let mut value = 0_u32;
    for d_idx in 0..DIGITS_MAX {
        let gx0 = origin_x + BOX_PAD + d_idx * ((5 + DIGIT_GAP) * CELL);
        let gy0 = origin_y + BOX_PAD;
        let mut observed = [0_u8; 7];
        for (gr, row_bits) in observed.iter_mut().enumerate() {
            for gc in 0..5 {
                // Sample inner 2x2 center of each 6x6 cell to be invariant to block ringing.
                let sx = gx0 + gc * CELL + CELL / 2;
                let sy = gy0 + gr * CELL + CELL / 2;
                let mut sum = 0_u32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let off = ((sy + dy - 1) * w + (sx + dx - 1)) * 4;
                        sum += u32::from(rgba[off]) + u32::from(rgba[off + 1]) + u32::from(rgba[off + 2]);
                    }
                }
                let mean_luma = sum / 12;
                if mean_luma >= 128 {
                    *row_bits |= 1 << (4 - gc);
                }
            }
        }
        // Match closest bitmap by Hamming distance (must uniquely identify the digit within small margin).
        let mut best_digit = 0_u32;
        let mut best_dist = u32::MAX;
        for (candidate, pattern) in FONT_5X7.iter().enumerate() {
            let dist: u32 = observed
                .iter()
                .zip(pattern.iter())
                .map(|(a, b)| (a ^ b).count_ones())
                .sum();
            if dist < best_dist {
                best_dist = dist;
                best_digit = candidate as u32;
            }
        }
        if best_dist > 3 {
            return Err(format!(
                "unreadable digit at slot {d_idx} (hamming distance {best_dist})"
            ));
        }
        value = value * 10 + best_digit;
    }
    Ok(value)
}
