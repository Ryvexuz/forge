//! Decoded pixels and conversions the callers already use.

use crate::error::{Error, malformed};

/// Sample layout of a decoded picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Color {
    Grey,
    GreyAlpha,
    Rgb,
    Rgba,
}

impl Color {
    #[must_use]
    pub const fn channels(self) -> usize {
        match self {
            Self::Grey => 1,
            Self::GreyAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }

    #[must_use]
    pub const fn has_alpha(self) -> bool {
        matches!(self, Self::GreyAlpha | Self::Rgba)
    }

    #[must_use]
    pub const fn has_color(self) -> bool {
        matches!(self, Self::Rgb | Self::Rgba)
    }
}

/// Bits in each sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    U8,
    U16,
}

impl Depth {
    #[must_use]
    pub const fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 => 2,
        }
    }
}

/// A decoded picture. 16-bit samples are native-endian, matching the previous `image` crate buffers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub color: Color,
    pub depth: Depth,
    pub data: Vec<u8>,
}

impl Picture {
    pub fn new(
        width: u32,
        height: u32,
        color: Color,
        depth: Depth,
        data: Vec<u8>,
    ) -> Result<Self, Error> {
        let expect = (width as usize)
            .checked_mul(height as usize)
            .and_then(|p| p.checked_mul(color.channels()))
            .and_then(|s| s.checked_mul(depth.bytes()))
            .ok_or_else(|| malformed("pixel buffer size overflow"))?;
        if data.len() != expect {
            return Err(malformed(format!(
                "pixel buffer length {} != expected {expect}",
                data.len()
            )));
        }
        Ok(Self {
            width,
            height,
            color,
            depth,
            data,
        })
    }

    #[must_use]
    pub fn bytes_per_pixel(&self) -> usize {
        self.color.channels() * self.depth.bytes()
    }

    /// 8-bit RGBA, expanding grey and dropping 16-bit samples the way `to_rgba8` does.
    #[must_use]
    pub fn to_rgba8(&self) -> Vec<u8> {
        let n = (self.width as usize) * (self.height as usize);
        let mut out = vec![0_u8; n * 4];
        for i in 0..n {
            let px = self.sample8(i);
            out[i * 4..i * 4 + 4].copy_from_slice(&px);
        }
        out
    }

    /// 8-bit RGB.
    #[must_use]
    pub fn to_rgb8(&self) -> Vec<u8> {
        let n = (self.width as usize) * (self.height as usize);
        let mut out = vec![0_u8; n * 3];
        for i in 0..n {
            let px = self.sample8(i);
            out[i * 3..i * 3 + 3].copy_from_slice(&px[..3]);
        }
        out
    }

    /// 8-bit luma using the same weights as the `image` crate (`0.2126, 0.7152, 0.0722`).
    #[must_use]
    pub fn to_luma8(&self) -> Vec<u8> {
        let n = (self.width as usize) * (self.height as usize);
        let mut out = vec![0_u8; n];
        for (i, slot) in out.iter_mut().enumerate() {
            let [r, g, b, _] = self.sample8(i);
            *slot = luma8(r, g, b);
        }
        out
    }

    /// 16-bit luma.
    #[must_use]
    pub fn to_luma16(&self) -> Vec<u16> {
        let n = (self.width as usize) * (self.height as usize);
        let mut out = vec![0_u16; n];
        for (i, slot) in out.iter_mut().enumerate() {
            let [r, g, b, _] = self.sample16(i);
            *slot = luma16(r, g, b);
        }
        out
    }

    fn sample8(&self, i: usize) -> [u8; 4] {
        match self.depth {
            Depth::U8 => {
                let c = self.color.channels();
                let at = i * c;
                match self.color {
                    Color::Grey => [self.data[at], self.data[at], self.data[at], 255],
                    Color::GreyAlpha => [
                        self.data[at],
                        self.data[at],
                        self.data[at],
                        self.data[at + 1],
                    ],
                    Color::Rgb => [self.data[at], self.data[at + 1], self.data[at + 2], 255],
                    Color::Rgba => [
                        self.data[at],
                        self.data[at + 1],
                        self.data[at + 2],
                        self.data[at + 3],
                    ],
                }
            }
            Depth::U16 => {
                let s = self.sample16(i);
                [
                    u16_to_u8(s[0]),
                    u16_to_u8(s[1]),
                    u16_to_u8(s[2]),
                    u16_to_u8(s[3]),
                ]
            }
        }
    }

    fn sample16(&self, i: usize) -> [u16; 4] {
        match self.depth {
            Depth::U8 => self.sample8(i).map(|v| u16::from(v) * 257),
            Depth::U16 => {
                let c = self.color.channels();
                let at = i * c * 2;
                let get = |k: usize| {
                    u16::from_ne_bytes([self.data[at + k * 2], self.data[at + k * 2 + 1]])
                };
                match self.color {
                    Color::Grey => {
                        let y = get(0);
                        [y, y, y, 65535]
                    }
                    Color::GreyAlpha => {
                        let y = get(0);
                        [y, y, y, get(1)]
                    }
                    Color::Rgb => [get(0), get(1), get(2), 65535],
                    Color::Rgba => [get(0), get(1), get(2), get(3)],
                }
            }
        }
    }
}

fn u16_to_u8(v: u16) -> u8 {
    ((u32::from(v) + 128) / 257) as u8
}

fn luma8(r: u8, g: u8, b: u8) -> u8 {
    // image 0.25 Luma conversion: (r as f32 * 0.2126 + g as f32 * 0.7152 + b as f32 * 0.0722) as u8
    // after rounding? The image crate uses:
    // `((r as u32 * 2126 + g as u32 * 7152 + b as u32 * 722) / 10000) as u8` in some versions
    // and a float path in others. Match the integer form used by image 0.25 Pixel::to_luma.
    ((u32::from(r) * 2126 + u32::from(g) * 7152 + u32::from(b) * 722) / 10_000) as u8
}

fn luma16(r: u16, g: u16, b: u16) -> u16 {
    ((u32::from(r) * 2126 + u32::from(g) * 7152 + u32::from(b) * 722) / 10_000) as u16
}

/// Apply an EXIF orientation tag (1..=8) to packed 8-bit or 16-bit pixels.
pub fn apply_orientation(picture: &mut Picture, orientation: u16) -> Result<(), Error> {
    if orientation <= 1 || orientation > 8 {
        return Ok(());
    }
    let w = picture.width as usize;
    let h = picture.height as usize;
    let bpp = picture.bytes_per_pixel();
    let src = picture.data.clone();
    let (nw, nh) = if orientation >= 5 {
        (picture.height, picture.width)
    } else {
        (picture.width, picture.height)
    };
    let mut dst = vec![0_u8; src.len()];
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (h - 1 - y, x),
                7 => (h - 1 - y, w - 1 - x),
                8 => (y, w - 1 - x),
                _ => (x, y),
            };
            let si = (y * w + x) * bpp;
            let di = (dy * nw as usize + dx) * bpp;
            dst[di..di + bpp].copy_from_slice(&src[si..si + bpp]);
        }
    }
    picture.width = nw;
    picture.height = nh;
    picture.data = dst;
    Ok(())
}
