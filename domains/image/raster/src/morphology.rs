//! Grayscale mathematical morphology on 2D `f32` images.
//!
//! Provides flat-structuring-element erosion, dilation, opening, closing,
//! morphological gradient, white top-hat, and black-hat operations on pure CPU.
//!
//! - [`StructuringElement::Rect`] uses a separable 1D van Herk / Gil-Werman
//!   running min/max algorithm (`O(1)` comparisons per pixel, independent of
//!   radius).
//! - [`StructuringElement::Disk`] uses a row-span decomposition of the exact
//!   Euclidean disk `{ (dx, dy) | dx^2 + dy^2 <= r^2 }`.
//! - [`StructuringElement::Custom`] uses a run-encoded direct masked scan with
//!   standard morphological reflection for dilation so that opening and closing
//!   form an exact adjunction and dilating a single bright pixel stamps the
//!   structuring element's footprint directly.
//!
//! All comparisons use a total IEEE-754 ordering on finite values (treating
//! `-0.0 < +0.0`), guaranteeing bit-identical results across platforms and
//! between separable van Herk / Gil-Werman and direct scans.

use std::fmt;

/// Maximum supported structuring-element radius (inclusive).
pub const MAX_RADIUS: u32 = 4096;

/// Single-channel row-major `f32` grayscale image.
///
/// Valid images have `width > 0`, `height > 0`, `data.len() == width * height`,
/// and exclusively finite samples (no `NaN` or infinities).
#[derive(Clone, Debug, PartialEq)]
pub struct GrayImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<f32>,
}

impl GrayImage {
    /// Creates and validates a [`GrayImage`] from an owned buffer.
    pub fn new(width: u32, height: u32, data: Vec<f32>) -> Result<Self, MorphError> {
        let image = Self {
            width,
            height,
            data,
        };
        image.validate()?;
        Ok(image)
    }

    /// Creates and validates a [`GrayImage`] by copying samples from a slice.
    pub fn from_slice(width: u32, height: u32, data: &[f32]) -> Result<Self, MorphError> {
        validate_image_parts(width, height, data)?;
        Ok(Self {
            width,
            height,
            data: data.to_vec(),
        })
    }

    /// Creates a [`GrayImage`] filled with a single finite sample value.
    pub fn filled(width: u32, height: u32, value: f32) -> Result<Self, MorphError> {
        let len = validate_dims(width, height)?;
        if !value.is_finite() {
            return Err(MorphError::NonFiniteSample {
                index: 0,
                value_bits: value.to_bits(),
            });
        }
        Ok(Self {
            width,
            height,
            data: vec![value; len],
        })
    }

    /// Validates dimensions, buffer length, and finiteness of all samples.
    pub fn validate(&self) -> Result<(), MorphError> {
        validate_image_parts(self.width, self.height, &self.data)
    }

    /// Returns the sample at `(x, y)` if in bounds and present in `data`.
    pub fn get(&self, x: u32, y: u32) -> Option<f32> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize)
            .checked_mul(self.width as usize)?
            .checked_add(x as usize)?;
        self.data.get(idx).copied()
    }

    /// Returns the underlying row-major sample slice.
    pub fn as_slice(&self) -> &[f32] {
        &self.data
    }
}

/// Flat (binary-support) structuring element for grayscale morphology.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StructuringElement {
    /// Axis-aligned rectangle spanning `[-rx, rx] x [-ry, ry]` (size `(2*rx + 1) x (2*ry + 1)`).
    ///
    /// Executed with separable 1D van Herk / Gil-Werman running extrema.
    Rect { rx: u32, ry: u32 },
    /// Euclidean disk `{ (dx, dy) | dx^2 + dy^2 <= r^2 }` centered at `(0, 0)`.
    ///
    /// Executed with row-span decomposition.
    Disk { r: u32 },
    /// Arbitrary row-major binary mask of dimensions `w x h` with origin at `anchor = (ax, ay)`.
    ///
    /// Each `true` entry at `(mx, my)` represents offset `(mx - ax, my - ay)`.
    Custom {
        w: u32,
        h: u32,
        mask: Vec<bool>,
        anchor: (u32, u32),
    },
}

impl StructuringElement {
    /// Convenience constructor for [`StructuringElement::Rect`].
    pub fn rect(rx: u32, ry: u32) -> Self {
        Self::Rect { rx, ry }
    }

    /// Convenience constructor for [`StructuringElement::Disk`].
    pub fn disk(r: u32) -> Self {
        Self::Disk { r }
    }

    /// Convenience constructor for [`StructuringElement::Custom`].
    pub fn custom(w: u32, h: u32, mask: Vec<bool>, anchor: (u32, u32)) -> Self {
        Self::Custom { w, h, mask, anchor }
    }

    /// Validates radii, dimensions, mask length, non-emptiness, and anchor bounds.
    pub fn validate(&self) -> Result<(), MorphError> {
        match self {
            Self::Rect { rx, ry } => {
                let max_r = (*rx).max(*ry);
                if max_r > MAX_RADIUS {
                    return Err(MorphError::RadiusTooLarge {
                        radius: max_r,
                        max: MAX_RADIUS,
                    });
                }
                Ok(())
            }
            Self::Disk { r } => {
                if *r > MAX_RADIUS {
                    return Err(MorphError::RadiusTooLarge {
                        radius: *r,
                        max: MAX_RADIUS,
                    });
                }
                Ok(())
            }
            Self::Custom {
                w,
                h,
                mask,
                anchor: (ax, ay),
            } => {
                if *w == 0 || *h == 0 {
                    return Err(MorphError::ZeroKernelDimension {
                        width: *w,
                        height: *h,
                    });
                }
                let expected = (*w as usize)
                    .checked_mul(*h as usize)
                    .ok_or(MorphError::KernelDimensionOverflow)?;
                if mask.len() != expected {
                    return Err(MorphError::KernelMaskLengthMismatch {
                        expected,
                        actual: mask.len(),
                    });
                }
                if *ax >= *w || *ay >= *h {
                    return Err(MorphError::AnchorOutOfBounds {
                        anchor: (*ax, *ay),
                        width: *w,
                        height: *h,
                    });
                }
                let reach_x = (*ax).max(*w - 1 - *ax);
                let reach_y = (*ay).max(*h - 1 - *ay);
                let max_reach = reach_x.max(reach_y);
                if max_reach > MAX_RADIUS {
                    return Err(MorphError::RadiusTooLarge {
                        radius: max_reach,
                        max: MAX_RADIUS,
                    });
                }
                if !mask.iter().any(|&active| active) {
                    return Err(MorphError::EmptyCustomMask);
                }
                Ok(())
            }
        }
    }
}

/// Out-of-bounds sampling policy for morphological neighborhoods.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Border {
    /// Clamp out-of-bounds coordinates to the nearest valid image pixel.
    #[default]
    Replicate,
    /// Substitute a fixed finite constant for any out-of-bounds sample.
    Constant(f32),
    /// Exclude out-of-bounds structuring-element taps from the min/max reduction.
    ///
    /// If a [`StructuringElement::Custom`] with an inactive anchor falls
    /// completely outside the image at some pixel, that pixel retains its
    /// original value so outputs remain finite.
    Ignore,
}

impl Border {
    /// Validates the border specification (rejecting non-finite constants).
    pub fn validate(self) -> Result<(), MorphError> {
        if let Self::Constant(value) = self
            && !value.is_finite()
        {
            return Err(MorphError::NonFiniteBorderValue {
                value_bits: value.to_bits(),
            });
        }
        Ok(())
    }
}

/// Validation or arithmetic failure returned by grayscale morphology operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MorphError {
    ZeroDimension {
        width: u32,
        height: u32,
    },
    DimensionOverflow,
    DataLengthMismatch {
        expected: usize,
        actual: usize,
    },
    NonFiniteSample {
        index: usize,
        value_bits: u32,
    },
    NonFiniteResult {
        index: usize,
        value_bits: u32,
    },
    RadiusTooLarge {
        radius: u32,
        max: u32,
    },
    ZeroKernelDimension {
        width: u32,
        height: u32,
    },
    KernelDimensionOverflow,
    KernelMaskLengthMismatch {
        expected: usize,
        actual: usize,
    },
    EmptyCustomMask,
    AnchorOutOfBounds {
        anchor: (u32, u32),
        width: u32,
        height: u32,
    },
    NonFiniteBorderValue {
        value_bits: u32,
    },
}

impl fmt::Display for MorphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDimension { width, height } => {
                write!(f, "image dimensions must be non-zero, got {width}x{height}")
            }
            Self::DimensionOverflow => write!(f, "image dimensions overflow usize"),
            Self::DataLengthMismatch { expected, actual } => {
                write!(f, "expected {expected} samples, got {actual}")
            }
            Self::NonFiniteSample { index, value_bits } => {
                write!(
                    f,
                    "sample at index {index} must be finite (bits 0x{value_bits:08x})"
                )
            }
            Self::NonFiniteResult { index, value_bits } => {
                write!(
                    f,
                    "output sample at index {index} is non-finite (bits 0x{value_bits:08x})"
                )
            }
            Self::RadiusTooLarge { radius, max } => {
                write!(f, "structuring-element radius {radius} exceeds limit {max}")
            }
            Self::ZeroKernelDimension { width, height } => {
                write!(
                    f,
                    "custom structuring-element dimensions must be non-zero, got {width}x{height}"
                )
            }
            Self::KernelDimensionOverflow => {
                write!(f, "custom structuring-element dimensions overflow usize")
            }
            Self::KernelMaskLengthMismatch { expected, actual } => {
                write!(
                    f,
                    "custom structuring-element mask expected {expected} entries, got {actual}"
                )
            }
            Self::EmptyCustomMask => {
                write!(
                    f,
                    "custom structuring-element mask must contain at least one true entry"
                )
            }
            Self::AnchorOutOfBounds {
                anchor: (ax, ay),
                width,
                height,
            } => {
                write!(
                    f,
                    "custom structuring-element anchor ({ax}, {ay}) is outside {width}x{height}"
                )
            }
            Self::NonFiniteBorderValue { value_bits } => {
                write!(
                    f,
                    "constant border value must be finite (bits 0x{value_bits:08x})"
                )
            }
        }
    }
}

impl std::error::Error for MorphError {}

/// Grayscale erosion: `(f ⊖ B)(p) = min_{b in B} f(p + b)`.
pub fn erode(
    image: &GrayImage,
    se: &StructuringElement,
    border: Border,
) -> Result<GrayImage, MorphError> {
    validate_inputs(image, se, border)?;
    Ok(apply_op(image, se, border, Op::Min))
}

/// Grayscale dilation: `(f ⊕ B)(p) = max_{b in B} f(p - b)`.
pub fn dilate(
    image: &GrayImage,
    se: &StructuringElement,
    border: Border,
) -> Result<GrayImage, MorphError> {
    validate_inputs(image, se, border)?;
    Ok(apply_op(image, se, border, Op::Max))
}

/// Morphological opening: `dilate(erode(image, se, border), se, border)`.
pub fn open(
    image: &GrayImage,
    se: &StructuringElement,
    border: Border,
) -> Result<GrayImage, MorphError> {
    validate_inputs(image, se, border)?;
    let eroded = apply_op(image, se, border, Op::Min);
    Ok(apply_op(&eroded, se, border, Op::Max))
}

/// Morphological closing: `erode(dilate(image, se, border), se, border)`.
pub fn close(
    image: &GrayImage,
    se: &StructuringElement,
    border: Border,
) -> Result<GrayImage, MorphError> {
    validate_inputs(image, se, border)?;
    let dilated = apply_op(image, se, border, Op::Max);
    Ok(apply_op(&dilated, se, border, Op::Min))
}

/// Beucher morphological gradient: `dilate(image, se, border) - erode(image, se, border)`.
///
/// Returns [`MorphError::NonFiniteResult`] if subtracting any pixel pair overflows to a
/// non-finite `f32`.
pub fn morphological_gradient(
    image: &GrayImage,
    se: &StructuringElement,
    border: Border,
) -> Result<GrayImage, MorphError> {
    validate_inputs(image, se, border)?;
    let dilated = apply_op(image, se, border, Op::Max);
    let eroded = apply_op(image, se, border, Op::Min);
    let data = subtract_finite(&dilated.data, &eroded.data)?;
    Ok(GrayImage {
        width: image.width,
        height: image.height,
        data,
    })
}

/// White top-hat transform: `image - open(image, se, border)`.
///
/// Isolates bright structures smaller than `se`. Returns [`MorphError::NonFiniteResult`] if
/// subtracting any pixel pair overflows to a non-finite `f32`.
pub fn top_hat(
    image: &GrayImage,
    se: &StructuringElement,
    border: Border,
) -> Result<GrayImage, MorphError> {
    validate_inputs(image, se, border)?;
    let eroded = apply_op(image, se, border, Op::Min);
    let opened = apply_op(&eroded, se, border, Op::Max);
    let data = subtract_finite(&image.data, &opened.data)?;
    Ok(GrayImage {
        width: image.width,
        height: image.height,
        data,
    })
}

/// Black-hat (bottom-hat) transform: `close(image, se, border) - image`.
///
/// Isolates dark structures smaller than `se`. Returns [`MorphError::NonFiniteResult`] if
/// subtracting any pixel pair overflows to a non-finite `f32`.
pub fn black_hat(
    image: &GrayImage,
    se: &StructuringElement,
    border: Border,
) -> Result<GrayImage, MorphError> {
    validate_inputs(image, se, border)?;
    let dilated = apply_op(image, se, border, Op::Max);
    let closed = apply_op(&dilated, se, border, Op::Min);
    let data = subtract_finite(&closed.data, &image.data)?;
    Ok(GrayImage {
        width: image.width,
        height: image.height,
        data,
    })
}

fn subtract_finite(lhs: &[f32], rhs: &[f32]) -> Result<Vec<f32>, MorphError> {
    debug_assert_eq!(lhs.len(), rhs.len());
    let mut data = Vec::with_capacity(lhs.len());
    for (index, (&a, &b)) in lhs.iter().zip(rhs.iter()).enumerate() {
        let diff = a - b;
        if !diff.is_finite() {
            return Err(MorphError::NonFiniteResult {
                index,
                value_bits: diff.to_bits(),
            });
        }
        data.push(diff);
    }
    Ok(data)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Min,
    Max,
}

impl Op {
    #[inline]
    fn combine(self, a: f32, b: f32) -> f32 {
        match self {
            // Total order on non-NaN IEEE-754 floats: -inf < ... < -0.0 < +0.0 < ... < +inf.
            // Commutative, associative, idempotent, and exact dual under unary negation.
            Self::Min => {
                if a < b || (a == b && a.is_sign_negative()) {
                    a
                } else {
                    b
                }
            }
            Self::Max => {
                if a > b || (a == b && a.is_sign_positive()) {
                    a
                } else {
                    b
                }
            }
        }
    }

    #[inline]
    fn identity(self) -> f32 {
        match self {
            Self::Min => f32::INFINITY,
            Self::Max => f32::NEG_INFINITY,
        }
    }
}

fn validate_dims(width: u32, height: u32) -> Result<usize, MorphError> {
    if width == 0 || height == 0 {
        return Err(MorphError::ZeroDimension { width, height });
    }
    (width as usize)
        .checked_mul(height as usize)
        .ok_or(MorphError::DimensionOverflow)
}

fn validate_image_parts(width: u32, height: u32, data: &[f32]) -> Result<(), MorphError> {
    let expected = validate_dims(width, height)?;
    if data.len() != expected {
        return Err(MorphError::DataLengthMismatch {
            expected,
            actual: data.len(),
        });
    }
    for (index, &sample) in data.iter().enumerate() {
        if !sample.is_finite() {
            return Err(MorphError::NonFiniteSample {
                index,
                value_bits: sample.to_bits(),
            });
        }
    }
    Ok(())
}

fn validate_inputs(
    image: &GrayImage,
    se: &StructuringElement,
    border: Border,
) -> Result<(), MorphError> {
    image.validate()?;
    se.validate()?;
    border.validate()?;
    Ok(())
}

fn apply_op(image: &GrayImage, se: &StructuringElement, border: Border, op: Op) -> GrayImage {
    let w = image.width as usize;
    let h = image.height as usize;
    let data = match se {
        StructuringElement::Rect { rx, ry } => {
            apply_rect(&image.data, w, h, *rx as usize, *ry as usize, border, op)
        }
        StructuringElement::Disk { r } => apply_disk(&image.data, w, h, *r, border, op),
        StructuringElement::Custom {
            w: kw,
            h: kh,
            mask,
            anchor,
        } => apply_custom(&image.data, w, h, *kw, *kh, mask, *anchor, border, op),
    };
    GrayImage {
        width: image.width,
        height: image.height,
        data,
    }
}

struct VhgwScratch {
    buf: Vec<f32>,
    prefix: Vec<f32>,
    suffix: Vec<f32>,
}

impl VhgwScratch {
    fn new(padded_len: usize) -> Self {
        Self {
            buf: vec![0.0; padded_len],
            prefix: vec![0.0; padded_len],
            suffix: vec![0.0; padded_len],
        }
    }
}

/// 1D sliding window min/max using van Herk / Gil-Werman in `O(n)` time (`<= 3` ops/sample).
fn vhgw_1d(
    src: &[f32],
    dst: &mut [f32],
    radius: usize,
    border: Border,
    op: Op,
    scratch: &mut VhgwScratch,
) {
    let n = src.len();
    debug_assert_eq!(dst.len(), n);
    debug_assert!(n > 0);

    if radius == 0 {
        dst.copy_from_slice(src);
        return;
    }

    // When `radius >= n - 1` (and `radius >= 1`), every index's window covers the
    // entire signal `[0, n)` plus out-of-bounds padding on at least one side.
    if radius >= n - 1 {
        let mut acc = src[0];
        for &v in &src[1..] {
            acc = op.combine(acc, v);
        }
        if let Border::Constant(c) = border {
            acc = op.combine(acc, c);
        }
        dst.fill(acc);
        return;
    }

    let window = 2 * radius + 1;
    let padded_len = n + 2 * radius;
    debug_assert_eq!(scratch.buf.len(), padded_len);

    let (left_pad, right_pad) = match border {
        Border::Replicate => (src[0], src[n - 1]),
        Border::Constant(c) => (c, c),
        Border::Ignore => (op.identity(), op.identity()),
    };

    scratch.buf[..radius].fill(left_pad);
    scratch.buf[radius..radius + n].copy_from_slice(src);
    scratch.buf[radius + n..padded_len].fill(right_pad);

    let buf = &scratch.buf;
    let prefix = &mut scratch.prefix;
    let suffix = &mut scratch.suffix;

    // Forward prefix reduction within each block of length `window`.
    let mut block_start = 0;
    while block_start < padded_len {
        let block_end = (block_start + window).min(padded_len);
        let mut acc = buf[block_start];
        prefix[block_start] = acc;
        for i in (block_start + 1)..block_end {
            acc = op.combine(acc, buf[i]);
            prefix[i] = acc;
        }

        // Backward suffix reduction within the same block.
        let last = block_end - 1;
        let mut acc = buf[last];
        suffix[last] = acc;
        for i in (block_start..last).rev() {
            acc = op.combine(buf[i], acc);
            suffix[i] = acc;
        }

        block_start = block_end;
    }

    // Every window `[i, i + window - 1]` either aligns with a single block
    // or spans the suffix of block `b` and prefix of block `b + 1`.
    let offset = window - 1;
    for i in 0..n {
        dst[i] = op.combine(suffix[i], prefix[i + offset]);
    }
}

fn apply_rect(
    src: &[f32],
    w: usize,
    h: usize,
    rx: usize,
    ry: usize,
    border: Border,
    op: Op,
) -> Vec<f32> {
    if rx == 0 && ry == 0 {
        return src.to_vec();
    }

    // Horizontal pass.
    let horiz: Vec<f32>;
    let after_horiz: &[f32] = if rx == 0 {
        src
    } else {
        let mut tmp = vec![0.0; w * h];
        let scratch_len = if rx < w - 1 { w + 2 * rx } else { 0 };
        let mut scratch = VhgwScratch::new(scratch_len);
        for y in 0..h {
            let row_start = y * w;
            let row_end = row_start + w;
            vhgw_1d(
                &src[row_start..row_end],
                &mut tmp[row_start..row_end],
                rx,
                border,
                op,
                &mut scratch,
            );
        }
        if ry == 0 {
            return tmp;
        }
        horiz = tmp;
        &horiz
    };

    // Vertical pass.
    let mut out = vec![0.0; w * h];
    let scratch_len = if ry < h - 1 { h + 2 * ry } else { 0 };
    let mut scratch = VhgwScratch::new(scratch_len);
    let mut col_in = vec![0.0; h];
    let mut col_out = vec![0.0; h];

    for x in 0..w {
        for y in 0..h {
            col_in[y] = after_horiz[y * w + x];
        }
        vhgw_1d(&col_in, &mut col_out, ry, border, op, &mut scratch);
        for y in 0..h {
            out[y * w + x] = col_out[y];
        }
    }

    out
}

fn apply_disk(src: &[f32], w: usize, h: usize, r: u32, border: Border, op: Op) -> Vec<f32> {
    if r == 0 {
        return src.to_vec();
    }

    let r_i64 = i64::from(r);
    let r2 = r_i64 * r_i64;
    let mut spans = Vec::with_capacity(2 * (r as usize) + 1);
    for dy in -r_i64..=r_i64 {
        let rem = (r2 - dy * dy) as u64;
        let hx = rem.isqrt() as isize;
        spans.push((dy as isize, hx));
    }

    let w_i = w as isize;
    let h_i = h as isize;
    let mut out = vec![0.0; w * h];

    for y in 0..h {
        let y_i = y as isize;
        let out_row = &mut out[y * w..(y + 1) * w];
        for (x, dst_px) in out_row.iter_mut().enumerate() {
            let x_i = x as isize;
            let mut acc = op.identity();

            for &(dy, hx) in &spans {
                let ny = y_i + dy;
                match border {
                    Border::Replicate => {
                        let row = ny.clamp(0, h_i - 1) as usize;
                        let row_slice = &src[row * w..(row + 1) * w];
                        let x0 = (x_i - hx).max(0) as usize;
                        let x1 = (x_i + hx).min(w_i - 1) as usize;
                        for &v in &row_slice[x0..=x1] {
                            acc = op.combine(acc, v);
                        }
                    }
                    Border::Ignore => {
                        if ny < 0 || ny >= h_i {
                            continue;
                        }
                        let row = ny as usize;
                        let row_slice = &src[row * w..(row + 1) * w];
                        let x0 = (x_i - hx).max(0) as usize;
                        let x1 = (x_i + hx).min(w_i - 1) as usize;
                        for &v in &row_slice[x0..=x1] {
                            acc = op.combine(acc, v);
                        }
                    }
                    Border::Constant(c) => {
                        if ny < 0 || ny >= h_i {
                            acc = op.combine(acc, c);
                            continue;
                        }
                        let row = ny as usize;
                        let row_slice = &src[row * w..(row + 1) * w];
                        let left = x_i - hx;
                        let right = x_i + hx;
                        if left < 0 || right >= w_i {
                            acc = op.combine(acc, c);
                        }
                        let x0 = left.max(0) as usize;
                        let x1 = right.min(w_i - 1) as usize;
                        for &v in &row_slice[x0..=x1] {
                            acc = op.combine(acc, v);
                        }
                    }
                }
            }

            *dst_px = acc;
        }
    }

    out
}

#[derive(Clone, Copy)]
struct MaskRun {
    dy: isize,
    dx_start: isize,
    dx_end: isize,
}

fn build_custom_runs(
    kw: u32,
    kh: u32,
    mask: &[bool],
    anchor: (u32, u32),
    reflect: bool,
) -> Vec<MaskRun> {
    let kw_u = kw as usize;
    let kh_u = kh as usize;
    let ax = anchor.0 as isize;
    let ay = anchor.1 as isize;
    let mut runs = Vec::new();

    for my in 0..kh_u {
        let row = &mask[my * kw_u..(my + 1) * kw_u];
        let mut mx = 0;
        while mx < kw_u {
            if !row[mx] {
                mx += 1;
                continue;
            }
            let start = mx;
            while mx + 1 < kw_u && row[mx + 1] {
                mx += 1;
            }
            let end = mx;
            if reflect {
                runs.push(MaskRun {
                    dy: ay - my as isize,
                    dx_start: ax - end as isize,
                    dx_end: ax - start as isize,
                });
            } else {
                runs.push(MaskRun {
                    dy: my as isize - ay,
                    dx_start: start as isize - ax,
                    dx_end: end as isize - ax,
                });
            }
            mx += 1;
        }
    }

    runs.sort_by_key(|run| (run.dy, run.dx_start, run.dx_end));
    runs
}

#[allow(clippy::too_many_arguments)]
fn apply_custom(
    src: &[f32],
    w: usize,
    h: usize,
    kw: u32,
    kh: u32,
    mask: &[bool],
    anchor: (u32, u32),
    border: Border,
    op: Op,
) -> Vec<f32> {
    // Dilation reflects the structuring element so that (erode, dilate) forms an adjunction
    // and dilating a single bright pixel reproduces the mask footprint unreflected.
    let reflect = matches!(op, Op::Max);
    let runs = build_custom_runs(kw, kh, mask, anchor, reflect);

    let w_i = w as isize;
    let h_i = h as isize;
    let mut out = vec![0.0; w * h];

    for y in 0..h {
        let y_i = y as isize;
        let out_row = &mut out[y * w..(y + 1) * w];
        for (x, dst_px) in out_row.iter_mut().enumerate() {
            let x_i = x as isize;
            let mut acc = op.identity();
            let mut any_hit = false;

            for run in &runs {
                let ny = y_i + run.dy;
                let left = x_i + run.dx_start;
                let right = x_i + run.dx_end;

                match border {
                    Border::Replicate => {
                        let row = ny.clamp(0, h_i - 1) as usize;
                        let row_slice = &src[row * w..(row + 1) * w];
                        if right < 0 {
                            acc = op.combine(acc, row_slice[0]);
                        } else if left >= w_i {
                            acc = op.combine(acc, row_slice[w - 1]);
                        } else {
                            let x0 = left.max(0) as usize;
                            let x1 = right.min(w_i - 1) as usize;
                            for &v in &row_slice[x0..=x1] {
                                acc = op.combine(acc, v);
                            }
                        }
                        any_hit = true;
                    }
                    Border::Constant(c) => {
                        if ny < 0 || ny >= h_i {
                            acc = op.combine(acc, c);
                        } else {
                            if left < 0 || right >= w_i {
                                acc = op.combine(acc, c);
                            }
                            if right >= 0 && left < w_i {
                                let row = ny as usize;
                                let row_slice = &src[row * w..(row + 1) * w];
                                let x0 = left.max(0) as usize;
                                let x1 = right.min(w_i - 1) as usize;
                                for &v in &row_slice[x0..=x1] {
                                    acc = op.combine(acc, v);
                                }
                            }
                        }
                        any_hit = true;
                    }
                    Border::Ignore => {
                        if ny < 0 || ny >= h_i || right < 0 || left >= w_i {
                            continue;
                        }
                        let row = ny as usize;
                        let row_slice = &src[row * w..(row + 1) * w];
                        let x0 = left.max(0) as usize;
                        let x1 = right.min(w_i - 1) as usize;
                        for &v in &row_slice[x0..=x1] {
                            acc = op.combine(acc, v);
                        }
                        any_hit = true;
                    }
                }
            }

            *dst_px = if any_hit { acc } else { src[y * w + x] };
        }
    }

    out
}
