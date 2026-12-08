//! Planar YUV 4:2:0 video frame representation.

/// Planar 8-bit YUV 4:2:0 video frame with presentation timestamp in arbitrary units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    pub pts: i64,
}

impl VideoFrame {
    /// Chroma width `(width + 1) / 2` and chroma height `(height + 1) / 2`.
    #[must_use]
    pub const fn chroma_dimensions(width: u32, height: u32) -> (u32, u32) {
        (width.div_ceil(2), height.div_ceil(2))
    }

    #[must_use]
    pub fn is_valid_layout(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let luma_len = (self.width as usize).saturating_mul(self.height as usize);
        let (cw, ch) = Self::chroma_dimensions(self.width, self.height);
        let chroma_len = (cw as usize).saturating_mul(ch as usize);
        self.y.len() == luma_len && self.u.len() == chroma_len && self.v.len() == chroma_len
    }
}
