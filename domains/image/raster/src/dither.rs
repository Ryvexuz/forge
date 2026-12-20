//! Error-diffusion and ordered dithering for normalized `f32` images.
//!
//! All input samples and palette entries are validated to be finite and in
//! `[0, 1]`. Alpha is passed through untouched for level quantization and for
//! opaque palettes (all entries with alpha `1.0`). When a palette contains
//! translucent entries (`alpha < 1.0`), alpha participates in distance and
//! error propagation for alpha-bearing images (2 or 4 channels).

use std::fmt;

/// Row-major interleaved image with `channels` in `1..=4` and samples in `[0, 1]`.
#[derive(Clone, Debug, PartialEq)]
pub struct DitherImage {
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub data: Vec<f32>,
}

/// RGBA color palette with finite entries in `[0, 1]`.
///
/// Must contain between `1` and `65_536` colors (inclusive).
#[derive(Clone, Debug, PartialEq)]
pub struct Palette {
    pub colors: Vec<[f32; 4]>,
}

/// Dithering algorithm selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DitherMethod {
    FloydSteinberg,
    JarvisJudiceNinke,
    Atkinson,
    Sierra2,
    /// Ordered dithering using a Bayer threshold matrix of size `2`, `4`, or `8`.
    Bayer(u8),
    /// Direct nearest-level or nearest-palette quantization without dithering.
    Threshold,
}

/// Options controlling scanning order and optional level override.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DitherOptions {
    /// Alternate scan direction on odd rows during error diffusion.
    pub serpentine: bool,
    /// Optional uniform quantization level count (`>= 2`).
    ///
    /// When `Some(levels)` is supplied alongside [`Quantizer::Levels`], this
    /// value overrides the quantizer's level count. Always validated when `Some`.
    pub levels_per_channel: Option<u8>,
}

/// Target quantization scheme.
#[derive(Clone, Debug, PartialEq)]
pub enum Quantizer {
    /// Uniformly spaced levels per color channel in `[0, 1]` (must be `>= 2`).
    Levels(u8),
    /// Nearest color entry in the palette by squared Euclidean distance.
    Palette(Palette),
}

/// Output image and optional palette index map.
#[derive(Clone, Debug, PartialEq)]
pub struct DitherOutput {
    /// Row-major palette indices when using [`Quantizer::Palette`], otherwise `None`.
    pub indices: Option<Vec<u16>>,
    /// Row-major interleaved quantized samples matching the input layout.
    pub data: Vec<f32>,
}

/// Validation failure returned by [`dither`] or [`bayer_matrix`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DitherError {
    ZeroDimension {
        width: u32,
        height: u32,
    },
    InvalidChannels {
        channels: u8,
    },
    DimensionOverflow,
    DataLengthMismatch {
        expected: usize,
        actual: usize,
    },
    InvalidSample {
        index: usize,
        value_bits: u32,
    },
    EmptyPalette,
    PaletteTooLarge {
        len: usize,
    },
    InvalidPaletteSample {
        entry: usize,
        channel: usize,
        value_bits: u32,
    },
    InvalidLevels {
        levels: u8,
    },
    InvalidBayerSize {
        size: u8,
    },
}

impl fmt::Display for DitherError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDimension { width, height } => {
                write!(f, "image dimensions must be non-zero, got {width}x{height}")
            }
            Self::InvalidChannels { channels } => {
                write!(f, "channel count must be in 1..=4, got {channels}")
            }
            Self::DimensionOverflow => write!(f, "image dimensions overflow usize"),
            Self::DataLengthMismatch { expected, actual } => {
                write!(f, "expected {expected} samples, got {actual}")
            }
            Self::InvalidSample { index, value_bits } => {
                let value = f32::from_bits(*value_bits);
                write!(
                    f,
                    "image sample at index {index} must be finite and in [0, 1], got {value}"
                )
            }
            Self::EmptyPalette => write!(f, "palette must contain at least one color"),
            Self::PaletteTooLarge { len } => {
                write!(f, "palette must contain at most 65536 colors, got {len}")
            }
            Self::InvalidPaletteSample {
                entry,
                channel,
                value_bits,
            } => {
                let value = f32::from_bits(*value_bits);
                write!(
                    f,
                    "palette entry {entry} channel {channel} must be finite and in [0, 1], got {value}"
                )
            }
            Self::InvalidLevels { levels } => {
                write!(f, "levels per channel must be >= 2, got {levels}")
            }
            Self::InvalidBayerSize { size } => {
                write!(f, "Bayer matrix size must be 2, 4, or 8, got {size}")
            }
        }
    }
}

impl std::error::Error for DitherError {}

const MAX_PALETTE_LEN: usize = u16::MAX as usize + 1;

/// Error-diffusion tap `(dx, dy, weight)` relative to the current pixel.
///
/// `dx` is negated on right-to-left serpentine rows.
type KernelTap = (i32, i32, f32);

/// Floyd-Steinberg kernel (sum = 16/16 = 1.0).
const FLOYD_STEINBERG: &[KernelTap] = &[
    (1, 0, 7.0 / 16.0),
    (-1, 1, 3.0 / 16.0),
    (0, 1, 5.0 / 16.0),
    (1, 1, 1.0 / 16.0),
];

/// Jarvis-Judice-Ninke kernel (sum = 48/48 = 1.0).
const JARVIS_JUDICE_NINKE: &[KernelTap] = &[
    (1, 0, 7.0 / 48.0),
    (2, 0, 5.0 / 48.0),
    (-2, 1, 3.0 / 48.0),
    (-1, 1, 5.0 / 48.0),
    (0, 1, 7.0 / 48.0),
    (1, 1, 5.0 / 48.0),
    (2, 1, 3.0 / 48.0),
    (-2, 2, 1.0 / 48.0),
    (-1, 2, 3.0 / 48.0),
    (0, 2, 5.0 / 48.0),
    (1, 2, 3.0 / 48.0),
    (2, 2, 1.0 / 48.0),
];

/// Atkinson kernel (sum = 6/8 = 0.75; intentionally drops 25% of error).
const ATKINSON: &[KernelTap] = &[
    (1, 0, 1.0 / 8.0),
    (2, 0, 1.0 / 8.0),
    (-1, 1, 1.0 / 8.0),
    (0, 1, 1.0 / 8.0),
    (1, 1, 1.0 / 8.0),
    (0, 2, 1.0 / 8.0),
];

/// Sierra two-row kernel (sum = 16/16 = 1.0).
const SIERRA2: &[KernelTap] = &[
    (1, 0, 4.0 / 16.0),
    (2, 0, 3.0 / 16.0),
    (-2, 1, 1.0 / 16.0),
    (-1, 1, 2.0 / 16.0),
    (0, 1, 3.0 / 16.0),
    (1, 1, 2.0 / 16.0),
    (2, 1, 1.0 / 16.0),
];

fn is_unit_sample(value: f32) -> bool {
    value.is_finite() && (0.0..=1.0).contains(&value)
}

fn bayer_indices(size: usize) -> Vec<u32> {
    if size == 1 {
        return vec![0];
    }
    let half = size / 2;
    let prev = bayer_indices(half);
    let mut out = vec![0u32; size * size];
    for y in 0..half {
        for x in 0..half {
            let v = prev[y * half + x] * 4;
            out[y * size + x] = v;
            out[y * size + (x + half)] = v + 2;
            out[(y + half) * size + x] = v + 3;
            out[(y + half) * size + (x + half)] = v + 1;
        }
    }
    out
}

/// Returns the recursively generated `n x n` Bayer threshold matrix normalized to `(i + 0.5) / n²`.
///
/// Only sizes `2`, `4`, and `8` are accepted.
pub fn bayer_matrix(n: u8) -> Result<Vec<f32>, DitherError> {
    if !matches!(n, 2 | 4 | 8) {
        return Err(DitherError::InvalidBayerSize { size: n });
    }
    let size = usize::from(n);
    let denom = (size * size) as f32;
    Ok(bayer_indices(size)
        .into_iter()
        .map(|i| (i as f32 + 0.5) / denom)
        .collect())
}

fn validate_image(image: &DitherImage) -> Result<(usize, usize, usize), DitherError> {
    if image.width == 0 || image.height == 0 {
        return Err(DitherError::ZeroDimension {
            width: image.width,
            height: image.height,
        });
    }
    if !(1..=4).contains(&image.channels) {
        return Err(DitherError::InvalidChannels {
            channels: image.channels,
        });
    }
    let width = usize::try_from(image.width).map_err(|_| DitherError::DimensionOverflow)?;
    let height = usize::try_from(image.height).map_err(|_| DitherError::DimensionOverflow)?;
    let channels = usize::from(image.channels);
    let pixel_count = width
        .checked_mul(height)
        .ok_or(DitherError::DimensionOverflow)?;
    let expected = pixel_count
        .checked_mul(channels)
        .ok_or(DitherError::DimensionOverflow)?;
    if image.data.len() != expected {
        return Err(DitherError::DataLengthMismatch {
            expected,
            actual: image.data.len(),
        });
    }
    for (index, &value) in image.data.iter().enumerate() {
        if !is_unit_sample(value) {
            return Err(DitherError::InvalidSample {
                index,
                value_bits: value.to_bits(),
            });
        }
    }
    Ok((width, height, channels))
}

fn validate_palette(palette: &Palette) -> Result<bool, DitherError> {
    if palette.colors.is_empty() {
        return Err(DitherError::EmptyPalette);
    }
    if palette.colors.len() > MAX_PALETTE_LEN {
        return Err(DitherError::PaletteTooLarge {
            len: palette.colors.len(),
        });
    }
    let mut has_alpha = false;
    for (entry, color) in palette.colors.iter().enumerate() {
        for (channel, &value) in color.iter().enumerate() {
            if !is_unit_sample(value) {
                return Err(DitherError::InvalidPaletteSample {
                    entry,
                    channel,
                    value_bits: value.to_bits(),
                });
            }
        }
        if color[3] < 1.0 {
            has_alpha = true;
        }
    }
    Ok(has_alpha)
}

fn quantize_level(value: f32, levels: u8) -> f32 {
    let max_idx = (levels - 1) as f32;
    let rounded = (value.clamp(0.0, 1.0) * max_idx).round();
    (rounded / max_idx).clamp(0.0, 1.0)
}

fn nearest_palette_index(
    sample: [f32; 4],
    palette: &[[f32; 4]],
    compare_alpha: bool,
) -> (usize, [f32; 4]) {
    let mut best_idx = 0usize;
    let mut best_dist = f32::INFINITY;
    for (idx, entry) in palette.iter().enumerate() {
        let dr = sample[0] - entry[0];
        let dg = sample[1] - entry[1];
        let db = sample[2] - entry[2];
        let mut dist = dr * dr + dg * dg + db * db;
        if compare_alpha {
            let da = sample[3] - entry[3];
            dist += da * da;
        }
        // Strict `<` guarantees ties go to the lowest index.
        if dist < best_dist {
            best_dist = dist;
            best_idx = idx;
        }
    }
    (best_idx, palette[best_idx])
}

fn palette_bayer_spread(palette: &[[f32; 4]], channels: usize, compare_alpha: bool) -> f32 {
    let len = palette.len();
    if len <= 2 {
        return 1.0;
    }
    let is_grayscale = channels <= 2 || palette.iter().all(|c| c[0] == c[1] && c[1] == c[2]);
    let dims = match (is_grayscale, compare_alpha) {
        (true, false) => 1.0,
        (true, true) => 2.0,
        (false, false) => 3.0,
        (false, true) => 4.0,
    };
    let steps = ((len as f32).powf(1.0 / dims) - 1.0).max(1.0);
    1.0 / steps
}

fn color_channel_count(channels: usize) -> usize {
    match channels {
        1 | 2 => 1,
        3 | 4 => 3,
        _ => unreachable!("channels validated to be in 1..=4"),
    }
}

fn kernel_for_method(method: DitherMethod) -> Option<&'static [KernelTap]> {
    match method {
        DitherMethod::FloydSteinberg => Some(FLOYD_STEINBERG),
        DitherMethod::JarvisJudiceNinke => Some(JARVIS_JUDICE_NINKE),
        DitherMethod::Atkinson => Some(ATKINSON),
        DitherMethod::Sierra2 => Some(SIERRA2),
        DitherMethod::Bayer(_) | DitherMethod::Threshold => None,
    }
}

fn read_palette_sample(src: &[f32], base: usize, channels: usize) -> [f32; 4] {
    match channels {
        1 => [src[base], src[base], src[base], 1.0],
        2 => [src[base], src[base], src[base], src[base + 1]],
        3 => [src[base], src[base + 1], src[base + 2], 1.0],
        4 => [src[base], src[base + 1], src[base + 2], src[base + 3]],
        _ => unreachable!("channels validated to be in 1..=4"),
    }
}

fn write_palette_pixel(
    out: &mut [f32],
    original: &[f32],
    base: usize,
    channels: usize,
    chosen: [f32; 4],
    compare_alpha: bool,
) {
    match channels {
        1 => out[base] = chosen[0],
        2 => {
            out[base] = chosen[0];
            out[base + 1] = if compare_alpha {
                chosen[3]
            } else {
                original[base + 1]
            };
        }
        3 => {
            out[base] = chosen[0];
            out[base + 1] = chosen[1];
            out[base + 2] = chosen[2];
        }
        4 => {
            out[base] = chosen[0];
            out[base + 1] = chosen[1];
            out[base + 2] = chosen[2];
            out[base + 3] = if compare_alpha {
                chosen[3]
            } else {
                original[base + 3]
            };
        }
        _ => unreachable!("channels validated to be in 1..=4"),
    }
}

fn palette_error(
    sample: [f32; 4],
    chosen: [f32; 4],
    channels: usize,
    compare_alpha: bool,
) -> [f32; 4] {
    let mut err = [0.0f32; 4];
    match channels {
        1 => err[0] = sample[0] - chosen[0],
        2 => {
            err[0] = sample[0] - chosen[0];
            if compare_alpha {
                err[1] = sample[3] - chosen[3];
            }
        }
        3 => {
            err[0] = sample[0] - chosen[0];
            err[1] = sample[1] - chosen[1];
            err[2] = sample[2] - chosen[2];
        }
        4 => {
            err[0] = sample[0] - chosen[0];
            err[1] = sample[1] - chosen[1];
            err[2] = sample[2] - chosen[2];
            if compare_alpha {
                err[3] = sample[3] - chosen[3];
            }
        }
        _ => unreachable!("channels validated to be in 1..=4"),
    }
    err
}

#[allow(clippy::too_many_arguments)]
fn diffuse_error(
    buf: &mut [f32],
    width: usize,
    height: usize,
    channels: usize,
    x: usize,
    y: usize,
    dir: i64,
    kernel: &[KernelTap],
    active_channels: usize,
    err: [f32; 4],
) {
    let w = width as i64;
    let h = height as i64;
    let xi = x as i64;
    let yi = y as i64;
    for &(dx, dy, weight) in kernel {
        let nx = xi + i64::from(dx) * dir;
        let ny = yi + i64::from(dy);
        if nx >= 0 && nx < w && ny >= 0 && ny < h {
            let nbase = (ny as usize * width + nx as usize) * channels;
            for (c, &ec) in err.iter().enumerate().take(active_channels) {
                buf[nbase + c] += ec * weight;
            }
        }
    }
}

/// Dithers `image` using `method`, `quantizer`, and `opts`.
///
/// The result is completely deterministic and performs full input validation
/// before allocating working buffers.
pub fn dither(
    image: &DitherImage,
    method: DitherMethod,
    quantizer: &Quantizer,
    opts: DitherOptions,
) -> Result<DitherOutput, DitherError> {
    let (width, height, channels) = validate_image(image)?;

    if let Some(levels) = opts.levels_per_channel
        && levels < 2
    {
        return Err(DitherError::InvalidLevels { levels });
    }

    let bayer = match method {
        DitherMethod::Bayer(n) => Some((usize::from(n), bayer_matrix(n)?)),
        _ => None,
    };

    enum ValidatedQuantizer<'a> {
        Levels(u8),
        Palette {
            colors: &'a [[f32; 4]],
            has_alpha: bool,
        },
    }

    let validated = match quantizer {
        Quantizer::Levels(q_levels) => {
            if *q_levels < 2 {
                return Err(DitherError::InvalidLevels { levels: *q_levels });
            }
            ValidatedQuantizer::Levels(opts.levels_per_channel.unwrap_or(*q_levels))
        }
        Quantizer::Palette(palette) => {
            let has_alpha = validate_palette(palette)?;
            ValidatedQuantizer::Palette {
                colors: &palette.colors,
                has_alpha,
            }
        }
    };

    let pixel_count = width * height;
    let kernel = kernel_for_method(method);

    match validated {
        ValidatedQuantizer::Levels(levels) => {
            let color_ch = color_channel_count(channels);
            let mut out = image.data.clone();

            if let Some(kernel) = kernel {
                let mut buf = image.data.clone();
                for y in 0..height {
                    let reverse = opts.serpentine && (y % 2 == 1);
                    let dir = if reverse { -1i64 } else { 1i64 };
                    for step in 0..width {
                        let x = if reverse { width - 1 - step } else { step };
                        let base = (y * width + x) * channels;
                        let mut err = [0.0f32; 4];
                        for c in 0..color_ch {
                            let old = buf[base + c];
                            let new = quantize_level(old, levels);
                            out[base + c] = new;
                            err[c] = old - new;
                        }
                        diffuse_error(
                            &mut buf, width, height, channels, x, y, dir, kernel, color_ch, err,
                        );
                    }
                }
            } else if let Some((size, ref matrix)) = bayer {
                let spread = 1.0 / (levels - 1) as f32;
                for y in 0..height {
                    let my = (y % size) * size;
                    for x in 0..width {
                        let threshold = matrix[my + (x % size)];
                        let bias = (threshold - 0.5) * spread;
                        let base = (y * width + x) * channels;
                        for c in 0..color_ch {
                            out[base + c] = quantize_level(image.data[base + c] + bias, levels);
                        }
                    }
                }
            } else {
                for y in 0..height {
                    for x in 0..width {
                        let base = (y * width + x) * channels;
                        for c in 0..color_ch {
                            out[base + c] = quantize_level(image.data[base + c], levels);
                        }
                    }
                }
            }

            Ok(DitherOutput {
                indices: None,
                data: out,
            })
        }
        ValidatedQuantizer::Palette { colors, has_alpha } => {
            let compare_alpha = has_alpha && (channels == 2 || channels == 4);
            let active_ch = if compare_alpha {
                channels
            } else {
                color_channel_count(channels)
            };
            let mut indices = vec![0u16; pixel_count];
            let mut out = vec![0.0f32; image.data.len()];

            if let Some(kernel) = kernel {
                let mut buf = image.data.clone();
                for y in 0..height {
                    let reverse = opts.serpentine && (y % 2 == 1);
                    let dir = if reverse { -1i64 } else { 1i64 };
                    for step in 0..width {
                        let x = if reverse { width - 1 - step } else { step };
                        let px = y * width + x;
                        let base = px * channels;
                        let sample = read_palette_sample(&buf, base, channels);
                        let (idx, chosen) = nearest_palette_index(sample, colors, compare_alpha);
                        indices[px] = idx as u16;
                        write_palette_pixel(
                            &mut out,
                            &image.data,
                            base,
                            channels,
                            chosen,
                            compare_alpha,
                        );
                        let err = palette_error(sample, chosen, channels, compare_alpha);
                        diffuse_error(
                            &mut buf, width, height, channels, x, y, dir, kernel, active_ch, err,
                        );
                    }
                }
            } else if let Some((size, ref matrix)) = bayer {
                let spread = match opts.levels_per_channel {
                    Some(l) => 1.0 / (l - 1) as f32,
                    None => palette_bayer_spread(colors, channels, compare_alpha),
                };
                for y in 0..height {
                    let my = (y % size) * size;
                    for x in 0..width {
                        let px = y * width + x;
                        let base = px * channels;
                        let threshold = matrix[my + (x % size)];
                        let bias = (threshold - 0.5) * spread;
                        let mut sample = read_palette_sample(&image.data, base, channels);
                        sample[0] += bias;
                        sample[1] += bias;
                        sample[2] += bias;
                        if compare_alpha {
                            sample[3] += bias;
                        }
                        let (idx, chosen) = nearest_palette_index(sample, colors, compare_alpha);
                        indices[px] = idx as u16;
                        write_palette_pixel(
                            &mut out,
                            &image.data,
                            base,
                            channels,
                            chosen,
                            compare_alpha,
                        );
                    }
                }
            } else {
                for y in 0..height {
                    for x in 0..width {
                        let px = y * width + x;
                        let base = px * channels;
                        let sample = read_palette_sample(&image.data, base, channels);
                        let (idx, chosen) = nearest_palette_index(sample, colors, compare_alpha);
                        indices[px] = idx as u16;
                        write_palette_pixel(
                            &mut out,
                            &image.data,
                            base,
                            channels,
                            chosen,
                            compare_alpha,
                        );
                    }
                }
            }

            Ok(DitherOutput {
                indices: Some(indices),
                data: out,
            })
        }
    }
}
