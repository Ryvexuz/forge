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
    const fn flags(self) -> u32 {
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
        Kind::Relief => Cow::Owned(straightened(rgba)),
        _ => Cow::Borrowed(rgba),
    };
    let mut pixels = vec![whole];
    let sizes: Vec<_> = Packed::sizes(kind, width, height).collect();
    for pair in sizes.windows(2) {
        let [(w, h, _), (to_w, to_h, _)] = [pair[0], pair[1]];
        let from = pixels.last().expect("the first one is there");
        let mut half = halved(
            from,
            [w as usize, h as usize],
            [to_w as usize, to_h as usize],
            kind,
        );
        if kind == Kind::Relief {
            half = straightened(&half);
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
        gather(cells, pixels, size, y);
        match kind {
            Kind::Color | Kind::Numbers => ctt_bc7f::compress_blocks_into(cells, out, care.flags()),
            Kind::Single | Kind::Relief => {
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
fn gather(cells: &mut Vec<u8>, pixels: &[u8], [w, h]: [usize; 2], row: usize) {
    let across = w.div_ceil(4);
    cells.resize(across * 64, 0);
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
    srgb: Vec<u8>,
}

static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    let linear = |v: usize| {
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
    Tables {
        linear: std::array::from_fn(linear),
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
        out = Some(halved(
            out.as_deref().unwrap_or(rgba),
            sizes[0],
            sizes[1],
            kind,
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
fn halved(from: &[u8], [w, h]: [usize; 2], [to_w, to_h]: [usize; 2], kind: Kind) -> Vec<u8> {
    let tables = &*TABLES;
    let colored = kind == Kind::Color;
    let columns = between(w, to_w);
    let mut out = Vec::with_capacity(to_w * to_h * 4);
    let texels = from.as_chunks::<4>().0;
    let read = |texel: &[u8; 4]| {
        let [r, g, b, a] = *texel;
        let [r, g, b] = [r, g, b].map(|v| {
            if colored {
                tables.linear[usize::from(v)]
            } else {
                f32::from(v)
            }
        });
        [r, g, b, f32::from(a)]
    };
    for (above, below, down) in between(h, to_h) {
        let rows = [above, below].map(|y| &texels[y * w..(y + 1) * w]);
        for &(left, right, across) in &columns {
            let [a, b] = rows.map(|row| {
                let [a, b] = [left, right].map(|x| read(&row[x]));
                std::array::from_fn::<f32, 4, _>(|c| a[c] + (b[c] - a[c]) * across)
            });
            let [r, g, b, a] = std::array::from_fn(|c| a[c] + (b[c] - a[c]) * down);
            let [r, g, b] = [r, g, b].map(|v| match colored {
                true => tables.srgb[(v * (FINE - 1) as f32 + 0.5) as usize],
                false => (v + 0.5) as u8,
            });
            out.extend([r, g, b, (a + 0.5) as u8]);
        }
    }
    out
}

/// A normal map whose normals all have the length 1, because only two of their three numbers are
/// kept. 128 stands for zero. Many normal maps have only two numbers from the start, and then blue is
/// empty.
fn straightened(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for &[x, y, z, _] in rgba.as_chunks::<4>().0 {
        let [x, y, z] = [x, y, z].map(|v| (f32::from(v) - 128.0) / 127.0);
        // Nothing looks away from where it is, so a third number like that says nothing.
        let z = if z > 0.0 {
            z
        } else {
            (1.0 - x * x - y * y).max(1e-6).sqrt()
        };
        let scale = 127.0 / (x * x + y * y + z * z).sqrt();
        let [x, y, z] = [x, y, z].map(|v| (v * scale + 128.5) as u8);
        out.extend([x, y, z, 255]);
    }
    out
}

#[cfg(test)]
#[path = "pack_tests.rs"]
mod tests;
