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

/// Normalize a finite rotation angle in degrees (such as SDL3's `-180.0..180.0` barrel rotation)
/// into `0..=359`. Returns `None` for NaN or infinite values.
#[inline]
pub fn normalize_pen_rotation_degrees(degrees: f32) -> Option<u16> {
    if !degrees.is_finite() {
        return None;
    }
    let wrapped = degrees.rem_euclid(360.0);
    let rounded = wrapped.round() as u32;
    Some((rounded % 360) as u16)
}

/// A single contact in client coordinates. Hover never starts a stroke.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PenPhase {
    Down,
    Move,
    Up,
    Cancel,
}

/// The timestamp origin is always the receiving window's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PenTimeSource {
    Synthetic,
    PointerQpc,
    DispatchQpc,
    LinuxMonotonic,
    DispatchMonotonic,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PenSample {
    pub id: u32,
    pub phase: PenPhase,
    pub x: i32,
    pub y: i32,
    pub pressure: f32,
    pub tilt_x: i16,
    pub tilt_y: i16,
    pub rotation: u16,
    pub t0_us: u64,
    pub source: PenTimeSource,
}

impl PenSample {
    pub fn valid(&self) -> bool {
        (0.0..=1.0).contains(&self.pressure)
            && (-90..=90).contains(&self.tilt_x)
            && (-90..=90).contains(&self.tilt_y)
            && self.rotation <= 359
    }
}

/// Windows tags pen-promoted mouse messages with MI_WP_SIGNATURE, with bit 7 clear.
/// Touch promotion carries the same signature with bit 7 set.
pub fn is_promoted_pen(extra_info: usize) -> bool {
    extra_info & 0xffff_ff80 == 0xff51_5700
}
