//! Compresses pictures with all their smaller sizes.

use crate::file::Ready;
use crate::one;
use crate::read::Blocks;
use std::borrow::Cow;
use std::sync::LazyLock;
use threads::Pool;
use threads::prelude::*;

/// How much work goes into a picture. It only makes a difference for BC7, which can say the same in
/// many ways.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Care {
    /// For somebody who waits. Loses one or two decibels more.
    Quick,
    /// Takes two to nine times as long.
    Good,
}

impl Care {
    pub(crate) const fn flags(self) -> u32 {
        match self {
            Self::Quick => ctt_bc7f::bindings::cPackBC7FlagDefaultFaster,
            // Tries everything that is worked out rather than searched for.
            Self::Good => ctt_bc7f::bindings::cPackBC7FlagDefaultPartiallyAnalytical,
        }
    }
}

/// What a picture is for, which decides how it is compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Kind {
    /// Colours in sRGB, and how much is there. BC7.
    Color = 0,
    /// Up to four numbers that have nothing to do with each other. BC7.
    Numbers = 1,
    /// Only the first channel counts. BC4, half as large as the others.
    Single = 2,
    /// A normal map. BC5 with the first two channels. The third one is what makes the length 1.
    Relief = 3,
    /// Light without an upper limit. BC6H. See [`crate::pack_light`].
    Light = 4,
}

impl Kind {
    pub(crate) const ALL: [Self; 5] = [
        Self::Color,
        Self::Numbers,
        Self::Single,
        Self::Relief,
        Self::Light,
    ];

    /// Bytes for each 4 by 4 pixels.
    #[must_use]
    pub const fn block(self) -> usize {
        match self {
            Self::Single => 8,
            _ => 16,
        }
    }
}

/// A compressed picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packed {
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
    /// Whether more work would not make it any better.
    pub good: bool,
    /// The whole picture first, then half as wide and high each time, down to a single pixel.
    /// Every level is made of whole blocks, row by row.
    pub levels: Vec<Vec<u8>>,
}

impl Packed {
    /// Of all levels together.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.levels.iter().map(Vec::len).sum()
    }

    /// Without the sizes with a side longer than `most`. `None` if the rest is not one that would
    /// be compressed, see [`fits`].
    #[must_use]
    pub fn within(mut self, most: u32) -> Option<Self> {
        let mut gone = 0;
        while self.width.max(self.height) > most.max(1) {
            [self.width, self.height] = [self.width, self.height].map(|side| (side / 2).max(1));
            gone += 1;
        }
        if gone == 0 {
            return Some(self);
        }
        if gone >= self.levels.len() || !fits(self.width, self.height) {
            return None;
        }
        self.levels.drain(..gone);
        Some(self)
    }

    /// Its pixels where no side is longer than `most`, see [`Ready::small`].
    #[must_use]
    pub fn small(&self, most: u32) -> Option<(u32, u32, Vec<u8>)> {
        let size = |level: usize| [self.width, self.height].map(|side| (side >> level).max(1));
        let first = (0..self.levels.len()).find(|at| size(*at).iter().all(|v| *v <= most))?;
        let [width, height] = size(first);
        let part = Self {
            kind: self.kind,
            width,
            height,
            good: self.good,
            levels: vec![self.levels[first].clone()],
        };
        part.ready()?.small(most)
    }

    /// Its blocks for a graphics card. `None` for light, whose blocks only cards can read.
    #[must_use]
    pub fn ready(self) -> Option<Ready> {
        let blocks = match self.kind {
            Kind::Color | Kind::Numbers => Blocks::Bc7,
            Kind::Single => Blocks::Bc4 { signed: false },
            Kind::Relief => Blocks::Bc5 { signed: false },
            Kind::Light => return None,
        };
        Some(Ready {
            blocks,
            width: self.width,
            height: self.height,
            levels: self.levels,
        })
    }

    /// How many levels a picture has, and how many bytes each takes.
    pub(crate) fn sizes(
        kind: Kind,
        width: u32,
        height: u32,
    ) -> impl Iterator<Item = (u32, u32, usize)> {
        let count = match kind {
            // Its light is worked out from the largest one.
            Kind::Light => 1,
            _ => width.max(height).max(1).ilog2() + 1,
        };
        (0..count).map(move |level| {
            let [w, h] = [width, height].map(|side| (side >> level).max(1));
            let blocks = w.div_ceil(4) as usize * h.div_ceil(4) as usize;
            (w, h, blocks * kind.block())
        })
    }
}

/// Whether a picture of this size can be compressed, and is large enough for that to be worth
/// anything. Graphics cards ask for sides that are multiples of 4.
#[must_use]
pub const fn fits(width: u32, height: u32) -> bool {
    width.is_multiple_of(4) && height.is_multiple_of(4) && width as u64 * height as u64 >= 64 * 64
}

/// Compresses a picture of four bytes for each pixel, top row first. [`Care::Quick`] does that
/// in the pool that this thread is for. The rest has time and stays here.
///
/// # Panics
/// If `rgba` is not as long as the size says, or the size does not fit, see [`fits`].
#[must_use]
pub fn pack(width: u32, height: u32, rgba: &[u8], kind: Kind, care: Care) -> Packed {
    pack_on(care == Care::Quick, (width, height), rgba, kind, care)
}

/// The same on the calling thread alone, for somebody who has many pictures to compress and does so
/// on several threads already.
///
/// # Panics
/// Like [`pack`].
#[must_use]
pub fn pack_alone(size: (u32, u32), rgba: &[u8], kind: Kind, care: Care) -> Packed {
    pack_on(false, size, rgba, kind, care)
}

fn pack_on(
    shares: bool,
    (width, height): (u32, u32),
    rgba: &[u8],
    kind: Kind,
    care: Care,
) -> Packed {
    assert!(fits(width, height), "{width} by {height} pixels");
    assert_eq!(rgba.len(), width as usize * height as usize * 4);
    assert_ne!(kind, Kind::Light, "see pack_light");
    let whole = match kind {
        Kind::Relief => Cow::Owned(straightened_on(rgba, shares)),
        _ => Cow::Borrowed(rgba),
    };
    let mut pixels = vec![whole];
    let sizes: Vec<_> = Packed::sizes(kind, width, height).collect();
    for pair in sizes.windows(2) {
        let [(w, h, _), (to_w, to_h, _)] = [pair[0], pair[1]];
        let from = pixels.last().expect("the first one is there");
        let mut half = halved_on(
            from,
            [w as usize, h as usize],
            [to_w as usize, to_h as usize],
            kind,
            shares,
        );
        if kind == Kind::Relief {
            half = straightened_on(&half, shares);
        }
        pixels.push(Cow::Owned(half));
    }
    let mut levels: Vec<Vec<u8>> = sizes.iter().map(|(.., bytes)| vec![0; *bytes]).collect();
    let rows = levels
        .iter_mut()
        .zip(&sizes)
        .zip(&pixels)
        .flat_map(|((out, size), pixels)| {
            let [w, h] = [size.0, size.1].map(|side| side as usize);
            let line = w.div_ceil(4) * kind.block();
            out.chunks_exact_mut(line)
                .enumerate()
                .map(move |(y, out)| (y, out, [w, h], &pixels[..]))
        });
    // The first is somewhere to put the pixels of a row, and serves for the next one as well.
    let row = |cells: &mut Vec<u8>,
               (y, out, size, pixels): (usize, &mut [u8], [usize; 2], &[u8])| {
        let [w, h] = size;
        match kind {
            Kind::Color | Kind::Numbers => {
                gather(cells, pixels, size, y);
                ctt_bc7f::compress_blocks_into(cells, out, care.flags());
            }
            Kind::Single if w.is_multiple_of(4) && y * 4 + 3 < h => {
                let stride = w * 4;
                let base = y * 4 * stride;
                let r0 = &pixels[base..base + stride];
                let r1 = &pixels[base + stride..base + 2 * stride];
                let r2 = &pixels[base + 2 * stride..base + 3 * stride];
                let r3 = &pixels[base + 3 * stride..base + 4 * stride];
                one::compress_row_rgba_single(r0, r1, r2, r3, out.as_chunks_mut::<8>().0);
            }
            Kind::Relief if w.is_multiple_of(4) && y * 4 + 3 < h => {
                let stride = w * 4;
                let base = y * 4 * stride;
                let r0 = &pixels[base..base + stride];
                let r1 = &pixels[base + stride..base + 2 * stride];
                let r2 = &pixels[base + 2 * stride..base + 3 * stride];
                let r3 = &pixels[base + 3 * stride..base + 4 * stride];
                one::compress_row_rgba_relief(r0, r1, r2, r3, out.as_chunks_mut::<16>().0);
            }
            Kind::Single | Kind::Relief => {
                gather(cells, pixels, size, y);
                let halves = out.as_chunks_mut::<8>().0;
                let channels = kind.block() / 8;
                let cells = cells.as_chunks::<64>().0;
                for (halves, cell) in halves.chunks_exact_mut(channels).zip(cells) {
                    for (channel, half) in halves.iter_mut().enumerate() {
                        *half = one::compress(&std::array::from_fn(|at| cell[at * 4 + channel]));
                    }
                }
            }
            Kind::Light => {}
        }
    };
    if shares {
        let rows: Vec<_> = rows.collect();
        Pool::shared().run(|| rows.into_par_iter().for_each_init(Vec::new, row));
    } else {
        let mut cells = Vec::new();
        rows.for_each(|of| row(&mut cells, of));
    }
    Packed {
        kind,
        width,
        height,
        good: care == Care::Good || !matches!(kind, Kind::Color | Kind::Numbers),
        levels,
    }
}

/// The pixels of a row of blocks, one block after the other. What is beyond the edge is like the
/// pixels at the edge.
pub(crate) fn gather(cells: &mut Vec<u8>, pixels: &[u8], [w, h]: [usize; 2], row: usize) {
    let across = w.div_ceil(4);
    cells.resize(across * 64, 0);
    if w.is_multiple_of(4) && row * 4 + 3 < h {
        let stride = w * 4;
        let base = row * 4 * stride;
        let r0 = &pixels[base..base + stride];
        let r1 = &pixels[base + stride..base + 2 * stride];
        let r2 = &pixels[base + 2 * stride..base + 3 * stride];
        let r3 = &pixels[base + 3 * stride..base + 4 * stride];
        for (x, cell) in cells.as_chunks_mut::<64>().0.iter_mut().enumerate() {
            let s = x * 16;
            cell[0..16].copy_from_slice(&r0[s..s + 16]);
            cell[16..32].copy_from_slice(&r1[s..s + 16]);
            cell[32..48].copy_from_slice(&r2[s..s + 16]);
            cell[48..64].copy_from_slice(&r3[s..s + 16]);
        }
        return;
    }
    for y in 0..4 {
        let line = &pixels[(row * 4 + y).min(h - 1) * w * 4..][..w * 4];
        for (x, cell) in cells.as_chunks_mut::<64>().0.iter_mut().enumerate() {
            let to = &mut cell[y * 16..y * 16 + 16];
            if let Some(from) = line.get(x * 16..x * 16 + 16) {
                to.copy_from_slice(from);
            } else {
                for (i, pixel) in to.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let at = (x * 4 + i).min(w - 1) * 4;
                    pixel.copy_from_slice(&line[at..at + 4]);
                }
            }
        }
    }
}

/// Steps between dark and light when going back to sRGB, more than enough for 8 bits.
const FINE: usize = 1 << 14;

struct Tables {
    linear: [f32; 256],
    /// `linear[v] * ((FINE - 1) as f32 * 0.25)` for exact 2x2 sRGB box averaging.
    linear_q: [f32; 256],
    srgb: Vec<u8>,
}

static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    let linear_fn = |v: usize| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let srgb = |v: usize| {
        let v = v as f32 / (FINE - 1) as f32;
        let v = if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (v * 255.0 + 0.5) as u8
    };
    let linear: [f32; 256] = std::array::from_fn(linear_fn);
    let q_scale = (FINE - 1) as f32 * 0.25;
    let linear_q = linear.map(|v| v * q_scale);
    Tables {
        linear,
        linear_q,
        srgb: (0..FINE).map(srgb).collect(),
    }
});

/// A picture of four bytes for each pixel, halved until no side is longer than `most`. `None` if it
/// is small enough already.
#[must_use]
pub fn smaller(
    (mut width, mut height): (u32, u32),
    rgba: &[u8],
    most: u32,
    kind: Kind,
) -> Option<(u32, u32, Vec<u8>)> {
    let mut out: Option<Vec<u8>> = None;
    while width.max(height) > most.max(1) {
        let to = [width, height].map(|side| (side / 2).max(1));
        let sizes = [[width, height], to].map(|size| size.map(|side| side as usize));
        out = Some(halved_on(
            out.as_deref().unwrap_or(rgba),
            sizes[0],
            sizes[1],
            kind,
            true,
        ));
        [width, height] = to;
    }
    out.map(|rgba| (width, height, rgba))
}

/// The two pixels that one of a smaller picture lies between, and how near it is to the second.
fn between(from: usize, to: usize) -> Vec<(usize, usize, f32)> {
    let scale = from as f32 / to as f32;
    let pair = |x: usize| {
        let at = ((x as f32 + 0.5) * scale - 0.5).max(0.0);
        let first = (at as usize).min(from - 1);
        (first, (first + 1).min(from - 1), at - first as f32)
    };
    (0..to).map(pair).collect()
}

/// A picture at half the size, as a graphics card makes it: every pixel is what lies at its middle.
/// Colours are mixed as light.
#[cfg_attr(not(test), allow(dead_code))]
fn halved(from: &[u8], [w, h]: [usize; 2], [to_w, to_h]: [usize; 2], kind: Kind) -> Vec<u8> {
    halved_on(from, [w, h], [to_w, to_h], kind, false)
}

fn halved_on(
    from: &[u8],
    [w, h]: [usize; 2],
    [to_w, to_h]: [usize; 2],
    kind: Kind,
    shares: bool,
) -> Vec<u8> {
    if w == to_w * 2 && h == to_h * 2 {
        return halved_2x2(from, w, to_w, to_h, kind == Kind::Color, shares);
    }
    let tables = &*TABLES;
    let colored = kind == Kind::Color;
    let columns = between(w, to_w);
    let rows_map = between(h, to_h);
    let mut out = vec![0_u8; to_w * to_h * 4];
    let texels = from.as_chunks::<4>().0;
    let do_row = |(dst_row, &(above, below, down)): (&mut [u8], &(usize, usize, f32))| {
        let row0 = &texels[above * w..(above + 1) * w];
        let row1 = &texels[below * w..(below + 1) * w];
        let dst = dst_row.as_chunks_mut::<4>().0;
        if colored {
            let lin = &tables.linear;
            let srgb = &tables.srgb;
            let fine = (FINE - 1) as f32;
            for (out_px, &(left, right, across)) in dst.iter_mut().zip(&columns) {
                let p00 = row0[left];
                let p01 = row0[right];
                let p10 = row1[left];
                let p11 = row1[right];
                let mix = |c: usize| {
                    let a0 = lin[usize::from(p00[c])];
                    let a = a0 + (lin[usize::from(p01[c])] - a0) * across;
                    let b0 = lin[usize::from(p10[c])];
                    let b = b0 + (lin[usize::from(p11[c])] - b0) * across;
                    let v = a + (b - a) * down;
                    srgb[(v * fine + 0.5) as usize]
                };
                let a0 = f32::from(p00[3]);
                let a = a0 + (f32::from(p01[3]) - a0) * across;
                let b0 = f32::from(p10[3]);
                let b = b0 + (f32::from(p11[3]) - b0) * across;
                let alpha = a + (b - a) * down;
                *out_px = [mix(0), mix(1), mix(2), (alpha + 0.5) as u8];
            }
        } else {
            for (out_px, &(left, right, across)) in dst.iter_mut().zip(&columns) {
                let p00 = row0[left];
                let p01 = row0[right];
                let p10 = row1[left];
                let p11 = row1[right];
                *out_px = std::array::from_fn(|c| {
                    let a0 = f32::from(p00[c]);
                    let a = a0 + (f32::from(p01[c]) - a0) * across;
                    let b0 = f32::from(p10[c]);
                    let b = b0 + (f32::from(p11[c]) - b0) * across;
                    (a + (b - a) * down + 0.5) as u8
                });
            }
        }
    };
    if shares && to_w * to_h >= 16_384 {
        Pool::shared().run(|| {
            out.par_chunks_exact_mut(to_w * 4)
                .zip(rows_map.par_iter())
                .for_each(do_row);
        });
    } else {
        out.chunks_exact_mut(to_w * 4)
            .zip(rows_map.iter())
            .for_each(do_row);
    }
    out
}

/// Fast path when each output pixel is the exact 2x2 average of four input pixels.
fn halved_2x2(
    from: &[u8],
    w: usize,
    to_w: usize,
    to_h: usize,
    colored: bool,
    shares: bool,
) -> Vec<u8> {
    let mut out = vec![0_u8; to_w * to_h * 4];
    let src_stride = w * 4;
    let dst_stride = to_w * 4;
    let use_avx2 = !colored && has_avx2();
    let tables = if colored { Some(&*TABLES) } else { None };
    let process_band = |y0: usize, dst_band: &mut [u8]| {
        for (dy, dst_row) in dst_band.chunks_exact_mut(dst_stride).enumerate() {
            let sy = (y0 + dy) * 2;
            let r0 = &from[sy * src_stride..(sy + 1) * src_stride];
            let r1 = &from[(sy + 1) * src_stride..(sy + 2) * src_stride];
            if let Some(tables) = tables {
                halved_2x2_srgb_row(r0, r1, dst_row, &tables.linear_q, &tables.srgb);
            } else if use_avx2 {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: `has_avx2()` checked `is_x86_feature_detected!("avx2")`.
                unsafe {
                    halved_2x2_linear_row_avx2(r0, r1, dst_row);
                }
            } else {
                halved_2x2_linear_row_scalar(r0, r1, dst_row);
            }
        }
    };
    if shares && to_w * to_h >= 16_384 && to_h >= 16 {
        let band_rows = (to_h / 16).clamp(8, 32);
        let band_bytes = band_rows * dst_stride;
        Pool::shared().run(|| {
            out.par_chunks_mut(band_bytes)
                .enumerate()
                .for_each(|(band, dst)| process_band(band * band_rows, dst));
        });
    } else {
        process_band(0, &mut out);
    }
    out
}

#[inline]
fn halved_2x2_srgb_row(r0: &[u8], r1: &[u8], dst: &mut [u8], lq: &[f32; 256], srgb: &[u8]) {
    for ((a, b), out) in r0
        .as_chunks::<8>()
        .0
        .iter()
        .zip(r1.as_chunks::<8>().0)
        .zip(dst.as_chunks_mut::<4>().0)
    {
        let r = lq[usize::from(a[0])]
            + lq[usize::from(a[4])]
            + lq[usize::from(b[0])]
            + lq[usize::from(b[4])];
        let g = lq[usize::from(a[1])]
            + lq[usize::from(a[5])]
            + lq[usize::from(b[1])]
            + lq[usize::from(b[5])];
        let bl = lq[usize::from(a[2])]
            + lq[usize::from(a[6])]
            + lq[usize::from(b[2])]
            + lq[usize::from(b[6])];
        let alpha =
            (u16::from(a[3]) + u16::from(a[7]) + u16::from(b[3]) + u16::from(b[7]) + 2) >> 2;
        out[0] = srgb[(r + 0.5) as usize];
        out[1] = srgb[(g + 0.5) as usize];
        out[2] = srgb[(bl + 0.5) as usize];
        out[3] = alpha as u8;
    }
}

#[inline]
fn halved_2x2_linear_row_scalar(r0: &[u8], r1: &[u8], dst: &mut [u8]) {
    for ((a, b), out) in r0
        .as_chunks::<8>()
        .0
        .iter()
        .zip(r1.as_chunks::<8>().0)
        .zip(dst.as_chunks_mut::<4>().0)
    {
        for c in 0..4 {
            out[c] = ((u16::from(a[c])
                + u16::from(a[c + 4])
                + u16::from(b[c])
                + u16::from(b[c + 4])
                + 2)
                >> 2) as u8;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn halved_2x2_linear_row_avx2(r0: &[u8], r1: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::*;
    let out_px = dst.len() / 4;
    let vec_px = out_px & !3;
    let zero = _mm256_setzero_si256();
    let two = _mm256_set1_epi16(2);
    let mut x = 0_usize;
    while x < vec_px {
        let src_off = x * 8;
        let dst_off = x * 4;
        // SAFETY: `x + 4 <= out_px` implies `src_off + 32 <= r0.len().min(r1.len())`
        // and `dst_off + 16 <= dst.len()`.
        unsafe {
            let v0 = _mm256_loadu_si256(r0.as_ptr().add(src_off).cast());
            let v1 = _mm256_loadu_si256(r1.as_ptr().add(src_off).cast());
            let s0 = _mm256_shuffle_epi32::<0xD8>(v0);
            let s1 = _mm256_shuffle_epi32::<0xD8>(v1);
            let r0_e = _mm256_unpacklo_epi8(s0, zero);
            let r0_o = _mm256_unpackhi_epi8(s0, zero);
            let r1_e = _mm256_unpacklo_epi8(s1, zero);
            let r1_o = _mm256_unpackhi_epi8(s1, zero);
            let sum = _mm256_add_epi16(
                _mm256_add_epi16(_mm256_add_epi16(r0_e, r0_o), _mm256_add_epi16(r1_e, r1_o)),
                two,
            );
            let avg = _mm256_srli_epi16::<2>(sum);
            let packed = _mm256_packus_epi16(avg, zero);
            let compacted = _mm256_permute4x64_epi64::<0b00_00_10_00>(packed);
            _mm_storeu_si128(
                dst.as_mut_ptr().add(dst_off).cast(),
                _mm256_castsi256_si128(compacted),
            );
        }
        x += 4;
    }
    if x < out_px {
        halved_2x2_linear_row_scalar(&r0[x * 8..], &r1[x * 8..], &mut dst[x * 4..]);
    }
}

#[inline]
fn has_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// A normal map whose normals all have the length 1, because only two of their three numbers are
/// kept. 128 stands for zero. Many normal maps have only two numbers from the start, and then blue is
/// empty.
#[cfg_attr(not(test), allow(dead_code))]
fn straightened(rgba: &[u8]) -> Vec<u8> {
    straightened_on(rgba, false)
}

fn straightened_on(rgba: &[u8], shares: bool) -> Vec<u8> {
    let mut out = vec![0_u8; rgba.len()];
    let use_avx2 = has_avx2();
    let do_chunk = |(src, dst): (&[u8], &mut [u8])| {
        if use_avx2 {
            #[cfg(target_arch = "x86_64")]
            // SAFETY: `has_avx2()` checked `is_x86_feature_detected!("avx2")`.
            unsafe {
                straightened_slice_avx2(src, dst);
            }
        } else {
            straightened_slice_scalar(src, dst);
        }
    };
    if shares && rgba.len() >= 65_536 {
        const CHUNK: usize = 65_536;
        Pool::shared().run(|| {
            rgba.par_chunks(CHUNK)
                .zip(out.par_chunks_mut(CHUNK))
                .for_each(do_chunk);
        });
    } else {
        do_chunk((rgba, &mut out));
    }
    out
}

fn straightened_slice_scalar(src: &[u8], dst: &mut [u8]) {
    for (&[x, y, z, _], out) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0)
    {
        let [x, y, z] = [x, y, z].map(|v| (f32::from(v) - 128.0) / 127.0);
        // Nothing looks away from where it is, so a third number like that says nothing.
        let z = if z > 0.0 {
            z
        } else {
            (1.0 - x * x - y * y).max(1e-6).sqrt()
        };
        let scale = 127.0 / (x * x + y * y + z * z).sqrt();
        out[0] = (x * scale + 128.5) as u8;
        out[1] = (y * scale + 128.5) as u8;
        out[2] = (z * scale + 128.5) as u8;
        out[3] = 255;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn straightened_slice_avx2(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::*;
    let len = src.len().min(dst.len());
    let vec_bytes = len & !31;
    let mask = _mm256_set1_epi32(0xFF);
    let alpha_mask = _mm256_set1_epi32(-0x0100_0000_i32); // 0xFF00_0000
    let c128 = _mm256_set1_ps(128.0);
    let c127 = _mm256_set1_ps(127.0);
    let c128_5 = _mm256_set1_ps(128.5);
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let eps = _mm256_set1_ps(1e-6);
    let mut off = 0_usize;
    while off < vec_bytes {
        // SAFETY: `off + 32 <= vec_bytes <= len`, so both 32-byte unaligned load and store are in bounds.
        unsafe {
            let px = _mm256_loadu_si256(src.as_ptr().add(off).cast());
            let rx = _mm256_cvtepi32_ps(_mm256_and_si256(px, mask));
            let gy = _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32::<8>(px), mask));
            let bz = _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32::<16>(px), mask));
            let x = _mm256_div_ps(_mm256_sub_ps(rx, c128), c127);
            let y = _mm256_div_ps(_mm256_sub_ps(gy, c128), c127);
            let mut z = _mm256_div_ps(_mm256_sub_ps(bz, c128), c127);
            let x2 = _mm256_mul_ps(x, x);
            let y2 = _mm256_mul_ps(y, y);
            let z_pos = _mm256_cmp_ps::<_CMP_GT_OQ>(z, zero);
            if _mm256_movemask_ps(z_pos) != 0xFF {
                let rem = _mm256_sub_ps(_mm256_sub_ps(one, x2), y2);
                let z_rec = _mm256_sqrt_ps(_mm256_max_ps(rem, eps));
                z = _mm256_blendv_ps(z_rec, z, z_pos);
            }
            let len2 = _mm256_add_ps(_mm256_add_ps(x2, y2), _mm256_mul_ps(z, z));
            let scale = _mm256_div_ps(c127, _mm256_sqrt_ps(len2));
            let ox = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(x, scale), c128_5));
            let oy = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(y, scale), c128_5));
            let oz = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(z, scale), c128_5));
            let packed = _mm256_or_si256(
                _mm256_or_si256(ox, _mm256_slli_epi32::<8>(oy)),
                _mm256_or_si256(_mm256_slli_epi32::<16>(oz), alpha_mask),
            );
            _mm256_storeu_si256(dst.as_mut_ptr().add(off).cast(), packed);
        }
        off += 32;
    }
    if off < len {
        straightened_slice_scalar(&src[off..len], &mut dst[off..len]);
    }
}

#[cfg(test)]
#[path = "pack_tests.rs"]
mod tests;
