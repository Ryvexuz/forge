//! Caller-supplied decode safety limits enforced before allocating pixel/sample buffers.

/// Hard decode bounds required explicitly by every decoder in `mediaio` (no silent unlimited default).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeLimits {
    pub max_width: u32,
    pub max_height: u32,
    pub max_pixels: u64,
    pub max_bytes: usize,
    pub max_frames: u64,
    pub max_channels: u16,
    pub max_sample_rate: u32,
}

impl DecodeLimits {
    /// Generous preset suitable for standard SD/HD/4K media tests, still strictly bounded.
    #[must_use]
    pub const fn standard_4k() -> Self {
        Self {
            max_width: 8192,
            max_height: 8192,
            max_pixels: 33_177_600, // 7680x4320 (~8K)
            max_bytes: 256 * 1024 * 1024,
            max_frames: 100_000_000,
            max_channels: 16,
            max_sample_rate: 384_000,
        }
    }

    pub fn check_dimensions(&self, width: u32, height: u32, bytes_per_pixel: usize) -> Result<usize, String> {
        if width == 0 || height == 0 {
            return Err(format!("invalid image dimensions {width}x{height}"));
        }
        if width > self.max_width || height > self.max_height {
            return Err(format!(
                "dimensions {width}x{height} exceed DecodeLimits {}x{}",
                self.max_width, self.max_height
            ));
        }
        let pixels = (width as u64)
            .checked_mul(height as u64)
            .ok_or_else(|| "pixel count overflow".to_string())?;
        if pixels > self.max_pixels {
            return Err(format!(
                "pixel count {pixels} exceeds DecodeLimits max_pixels {}",
                self.max_pixels
            ));
        }
        let px_usize = usize::try_from(pixels).map_err(|_| "pixel count exceeds usize".to_string())?;
        let total_bytes = px_usize
            .checked_mul(bytes_per_pixel)
            .ok_or_else(|| "decoded buffer byte count overflow".to_string())?;
        if total_bytes > self.max_bytes {
            return Err(format!(
                "decoded size {total_bytes} bytes exceeds DecodeLimits max_bytes {}",
                self.max_bytes
            ));
        }
        Ok(total_bytes)
    }

    pub fn check_audio(&self, channels: u16, sample_rate: u32, frames: u64, bytes_per_frame: usize) -> Result<usize, String> {
        if channels == 0 || sample_rate == 0 {
            return Err(format!("invalid audio format: channels={channels}, rate={sample_rate}"));
        }
        if channels > self.max_channels {
            return Err(format!("channels {channels} exceed max_channels {}", self.max_channels));
        }
        if sample_rate > self.max_sample_rate {
            return Err(format!("sample rate {sample_rate} exceeds max_sample_rate {}", self.max_sample_rate));
        }
        if frames > self.max_frames {
            return Err(format!("frame count {frames} exceeds max_frames {}", self.max_frames));
        }
        let frames_usize = usize::try_from(frames).map_err(|_| "frame count exceeds usize".to_string())?;
        let total = frames_usize
            .checked_mul(bytes_per_frame)
            .ok_or_else(|| "audio byte count overflow".to_string())?;
        if total > self.max_bytes {
            return Err(format!(
                "audio data size {total} exceeds max_bytes {}",
                self.max_bytes
            ));
        }
        Ok(total)
    }
}
