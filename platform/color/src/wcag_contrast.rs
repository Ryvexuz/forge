//! WCAG 2.x relative luminance, contrast ratio, conformance levels, and sRGB hex parsing.
//!
//! Implements the W3C WCAG 2.1 / 2.2 luminance and contrast specifications:
//! - [`srgb_channel_to_linear`]: IEC 61966-2-1 / WCAG 2.x piecewise sRGB transfer function
//!   (threshold `0.04045`, linear slope `12.92`, gamma exponent `2.4`).
//! - [`relative_luminance`] and [`relative_luminance_f`]:
//!   `L = 0.2126 * R + 0.7152 * G + 0.0722 * B`.
//! - [`contrast_ratio`]: `(L1 + 0.05) / (L2 + 0.05)` with `L1 >= L2` (symmetric, in `[1, 21]`).
//! - [`conformance`]: WCAG AA / AAA classification for normal and large text.
//! - [`parse_hex`]: case-insensitive `#RGB` / `#RRGGBB` (with or without `#`) parser.
//!
//! All operations are deterministic, use pure `std` `f64` arithmetic, contain no `unsafe`,
//! validate inputs fail-closed, and never panic.

use std::fmt;

/// WCAG 2.x / IEC 61966-2-1 threshold separating the linear and power-law sRGB segments.
pub const SRGB_LINEAR_THRESHOLD: f64 = 0.04045;

/// Linear-segment divisor for sRGB transfer function (`c / 12.92`).
pub const SRGB_LINEAR_SLOPE: f64 = 12.92;

/// Power-law offset for sRGB transfer function (`(c + 0.055) / 1.055`).
pub const SRGB_GAMMA_OFFSET: f64 = 0.055;

/// Power-law divisor for sRGB transfer function (`(c + 0.055) / 1.055`).
pub const SRGB_GAMMA_SCALE: f64 = 1.055;

/// Power-law exponent for sRGB transfer function (`^ 2.4`).
pub const SRGB_GAMMA_EXPONENT: f64 = 2.4;

/// Rec. 709 / sRGB red luminance weight.
pub const LUMA_COEFF_R: f64 = 0.2126;

/// Rec. 709 / sRGB green luminance weight.
pub const LUMA_COEFF_G: f64 = 0.7152;

/// Rec. 709 / sRGB blue luminance weight.
pub const LUMA_COEFF_B: f64 = 0.0722;

/// WCAG contrast ratio numerator/denominator luminance offset (`0.05`).
pub const CONTRAST_OFFSET: f64 = 0.05;

/// Minimum physically possible WCAG contrast ratio (identical luminance).
pub const MIN_CONTRAST_RATIO: f64 = 1.0;

/// Maximum physically possible WCAG contrast ratio (pure black vs. pure white).
pub const MAX_CONTRAST_RATIO: f64 = 21.0;

/// WCAG AA minimum contrast ratio for large text.
pub const THRESHOLD_AA_LARGE: f64 = 3.0;

/// WCAG AA minimum contrast ratio for normal text (also WCAG AAA for large text).
pub const THRESHOLD_AA_NORMAL: f64 = 4.5;

/// WCAG AAA minimum contrast ratio for large text.
pub const THRESHOLD_AAA_LARGE: f64 = 4.5;

/// WCAG AAA minimum contrast ratio for normal text.
pub const THRESHOLD_AAA_NORMAL: f64 = 7.0;

/// An 8-bit per channel sRGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Srgb8 {
    /// Red channel (`0..=255`).
    pub r: u8,
    /// Green channel (`0..=255`).
    pub g: u8,
    /// Blue channel (`0..=255`).
    pub b: u8,
}

impl Srgb8 {
    /// Pure black (`#000000`).
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0 };

    /// Pure white (`#FFFFFF`).
    pub const WHITE: Self = Self {
        r: 255,
        g: 255,
        b: 255,
    };

    /// Constructs an 8-bit sRGB color from `(r, g, b)` channel values.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// Text size category defined by WCAG 2.x for contrast thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TextSize {
    /// Normal body text (AA >= 4.5:1, AAA >= 7.0:1).
    Normal,
    /// Large-scale text, e.g. >= 18pt regular or >= 14pt bold (AA >= 3.0:1, AAA >= 4.5:1).
    Large,
}

/// WCAG 2.x contrast conformance level, ordered from lowest to highest (`Fail < AaLarge < Aa < Aaa`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Conformance {
    /// Does not meet the minimum contrast requirement for the requested text size.
    Fail,
    /// Meets WCAG AA contrast for large text (`>= 3.0:1`, `< 4.5:1`).
    AaLarge,
    /// Meets WCAG AA contrast for normal text (`>= 4.5:1`, `< 7.0:1`).
    Aa,
    /// Meets WCAG AAA contrast (`>= 7.0:1` for normal text, `>= 4.5:1` for large text).
    Aaa,
}

/// Errors returned by fallible WCAG contrast and parsing operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContrastError {
    /// A floating-point input was `NaN`, `+Inf`, or `-Inf`.
    NonFinite,
    /// A channel (`[0.0, 1.0]`) or contrast ratio (`[1.0, 21.0]`) was outside its valid range.
    OutOfRange,
    /// A hex color string was empty, had an invalid length, or contained non-hex characters.
    BadHex,
}

impl fmt::Display for ContrastError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite floating-point input"),
            Self::OutOfRange => write!(f, "value outside valid range"),
            Self::BadHex => write!(f, "malformed sRGB hex color string"),
        }
    }
}

impl std::error::Error for ContrastError {}

/// Converts a single normalized sRGB channel value in `[0.0, 1.0]` to linear light
/// using the WCAG 2.x / IEC 61966-2-1 transfer function:
///
/// - If `c <= 0.04045`: `c / 12.92`
/// - Else: `((c + 0.055) / 1.055).powf(2.4)`
///
/// # Errors
/// - [`ContrastError::NonFinite`] if `c` is `NaN` or `±Inf`.
/// - [`ContrastError::OutOfRange`] if `c < 0.0` or `c > 1.0`.
#[inline]
pub fn srgb_channel_to_linear(c: f64) -> Result<f64, ContrastError> {
    if !c.is_finite() {
        return Err(ContrastError::NonFinite);
    }
    if !(0.0..=1.0).contains(&c) {
        return Err(ContrastError::OutOfRange);
    }
    if c == 0.0 {
        return Ok(0.0);
    }
    if c <= SRGB_LINEAR_THRESHOLD {
        Ok(c / SRGB_LINEAR_SLOPE)
    } else {
        Ok(((c + SRGB_GAMMA_OFFSET) / SRGB_GAMMA_SCALE).powf(SRGB_GAMMA_EXPONENT))
    }
}

/// Computes WCAG 2.x relative luminance for an 8-bit sRGB color.
///
/// Returns `L = 0.2126 * R + 0.7152 * G + 0.0722 * B` in `[0.0, 1.0]`, where `R`, `G`, `B`
/// are the linearized sRGB channels.
#[inline]
#[must_use]
pub fn relative_luminance(c: Srgb8) -> f64 {
    let r = srgb_u8_to_linear(c.r);
    let g = srgb_u8_to_linear(c.g);
    let b = srgb_u8_to_linear(c.b);
    LUMA_COEFF_R * r + LUMA_COEFF_G * g + LUMA_COEFF_B * b
}

#[inline]
fn srgb_u8_to_linear(v: u8) -> f64 {
    if v == 0 {
        return 0.0;
    }
    let c = f64::from(v) / 255.0;
    if c <= SRGB_LINEAR_THRESHOLD {
        c / SRGB_LINEAR_SLOPE
    } else {
        ((c + SRGB_GAMMA_OFFSET) / SRGB_GAMMA_SCALE).powf(SRGB_GAMMA_EXPONENT)
    }
}

/// Computes WCAG 2.x relative luminance for normalized sRGB channels `[r, g, b]` in `[0.0, 1.0]`.
///
/// Each channel is linearized with [`srgb_channel_to_linear`] and combined as
/// `0.2126 * R + 0.7152 * G + 0.0722 * B`.
///
/// # Errors
/// - [`ContrastError::NonFinite`] if any channel is `NaN` or `±Inf`.
/// - [`ContrastError::OutOfRange`] if any channel is outside `[0.0, 1.0]`.
#[inline]
pub fn relative_luminance_f(rgb: [f64; 3]) -> Result<f64, ContrastError> {
    if rgb.iter().any(|c| !c.is_finite()) {
        return Err(ContrastError::NonFinite);
    }
    let r = srgb_channel_to_linear(rgb[0])?;
    let g = srgb_channel_to_linear(rgb[1])?;
    let b = srgb_channel_to_linear(rgb[2])?;
    Ok(LUMA_COEFF_R * r + LUMA_COEFF_G * g + LUMA_COEFF_B * b)
}

/// Computes the symmetric WCAG 2.x contrast ratio between two 8-bit sRGB colors:
///
/// `(L1 + 0.05) / (L2 + 0.05)` where `L1 = max(L(a), L(b))` and `L2 = min(L(a), L(b))`.
///
/// The returned ratio is always finite and lies in `[1.0, 21.0]`.
#[inline]
#[must_use]
pub fn contrast_ratio(a: Srgb8, b: Srgb8) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (l1, l2) = if la >= lb { (la, lb) } else { (lb, la) };
    (l1 + CONTRAST_OFFSET) / (l2 + CONTRAST_OFFSET)
}

/// Evaluates the WCAG 2.x conformance level for a contrast `ratio` and [`TextSize`].
///
/// - [`TextSize::Normal`]: `>= 7.0` -> [`Conformance::Aaa`], `>= 4.5` -> [`Conformance::Aa`],
///   otherwise [`Conformance::Fail`].
/// - [`TextSize::Large`]: `>= 4.5` -> [`Conformance::Aaa`], `>= 3.0` -> [`Conformance::AaLarge`],
///   otherwise [`Conformance::Fail`].
///
/// # Errors
/// - [`ContrastError::NonFinite`] if `ratio` is `NaN` or `±Inf`.
/// - [`ContrastError::OutOfRange`] if `ratio` is outside `[1.0, 21.0]`.
#[inline]
pub fn conformance(ratio: f64, size: TextSize) -> Result<Conformance, ContrastError> {
    if !ratio.is_finite() {
        return Err(ContrastError::NonFinite);
    }
    if !(MIN_CONTRAST_RATIO..=MAX_CONTRAST_RATIO).contains(&ratio) {
        return Err(ContrastError::OutOfRange);
    }
    let level = match size {
        TextSize::Normal => {
            if ratio >= THRESHOLD_AAA_NORMAL {
                Conformance::Aaa
            } else if ratio >= THRESHOLD_AA_NORMAL {
                Conformance::Aa
            } else {
                Conformance::Fail
            }
        }
        TextSize::Large => {
            if ratio >= THRESHOLD_AAA_LARGE {
                Conformance::Aaa
            } else if ratio >= THRESHOLD_AA_LARGE {
                Conformance::AaLarge
            } else {
                Conformance::Fail
            }
        }
    };
    Ok(level)
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parses a CSS-style sRGB hex color string into [`Srgb8`].
///
/// Accepts 3-digit (`#RGB` / `RGB`) and 6-digit (`#RRGGBB` / `RRGGBB`) forms,
/// with or without a single leading `#`, case-insensitively.
/// Never panics on any `&str`, including arbitrary multibyte UTF-8 input.
///
/// # Errors
/// - [`ContrastError::BadHex`] if the string is empty, has an unsupported length,
///   or contains any non-hexadecimal character.
pub fn parse_hex(s: &str) -> Result<Srgb8, ContrastError> {
    let hex = s.strip_prefix('#').unwrap_or(s);
    match *hex.as_bytes() {
        [r, g, b] => {
            let r = hex_nibble(r).ok_or(ContrastError::BadHex)?;
            let g = hex_nibble(g).ok_or(ContrastError::BadHex)?;
            let b = hex_nibble(b).ok_or(ContrastError::BadHex)?;
            Ok(Srgb8 {
                r: (r << 4) | r,
                g: (g << 4) | g,
                b: (b << 4) | b,
            })
        }
        [r0, r1, g0, g1, b0, b1] => {
            let r = (hex_nibble(r0).ok_or(ContrastError::BadHex)? << 4)
                | hex_nibble(r1).ok_or(ContrastError::BadHex)?;
            let g = (hex_nibble(g0).ok_or(ContrastError::BadHex)? << 4)
                | hex_nibble(g1).ok_or(ContrastError::BadHex)?;
            let b = (hex_nibble(b0).ok_or(ContrastError::BadHex)? << 4)
                | hex_nibble(b1).ok_or(ContrastError::BadHex)?;
            Ok(Srgb8 { r, g, b })
        }
        _ => Err(ContrastError::BadHex),
    }
}
