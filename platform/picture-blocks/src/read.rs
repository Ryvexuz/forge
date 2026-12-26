//! Pictures as graphics cards keep them: in blocks of 4 by 4 pixels, compressed as BC1 to BC5
//! and BC7. The rules are those of the Vulkan and Direct3D specifications.

use std::ops::Range;

/// How the blocks are compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocks {
    /// Without `holes`, pixels that are not there are black.
    Bc1 {
        holes: bool,
    },
    Bc2,
    Bc3,
    /// One channel, which is grey here.
    Bc4 {
        signed: bool,
    },
    /// Two channels, which hold a direction. The third one is worked out from them.
    Bc5 {
        signed: bool,
    },
    Bc7,
}

/// Red, green, blue and alpha of a pixel from 0 to 1.
pub type Pixel = [f32; 4];

impl Blocks {
    /// Bytes of a block.
    pub fn bytes(self) -> usize {
        match self {
            Self::Bc1 { .. } | Self::Bc4 { .. } => 8,
            _ => 16,
        }
    }

    /// The 16 pixels of a block, row by row.
    pub fn read(self, block: &[u8]) -> [Pixel; 16] {
        let small = |at: usize| u64_at(block, at);
        match self {
            Self::Bc1 { holes } => {
                let mut out = colors(small(0), true);
                if !holes {
                    out.iter_mut().for_each(|pixel| pixel[3] = 1.0);
                }
                out
            }
            Self::Bc2 => {
                let mut out = colors(small(8), false);
                for (at, pixel) in out.iter_mut().enumerate() {
                    pixel[3] = (small(0) >> (at * 4) & 0xf) as f32 / 15.0;
                }
                out
            }
            Self::Bc3 => {
                let mut out = colors(small(8), false);
                for (pixel, alpha) in out.iter_mut().zip(channel(small(0), false)) {
                    pixel[3] = alpha;
                }
                out
            }
            Self::Bc4 { signed } => channel(small(0), signed).map(|value| {
                let grey = if signed { value * 0.5 + 0.5 } else { value };
                [grey, grey, grey, 1.0]
            }),
            Self::Bc5 { signed } => {
                let (x, y) = (channel(small(0), signed), channel(small(8), signed));
                std::array::from_fn(|at| {
                    let [x, y] = [x[at], y[at]];
                    let [x, y] = if signed {
                        [x, y]
                    } else {
                        [x * 2.0 - 1.0, y * 2.0 - 1.0]
                    };
                    let z = (1.0 - x * x - y * y).max(0.0).sqrt();
                    [x * 0.5 + 0.5, y * 0.5 + 0.5, z * 0.5 + 0.5, 1.0]
                })
            }
            Self::Bc7 => bc7(u128::from(small(0)) | u128::from(small(8)) << 64)
                .map(|pixel| pixel.map(|value| f32::from(value) / 255.0)),
        }
    }
}

fn u64_at(data: &[u8], at: usize) -> u64 {
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&data[at..at + 8]);
    u64::from_le_bytes(bytes)
}

/// The colours of BC1. `three` allows blocks with three colours and pixels that are not there.
fn colors(block: u64, three: bool) -> [Pixel; 16] {
    let ends = [block as u16, (block >> 16) as u16];
    let [a, b] = ends.map(|end| {
        let part = |shift: u16, most: u16| f32::from(end >> shift & most) / f32::from(most);
        [part(11, 31), part(5, 63), part(0, 31)]
    });
    let mix = |share: f32| {
        let [r, g, b] = [0, 1, 2].map(|k| a[k] + (b[k] - a[k]) * share);
        [r, g, b, 1.0]
    };
    let four = !three || ends[0] > ends[1];
    let all = match four {
        true => [mix(0.0), mix(1.0), mix(1.0 / 3.0), mix(2.0 / 3.0)],
        false => [mix(0.0), mix(1.0), mix(0.5), [0.0; 4]],
    };
    std::array::from_fn(|at| all[(block >> (32 + at * 2) & 3) as usize])
}

/// A single channel: two ends, and 3 bits for each pixel.
fn channel(block: u64, signed: bool) -> [f32; 16] {
    let [a, b] = [block as u8, (block >> 8) as u8];
    let (low, first) = match signed {
        true => (-1.0, a as i8 > b as i8),
        false => (0.0, a > b),
    };
    let [a, b] = [a, b].map(|end| match signed {
        true => (f32::from(end as i8) / 127.0).max(-1.0),
        false => f32::from(end) / 255.0,
    });
    std::array::from_fn(|at| {
        let index = (block >> (16 + at * 3) & 7) as u8;
        match (index, first) {
            (0, _) => a,
            (1, _) => b,
            (_, true) => a + (b - a) * f32::from(index - 1) / 7.0,
            (6, false) => low,
            (7, false) => 1.0,
            (_, false) => a + (b - a) * f32::from(index - 1) / 5.0,
        }
    })
}

/// One of the eight ways to divide the bits of a BC7 block.
struct Mode {
    /// Areas with colours of their own.
    areas: usize,
    /// Bits for how the areas lie.
    shape: u32,
    /// Bits that say which channel changes its place with alpha.
    rotation: u32,
    /// Bits that say which of the two sets of indices is for the colours.
    choice: u32,
    color: u32,
    alpha: u32,
    /// The lowest bit of all channels of an end, for each end or both ends together.
    low_bits: LowBits,
    index: u32,
    /// A second set of indices.
    other: u32,
}

#[derive(PartialEq)]
enum LowBits {
    None,
    Each,
    Both,
}

const fn mode(areas: usize, [shape, rotation, choice]: [u32; 3], [color, alpha]: [u32; 2]) -> Mode {
    Mode {
        areas,
        shape,
        rotation,
        choice,
        color,
        alpha,
        low_bits: LowBits::None,
        index: 2,
        other: 0,
    }
}

const MODES: [Mode; 8] = [
    Mode {
        low_bits: LowBits::Each,
        index: 3,
        ..mode(3, [4, 0, 0], [4, 0])
    },
    Mode {
        low_bits: LowBits::Both,
        index: 3,
        ..mode(2, [6, 0, 0], [6, 0])
    },
    mode(3, [6, 0, 0], [5, 0]),
    Mode {
        low_bits: LowBits::Each,
        ..mode(2, [6, 0, 0], [7, 0])
    },
    Mode {
        other: 3,
        ..mode(1, [0, 2, 1], [5, 6])
    },
    Mode {
        other: 2,
        ..mode(1, [0, 2, 0], [7, 8])
    },
    Mode {
        low_bits: LowBits::Each,
        index: 4,
        ..mode(1, [0, 0, 0], [7, 7])
    },
    Mode {
        low_bits: LowBits::Each,
        ..mode(2, [6, 0, 0], [5, 5])
    },
];

/// Takes numbers from the lowest bits upwards.
struct Bits(u128);

impl Bits {
    fn take(&mut self, count: u32) -> u8 {
        let out = (self.0 & ((1 << count) - 1)) as u8;
        self.0 >>= count;
        out
    }
}

fn bc7(block: u128) -> [[u8; 4]; 16] {
    let number = block.trailing_zeros();
    let Some(mode) = MODES.get(number as usize) else {
        // Not allowed, and nothing by the specification.
        return [[0; 4]; 16];
    };
    let mut bits = Bits(block >> (number + 1));
    let shape = usize::from(bits.take(mode.shape));
    let rotation = usize::from(bits.take(mode.rotation));
    let swapped = bits.take(mode.choice) == 1;

    // Channel by channel, for both ends of every area.
    let ends = mode.areas * 2;
    let mut values = [[0_u8; 4]; 6];
    for channel in 0..4 {
        let count = if channel == 3 { mode.alpha } else { mode.color };
        for end in &mut values[..ends] {
            end[channel] = bits.take(count);
        }
    }
    let mut low = [0; 6];
    match mode.low_bits {
        LowBits::None => {}
        LowBits::Each => low[..ends].iter_mut().for_each(|bit| *bit = bits.take(1)),
        LowBits::Both => {
            for pair in low[..ends].as_chunks_mut::<2>().0 {
                pair.fill(bits.take(1));
            }
        }
    }
    let more = u32::from(mode.low_bits != LowBits::None);
    for (end, low) in values.iter_mut().zip(low) {
        for (channel, value) in end.iter_mut().enumerate() {
            let count = if channel == 3 { mode.alpha } else { mode.color };
            if count == 0 {
                *value = 255;
                continue;
            }
            let count = count + more;
            let whole = (*value << more | if more == 1 { low } else { 0 }) << (8 - count);
            // The highest bits again below the lowest, so that all ones are white.
            *value = whole | whole.checked_shr(count).unwrap_or(0);
        }
    }

    let area = |at: usize| match mode.areas {
        1 => 0,
        2 => usize::from(TWO[shape] >> at & 1),
        _ => (THREE[shape] >> (at * 2) & 3) as usize,
    };
    // These have one bit less, because their highest one is always 0.
    let first = |at: usize| match mode.areas {
        1 => at == 0,
        2 => at == 0 || at == usize::from(TWO_SECOND[shape]),
        _ => {
            let others = [THREE_SECOND[shape], THREE_THIRD[shape]];
            at == 0 || others.map(usize::from).contains(&at)
        }
    };
    let index: [u8; 16] = std::array::from_fn(|at| bits.take(mode.index - u32::from(first(at))));
    let other: [u8; 16] = std::array::from_fn(|at| match mode.other {
        0 => 0,
        count => bits.take(count - u32::from(at == 0)),
    });
    std::array::from_fn(|at| {
        let one = share(mode.index, index[at]);
        let two = if mode.other == 0 {
            one
        } else {
            share(mode.other, other[at])
        };
        let (color, alpha) = if swapped { (two, one) } else { (one, two) };
        let pair = area(at) * 2;
        let mut pixel: [u8; 4] = std::array::from_fn(|channel| {
            let share = if channel == 3 { alpha } else { color };
            let [a, b] = [values[pair], values[pair + 1]].map(|end| u16::from(end[channel]));
            ((a * (64 - share) + b * share + 32) >> 6) as u8
        });
        if rotation > 0 {
            pixel.swap(3, rotation - 1);
        }
        pixel
    })
}

/// How much of the second end an index means, in parts of 64.
fn share(bits: u32, index: u8) -> u16 {
    let index = usize::from(index);
    match bits {
        2 => [0, 21, 43, 64][index],
        3 => [0, 9, 18, 27, 37, 46, 55, 64][index],
        _ => [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64][index],
    }
}

/// How two areas lie in a block: a bit for each pixel.
const TWO: [u16; 64] = [
    0xcccc, 0x8888, 0xeeee, 0xecc8, 0xc880, 0xfeec, 0xfec8, 0xec80, 0xc800, 0xffec, 0xfe80, 0xe800,
    0xffe8, 0xff00, 0xfff0, 0xf000, 0xf710, 0x008e, 0x7100, 0x08ce, 0x008c, 0x7310, 0x3100, 0x8cce,
    0x088c, 0x3110, 0x6666, 0x366c, 0x17e8, 0x0ff0, 0x718e, 0x399c, 0xaaaa, 0xf0f0, 0x5a5a, 0x33cc,
    0x3c3c, 0x55aa, 0x9696, 0xa55a, 0x73ce, 0x13c8, 0x324c, 0x3bdc, 0x6996, 0xc33c, 0x9966, 0x0660,
    0x0272, 0x04e4, 0x4e40, 0x2720, 0xc936, 0x936c, 0x39c6, 0x639c, 0x9336, 0x9cc6, 0x817e, 0xe718,
    0xccf0, 0x0fcc, 0x7744, 0xee22,
];

/// How three areas lie in a block: two bits for each pixel.
const THREE: [u32; 64] = [
    0xaa68_5050,
    0x6a5a_5040,
    0x5a5a_4200,
    0x5450_a0a8,
    0xa5a5_0000,
    0xa0a0_5050,
    0x5555_a0a0,
    0x5a5a_5050,
    0xaa55_0000,
    0xaa55_5500,
    0xaaaa_5500,
    0x9090_9090,
    0x9494_9494,
    0xa4a4_a4a4,
    0xa9a5_9450,
    0x2a0a_4250,
    0xa594_5040,
    0x0a42_5054,
    0xa5a5_a500,
    0x55a0_a0a0,
    0xa8a8_5454,
    0x6a6a_4040,
    0xa4a4_5000,
    0x1a1a_0500,
    0x0050_a4a4,
    0xaaa5_9090,
    0x1469_6914,
    0x6969_1400,
    0xa085_85a0,
    0xaa82_1414,
    0x50a4_a450,
    0x6a5a_0200,
    0xa9a5_8000,
    0x5090_a0a8,
    0xa8a0_9050,
    0x2424_2424,
    0x00aa_5500,
    0x2492_4924,
    0x2449_9224,
    0x50a5_0a50,
    0x500a_a550,
    0xaaaa_4444,
    0x6666_0000,
    0xa5a0_a5a0,
    0x50a0_50a0,
    0x6928_6928,
    0x44aa_aa44,
    0x6666_6600,
    0xaa44_4444,
    0x54a8_54a8,
    0x9580_9580,
    0x9696_9600,
    0xa854_54a8,
    0x8095_9580,
    0xaa14_1414,
    0x9696_0000,
    0xaaaa_1414,
    0xa050_50a0,
    0xa0a5_a5a0,
    0x9600_0000,
    0x4080_4080,
    0xa9a8_a9a8,
    0xaaaa_aa44,
    0x2a4a_5254,
];

/// The first pixel of the second of two areas, as far as the bits are concerned.
const TWO_SECOND: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 2, 8, 2, 2, 8, 8, 15, 2, 8,
    2, 2, 8, 8, 2, 2, 15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6, 6, 2, 6, 8, 15, 15, 2,
    2, 15, 15, 15, 15, 15, 2, 2, 15,
];
const THREE_SECOND: [u8; 64] = [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5,
    15, 15, 8, 15, 3, 5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15, 3, 15, 5, 5, 5, 8, 5, 10, 5,
    10, 8, 13, 15, 12, 3, 3,
];
const THREE_THIRD: [u8; 64] = [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8, 15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6,
    10, 15, 15, 10, 8, 15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8, 15, 3, 15, 15, 15,
    15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
];

/// How the pixels of a picture are written down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Blocks(Blocks),
    /// So many channels with 8 bits, in the order red, green, blue and alpha.
    Bytes(usize),
    /// Blue, green, red and alpha.
    Turned,
}

/// The largest version of the picture in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    pub size: [usize; 2],
    pub layout: Layout,
    /// Where it is in the file.
    pub at: Range<usize>,
}

const DAMAGED: &str = "the end of the file is missing";
const UNKNOWN: &str = "there is no preview for this kind of compression";

impl Stored {
    fn new(size: [Option<u32>; 2], layout: Layout, at: usize) -> Result<Self, String> {
        let size = size.map(|side| side.unwrap_or(0) as usize);
        // The largest that any graphics card takes.
        if size.contains(&0) || size[0].max(size[1]) > 32_768 {
            return Err("the picture has an unusual size".to_owned());
        }
        let bytes = match layout {
            Layout::Blocks(blocks) => size[0].div_ceil(4) * size[1].div_ceil(4) * blocks.bytes(),
            Layout::Bytes(channels) => size[0] * size[1] * channels,
            Layout::Turned => size[0] * size[1] * 4,
        };
        Ok(Self {
            size,
            layout,
            at: at..at + bytes,
        })
    }

    /// Calls `each` for the rows from top to bottom, with pixels from 0 to 1.
    pub fn rows(&self, file: &[u8], mut each: impl FnMut(&[Pixel])) -> Result<(), String> {
        let data = file.get(self.at.clone()).ok_or(DAMAGED)?;
        let [width, _] = self.size;
        let blocks = match self.layout {
            Layout::Blocks(blocks) => blocks,
            Layout::Bytes(channels) => {
                let mut row = vec![[0.0, 0.0, 0.0, 1.0]; width];
                for bytes in data.chunks_exact(width * channels) {
                    for (pixel, bytes) in row.iter_mut().zip(bytes.chunks_exact(channels)) {
                        for (value, byte) in pixel.iter_mut().zip(bytes) {
                            *value = f32::from(*byte) / 255.0;
                        }
                        if channels == 1 {
                            *pixel = [pixel[0], pixel[0], pixel[0], 1.0];
                        }
                    }
                    each(&row);
                }
                return Ok(());
            }
            Layout::Turned => {
                let mut row = vec![[0.0; 4]; width];
                for bytes in data.chunks_exact(width * 4) {
                    for (pixel, bytes) in row.iter_mut().zip(bytes.as_chunks::<4>().0) {
                        let order = [bytes[2], bytes[1], bytes[0], bytes[3]];
                        *pixel = order.map(|byte| f32::from(byte) / 255.0);
                    }
                    each(&row);
                }
                return Ok(());
            }
        };
        let across = width.div_ceil(4);
        let mut four = vec![[0.0; 4]; across * 16];
        let mut left = self.size[1];
        for line in data.chunks_exact(across * blocks.bytes()) {
            for (x, block) in line.chunks_exact(blocks.bytes()).enumerate() {
                for (row, pixels) in blocks.read(block).as_chunks::<4>().0.iter().enumerate() {
                    let at = (row * across + x) * 4;
                    four[at..at + 4].copy_from_slice(pixels);
                }
            }
            for row in four.chunks_exact(across * 4).take(left) {
                each(&row[..width]);
            }
            left = left.saturating_sub(4);
        }
        Ok(())
    }
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// A DDS file. `None` if it has no compression and says with masks where the channels are.
pub fn dds(data: &[u8]) -> Option<Result<Stored, String>> {
    const NAMED: u32 = 0x4;
    if u32_at(data, 80)? & NAMED == 0 {
        return None;
    }
    let mut start = 128;
    let blocks = |blocks| Some(Layout::Blocks(blocks));
    let layout = match data.get(84..88)? {
        b"DXT1" => blocks(Blocks::Bc1 { holes: true }),
        b"DXT2" | b"DXT3" => blocks(Blocks::Bc2),
        b"DXT4" | b"DXT5" => blocks(Blocks::Bc3),
        b"ATI1" | b"BC4U" => blocks(Blocks::Bc4 { signed: false }),
        b"BC4S" => blocks(Blocks::Bc4 { signed: true }),
        b"ATI2" | b"BC5U" => blocks(Blocks::Bc5 { signed: false }),
        b"BC5S" => blocks(Blocks::Bc5 { signed: true }),
        b"DX10" => {
            start = 148;
            match u32_at(data, 128)? {
                27..=29 => Some(Layout::Bytes(4)),
                60 | 61 => Some(Layout::Bytes(1)),
                70..=72 => blocks(Blocks::Bc1 { holes: true }),
                73..=75 => blocks(Blocks::Bc2),
                76..=78 => blocks(Blocks::Bc3),
                79 | 80 => blocks(Blocks::Bc4 { signed: false }),
                81 => blocks(Blocks::Bc4 { signed: true }),
                82 | 83 => blocks(Blocks::Bc5 { signed: false }),
                84 => blocks(Blocks::Bc5 { signed: true }),
                87 | 90 | 91 => Some(Layout::Turned),
                97..=99 => blocks(Blocks::Bc7),
                _ => None,
            }
        }
        _ => None,
    };
    let size = [u32_at(data, 16), u32_at(data, 12)];
    Some(match layout {
        Some(layout) => Stored::new(size, layout, start),
        None => Err(UNKNOWN.to_owned()),
    })
}

/// A KTX2 file. Its formats are those of Vulkan.
pub fn ktx2(data: &[u8]) -> Result<Stored, String> {
    let number = |at: usize| u32_at(data, at).ok_or(DAMAGED);
    let blocks = Layout::Blocks;
    let layout = match (number(44)?, number(12)?) {
        // Everything is compressed once more.
        (1.., _) => return Err(UNKNOWN.to_owned()),
        (_, 9 | 15) => Layout::Bytes(1),
        (_, 23 | 29) => Layout::Bytes(3),
        (_, 37 | 43) => Layout::Bytes(4),
        (_, 44 | 50) => Layout::Turned,
        (_, 131 | 132) => blocks(Blocks::Bc1 { holes: false }),
        (_, 133 | 134) => blocks(Blocks::Bc1 { holes: true }),
        (_, 135 | 136) => blocks(Blocks::Bc2),
        (_, 137 | 138) => blocks(Blocks::Bc3),
        (_, 139) => blocks(Blocks::Bc4 { signed: false }),
        (_, 140) => blocks(Blocks::Bc4 { signed: true }),
        (_, 141) => blocks(Blocks::Bc5 { signed: false }),
        (_, 142) => blocks(Blocks::Bc5 { signed: true }),
        (_, 145 | 146) => blocks(Blocks::Bc7),
        _ => return Err(UNKNOWN.to_owned()),
    };
    // The largest one comes first in the list of levels.
    let start = data.get(80..88).map(|_| u64_at(data, 80)).ok_or(DAMAGED)?;
    let start = usize::try_from(start).ok().filter(|&at| at <= data.len());
    let height = number(24)?.max(1);
    Stored::new(
        [Some(number(20)?), Some(height)],
        layout,
        start.ok_or(DAMAGED)?,
    )
}

#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
