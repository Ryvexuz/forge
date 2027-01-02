//! Size limits applied before any pixel buffer is allocated.

use crate::error::{Error, limit};

/// Hard bounds for one decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_width: u32,
    pub max_height: u32,
    pub max_pixels: u64,
    pub max_bytes: usize,
}

impl Limits {
    /// Bounds for model import and render textures. Large pictures that the
    /// previous `image` loader accepted still fit; overflow and absurd sizes do not.
    #[must_use]
    pub const fn textures() -> Self {
        Self {
            max_width: 65_535,
            max_height: 65_535,
            max_pixels: 300_000_000,
            max_bytes: 1 << 32,
        }
    }

    /// Bounds used by project-screen previews and ordinary imports.
    #[must_use]
    pub const fn standard() -> Self {
        Self {
            max_width: 32_768,
            max_height: 32_768,
            max_pixels: 100_000_000,
            max_bytes: 1 << 30,
        }
    }

    /// Checks dimensions and the decoded buffer size.
    pub fn check(&self, width: u32, height: u32, bytes_per_pixel: usize) -> Result<usize, Error> {
        if width == 0 || height == 0 {
            return Err(limit(format!("invalid dimensions {width}x{height}")));
        }
        if width > self.max_width || height > self.max_height {
            return Err(limit(format!(
                "dimensions {width}x{height} exceed {}x{}",
                self.max_width, self.max_height
            )));
        }
        let pixels = u64::from(width)
            .checked_mul(u64::from(height))
            .ok_or_else(|| limit("pixel count overflow"))?;
        if pixels > self.max_pixels {
            return Err(limit(format!(
                "pixel count {pixels} exceeds {}",
                self.max_pixels
            )));
        }
        let px = usize::try_from(pixels).map_err(|_| limit("pixel count exceeds usize"))?;
        let bytes = px
            .checked_mul(bytes_per_pixel)
            .ok_or_else(|| limit("decoded byte count overflow"))?;
        if bytes > self.max_bytes {
            return Err(limit(format!(
                "decoded size {bytes} exceeds max_bytes {}",
                self.max_bytes
            )));
        }
        Ok(bytes)
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::standard()
    }
}
