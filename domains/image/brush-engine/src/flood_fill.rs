//! Tolerance-based scanline bucket fill for straight-alpha RGBA8 buffers.
//!
//! Uses an explicit-stack scanline fill (no recursion) with deterministic
//! integer math across platforms and zero `unsafe` code.

#![forbid(unsafe_code)]

use std::fmt;

/// Validation errors returned by [`fill_mask`] and [`apply_fill`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillError {
    /// Either width or height is zero.
    ZeroSize,
    /// The RGBA8 pixel buffer length does not equal `w * h * 4` (or overflows).
    SizeMismatch,
    /// The seed coordinate `(x, y)` lies outside `0..w` × `0..h`.
    SeedOutOfBounds,
    /// A mask slice or [`FillMask`] does not match the image dimensions `w × h`.
    MaskSizeMismatch,
}

impl fmt::Display for FillError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ZeroSize => "image dimensions must be non-zero",
            Self::SizeMismatch => "pixel buffer length does not match width * height * 4",
            Self::SeedOutOfBounds => "seed coordinate is out of image bounds",
            Self::MaskSizeMismatch => "mask dimensions or length do not match width * height",
        })
    }
}

impl std::error::Error for FillError {}

/// Neighbor connectivity used during contiguous flooding and edge antialiasing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Connectivity {
    /// Cardinal neighbors: left, right, up, down.
    #[default]
    Four,
    /// Cardinal and diagonal neighbors.
    Eight,
}

/// Source data sampled to decide whether each pixel matches the seed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SampleMode<'a> {
    /// Sample the input straight RGBA8 buffer (max per-channel diff including alpha).
    #[default]
    Layer,
    /// Sample a single-channel 8-bit mask of length `w * h`.
    Mask(&'a [u8]),
}

/// Configuration options for [`fill_mask`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FillOptions<'a> {
    /// Maximum allowed per-channel absolute difference from the seed pixel (`0..=255`).
    pub tolerance: u8,
    /// Neighbor connectivity for flood traversal and antialiased edge adjacency.
    pub connectivity: Connectivity,
    /// Buffer to sample when evaluating pixel differences against the seed.
    pub sample: SampleMode<'a>,
    /// When `true`, flood only the connected region containing the seed; when `false`,
    /// select every matching pixel globally.
    pub contiguous: bool,
    /// When `true`, rejected pixels adjacent (under `connectivity`) to filled pixels
    /// receive partial coverage `round(255 * (1 - (diff - tol) / (tol + 1)))` clamped
    /// to `0..=255`.
    pub antialias_edge: bool,
}

impl Default for FillOptions<'_> {
    fn default() -> Self {
        Self {
            tolerance: 0,
            connectivity: Connectivity::Four,
            sample: SampleMode::Layer,
            contiguous: true,
            antialias_edge: false,
        }
    }
}

/// Coverage mask produced by [`fill_mask`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FillMask {
    /// Image width in pixels.
    pub w: u32,
    /// Image height in pixels.
    pub h: u32,
    /// Row-major per-pixel coverage (`0..=255`), length `w * h`.
    /// Matched interior pixels always have coverage `255`.
    pub coverage: Vec<u8>,
    /// Tight half-open bounding box `(x0, y0, x1, y1)` covering `[x0, x1) × [y0, y1)`
    /// of all pixels with nonzero coverage, or `None` if coverage is all zero.
    pub bbox: Option<(u32, u32, u32, u32)>,
    /// Number of pixels with full (`255`) coverage.
    pub count: usize,
}

impl FillMask {
    /// Returns the coverage at `(x, y)` if within bounds.
    pub fn coverage_at(&self, x: u32, y: u32) -> Option<u8> {
        if x >= self.w || y >= self.h {
            return None;
        }
        let idx = (y as usize)
            .checked_mul(self.w as usize)?
            .checked_add(x as usize)?;
        self.coverage.get(idx).copied()
    }
}

#[derive(Debug, Clone, Copy)]
struct Span {
    lx: u32,
    rx: u32,
    y: u32,
}

fn validate_rgba_buffer(pixels: &[u8], w: u32, h: u32) -> Result<usize, FillError> {
    if w == 0 || h == 0 {
        return Err(FillError::ZeroSize);
    }
    let w_usize = usize::try_from(w).map_err(|_| FillError::SizeMismatch)?;
    let h_usize = usize::try_from(h).map_err(|_| FillError::SizeMismatch)?;
    let pixel_count = w_usize
        .checked_mul(h_usize)
        .ok_or(FillError::SizeMismatch)?;
    let expected_bytes = pixel_count.checked_mul(4).ok_or(FillError::SizeMismatch)?;
    if pixels.len() != expected_bytes {
        return Err(FillError::SizeMismatch);
    }
    Ok(pixel_count)
}

#[inline]
fn rgba_at(pixels: &[u8], idx: usize) -> [u8; 4] {
    let base = idx * 4;
    [
        pixels[base],
        pixels[base + 1],
        pixels[base + 2],
        pixels[base + 3],
    ]
}

#[inline]
fn rgba_diff(a: [u8; 4], b: [u8; 4]) -> u8 {
    a[0].abs_diff(b[0])
        .max(a[1].abs_diff(b[1]))
        .max(a[2].abs_diff(b[2]))
        .max(a[3].abs_diff(b[3]))
}

/// Deterministic integer evaluation of `round(255 * (1 - (diff - tol) / (tol + 1)))`
/// clamped to `0..=255` for a rejected pixel (`diff > tol`).
#[inline]
fn antialias_coverage(diff: u8, tol: u8) -> u8 {
    if diff <= tol {
        return 255;
    }
    let excess = u32::from(diff) - u32::from(tol);
    let denom = u32::from(tol) + 1;
    if excess >= denom {
        return 0;
    }
    let num = denom - excess;
    ((255 * num + denom / 2) / denom) as u8
}

#[derive(Debug, Clone, Copy)]
enum Sampler<'a> {
    Layer { pixels: &'a [u8], seed: [u8; 4] },
    Mask { mask: &'a [u8], seed: u8 },
}

impl<'a> Sampler<'a> {
    #[inline]
    fn diff(self, idx: usize) -> u8 {
        match self {
            Self::Layer { pixels, seed } => rgba_diff(rgba_at(pixels, idx), seed),
            Self::Mask { mask, seed } => mask[idx].abs_diff(seed),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn extend_and_mark(
    coverage: &mut [u8],
    w: u32,
    x: u32,
    y: u32,
    sampler: Sampler<'_>,
    tol: u8,
    count: &mut usize,
    min_x: &mut u32,
    min_y: &mut u32,
    max_x: &mut u32,
    max_y: &mut u32,
) -> Span {
    let row_start = (y as usize) * (w as usize);
    let mut lx = x;
    while lx > 0 {
        let idx = row_start + (lx - 1) as usize;
        if coverage[idx] == 0 && sampler.diff(idx) <= tol {
            lx -= 1;
        } else {
            break;
        }
    }
    let mut rx = x;
    while rx < w - 1 {
        let idx = row_start + (rx + 1) as usize;
        if coverage[idx] == 0 && sampler.diff(idx) <= tol {
            rx += 1;
        } else {
            break;
        }
    }
    for px in lx..=rx {
        coverage[row_start + px as usize] = 255;
    }
    *count += (rx - lx + 1) as usize;
    *min_x = (*min_x).min(lx);
    *min_y = (*min_y).min(y);
    *max_x = (*max_x).max(rx);
    *max_y = (*max_y).max(y);
    Span { lx, rx, y }
}

#[inline]
fn has_filled_neighbor(
    coverage: &[u8],
    w: u32,
    h: u32,
    x: u32,
    y: u32,
    connectivity: Connectivity,
) -> bool {
    let w_usize = w as usize;
    let x_usize = x as usize;
    let y_usize = y as usize;
    let row = y_usize * w_usize;

    if x > 0 && coverage[row + x_usize - 1] == 255 {
        return true;
    }
    if x < w - 1 && coverage[row + x_usize + 1] == 255 {
        return true;
    }
    if y > 0 {
        let up = (y_usize - 1) * w_usize;
        if coverage[up + x_usize] == 255 {
            return true;
        }
        if connectivity == Connectivity::Eight {
            if x > 0 && coverage[up + x_usize - 1] == 255 {
                return true;
            }
            if x < w - 1 && coverage[up + x_usize + 1] == 255 {
                return true;
            }
        }
    }
    if y < h - 1 {
        let down = (y_usize + 1) * w_usize;
        if coverage[down + x_usize] == 255 {
            return true;
        }
        if connectivity == Connectivity::Eight {
            if x > 0 && coverage[down + x_usize - 1] == 255 {
                return true;
            }
            if x < w - 1 && coverage[down + x_usize + 1] == 255 {
                return true;
            }
        }
    }
    false
}

/// Computes a flood-fill coverage mask starting from `seed`.
///
/// The seed pixel is always filled with coverage `255`. For `contiguous = true`,
/// an explicit-stack horizontal scanline fill visits all matching pixels
/// reachable under `opts.connectivity`. For `contiguous = false`, every pixel in
/// the image within `opts.tolerance` of the seed is selected.
pub fn fill_mask(
    pixels: &[u8],
    w: u32,
    h: u32,
    seed: (u32, u32),
    opts: FillOptions<'_>,
) -> Result<FillMask, FillError> {
    let pixel_count = validate_rgba_buffer(pixels, w, h)?;

    if let SampleMode::Mask(mask) = opts.sample
        && mask.len() != pixel_count
    {
        return Err(FillError::MaskSizeMismatch);
    }

    let (seed_x, seed_y) = seed;
    if seed_x >= w || seed_y >= h {
        return Err(FillError::SeedOutOfBounds);
    }

    let seed_idx = (seed_y as usize) * (w as usize) + (seed_x as usize);
    let sampler = match opts.sample {
        SampleMode::Layer => Sampler::Layer {
            pixels,
            seed: rgba_at(pixels, seed_idx),
        },
        SampleMode::Mask(mask) => Sampler::Mask {
            mask,
            seed: mask[seed_idx],
        },
    };

    let mut coverage = vec![0u8; pixel_count];
    let mut count = 0usize;
    let mut min_x = seed_x;
    let mut min_y = seed_y;
    let mut max_x = seed_x;
    let mut max_y = seed_y;
    let tol = opts.tolerance;

    if opts.contiguous {
        let mut stack: Vec<Span> = Vec::new();
        let initial = extend_and_mark(
            &mut coverage,
            w,
            seed_x,
            seed_y,
            sampler,
            tol,
            &mut count,
            &mut min_x,
            &mut min_y,
            &mut max_x,
            &mut max_y,
        );
        stack.push(initial);

        while let Some(span) = stack.pop() {
            let (scan_l, scan_r) = match opts.connectivity {
                Connectivity::Four => (span.lx, span.rx),
                Connectivity::Eight => (
                    span.lx.saturating_sub(1),
                    if span.rx < w - 1 {
                        span.rx + 1
                    } else {
                        span.rx
                    },
                ),
            };

            let neighbor_rows = [
                (span.y > 0).then(|| span.y - 1),
                (span.y < h - 1).then(|| span.y + 1),
            ];
            for ny in neighbor_rows.into_iter().flatten() {
                let row_start = (ny as usize) * (w as usize);
                let mut sx = scan_l;
                while sx <= scan_r {
                    let idx = row_start + sx as usize;
                    if coverage[idx] == 0 && sampler.diff(idx) <= tol {
                        let child = extend_and_mark(
                            &mut coverage,
                            w,
                            sx,
                            ny,
                            sampler,
                            tol,
                            &mut count,
                            &mut min_x,
                            &mut min_y,
                            &mut max_x,
                            &mut max_y,
                        );
                        stack.push(child);
                        if child.rx >= scan_r {
                            break;
                        }
                        sx = child.rx + 1;
                    } else {
                        if sx == scan_r {
                            break;
                        }
                        sx += 1;
                    }
                }
            }
        }
    } else {
        for y in 0..h {
            let row_start = (y as usize) * (w as usize);
            for x in 0..w {
                let idx = row_start + x as usize;
                if sampler.diff(idx) <= tol {
                    coverage[idx] = 255;
                    count += 1;
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }
    }

    if opts.antialias_edge && tol > 0 && tol < u8::MAX {
        let aa_x0 = min_x.saturating_sub(1);
        let aa_y0 = min_y.saturating_sub(1);
        let aa_x1 = if max_x < w - 1 { max_x + 1 } else { max_x };
        let aa_y1 = if max_y < h - 1 { max_y + 1 } else { max_y };

        for y in aa_y0..=aa_y1 {
            let row_start = (y as usize) * (w as usize);
            for x in aa_x0..=aa_x1 {
                let idx = row_start + x as usize;
                if coverage[idx] != 0 {
                    continue;
                }
                if has_filled_neighbor(&coverage, w, h, x, y, opts.connectivity) {
                    let cov = antialias_coverage(sampler.diff(idx), tol);
                    if cov > 0 {
                        coverage[idx] = cov;
                        min_x = min_x.min(x);
                        min_y = min_y.min(y);
                        max_x = max_x.max(x);
                        max_y = max_y.max(y);
                    }
                }
            }
        }
    }

    Ok(FillMask {
        w,
        h,
        coverage,
        bbox: Some((min_x, min_y, max_x + 1, max_y + 1)),
        count,
    })
}

/// Composites `color` (straight RGBA8) onto `pixels` weighted by `mask.coverage`
/// using straight-alpha source-over with deterministic integer rounding.
pub fn apply_fill(
    pixels: &mut [u8],
    w: u32,
    h: u32,
    mask: &FillMask,
    color: [u8; 4],
) -> Result<(), FillError> {
    let pixel_count = validate_rgba_buffer(pixels, w, h)?;
    if mask.w != w || mask.h != h || mask.coverage.len() != pixel_count {
        return Err(FillError::MaskSizeMismatch);
    }

    let Some((x0, y0, x1, y1)) = mask.bbox else {
        return Ok(());
    };
    if x0 > x1 || x1 > w || y0 > y1 || y1 > h {
        return Err(FillError::MaskSizeMismatch);
    }

    if color[3] == 0 {
        return Ok(());
    }

    let sr = u64::from(color[0]);
    let sg = u64::from(color[1]);
    let sb = u64::from(color[2]);
    let sa = u64::from(color[3]);
    let w_usize = w as usize;

    for y in y0..y1 {
        let row_start = (y as usize) * w_usize;
        for x in x0..x1 {
            let idx = row_start + x as usize;
            let cov = mask.coverage[idx];
            if cov == 0 {
                continue;
            }
            let base = idx * 4;
            if cov == 255 && color[3] == 255 {
                pixels[base..base + 4].copy_from_slice(&color);
                continue;
            }

            let s_alpha = sa * u64::from(cov); // in 1..=65025 (scaled by 255^2)
            let da = u64::from(pixels[base + 3]);
            let w_s = s_alpha * 255; // scaled by 255^3
            let w_d = da * (65_025 - s_alpha); // scaled by 255^3
            let w_out = w_s + w_d; // scaled by 255^3

            let out_a = (w_out + 32_512) / 65_025;
            if out_a == 0 {
                continue;
            }

            let half = w_out / 2;
            let dr = u64::from(pixels[base]);
            let dg = u64::from(pixels[base + 1]);
            let db = u64::from(pixels[base + 2]);

            pixels[base] = ((sr * w_s + dr * w_d + half) / w_out) as u8;
            pixels[base + 1] = ((sg * w_s + dg * w_d + half) / w_out) as u8;
            pixels[base + 2] = ((sb * w_s + db * w_d + half) / w_out) as u8;
            pixels[base + 3] = out_a as u8;
        }
    }

    Ok(())
}
