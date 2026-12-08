//! Pixel buffers, coverage masks, and image comparison utilities.
//!
//! Alpha convention across `vector2d`:
//! Every [`Rgba8Image`] stores **premultiplied sRGBA** bytes in row-major order
//! (`[r, g, b, a]` per pixel, where `0 <= r, g, b <= a <= 255`).

/// Premultiplied RGBA8 image buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgba8Image {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Rgba8Image {
    /// Creates an image filled with transparent black `(0, 0, 0, 0)`.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize) * (height as usize) * 4;
        Self {
            width,
            height,
            data: vec![0_u8; len],
        }
    }

    /// Creates an image cleared to the given premultiplied RGBA8 pixel.
    #[must_use]
    pub fn filled(width: u32, height: u32, rgba: [u8; 4]) -> Self {
        let count = (width as usize) * (height as usize);
        let mut data = Vec::with_capacity(count * 4);
        for _ in 0..count {
            data.extend_from_slice(&rgba);
        }
        Self {
            width,
            height,
            data,
        }
    }

    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.data[idx],
            self.data[idx + 1],
            self.data[idx + 2],
            self.data[idx + 3],
        ]
    }

    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        self.data[idx..idx + 4].copy_from_slice(&rgba);
    }
}

/// Per-pixel analytic coverage mask in `[0.0, 1.0]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Mask {
    pub width: u32,
    pub height: u32,
    pub coverage: Vec<f32>,
}

impl Mask {
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            coverage: vec![0.0_f32; (width as usize) * (height as usize)],
        }
    }

    #[must_use]
    pub fn get(&self, x: u32, y: u32) -> f32 {
        self.coverage[(y as usize) * (self.width as usize) + (x as usize)]
    }
}

/// Summary of pixel comparison between two images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageDiff {
    pub bad_pixels: usize,
    pub max_diff: u8,
    pub total_pixels: usize,
}

impl ImageDiff {
    #[must_use]
    pub fn bad_fraction(self) -> f64 {
        if self.total_pixels == 0 {
            0.0
        } else {
            (self.bad_pixels as f64) / (self.total_pixels as f64)
        }
    }
}

/// Compares two same-sized `Rgba8Image` buffers channel-by-channel.
///
/// Returns `None` if dimensions differ.
#[must_use]
pub fn diff(a: &Rgba8Image, b: &Rgba8Image, max_diff: u8) -> Option<ImageDiff> {
    if a.width != b.width || a.height != b.height {
        return None;
    }
    let total_pixels = (a.width as usize) * (a.height as usize);
    let mut bad_pixels = 0_usize;
    let mut max_seen = 0_u8;
    for (pa, pb) in a
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.data.as_chunks::<4>().0)
    {
        let d = pa[0]
            .abs_diff(pb[0])
            .max(pa[1].abs_diff(pb[1]))
            .max(pa[2].abs_diff(pb[2]))
            .max(pa[3].abs_diff(pb[3]));
        if d > max_seen {
            max_seen = d;
        }
        if d > max_diff {
            bad_pixels += 1;
        }
    }
    Some(ImageDiff {
        bad_pixels,
        max_diff: max_seen,
        total_pixels,
    })
}
