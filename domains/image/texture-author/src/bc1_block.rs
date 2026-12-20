//! Exact BC1 (DXT1) 4×4 block decoder and deterministic bounding-box encoder.
//!
//! Implements bit-exact RGB565 packing (nearest-integer rounded) and unpacking
//! (bit replication), exact BC1 4-color (`c0 > c1`) and 3-color + punch-through
//! alpha (`c0 <= c1`) decoding, and a deterministic bounding-box + luminance-weighted
//! principal-axis encoder with image-level edge clamping.

use std::fmt;

/// Maximum supported image width or height in pixels for [`encode_image`] and [`decode_image`].
pub const MAX_IMAGE_DIM: u32 = 65_536;

/// Rec. 709 luminance weights used to construct the luminance-weighted principal axis.
const LUMA_R: f64 = 0.2126;
const LUMA_G: f64 = 0.7152;
const LUMA_B: f64 = 0.0722;

/// Number of cyclic Jacobi sweeps for the 3×3 symmetric eigensolver.
const JACOBI_SWEEPS: usize = 8;

/// Unpacked 8-bit per channel RGBA texel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rgba8 {
    /// Red channel (`0..=255`).
    pub r: u8,
    /// Green channel (`0..=255`).
    pub g: u8,
    /// Blue channel (`0..=255`).
    pub b: u8,
    /// Alpha channel (`0..=255`).
    pub a: u8,
}

impl Rgba8 {
    /// Constructs an [`Rgba8`] texel from its four channels.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Constructs an opaque (`a = 255`) [`Rgba8`] texel.
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Returns the texel channels as `[r, g, b, a]`.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// Constructs an [`Rgba8`] texel from `[r, g, b, a]`.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 4]) -> Self {
        Self {
            r: bytes[0],
            g: bytes[1],
            b: bytes[2],
            a: bytes[3],
        }
    }
}

/// Encoded 8-byte BC1 (DXT1) 4×4 texel block.
///
/// Little-endian layout:
/// - bytes `0..2`: `c0` (RGB565 endpoint 0)
/// - bytes `2..4`: `c1` (RGB565 endpoint 1)
/// - bytes `4..8`: 16 × 2-bit palette indices, row-major, LSB-first
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Bc1Block(pub [u8; 8]);

impl Bc1Block {
    /// Constructs a [`Bc1Block`] from little-endian endpoints `c0`, `c1`, and packed 2-bit `indices`.
    #[must_use]
    pub const fn from_parts(c0: u16, c1: u16, indices: u32) -> Self {
        let b0 = c0.to_le_bytes();
        let b1 = c1.to_le_bytes();
        let idx = indices.to_le_bytes();
        Self([b0[0], b0[1], b1[0], b1[1], idx[0], idx[1], idx[2], idx[3]])
    }

    /// Returns RGB565 endpoint `c0`.
    #[must_use]
    pub const fn c0(&self) -> u16 {
        u16::from_le_bytes([self.0[0], self.0[1]])
    }

    /// Returns RGB565 endpoint `c1`.
    #[must_use]
    pub const fn c1(&self) -> u16 {
        u16::from_le_bytes([self.0[2], self.0[3]])
    }

    /// Returns the packed 16 × 2-bit index word (pixel `i = y * 4 + x` in bits `2*i..2*i+2`).
    #[must_use]
    pub const fn indices(&self) -> u32 {
        u32::from_le_bytes([self.0[4], self.0[5], self.0[6], self.0[7]])
    }

    /// Returns a reference to the underlying 8-byte representation.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 8] {
        &self.0
    }
}

/// Encoding mode for BC1 blocks and images.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Bc1Mode {
    /// 4-color opaque mode (`c0 > c1`, or `c0 == c1` with all indices `0`).
    #[default]
    Opaque,
    /// 3-color + 1-bit punch-through transparency (`c0 <= c1`, `alpha < 128` mapped to index `3`).
    PunchThrough,
}

/// Errors returned by BC1 image encoding and decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Bc1Error {
    /// Image dimensions exceed [`MAX_IMAGE_DIM`] or overflow size arithmetic.
    BadDimensions,
    /// Input byte slice length does not match the expected RGBA8 or BC1 buffer length.
    BufferSizeMismatch,
    /// Image width or height is zero.
    ZeroSize,
}

impl fmt::Display for Bc1Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadDimensions => write!(
                f,
                "invalid BC1 image dimensions: must be at most {MAX_IMAGE_DIM} and fit in memory"
            ),
            Self::BufferSizeMismatch => {
                write!(f, "input buffer size does not match image dimensions")
            }
            Self::ZeroSize => write!(f, "image width and height must both be non-zero"),
        }
    }
}

impl std::error::Error for Bc1Error {}

/// Packs 8-bit `(r, g, b)` channels into RGB565 using exact nearest-integer rounding.
///
/// Since `255` is odd, `(v * max_q + 127) / 255` implements exact mathematical
/// rounding for every `v` in `0..=255` and is an exact inverse of [`rgb565_unpack`]
/// across all `65536` RGB565 values.
#[must_use]
pub const fn rgb565_pack(r: u8, g: u8, b: u8) -> u16 {
    let r5 = (r as u16 * 31 + 127) / 255;
    let g6 = (g as u16 * 63 + 127) / 255;
    let b5 = (b as u16 * 31 + 127) / 255;
    (r5 << 11) | (g6 << 5) | b5
}

/// Unpacks an RGB565 value into 8-bit `(r, g, b)` channels using bit replication.
#[must_use]
pub const fn rgb565_unpack(c: u16) -> (u8, u8, u8) {
    let r5 = ((c >> 11) & 0x1F) as u8;
    let g6 = ((c >> 5) & 0x3F) as u8;
    let b5 = (c & 0x1F) as u8;
    let r = (r5 << 3) | (r5 >> 2);
    let g = (g6 << 2) | (g6 >> 4);
    let b = (b5 << 3) | (b5 >> 2);
    (r, g, b)
}

/// Integer 2/3 + 1/3 interpolation `(2a + b + 1) / 3`.
#[inline]
const fn lerp_third(a: u8, b: u8) -> u8 {
    ((2 * a as u16 + b as u16 + 1) / 3) as u8
}

/// Integer 1/2 + 1/2 midpoint `(a + b) / 2`.
#[inline]
const fn lerp_half(a: u8, b: u8) -> u8 {
    ((a as u16 + b as u16) / 2) as u8
}

/// Builds the exact 4-entry BC1 color palette for endpoints `(c0, c1)`.
#[inline]
const fn decode_palette(c0: u16, c1: u16) -> [Rgba8; 4] {
    let (r0, g0, b0) = rgb565_unpack(c0);
    let (r1, g1, b1) = rgb565_unpack(c1);
    let p0 = Rgba8::rgb(r0, g0, b0);
    let p1 = Rgba8::rgb(r1, g1, b1);

    if c0 > c1 {
        let p2 = Rgba8::rgb(lerp_third(r0, r1), lerp_third(g0, g1), lerp_third(b0, b1));
        let p3 = Rgba8::rgb(lerp_third(r1, r0), lerp_third(g1, g0), lerp_third(b1, b0));
        [p0, p1, p2, p3]
    } else {
        let p2 = Rgba8::rgb(lerp_half(r0, r1), lerp_half(g0, g1), lerp_half(b0, b1));
        let p3 = Rgba8::new(0, 0, 0, 0);
        [p0, p1, p2, p3]
    }
}

/// Decodes a single 8-byte [`Bc1Block`] into 16 row-major [`Rgba8`] texels.
///
/// - When `c0 > c1`, uses the 4-color opaque palette with `(2a + b + 1) / 3` interpolation.
/// - When `c0 <= c1`, uses the 3-color palette (`c0`, `c1`, `(c0 + c1) / 2`) plus
///   transparent black `(0, 0, 0, 0)` at index `3`.
#[must_use]
pub fn decode_block(block: &Bc1Block) -> [Rgba8; 16] {
    let palette = decode_palette(block.c0(), block.c1());
    let bits = block.indices();
    let mut out = [Rgba8::default(); 16];
    for (i, pixel) in out.iter_mut().enumerate() {
        let idx = ((bits >> (2 * i)) & 0b11) as usize;
        *pixel = palette[idx];
    }
    out
}

/// Exact integer squared RGB Euclidean distance.
#[inline]
const fn rgb_dist_sq(a: Rgba8, b: Rgba8) -> u32 {
    let dr = a.r as i32 - b.r as i32;
    let dg = a.g as i32 - b.g as i32;
    let db = a.b as i32 - b.b as i32;
    (dr * dr + dg * dg + db * db) as u32
}

/// Deterministic algebraic 3×3 symmetric Jacobi eigensolver returning the top two
/// unit eigenvectors ordered by descending eigenvalue.
///
/// Uses only IEEE-754 basic arithmetic and `sqrt` (no transcendental libm calls)
/// for cross-platform bit-for-bit determinism.
fn top_two_eigenvectors_3x3(mut a: [[f64; 3]; 3]) -> ([f64; 3], [f64; 3]) {
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    const PAIRS: [(usize, usize); 3] = [(0, 1), (0, 2), (1, 2)];

    for _ in 0..JACOBI_SWEEPS {
        for &(p, q) in &PAIRS {
            let apq = a[p][q];
            if apq.abs() <= 1e-18 {
                continue;
            }
            let tau = (a[q][q] - a[p][p]) / (2.0 * apq);
            let t = if tau >= 0.0 {
                1.0 / (tau + (1.0 + tau * tau).sqrt())
            } else {
                -1.0 / (-tau + (1.0 + tau * tau).sqrt())
            };
            let c = 1.0 / (1.0 + t * t).sqrt();
            let s = t * c;

            let app = a[p][p];
            let aqq = a[q][q];
            a[p][p] = app - t * apq;
            a[q][q] = aqq + t * apq;
            a[p][q] = 0.0;
            a[q][p] = 0.0;

            for r in 0..3 {
                if r != p && r != q {
                    let arp = a[r][p];
                    let arq = a[r][q];
                    a[r][p] = c * arp - s * arq;
                    a[p][r] = a[r][p];
                    a[r][q] = s * arp + c * arq;
                    a[q][r] = a[r][q];
                }
            }

            for row in &mut v {
                let vrp = row[p];
                let vrq = row[q];
                row[p] = c * vrp - s * vrq;
                row[q] = s * vrp + c * vrq;
            }
        }
    }

    // Order column indices by descending eigenvalue; ties break toward lower index.
    let mut order = [0usize, 1, 2];
    for i in 0..3 {
        for j in (i + 1)..3 {
            if a[order[j]][order[j]] > a[order[i]][order[i]] {
                order.swap(i, j);
            }
        }
    }

    let extract = |col: usize, fallback: [f64; 3]| -> [f64; 3] {
        let mut vec = [v[0][col], v[1][col], v[2][col]];
        let norm = (vec[0] * vec[0] + vec[1] * vec[1] + vec[2] * vec[2]).sqrt();
        if norm > 0.0 && norm.is_finite() {
            vec[0] /= norm;
            vec[1] /= norm;
            vec[2] /= norm;
        } else {
            return fallback;
        }

        // Canonicalize sign deterministically using the component of largest magnitude.
        let mut max_idx = 0usize;
        let mut max_abs = vec[0].abs();
        for (i, &val) in vec.iter().enumerate().skip(1) {
            if val.abs() > max_abs {
                max_abs = val.abs();
                max_idx = i;
            }
        }
        if vec[max_idx] < 0.0 {
            vec[0] = -vec[0];
            vec[1] = -vec[1];
            vec[2] = -vec[2];
        }
        vec
    };

    (
        extract(order[0], [1.0, 0.0, 0.0]),
        extract(order[1], [0.0, 1.0, 0.0]),
    )
}

/// Maps a luminance-weighted direction back to a unit RGB direction.
fn weighted_to_rgb_axis(
    weighted: [f64; 3],
    sr: f64,
    sg: f64,
    sb: f64,
    fallback: [f64; 3],
) -> [f64; 3] {
    let raw = [weighted[0] / sr, weighted[1] / sg, weighted[2] / sb];
    let norm = (raw[0] * raw[0] + raw[1] * raw[1] + raw[2] * raw[2]).sqrt();
    if norm > 0.0 && norm.is_finite() {
        [raw[0] / norm, raw[1] / norm, raw[2] / norm]
    } else {
        fallback
    }
}

/// Computes the deterministic luminance-weighted primary and secondary axes in RGB
/// space, the primary weighted eigenvector, and the RGB mean of active pixels.
fn luminance_principal_axes(
    pixels: &[Rgba8; 16],
    active: &[bool; 16],
    active_count: usize,
) -> ([f64; 3], [f64; 3], [f64; 3], [f64; 3]) {
    let n = active_count as i64;
    let mut sum_r = 0i64;
    let mut sum_g = 0i64;
    let mut sum_b = 0i64;
    for i in 0..16 {
        if active[i] {
            sum_r += i64::from(pixels[i].r);
            sum_g += i64::from(pixels[i].g);
            sum_b += i64::from(pixels[i].b);
        }
    }
    let n_f = active_count as f64;
    let mean = [sum_r as f64 / n_f, sum_g as f64 / n_f, sum_b as f64 / n_f];

    let sr = LUMA_R.sqrt();
    let sg = LUMA_G.sqrt();
    let sb = LUMA_B.sqrt();

    // Exact integer-centered residuals scaled by n avoid floating-point cancellation.
    let mut cov = [[0.0f64; 3]; 3];
    for i in 0..16 {
        if active[i] {
            let dr = (n * i64::from(pixels[i].r) - sum_r) as f64 * sr;
            let dg = (n * i64::from(pixels[i].g) - sum_g) as f64 * sg;
            let db = (n * i64::from(pixels[i].b) - sum_b) as f64 * sb;
            let d = [dr, dg, db];
            for r in 0..3 {
                for c in 0..3 {
                    cov[r][c] += d[r] * d[c];
                }
            }
        }
    }

    let (w_primary, w_secondary) = top_two_eigenvectors_3x3(cov);
    let rgb_primary = weighted_to_rgb_axis(w_primary, sr, sg, sb, [1.0, 0.0, 0.0]);
    let rgb_secondary = weighted_to_rgb_axis(w_secondary, sr, sg, sb, [0.0, 1.0, 0.0]);

    (rgb_primary, rgb_secondary, w_primary, mean)
}

/// Evaluates a candidate endpoint pair `(raw_c0, raw_c1)` under `mode`, enforcing
/// canonical endpoint ordering and nearest-index assignment with ties going to
/// the lower index. Returns `(encoded_block, total_rgb_sse)`.
fn evaluate_candidate(
    raw_c0: u16,
    raw_c1: u16,
    pixels: &[Rgba8; 16],
    mode: Bc1Mode,
) -> (Bc1Block, u64) {
    match mode {
        Bc1Mode::Opaque => {
            if raw_c0 == raw_c1 {
                let palette = decode_palette(raw_c0, raw_c1);
                let mut sse = 0u64;
                for &px in pixels {
                    sse += u64::from(rgb_dist_sq(px, palette[0]));
                }
                return (Bc1Block::from_parts(raw_c0, raw_c1, 0), sse);
            }

            let (c0, c1) = if raw_c0 > raw_c1 {
                (raw_c0, raw_c1)
            } else {
                (raw_c1, raw_c0)
            };
            let palette = decode_palette(c0, c1);
            let mut indices = 0u32;
            let mut sse = 0u64;
            for (i, &px) in pixels.iter().enumerate() {
                let mut best_idx = 0u32;
                let mut best_dist = rgb_dist_sq(px, palette[0]);
                for (idx, &entry) in palette.iter().enumerate().skip(1) {
                    let dist = rgb_dist_sq(px, entry);
                    if dist < best_dist {
                        best_dist = dist;
                        best_idx = idx as u32;
                    }
                }
                indices |= best_idx << (2 * i);
                sse += u64::from(best_dist);
            }
            (Bc1Block::from_parts(c0, c1, indices), sse)
        }
        Bc1Mode::PunchThrough => {
            let (c0, c1) = if raw_c0 <= raw_c1 {
                (raw_c0, raw_c1)
            } else {
                (raw_c1, raw_c0)
            };
            let palette = decode_palette(c0, c1);
            let mut indices = 0u32;
            let mut sse = 0u64;
            for (i, &px) in pixels.iter().enumerate() {
                if px.a < 128 {
                    indices |= 3u32 << (2 * i);
                } else {
                    let mut best_idx = 0u32;
                    let mut best_dist = rgb_dist_sq(px, palette[0]);
                    for (idx, &entry) in palette.iter().enumerate().take(3).skip(1) {
                        let dist = rgb_dist_sq(px, entry);
                        if dist < best_dist {
                            best_dist = dist;
                            best_idx = idx as u32;
                        }
                    }
                    indices |= best_idx << (2 * i);
                    sse += u64::from(best_dist);
                }
            }
            (Bc1Block::from_parts(c0, c1, indices), sse)
        }
    }
}

/// Deterministic one-step closed-form least-squares endpoint refinement for the
/// current index assignment. Returns `Some((c0, c1))` if the 2×2 normal system
/// is non-singular.
fn refine_endpoints_lsq(
    block: &Bc1Block,
    pixels: &[Rgba8; 16],
    mode: Bc1Mode,
) -> Option<(u16, u16)> {
    let c0 = block.c0();
    let c1 = block.c1();
    if c0 == c1 {
        return None;
    }

    let indices = block.indices();
    let (scale, weights): (i64, [(i64, i64); 4]) = match mode {
        Bc1Mode::Opaque => (3, [(3, 0), (0, 3), (2, 1), (1, 2)]),
        Bc1Mode::PunchThrough => (2, [(2, 0), (0, 2), (1, 1), (0, 0)]),
    };

    let mut a00 = 0i64;
    let mut a01 = 0i64;
    let mut a11 = 0i64;
    let mut b0 = [0i64; 3];
    let mut b1 = [0i64; 3];

    for (i, &px) in pixels.iter().enumerate() {
        let idx = ((indices >> (2 * i)) & 0b11) as usize;
        if mode == Bc1Mode::PunchThrough && (px.a < 128 || idx == 3) {
            continue;
        }
        let (w0, w1) = weights[idx];
        a00 += w0 * w0;
        a01 += w0 * w1;
        a11 += w1 * w1;
        let rgb = [i64::from(px.r), i64::from(px.g), i64::from(px.b)];
        for ch in 0..3 {
            b0[ch] += w0 * scale * rgb[ch];
            b1[ch] += w1 * scale * rgb[ch];
        }
    }

    let det = a00 * a11 - a01 * a01;
    if det <= 0 {
        return None;
    }

    let det_f = det as f64;
    let mut e0 = [0u8; 3];
    let mut e1 = [0u8; 3];
    for ch in 0..3 {
        let v0 = ((a11 * b0[ch] - a01 * b1[ch]) as f64 / det_f)
            .round()
            .clamp(0.0, 255.0) as u8;
        let v1 = ((a00 * b1[ch] - a01 * b0[ch]) as f64 / det_f)
            .round()
            .clamp(0.0, 255.0) as u8;
        e0[ch] = v0;
        e1[ch] = v1;
    }

    Some((
        rgb565_pack(e0[0], e0[1], e0[2]),
        rgb565_pack(e1[0], e1[1], e1[2]),
    ))
}

/// Packs an `[f64; 3]` RGB triple (clamped to `[0, 255]` and rounded) into RGB565.
#[inline]
fn pack_f64_rgb(rgb: [f64; 3]) -> u16 {
    let r = rgb[0].round().clamp(0.0, 255.0) as u8;
    let g = rgb[1].round().clamp(0.0, 255.0) as u8;
    let b = rgb[2].round().clamp(0.0, 255.0) as u8;
    rgb565_pack(r, g, b)
}

/// Encodes a 4×4 [`Rgba8`] block into an 8-byte [`Bc1Block`] deterministically.
///
/// Endpoints are derived from the active-pixel bounding box inset and oriented along
/// the luminance-weighted principal axis, combined with principal-axis extrema and
/// a deterministic least-squares refinement step. Each texel receives the nearest
/// palette index with ties broken toward the lower index.
///
/// - [`Bc1Mode::Opaque`]: enforces `c0 > c1` (swapping endpoints when needed); if both
///   endpoints quantize to the same RGB565 value (`c0 == c1`), emits all index `0`.
/// - [`Bc1Mode::PunchThrough`]: enforces `c0 <= c1` and maps texels with `alpha < 128`
///   to index `3` (transparent black).
#[must_use]
pub fn encode_block(pixels: &[Rgba8; 16], mode: Bc1Mode) -> Bc1Block {
    let mut active = [false; 16];
    let mut active_count = 0usize;
    let mut min_rgb = [255u8; 3];
    let mut max_rgb = [0u8; 3];

    for (i, &px) in pixels.iter().enumerate() {
        let is_active = match mode {
            Bc1Mode::Opaque => true,
            Bc1Mode::PunchThrough => px.a >= 128,
        };
        if is_active {
            active[i] = true;
            active_count += 1;
            min_rgb[0] = min_rgb[0].min(px.r);
            min_rgb[1] = min_rgb[1].min(px.g);
            min_rgb[2] = min_rgb[2].min(px.b);
            max_rgb[0] = max_rgb[0].max(px.r);
            max_rgb[1] = max_rgb[1].max(px.g);
            max_rgb[2] = max_rgb[2].max(px.b);
        }
    }

    // All pixels transparent in PunchThrough mode.
    if active_count == 0 {
        return Bc1Block::from_parts(0, 0, 0xFFFF_FFFF);
    }

    // Solid active color: exact 565 round-trip.
    if min_rgb == max_rgb {
        let c = rgb565_pack(min_rgb[0], min_rgb[1], min_rgb[2]);
        let (block, _) = evaluate_candidate(c, c, pixels, mode);
        return block;
    }

    let (rgb_axis, rgb_axis2, weighted_dir, mean) =
        luminance_principal_axes(pixels, &active, active_count);

    // Candidate 1: 1/16 inset bounding-box corners oriented along the principal axis.
    let mut inset_a = [0u8; 3];
    let mut inset_b = [0u8; 3];
    // Candidate 2: un-inset bounding-box corners oriented along the principal axis.
    let mut bbox_a = [0u8; 3];
    let mut bbox_b = [0u8; 3];
    for ch in 0..3 {
        let inset = (max_rgb[ch] - min_rgb[ch]) >> 4;
        let lo = min_rgb[ch] + inset;
        let hi = max_rgb[ch] - inset;
        if rgb_axis[ch] >= 0.0 {
            inset_a[ch] = lo;
            inset_b[ch] = hi;
            bbox_a[ch] = min_rgb[ch];
            bbox_b[ch] = max_rgb[ch];
        } else {
            inset_a[ch] = hi;
            inset_b[ch] = lo;
            bbox_a[ch] = max_rgb[ch];
            bbox_b[ch] = min_rgb[ch];
        }
    }

    // Candidate 3 & 4: extreme active pixels along the luminance-weighted principal axis
    // (un-inset guarantees exact endpoints on any 2-color block; inset improves smooth gradients).
    let wr = LUMA_R.sqrt() * weighted_dir[0];
    let wg = LUMA_G.sqrt() * weighted_dir[1];
    let wb = LUMA_B.sqrt() * weighted_dir[2];

    let mut min_proj = f64::INFINITY;
    let mut max_proj = f64::NEG_INFINITY;
    let mut min_px = pixels[0];
    let mut max_px = pixels[0];
    let mut min_t1 = f64::INFINITY;
    let mut max_t1 = f64::NEG_INFINITY;
    let mut min_t2 = f64::INFINITY;
    let mut max_t2 = f64::NEG_INFINITY;

    for (i, &px) in pixels.iter().enumerate() {
        if !active[i] {
            continue;
        }
        let proj = wr * f64::from(px.r) + wg * f64::from(px.g) + wb * f64::from(px.b);
        if proj < min_proj {
            min_proj = proj;
            min_px = px;
        }
        if proj > max_proj {
            max_proj = proj;
            max_px = px;
        }
        let dr = f64::from(px.r) - mean[0];
        let dg = f64::from(px.g) - mean[1];
        let db = f64::from(px.b) - mean[2];
        let t1 = dr * rgb_axis[0] + dg * rgb_axis[1] + db * rgb_axis[2];
        if t1 < min_t1 {
            min_t1 = t1;
        }
        if t1 > max_t1 {
            max_t1 = t1;
        }
        let t2 = dr * rgb_axis2[0] + dg * rgb_axis2[1] + db * rgb_axis2[2];
        if t2 < min_t2 {
            min_t2 = t2;
        }
        if t2 > max_t2 {
            max_t2 = t2;
        }
    }

    let p0 = [
        f64::from(min_px.r),
        f64::from(min_px.g),
        f64::from(min_px.b),
    ];
    let p1 = [
        f64::from(max_px.r),
        f64::from(max_px.g),
        f64::from(max_px.b),
    ];
    let seg_inset_a = [
        p0[0] + (p1[0] - p0[0]) / 16.0,
        p0[1] + (p1[1] - p0[1]) / 16.0,
        p0[2] + (p1[2] - p0[2]) / 16.0,
    ];
    let seg_inset_b = [
        p1[0] - (p1[0] - p0[0]) / 16.0,
        p1[1] - (p1[1] - p0[1]) / 16.0,
        p1[2] - (p1[2] - p0[2]) / 16.0,
    ];

    let line_endpoints = |axis: [f64; 3], t_min: f64, t_max: f64, inset_frac: f64| -> (u16, u16) {
        let dt = (t_max - t_min) * inset_frac;
        let a = [
            mean[0] + (t_min + dt) * axis[0],
            mean[1] + (t_min + dt) * axis[1],
            mean[2] + (t_min + dt) * axis[2],
        ];
        let b = [
            mean[0] + (t_max - dt) * axis[0],
            mean[1] + (t_max - dt) * axis[1],
            mean[2] + (t_max - dt) * axis[2],
        ];
        (pack_f64_rgb(a), pack_f64_rgb(b))
    };

    let candidates = [
        (
            rgb565_pack(inset_a[0], inset_a[1], inset_a[2]),
            rgb565_pack(inset_b[0], inset_b[1], inset_b[2]),
        ),
        (
            rgb565_pack(bbox_a[0], bbox_a[1], bbox_a[2]),
            rgb565_pack(bbox_b[0], bbox_b[1], bbox_b[2]),
        ),
        (
            rgb565_pack(min_px.r, min_px.g, min_px.b),
            rgb565_pack(max_px.r, max_px.g, max_px.b),
        ),
        (pack_f64_rgb(seg_inset_a), pack_f64_rgb(seg_inset_b)),
        line_endpoints(rgb_axis, min_t1, max_t1, 1.0 / 16.0),
        line_endpoints(rgb_axis, min_t1, max_t1, 0.0),
        line_endpoints(rgb_axis2, min_t2, max_t2, 0.0),
    ];

    let (mut best_block, mut best_sse) =
        evaluate_candidate(candidates[0].0, candidates[0].1, pixels, mode);
    for &(c0, c1) in &candidates[1..] {
        let (cand_block, cand_sse) = evaluate_candidate(c0, c1, pixels, mode);
        if cand_sse < best_sse {
            best_block = cand_block;
            best_sse = cand_sse;
        }
    }

    // Deterministic one-step least-squares refinement (accepted only on strict SSE improvement).
    if let Some((ref_c0, ref_c1)) = refine_endpoints_lsq(&best_block, pixels, mode) {
        let (ref_block, ref_sse) = evaluate_candidate(ref_c0, ref_c1, pixels, mode);
        if ref_sse < best_sse {
            best_block = ref_block;
        }
    }

    best_block
}

/// Validates image dimensions and returns `(w_usize, h_usize, blocks_x, blocks_y, rgba_len, bc1_len)`.
fn validate_image_dims(
    w: u32,
    h: u32,
) -> Result<(usize, usize, usize, usize, usize, usize), Bc1Error> {
    if w == 0 || h == 0 {
        return Err(Bc1Error::ZeroSize);
    }
    if w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        return Err(Bc1Error::BadDimensions);
    }
    let w_usize = usize::try_from(w).map_err(|_| Bc1Error::BadDimensions)?;
    let h_usize = usize::try_from(h).map_err(|_| Bc1Error::BadDimensions)?;
    let rgba_len = w_usize
        .checked_mul(h_usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(Bc1Error::BadDimensions)?;
    let blocks_x = w_usize.div_ceil(4);
    let blocks_y = h_usize.div_ceil(4);
    let bc1_len = blocks_x
        .checked_mul(blocks_y)
        .and_then(|n| n.checked_mul(8))
        .ok_or(Bc1Error::BadDimensions)?;
    Ok((w_usize, h_usize, blocks_x, blocks_y, rgba_len, bc1_len))
}

/// Encodes a tightly packed RGBA8 image (`w * h * 4` bytes) into BC1 blocks.
///
/// Images whose dimensions are not multiples of 4 are padded to the next multiple
/// of 4 by clamping edge pixel coordinates (`x.min(w - 1)`, `y.min(h - 1)`).
pub fn encode_image(w: u32, h: u32, rgba: &[u8], mode: Bc1Mode) -> Result<Vec<u8>, Bc1Error> {
    let (w_usize, h_usize, blocks_x, blocks_y, expected_rgba_len, bc1_len) =
        validate_image_dims(w, h)?;
    if rgba.len() != expected_rgba_len {
        return Err(Bc1Error::BufferSizeMismatch);
    }

    let mut out = Vec::with_capacity(bc1_len);
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let mut block_pixels = [Rgba8::default(); 16];
            for py in 0..4 {
                let src_y = (by * 4 + py).min(h_usize - 1);
                for px in 0..4 {
                    let src_x = (bx * 4 + px).min(w_usize - 1);
                    let off = (src_y * w_usize + src_x) * 4;
                    block_pixels[py * 4 + px] =
                        Rgba8::new(rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]);
                }
            }
            let block = encode_block(&block_pixels, mode);
            out.extend_from_slice(&block.0);
        }
    }

    Ok(out)
}

/// Decodes a tightly packed BC1 image (`ceil(w/4) * ceil(h/4) * 8` bytes) into
/// a tightly packed RGBA8 buffer (`w * h * 4` bytes).
pub fn decode_image(w: u32, h: u32, data: &[u8]) -> Result<Vec<u8>, Bc1Error> {
    let (w_usize, h_usize, blocks_x, blocks_y, rgba_len, expected_bc1_len) =
        validate_image_dims(w, h)?;
    if data.len() != expected_bc1_len {
        return Err(Bc1Error::BufferSizeMismatch);
    }

    let mut out = vec![0u8; rgba_len];
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let b_off = (by * blocks_x + bx) * 8;
            let mut raw = [0u8; 8];
            raw.copy_from_slice(&data[b_off..b_off + 8]);
            let decoded = decode_block(&Bc1Block(raw));
            for py in 0..4 {
                let dst_y = by * 4 + py;
                if dst_y >= h_usize {
                    break;
                }
                for px in 0..4 {
                    let dst_x = bx * 4 + px;
                    if dst_x >= w_usize {
                        break;
                    }
                    let off = (dst_y * w_usize + dst_x) * 4;
                    let p = decoded[py * 4 + px];
                    out[off] = p.r;
                    out[off + 1] = p.g;
                    out[off + 2] = p.b;
                    out[off + 3] = p.a;
                }
            }
        }
    }

    Ok(out)
}
