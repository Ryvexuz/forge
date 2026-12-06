//! Exact Windows `POINTER_PEN_INFO` pressure, tilt, and rotation decoders.

use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PenError {
    PressureOutOfRange(i32),
    TiltOutOfRange(i32),
    RotationOutOfRange(i32),
}

impl fmt::Display for PenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PressureOutOfRange(v) => write!(f, "pen pressure {v} outside 0..=1024"),
            Self::TiltOutOfRange(v) => write!(f, "pen tilt {v} outside -90..=90"),
            Self::RotationOutOfRange(v) => write!(f, "pen rotation {v} outside 0..=359"),
        }
    }
}

impl std::error::Error for PenError {}

/// Decode raw Windows pen pressure (`0..=1024`) to exact `raw / 1024.0`.
#[inline]
pub fn decode_pen_pressure(raw: i32) -> Result<f32, PenError> {
    if !(0..=1024).contains(&raw) {
        return Err(PenError::PressureOutOfRange(raw));
    }
    Ok((raw as f32) / 1024.0)
}

/// Decode raw Windows pen tilt (`-90..=90` degrees).
#[inline]
pub fn decode_pen_tilt(raw: i32) -> Result<i16, PenError> {
    if !(-90..=90).contains(&raw) {
        return Err(PenError::TiltOutOfRange(raw));
    }
    Ok(raw as i16)
}

/// Decode raw Windows pen rotation (`0..=359` degrees).
#[inline]
pub fn decode_pen_rotation(raw: i32) -> Result<u16, PenError> {
    if !(0..=359).contains(&raw) {
        return Err(PenError::RotationOutOfRange(raw));
    }
    Ok(raw as u16)
}
