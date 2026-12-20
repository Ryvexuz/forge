//! RGB ↔ HSV, HSL, HWB, and sRGB hex color-space conversions.
//!
//! All operations use pure `std` `f64` arithmetic, contain no `unsafe` code,
//! validate inputs fail-closed, and never panic on any input.
//!
//! ## Conventions
//! - RGB channels (`r`, `g`, `b`) and `s`, `v`, `l`, `w`, `b` lie in `[0.0, 1.0]`.
//!   Values within [`RANGE_TOLERANCE`] (`1e-12`) outside `[0.0, 1.0]` are clamped;
//!   values further out of range fail with [`HsvError::OutOfRange`] naming the channel.
//! - Hue `h` is in degrees, normalised into `[0.0, 360.0)` via `rem_euclid(360.0)`.
//!   Achromatic colors (`max == min` or `s == 0`) produce `h = 0.0` and `s = 0.0`.
//! - HWB colors with `w + b > 1.0` are normalised by scaling `w` and `b` by
//!   `1.0 / (w + b)` per CSS Color Module Level 4, yielding an achromatic grey.
//! - [`rgb_to_hex`] formats lowercase `"#rrggbb"` using round-half-up.
//! - [`hex_to_rgb`] accepts `#rgb` and `#rrggbb` case-insensitively.

use std::fmt;

/// Tolerance allowed outside `[0.0, 1.0]` before returning [`HsvError::OutOfRange`].
pub const RANGE_TOLERANCE: f64 = 1e-12;

/// An RGB color with channels in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgb {
    /// Red channel (`0.0..=1.0`).
    pub r: f64,
    /// Green channel (`0.0..=1.0`).
    pub g: f64,
    /// Blue channel (`0.0..=1.0`).
    pub b: f64,
}

/// An HSV (Hue, Saturation, Value) color.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hsv {
    /// Hue in degrees (`[0.0, 360.0)`).
    pub h: f64,
    /// Saturation (`0.0..=1.0`).
    pub s: f64,
    /// Value / brightness (`0.0..=1.0`).
    pub v: f64,
}

/// An HSL (Hue, Saturation, Lightness) color.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hsl {
    /// Hue in degrees (`[0.0, 360.0)`).
    pub h: f64,
    /// Saturation (`0.0..=1.0`).
    pub s: f64,
    /// Lightness (`0.0..=1.0`).
    pub l: f64,
}

/// An HWB (Hue, Whiteness, Blackness) color.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hwb {
    /// Hue in degrees (`[0.0, 360.0)`).
    pub h: f64,
    /// Whiteness (`0.0..=1.0`).
    pub w: f64,
    /// Blackness (`0.0..=1.0`).
    pub b: f64,
}

/// Errors returned by fallible HSV/HSL/HWB/hex conversion functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HsvError {
    /// A floating-point input was `NaN`, `+Inf`, or `-Inf`.
    NonFinite,
    /// A channel or hex string was outside its valid range/format.
    OutOfRange {
        /// Name of the offending channel (`"r"`, `"g"`, `"b"`, `"s"`, `"v"`, `"l"`, `"w"`, or `"hex"`).
        channel: &'static str,
    },
}

impl fmt::Display for HsvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => f.write_str("color component is non-finite (NaN or Inf)"),
            Self::OutOfRange { channel } => {
                write!(f, "color component '{channel}' is out of range")
            }
        }
    }
}

impl std::error::Error for HsvError {}

/// Validates that `value` is finite and within `[0.0 - RANGE_TOLERANCE, 1.0 + RANGE_TOLERANCE]`,
/// clamping values inside the tolerance band to `[0.0, 1.0]` and avoiding `-0.0`.
#[inline]
fn validate_unit(value: f64, channel: &'static str) -> Result<f64, HsvError> {
    if !value.is_finite() {
        return Err(HsvError::NonFinite);
    }
    if value < -RANGE_TOLERANCE || value > 1.0 + RANGE_TOLERANCE {
        return Err(HsvError::OutOfRange { channel });
    }
    let clamped = value.clamp(0.0, 1.0);
    if clamped == 0.0 { Ok(0.0) } else { Ok(clamped) }
}

/// Validates that hue `h` is finite and normalises it into `[0.0, 360.0)`.
#[inline]
fn validate_hue(h: f64) -> Result<f64, HsvError> {
    if !h.is_finite() {
        return Err(HsvError::NonFinite);
    }
    Ok(normalize_hue(h))
}

/// Wraps any finite hue angle in degrees into `[0.0, 360.0)` without `-0.0`.
#[inline]
fn normalize_hue(h: f64) -> f64 {
    let wrapped = h.rem_euclid(360.0);
    if wrapped >= 360.0 || wrapped == 0.0 {
        0.0
    } else {
        wrapped
    }
}

/// Avoids returning `-0.0` for exact zero outputs.
#[inline]
fn clean_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Computes the hue in `[0.0, 360.0)` from validated RGB channels, `max`, and `delta = max - min`.
#[inline]
fn rgb_hue(r: f64, g: f64, b: f64, max: f64, delta: f64) -> f64 {
    if delta == 0.0 {
        return 0.0;
    }
    let raw = if max == r {
        60.0 * ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    normalize_hue(raw)
}

/// Computes RGB channels for a given hue in `[0.0, 360.0)` and chroma/offset parameters,
/// placing `v` directly in the dominant slot so primaries and secondaries are exact.
#[inline]
fn sector_rgb(h: f64, min: f64, max: f64, rising: f64, falling: f64) -> Rgb {
    let sector = (h / 60.0).floor() as u8;
    let (r, g, b) = match sector {
        0 => (max, rising, min),
        1 => (falling, max, min),
        2 => (min, max, rising),
        3 => (min, falling, max),
        4 => (rising, min, max),
        _ => (max, min, falling),
    };
    Rgb {
        r: clean_zero(r.clamp(0.0, 1.0)),
        g: clean_zero(g.clamp(0.0, 1.0)),
        b: clean_zero(b.clamp(0.0, 1.0)),
    }
}

/// Converts an [`Rgb`] color to [`Hsv`].
pub fn rgb_to_hsv(rgb: Rgb) -> Result<Hsv, HsvError> {
    let r = validate_unit(rgb.r, "r")?;
    let g = validate_unit(rgb.g, "g")?;
    let b = validate_unit(rgb.b, "b")?;

    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;

    if delta == 0.0 {
        return Ok(Hsv {
            h: 0.0,
            s: 0.0,
            v: clean_zero(max),
        });
    }

    let h = rgb_hue(r, g, b, max, delta);
    let s = clean_zero((delta / max).clamp(0.0, 1.0));
    Ok(Hsv {
        h,
        s,
        v: clean_zero(max),
    })
}

/// Converts an [`Hsv`] color to [`Rgb`].
pub fn hsv_to_rgb(hsv: Hsv) -> Result<Rgb, HsvError> {
    let h = validate_hue(hsv.h)?;
    let s = validate_unit(hsv.s, "s")?;
    let v = validate_unit(hsv.v, "v")?;

    if s == 0.0 {
        return Ok(Rgb { r: v, g: v, b: v });
    }

    let f = (h / 60.0).fract();
    let min = v * (1.0 - s);
    let rising = v * (1.0 - s * (1.0 - f));
    let falling = v * (1.0 - s * f);
    Ok(sector_rgb(h, min, v, rising, falling))
}

/// Converts an [`Rgb`] color to [`Hsl`].
pub fn rgb_to_hsl(rgb: Rgb) -> Result<Hsl, HsvError> {
    let r = validate_unit(rgb.r, "r")?;
    let g = validate_unit(rgb.g, "g")?;
    let b = validate_unit(rgb.b, "b")?;

    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let l = (max + min) * 0.5;

    if delta == 0.0 {
        return Ok(Hsl {
            h: 0.0,
            s: 0.0,
            l: clean_zero(l),
        });
    }

    let denom = 1.0 - (2.0 * l - 1.0).abs();
    let s = if denom == 0.0 {
        0.0
    } else {
        (delta / denom).clamp(0.0, 1.0)
    };
    let h = if s == 0.0 {
        0.0
    } else {
        rgb_hue(r, g, b, max, delta)
    };
    Ok(Hsl {
        h,
        s: clean_zero(s),
        l: clean_zero(l.clamp(0.0, 1.0)),
    })
}

/// Converts an [`Hsl`] color to [`Rgb`].
pub fn hsl_to_rgb(hsl: Hsl) -> Result<Rgb, HsvError> {
    let h = validate_hue(hsl.h)?;
    let s = validate_unit(hsl.s, "s")?;
    let l = validate_unit(hsl.l, "l")?;

    if s == 0.0 {
        return Ok(Rgb { r: l, g: l, b: l });
    }

    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let m = l - c * 0.5;
    let max = l + c * 0.5;
    let f = (h / 60.0).fract();
    let rising = m + c * f;
    let falling = m + c * (1.0 - f);
    Ok(sector_rgb(h, m, max, rising, falling))
}

/// Converts an [`Rgb`] color to [`Hwb`].
pub fn rgb_to_hwb(rgb: Rgb) -> Result<Hwb, HsvError> {
    let r = validate_unit(rgb.r, "r")?;
    let g = validate_unit(rgb.g, "g")?;
    let b_chan = validate_unit(rgb.b, "b")?;

    let max = r.max(g).max(b_chan);
    let min = r.min(g).min(b_chan);
    let delta = max - min;
    let h = rgb_hue(r, g, b_chan, max, delta);
    let w = clean_zero(min);
    let b = clean_zero((1.0 - max).clamp(0.0, 1.0));
    Ok(Hwb { h, w, b })
}

/// Converts an [`Hwb`] color to [`Rgb`].
///
/// Per CSS Color Module Level 4, when `w + b >= 1.0`, both whiteness and blackness
/// are scaled by `1.0 / (w + b)` and the result is an achromatic grey with each
/// component equal to `w / (w + b)`.
pub fn hwb_to_rgb(hwb: Hwb) -> Result<Rgb, HsvError> {
    let h = validate_hue(hwb.h)?;
    let w = validate_unit(hwb.w, "w")?;
    let b = validate_unit(hwb.b, "b")?;

    let sum = w + b;
    if sum >= 1.0 {
        let grey = clean_zero((w / sum).clamp(0.0, 1.0));
        return Ok(Rgb {
            r: grey,
            g: grey,
            b: grey,
        });
    }

    let f = (h / 60.0).fract();
    let scale = 1.0 - sum;
    let max = 1.0 - b;
    let rising = w + scale * f;
    let falling = w + scale * (1.0 - f);
    Ok(sector_rgb(h, w, max, rising, falling))
}

/// Directly converts an [`Hsv`] color to [`Hsl`] without going through RGB.
pub fn hsv_to_hsl(hsv: Hsv) -> Result<Hsl, HsvError> {
    let h = validate_hue(hsv.h)?;
    let s = validate_unit(hsv.s, "s")?;
    let v = validate_unit(hsv.v, "v")?;

    let l = v * (1.0 - s * 0.5);
    let denom = l.min(1.0 - l);
    let s_hsl = if denom == 0.0 {
        0.0
    } else {
        ((v - l) / denom).clamp(0.0, 1.0)
    };
    let h_out = if s_hsl == 0.0 { 0.0 } else { h };
    Ok(Hsl {
        h: h_out,
        s: clean_zero(s_hsl),
        l: clean_zero(l.clamp(0.0, 1.0)),
    })
}

/// Directly converts an [`Hsl`] color to [`Hsv`] without going through RGB.
pub fn hsl_to_hsv(hsl: Hsl) -> Result<Hsv, HsvError> {
    let h = validate_hue(hsl.h)?;
    let s = validate_unit(hsl.s, "s")?;
    let l = validate_unit(hsl.l, "l")?;

    let v = l + s * l.min(1.0 - l);
    let s_hsv = if v == 0.0 {
        0.0
    } else {
        (2.0 * (1.0 - l / v)).clamp(0.0, 1.0)
    };
    let h_out = if s_hsv == 0.0 { 0.0 } else { h };
    Ok(Hsv {
        h: h_out,
        s: clean_zero(s_hsv),
        v: clean_zero(v.clamp(0.0, 1.0)),
    })
}

/// Converts a single RGB channel in `[0.0, 1.0]` to `u8` using round-half-up.
///
/// Non-finite and out-of-range values never panic: `NaN` and `-Inf` map to `0`,
/// `+Inf` maps to `255`, and finite values are clamped to `[0.0, 1.0]`.
#[inline]
fn channel_to_u8(c: f64) -> u8 {
    if !c.is_finite() {
        return if c.is_infinite() && c.is_sign_positive() {
            255
        } else {
            0
        };
    }
    let clamped = c.clamp(0.0, 1.0);
    (clamped * 255.0 + 0.5).floor().clamp(0.0, 255.0) as u8
}

/// Formats an [`Rgb`] color as lowercase `"#rrggbb"` using round-half-up quantization.
///
/// Never panics on any input; out-of-range finite channels are clamped to `[0.0, 1.0]`,
/// `NaN` and `-Inf` map to `00`, and `+Inf` maps to `ff`.
#[must_use]
pub fn rgb_to_hex(rgb: Rgb) -> String {
    let r = channel_to_u8(rgb.r);
    let g = channel_to_u8(rgb.g);
    let b = channel_to_u8(rgb.b);
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Parses an ASCII hex digit byte into `0..=15`.
#[inline]
fn parse_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parses a pair of ASCII hex digit bytes into `0..=255`.
#[inline]
fn parse_hex_byte(hi: u8, lo: u8) -> Option<u8> {
    let h = parse_hex_nibble(hi)?;
    let l = parse_hex_nibble(lo)?;
    Some((h << 4) | l)
}

/// Parses a case-insensitive `#rgb` or `#rrggbb` hex string into an [`Rgb`] color.
///
/// Returns `Err(HsvError::OutOfRange { channel: "hex" })` if the string does not
/// start with `#`, has the wrong length, or contains non-hexadecimal characters.
pub fn hex_to_rgb(hex: &str) -> Result<Rgb, HsvError> {
    const HEX_ERR: HsvError = HsvError::OutOfRange { channel: "hex" };
    let digits = hex.strip_prefix('#').ok_or(HEX_ERR)?.as_bytes();
    let (r, g, b) = match digits {
        [rh, gh, bh] => {
            let r = parse_hex_nibble(*rh).ok_or(HEX_ERR)?;
            let g = parse_hex_nibble(*gh).ok_or(HEX_ERR)?;
            let b = parse_hex_nibble(*bh).ok_or(HEX_ERR)?;
            (r * 17, g * 17, b * 17)
        }
        [r1, r2, g1, g2, b1, b2] => {
            let r = parse_hex_byte(*r1, *r2).ok_or(HEX_ERR)?;
            let g = parse_hex_byte(*g1, *g2).ok_or(HEX_ERR)?;
            let b = parse_hex_byte(*b1, *b2).ok_or(HEX_ERR)?;
            (r, g, b)
        }
        _ => return Err(HEX_ERR),
    };
    Ok(Rgb {
        r: f64::from(r) / 255.0,
        g: f64::from(g) / 255.0,
        b: f64::from(b) / 255.0,
    })
}
