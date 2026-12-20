//! Adobe/DaVinci Resolve `.cube` 3D LUT parser, serializer, and interpolator.
//!
//! Stores lattice entries in red-fastest order (`index = r + g * size + b * size * size`)
//! per the Cube LUT specification and supports nearest-neighbor, trilinear, and
//! 6-tetrahedron tetrahedral interpolation with explicit `NaN` handling.

use std::fmt::{self, Write as _};

/// Minimum supported 3D LUT dimension per axis.
pub const MIN_LUT_SIZE: usize = 2;

/// Maximum supported 3D LUT dimension per axis.
pub const MAX_LUT_SIZE: usize = 256;

/// Upper bound on upfront table pre-allocation during parsing before all lines are read.
const MAX_INITIAL_PREALLOC_ENTRIES: usize = 65 * 65 * 65;

/// Interpolation method used when sampling a [`Lut3d`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum Interp {
    /// Nearest lattice point.
    Nearest,
    /// Trilinear interpolation across the 8 surrounding lattice corners.
    #[default]
    Trilinear,
    /// Tetrahedral interpolation using the 6-tetrahedron unit-cube decomposition.
    Tetrahedral,
}

/// Policy controlling how `NaN` input pixel channels are handled during evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum NanPolicy {
    /// Fail with [`LutError::NanInput`] when any input channel is `NaN`.
    #[default]
    Error,
    /// Return the input pixel unchanged when any input channel is `NaN`.
    PassThrough,
}

/// Errors produced by [`Lut3d`] parsing, validation, serialization, and evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum LutError {
    /// Syntax, keyword, or value parsing error at a 1-based line number.
    Parse { line: usize, msg: String },
    /// Valid `.cube` keyword that is not supported by this 3D LUT evaluator (e.g. 1D LUT keys).
    Unsupported { line: usize, key: String },
    /// `LUT_3D_SIZE` outside [`MIN_LUT_SIZE`]..=[`MAX_LUT_SIZE`].
    InvalidSize(usize),
    /// Duplicate `LUT_3D_SIZE` declaration.
    DuplicateSize { line: usize },
    /// Duplicate `DOMAIN_MIN` or `DOMAIN_MAX` declaration.
    DuplicateDomain { line: usize, key: &'static str },
    /// Duplicate `TITLE` declaration.
    DuplicateTitle { line: usize },
    /// Required `LUT_3D_SIZE` declaration was missing.
    MissingSize,
    /// Domain bounds are non-finite or fail `domain_min[c] < domain_max[c]`.
    InvalidDomain { min: [f32; 3], max: [f32; 3] },
    /// Parsed or stored table entry count does not match `size^3`.
    EntryCountMismatch { expected: usize, actual: usize },
    /// Non-finite (`NaN` or `Inf`) value encountered in `.cube` text, domain, or table data.
    NonFinite {
        line: Option<usize>,
        context: String,
    },
    /// Input pixel contained a `NaN` component under [`NanPolicy::Error`].
    NanInput { rgb: [f32; 3] },
    /// Pixel stride passed to [`Lut3d::apply_image`] is smaller than 3 channels.
    InvalidStride(usize),
    /// Buffer length passed to [`Lut3d::apply_image`] is not divisible by `stride`.
    InvalidBufferLength { len: usize, stride: usize },
    /// `TITLE` contains a line break that cannot be safely serialized in `.cube` format.
    InvalidTitle(String),
}

impl fmt::Display for LutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse { line, msg } => write!(f, "line {line}: {msg}"),
            Self::Unsupported { line, key } => {
                write!(f, "line {line}: unsupported .cube keyword '{key}'")
            }
            Self::InvalidSize(size) => {
                write!(
                    f,
                    "invalid LUT_3D_SIZE {size}: must be in {MIN_LUT_SIZE}..={MAX_LUT_SIZE}"
                )
            }
            Self::DuplicateSize { line } => {
                write!(f, "line {line}: duplicate LUT_3D_SIZE declaration")
            }
            Self::DuplicateDomain { line, key } => {
                write!(f, "line {line}: duplicate {key} declaration")
            }
            Self::DuplicateTitle { line } => {
                write!(f, "line {line}: duplicate TITLE declaration")
            }
            Self::MissingSize => write!(f, "missing required LUT_3D_SIZE declaration"),
            Self::InvalidDomain { min, max } => {
                write!(
                    f,
                    "invalid domain: min={min:?}, max={max:?} (requires finite min < max)"
                )
            }
            Self::EntryCountMismatch { expected, actual } => {
                write!(
                    f,
                    "LUT entry count mismatch: expected {expected}, got {actual}"
                )
            }
            Self::NonFinite {
                line: Some(line),
                context,
            } => write!(f, "line {line}: non-finite value ({context})"),
            Self::NonFinite {
                line: None,
                context,
            } => write!(f, "non-finite value ({context})"),
            Self::NanInput { rgb } => write!(f, "NaN input pixel: {rgb:?}"),
            Self::InvalidStride(stride) => {
                write!(f, "invalid pixel stride {stride}: must be at least 3")
            }
            Self::InvalidBufferLength { len, stride } => {
                write!(
                    f,
                    "buffer length {len} is not a multiple of pixel stride {stride}"
                )
            }
            Self::InvalidTitle(msg) => write!(f, "invalid TITLE: {msg}"),
        }
    }
}

impl std::error::Error for LutError {}

/// A validated 3D lookup table compatible with Adobe/DaVinci Resolve `.cube` files.
///
/// Entries in [`Self::table`] are ordered with red varying fastest:
/// `index = r + g * size + b * size * size`.
#[derive(Debug, Clone, PartialEq)]
pub struct Lut3d {
    /// Grid dimension along each axis (`size * size * size` entries total).
    pub size: usize,
    /// Minimum input domain value for each channel `[r, g, b]`.
    pub domain_min: [f32; 3],
    /// Maximum input domain value for each channel `[r, g, b]`.
    pub domain_max: [f32; 3],
    /// Lattice output RGB triples with red varying fastest.
    pub table: Vec<[f32; 3]>,
    /// Optional LUT title from the `.cube` `TITLE` header.
    pub title: Option<String>,
}

impl Lut3d {
    /// Constructs an identity 3D LUT with domain `[0, 1]^3` and lattice dimension `size`.
    pub fn identity(size: usize) -> Result<Self, LutError> {
        let expected = expected_entry_count(size)?;
        let denom = (size - 1) as f32;
        let mut table = Vec::with_capacity(expected);
        for b in 0..size {
            let bf = b as f32 / denom;
            for g in 0..size {
                let gf = g as f32 / denom;
                for r in 0..size {
                    let rf = r as f32 / denom;
                    table.push([rf, gf, bf]);
                }
            }
        }
        Ok(Self {
            size,
            domain_min: [0.0, 0.0, 0.0],
            domain_max: [1.0, 1.0, 1.0],
            table,
            title: None,
        })
    }

    /// Parses an Adobe/Resolve `.cube` 3D LUT from UTF-8 text.
    ///
    /// Accepts both LF (`\n`) and CRLF (`\r\n`) line endings, blank lines, and `#` comment lines.
    /// Rejects 1D-LUT keywords, duplicate declarations, non-finite numbers, invalid sizes or
    /// domains, and mismatched entry counts.
    pub fn parse_cube(text: &str) -> Result<Self, LutError> {
        let mut size: Option<usize> = None;
        let mut expected_entries: usize = 0;
        let mut domain_min = [0.0_f32, 0.0, 0.0];
        let mut domain_max = [1.0_f32, 1.0, 1.0];
        let mut has_domain_min = false;
        let mut has_domain_max = false;
        let mut title: Option<String> = None;
        let mut table: Vec<[f32; 3]> = Vec::new();
        let mut actual_entries: usize = 0;

        for (idx, raw_line) in text.lines().enumerate() {
            let line_num = idx + 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }

            let (keyword, rest) = split_keyword(trimmed);
            match keyword {
                "TITLE" => {
                    if title.is_some() {
                        return Err(LutError::DuplicateTitle { line: line_num });
                    }
                    if actual_entries > 0 {
                        return Err(LutError::Parse {
                            line: line_num,
                            msg: "TITLE must appear before table data".to_owned(),
                        });
                    }
                    title = Some(parse_title(rest, line_num)?);
                }
                "LUT_3D_SIZE" => {
                    if size.is_some() {
                        return Err(LutError::DuplicateSize { line: line_num });
                    }
                    if actual_entries > 0 {
                        return Err(LutError::Parse {
                            line: line_num,
                            msg: "LUT_3D_SIZE must appear before table data".to_owned(),
                        });
                    }
                    let parsed = parse_size(rest, line_num)?;
                    let expected = expected_entry_count(parsed)?;
                    size = Some(parsed);
                    expected_entries = expected;
                    // Bound upfront allocation by both the constant cap and remaining text length.
                    let est_from_bytes = text.len() / 6;
                    let prealloc = expected
                        .min(MAX_INITIAL_PREALLOC_ENTRIES)
                        .min(est_from_bytes);
                    table.reserve(prealloc);
                }
                "DOMAIN_MIN" => {
                    if has_domain_min {
                        return Err(LutError::DuplicateDomain {
                            line: line_num,
                            key: "DOMAIN_MIN",
                        });
                    }
                    if actual_entries > 0 {
                        return Err(LutError::Parse {
                            line: line_num,
                            msg: "DOMAIN_MIN must appear before table data".to_owned(),
                        });
                    }
                    domain_min = parse_triple(rest, line_num, "DOMAIN_MIN")?;
                    has_domain_min = true;
                }
                "DOMAIN_MAX" => {
                    if has_domain_max {
                        return Err(LutError::DuplicateDomain {
                            line: line_num,
                            key: "DOMAIN_MAX",
                        });
                    }
                    if actual_entries > 0 {
                        return Err(LutError::Parse {
                            line: line_num,
                            msg: "DOMAIN_MAX must appear before table data".to_owned(),
                        });
                    }
                    domain_max = parse_triple(rest, line_num, "DOMAIN_MAX")?;
                    has_domain_max = true;
                }
                "LUT_1D_SIZE" | "LUT_1D_INPUT_RANGE" | "LUT_3D_INPUT_RANGE" => {
                    return Err(LutError::Unsupported {
                        line: line_num,
                        key: keyword.to_owned(),
                    });
                }
                _ => {
                    if size.is_none() {
                        return Err(LutError::Parse {
                            line: line_num,
                            msg: format!("unexpected token '{keyword}' before LUT_3D_SIZE"),
                        });
                    }
                    let entry = parse_triple(trimmed, line_num, "table entry")?;
                    actual_entries += 1;
                    if table.len() < expected_entries {
                        table.push(entry);
                    }
                }
            }
        }

        let sz = size.ok_or(LutError::MissingSize)?;
        validate_domain(domain_min, domain_max)?;
        if actual_entries != expected_entries {
            return Err(LutError::EntryCountMismatch {
                expected: expected_entries,
                actual: actual_entries,
            });
        }

        Ok(Self {
            size: sz,
            domain_min,
            domain_max,
            table,
            title,
        })
    }

    /// Validates size, domain bounds, entry count, title formatting, and finiteness of all entries.
    pub fn validate(&self) -> Result<(), LutError> {
        self.validate_header()?;
        if let Some(ref title) = self.title {
            validate_title_serializable(title)?;
        }
        for (idx, entry) in self.table.iter().enumerate() {
            if !is_finite_rgb(*entry) {
                return Err(LutError::NonFinite {
                    line: None,
                    context: format!("table entry {idx}: {entry:?}"),
                });
            }
        }
        Ok(())
    }

    /// Serializes this LUT to Adobe `.cube` text using fixed 6-decimal formatting and LF endings.
    pub fn to_cube_string(&self) -> Result<String, LutError> {
        self.validate()?;

        let mut out = String::with_capacity(128 + self.table.len().saturating_mul(28));
        if let Some(ref title) = self.title {
            let escaped = escape_title(title);
            let _ = writeln!(out, "TITLE \"{escaped}\"");
        }
        let _ = writeln!(out, "LUT_3D_SIZE {}", self.size);
        let _ = writeln!(
            out,
            "DOMAIN_MIN {:.6} {:.6} {:.6}",
            canon_zero(self.domain_min[0]),
            canon_zero(self.domain_min[1]),
            canon_zero(self.domain_min[2]),
        );
        let _ = writeln!(
            out,
            "DOMAIN_MAX {:.6} {:.6} {:.6}",
            canon_zero(self.domain_max[0]),
            canon_zero(self.domain_max[1]),
            canon_zero(self.domain_max[2]),
        );
        for entry in &self.table {
            let _ = writeln!(
                out,
                "{:.6} {:.6} {:.6}",
                canon_zero(entry[0]),
                canon_zero(entry[1]),
                canon_zero(entry[2]),
            );
        }
        Ok(out)
    }

    /// Evaluates the LUT on a single RGB pixel, rejecting `NaN` inputs with [`LutError::NanInput`].
    pub fn apply(&self, rgb: [f32; 3], interp: Interp) -> Result<[f32; 3], LutError> {
        self.apply_with_policy(rgb, interp, NanPolicy::Error)
    }

    /// Evaluates the LUT on a single RGB pixel using an explicit [`NanPolicy`].
    pub fn apply_with_policy(
        &self,
        rgb: [f32; 3],
        interp: Interp,
        nan_policy: NanPolicy,
    ) -> Result<[f32; 3], LutError> {
        self.validate_header()?;
        self.eval_rgb(rgb, interp, nan_policy)
    }

    /// Applies the LUT in place to an interleaved float pixel buffer.
    ///
    /// `stride` is the number of `f32` channels per pixel (must be `>= 3`). Only the first
    /// three channels (`r`, `g`, `b`) of each pixel are transformed; extra channels (such as
    /// alpha) are preserved unchanged. Under [`NanPolicy::Error`], the buffer is checked
    /// before modification so no partial update occurs on error.
    pub fn apply_image(
        &self,
        buffer: &mut [f32],
        stride: usize,
        interp: Interp,
        nan_policy: NanPolicy,
    ) -> Result<(), LutError> {
        if stride < 3 {
            return Err(LutError::InvalidStride(stride));
        }
        if !buffer.len().is_multiple_of(stride) {
            return Err(LutError::InvalidBufferLength {
                len: buffer.len(),
                stride,
            });
        }
        self.validate()?;

        if nan_policy == NanPolicy::Error {
            for px in buffer.chunks_exact(stride) {
                let rgb = [px[0], px[1], px[2]];
                if has_nan_rgb(rgb) {
                    return Err(LutError::NanInput { rgb });
                }
            }
        }

        for px in buffer.chunks_exact_mut(stride) {
            let out = self.eval_rgb([px[0], px[1], px[2]], interp, nan_policy)?;
            px[0] = out[0];
            px[1] = out[1];
            px[2] = out[2];
        }
        Ok(())
    }

    fn validate_header(&self) -> Result<(), LutError> {
        let expected = expected_entry_count(self.size)?;
        validate_domain(self.domain_min, self.domain_max)?;
        if self.table.len() != expected {
            return Err(LutError::EntryCountMismatch {
                expected,
                actual: self.table.len(),
            });
        }
        Ok(())
    }

    fn eval_rgb(
        &self,
        rgb: [f32; 3],
        interp: Interp,
        nan_policy: NanPolicy,
    ) -> Result<[f32; 3], LutError> {
        if has_nan_rgb(rgb) {
            return match nan_policy {
                NanPolicy::Error => Err(LutError::NanInput { rgb }),
                NanPolicy::PassThrough => Ok(rgb),
            };
        }

        let max_idx = (self.size - 1) as f32;
        let mut s = [0.0_f32; 3];
        for c in 0..3 {
            let min = self.domain_min[c] as f64;
            let max = self.domain_max[c] as f64;
            let t = (((rgb[c] as f64) - min) / (max - min)).clamp(0.0, 1.0) as f32;
            s[c] = t * max_idx;
        }

        match interp {
            Interp::Nearest => {
                let ir = (s[0].round() as usize).min(self.size - 1);
                let ig = (s[1].round() as usize).min(self.size - 1);
                let ib = (s[2].round() as usize).min(self.size - 1);
                let val = self.at(ir, ig, ib);
                check_finite_corner(val, ir, ig, ib)?;
                Ok(val)
            }
            Interp::Trilinear => {
                let (r0, g0, b0, dr, dg, db) = cell_and_frac(s, self.size);
                let c000 = self.checked_at(r0, g0, b0)?;
                let c100 = self.checked_at(r0 + 1, g0, b0)?;
                let c010 = self.checked_at(r0, g0 + 1, b0)?;
                let c110 = self.checked_at(r0 + 1, g0 + 1, b0)?;
                let c001 = self.checked_at(r0, g0, b0 + 1)?;
                let c101 = self.checked_at(r0 + 1, g0, b0 + 1)?;
                let c011 = self.checked_at(r0, g0 + 1, b0 + 1)?;
                let c111 = self.checked_at(r0 + 1, g0 + 1, b0 + 1)?;

                let mut out = [0.0_f32; 3];
                for ch in 0..3 {
                    let c00 = lerp(c000[ch], c100[ch], dr);
                    let c10 = lerp(c010[ch], c110[ch], dr);
                    let c01 = lerp(c001[ch], c101[ch], dr);
                    let c11 = lerp(c011[ch], c111[ch], dr);
                    let c0 = lerp(c00, c10, dg);
                    let c1 = lerp(c01, c11, dg);
                    out[ch] = lerp(c0, c1, db);
                }
                Ok(out)
            }
            Interp::Tetrahedral => {
                let (r0, g0, b0, dr, dg, db) = cell_and_frac(s, self.size);
                let c000 = self.checked_at(r0, g0, b0)?;
                let c111 = self.checked_at(r0 + 1, g0 + 1, b0 + 1)?;

                // 6-tetrahedron barycentric decomposition sharing the (0,0,0)->(1,1,1) gray axis.
                let (w0, w1, ca, w2, cb, w3) = if dr >= dg {
                    if dg >= db {
                        // T1: dr >= dg >= db
                        (
                            1.0 - dr,
                            dr - dg,
                            self.checked_at(r0 + 1, g0, b0)?,
                            dg - db,
                            self.checked_at(r0 + 1, g0 + 1, b0)?,
                            db,
                        )
                    } else if dr >= db {
                        // T2: dr >= db > dg
                        (
                            1.0 - dr,
                            dr - db,
                            self.checked_at(r0 + 1, g0, b0)?,
                            db - dg,
                            self.checked_at(r0 + 1, g0, b0 + 1)?,
                            dg,
                        )
                    } else {
                        // T3: db > dr >= dg
                        (
                            1.0 - db,
                            db - dr,
                            self.checked_at(r0, g0, b0 + 1)?,
                            dr - dg,
                            self.checked_at(r0 + 1, g0, b0 + 1)?,
                            dg,
                        )
                    }
                } else if dr >= db {
                    // T4: dg > dr >= db
                    (
                        1.0 - dg,
                        dg - dr,
                        self.checked_at(r0, g0 + 1, b0)?,
                        dr - db,
                        self.checked_at(r0 + 1, g0 + 1, b0)?,
                        db,
                    )
                } else if dg >= db {
                    // T5: dg >= db > dr
                    (
                        1.0 - dg,
                        dg - db,
                        self.checked_at(r0, g0 + 1, b0)?,
                        db - dr,
                        self.checked_at(r0, g0 + 1, b0 + 1)?,
                        dr,
                    )
                } else {
                    // T6: db > dg > dr
                    (
                        1.0 - db,
                        db - dg,
                        self.checked_at(r0, g0, b0 + 1)?,
                        dg - dr,
                        self.checked_at(r0, g0 + 1, b0 + 1)?,
                        dr,
                    )
                };

                let mut out = [0.0_f32; 3];
                for ch in 0..3 {
                    out[ch] = w0 * c000[ch] + w1 * ca[ch] + w2 * cb[ch] + w3 * c111[ch];
                }
                Ok(out)
            }
        }
    }

    #[inline]
    fn at(&self, r: usize, g: usize, b: usize) -> [f32; 3] {
        self.table[(b * self.size + g) * self.size + r]
    }

    #[inline]
    fn checked_at(&self, r: usize, g: usize, b: usize) -> Result<[f32; 3], LutError> {
        let val = self.at(r, g, b);
        check_finite_corner(val, r, g, b)?;
        Ok(val)
    }
}

#[inline]
fn cell_and_frac(s: [f32; 3], size: usize) -> (usize, usize, usize, f32, f32, f32) {
    let max_cell = size - 2;
    let r0 = (s[0].floor() as usize).min(max_cell);
    let g0 = (s[1].floor() as usize).min(max_cell);
    let b0 = (s[2].floor() as usize).min(max_cell);
    (
        r0,
        g0,
        b0,
        s[0] - r0 as f32,
        s[1] - g0 as f32,
        s[2] - b0 as f32,
    )
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    (1.0 - t) * a + t * b
}

#[inline]
fn canon_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

#[inline]
fn has_nan_rgb(rgb: [f32; 3]) -> bool {
    rgb[0].is_nan() || rgb[1].is_nan() || rgb[2].is_nan()
}

#[inline]
fn is_finite_rgb(rgb: [f32; 3]) -> bool {
    rgb[0].is_finite() && rgb[1].is_finite() && rgb[2].is_finite()
}

#[inline]
fn check_finite_corner(val: [f32; 3], r: usize, g: usize, b: usize) -> Result<(), LutError> {
    if is_finite_rgb(val) {
        Ok(())
    } else {
        Err(LutError::NonFinite {
            line: None,
            context: format!("table entry ({r}, {g}, {b}): {val:?}"),
        })
    }
}

fn expected_entry_count(size: usize) -> Result<usize, LutError> {
    if !(MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&size) {
        return Err(LutError::InvalidSize(size));
    }
    size.checked_mul(size)
        .and_then(|s2| s2.checked_mul(size))
        .ok_or(LutError::InvalidSize(size))
}

fn validate_domain(min: [f32; 3], max: [f32; 3]) -> Result<(), LutError> {
    for c in 0..3 {
        if !min[c].is_finite() || !max[c].is_finite() || min[c] >= max[c] {
            return Err(LutError::InvalidDomain { min, max });
        }
    }
    Ok(())
}

fn validate_title_serializable(title: &str) -> Result<(), LutError> {
    if title.contains('\n') || title.contains('\r') {
        return Err(LutError::InvalidTitle(
            "title must not contain newline characters".to_owned(),
        ));
    }
    Ok(())
}

fn split_keyword(line: &str) -> (&str, &str) {
    match line.split_once(char::is_whitespace) {
        Some((k, rest)) => (k, rest.trim()),
        None => (line, ""),
    }
}

fn parse_size(rest: &str, line: usize) -> Result<usize, LutError> {
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return Err(LutError::Parse {
            line,
            msg: format!("invalid LUT_3D_SIZE value '{rest}'"),
        });
    }
    rest.parse::<usize>().map_err(|_| LutError::Parse {
        line,
        msg: format!("LUT_3D_SIZE '{rest}' out of integer range"),
    })
}

fn parse_triple(s: &str, line: usize, context: &str) -> Result<[f32; 3], LutError> {
    let mut parts = s.split_whitespace();
    let mut out = [0.0_f32; 3];
    for (idx, slot) in out.iter_mut().enumerate() {
        let tok = parts.next().ok_or_else(|| LutError::Parse {
            line,
            msg: format!("expected 3 values for {context}, found {idx}"),
        })?;
        let val = tok.parse::<f32>().map_err(|_| LutError::Parse {
            line,
            msg: format!("invalid float '{tok}' in {context}"),
        })?;
        if !val.is_finite() {
            return Err(LutError::NonFinite {
                line: Some(line),
                context: format!("{context} value '{tok}'"),
            });
        }
        *slot = val;
    }
    if let Some(extra) = parts.next() {
        return Err(LutError::Parse {
            line,
            msg: format!("expected 3 values for {context}, found unexpected token '{extra}'"),
        });
    }
    Ok(out)
}

fn parse_title(rest: &str, line: usize) -> Result<String, LutError> {
    let Some(inner) = rest.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return Err(LutError::Parse {
            line,
            msg: "TITLE must be enclosed in double quotes".to_owned(),
        });
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    return Err(LutError::Parse {
                        line,
                        msg: format!("unsupported escape sequence '\\{other}' in TITLE"),
                    });
                }
                None => {
                    return Err(LutError::Parse {
                        line,
                        msg: "dangling backslash at end of TITLE".to_owned(),
                    });
                }
            },
            '"' => {
                return Err(LutError::Parse {
                    line,
                    msg: "unescaped double quote inside TITLE".to_owned(),
                });
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

fn escape_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    for ch in title.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out
}
