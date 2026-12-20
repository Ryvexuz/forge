//! Summed-area table (integral image) and O(1) rectangular sum, mean, variance,
//! and box-blur queries over single-channel `f32` images.
//!
//! Internally stores `(width + 1) x (height + 1)` prefix-sum tables for pixel
//! values and squared pixel values in `f64` with a zero first row and zero first
//! column. Accumulation is sequential and deterministic.

use std::fmt;

/// Errors returned when constructing or querying an [`IntegralImage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntegralError {
    /// Image width or height was zero.
    EmptyImage,
    /// Pixel buffer length did not match `width * height`.
    SizeMismatch { expected: usize, got: usize },
    /// Encountered a `NaN` or infinite pixel at `index`.
    NonFinite { index: usize },
    /// Query rectangle coordinate exceeded image bounds.
    RectOutOfBounds,
    /// Query rectangle had zero or inverted width or height (`x0 >= x1` or `y0 >= y1`).
    EmptyRect,
    /// Image or table dimensions overflowed `usize`.
    Overflow,
}

impl fmt::Display for IntegralError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyImage => write!(f, "image dimensions must be non-zero"),
            Self::SizeMismatch { expected, got } => {
                write!(f, "pixel count mismatch: expected {expected}, got {got}")
            }
            Self::NonFinite { index } => {
                write!(f, "pixel at index {index} is non-finite (NaN or Inf)")
            }
            Self::RectOutOfBounds => write!(f, "query rectangle exceeds image bounds"),
            Self::EmptyRect => write!(f, "query rectangle is empty (requires x0 < x1 and y0 < y1)"),
            Self::Overflow => write!(f, "image dimensions overflow usize"),
        }
    }
}

impl std::error::Error for IntegralError {}

/// Summed-area table storing `f64` prefix sums and squared prefix sums for a
/// single-channel row-major `f32` image.
///
/// Tables have dimensions `(width + 1) x (height + 1)` with row 0 and column 0
/// set to `0.0`.
#[derive(Clone, Debug, PartialEq)]
pub struct IntegralImage {
    width: usize,
    height: usize,
    sum: Vec<f64>,
    sum_sq: Vec<f64>,
}

impl IntegralImage {
    /// Builds an [`IntegralImage`] from a row-major slice of finite `f32` pixels.
    ///
    /// Returns:
    /// - [`IntegralError::EmptyImage`] if `width == 0` or `height == 0`.
    /// - [`IntegralError::Overflow`] if `width * height` or `(width + 1) * (height + 1)` overflows `usize`.
    /// - [`IntegralError::SizeMismatch`] if `pixels.len() != width * height`.
    /// - [`IntegralError::NonFinite`] with the first non-finite pixel index if any pixel is `NaN` or infinite.
    pub fn new(width: usize, height: usize, pixels: &[f32]) -> Result<Self, IntegralError> {
        if width == 0 || height == 0 {
            return Err(IntegralError::EmptyImage);
        }
        let expected = width.checked_mul(height).ok_or(IntegralError::Overflow)?;
        let table_w = width.checked_add(1).ok_or(IntegralError::Overflow)?;
        let table_h = height.checked_add(1).ok_or(IntegralError::Overflow)?;
        let table_len = table_w
            .checked_mul(table_h)
            .ok_or(IntegralError::Overflow)?;

        if pixels.len() != expected {
            return Err(IntegralError::SizeMismatch {
                expected,
                got: pixels.len(),
            });
        }

        for (index, &px) in pixels.iter().enumerate() {
            if !px.is_finite() {
                return Err(IntegralError::NonFinite { index });
            }
        }

        let mut sum = vec![0.0_f64; table_len];
        let mut sum_sq = vec![0.0_f64; table_len];

        for y in 0..height {
            let row_offset = y * width;
            let prev_row = y * table_w;
            let curr_row = (y + 1) * table_w;
            let mut row_sum = 0.0_f64;
            let mut row_sum_sq = 0.0_f64;
            for x in 0..width {
                let v = f64::from(pixels[row_offset + x]);
                row_sum += v;
                row_sum_sq += v * v;
                let col = x + 1;
                sum[curr_row + col] = sum[prev_row + col] + row_sum;
                sum_sq[curr_row + col] = sum_sq[prev_row + col] + row_sum_sq;
            }
        }

        Ok(Self {
            width,
            height,
            sum,
            sum_sq,
        })
    }

    /// Returns the image width in pixels.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Returns the image height in pixels.
    pub fn height(&self) -> usize {
        self.height
    }

    /// Returns the sum of all pixels in the half-open rectangle `[x0, x1) x [y0, y1)`.
    pub fn rect_sum(
        &self,
        x0: usize,
        y0: usize,
        x1: usize,
        y1: usize,
    ) -> Result<f64, IntegralError> {
        self.validate_rect(x0, y0, x1, y1)?;
        Ok(self.query_table(&self.sum, x0, y0, x1, y1))
    }

    /// Returns the arithmetic mean of all pixels in the half-open rectangle `[x0, x1) x [y0, y1)`.
    pub fn rect_mean(
        &self,
        x0: usize,
        y0: usize,
        x1: usize,
        y1: usize,
    ) -> Result<f64, IntegralError> {
        self.validate_rect(x0, y0, x1, y1)?;
        let area = ((x1 - x0) * (y1 - y0)) as f64;
        Ok(self.query_table(&self.sum, x0, y0, x1, y1) / area)
    }

    /// Returns the population variance of all pixels in the half-open rectangle
    /// `[x0, x1) x [y0, y1)`, clamped to `>= 0.0`.
    pub fn rect_variance(
        &self,
        x0: usize,
        y0: usize,
        x1: usize,
        y1: usize,
    ) -> Result<f64, IntegralError> {
        self.validate_rect(x0, y0, x1, y1)?;
        let count = (x1 - x0) * (y1 - y0);
        if count == 1 {
            return Ok(0.0);
        }
        let n = count as f64;
        let mean = self.query_table(&self.sum, x0, y0, x1, y1) / n;
        let mean_sq = self.query_table(&self.sum_sq, x0, y0, x1, y1) / n;
        let var = mean_sq - mean * mean;
        Ok(if var > 0.0 { var } else { 0.0 })
    }

    /// Applies an edge-clamped box blur of the given `radius`, returning a row-major
    /// `width * height` image where each pixel `(x, y)` is the mean over the
    /// intersection of `[x - radius, x + radius] x [y - radius, y + radius]` with
    /// the image bounds.
    pub fn box_blur(&self, radius: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.width * self.height);
        for y in 0..self.height {
            let y0 = y.saturating_sub(radius);
            let y1 = y.saturating_add(radius).saturating_add(1).min(self.height);
            let h = y1 - y0;
            for x in 0..self.width {
                let x0 = x.saturating_sub(radius);
                let x1 = x.saturating_add(radius).saturating_add(1).min(self.width);
                let area = ((x1 - x0) * h) as f64;
                let mean = self.query_table(&self.sum, x0, y0, x1, y1) / area;
                out.push(mean as f32);
            }
        }
        out
    }

    #[inline]
    fn validate_rect(
        &self,
        x0: usize,
        y0: usize,
        x1: usize,
        y1: usize,
    ) -> Result<(), IntegralError> {
        if x0 > self.width || x1 > self.width || y0 > self.height || y1 > self.height {
            return Err(IntegralError::RectOutOfBounds);
        }
        if x0 >= x1 || y0 >= y1 {
            return Err(IntegralError::EmptyRect);
        }
        Ok(())
    }

    #[inline]
    fn query_table(&self, table: &[f64], x0: usize, y0: usize, x1: usize, y1: usize) -> f64 {
        let stride = self.width + 1;
        let row0 = y0 * stride;
        let row1 = y1 * stride;
        (table[row1 + x1] - table[row0 + x1]) - (table[row1 + x0] - table[row0 + x0])
    }
}
