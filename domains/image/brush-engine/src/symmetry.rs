//! Point and dab-angle symmetry transforms for strokes and dabs.

use std::f64::consts::{PI, TAU};
use std::fmt;

/// Minimum segment count allowed for radial symmetry modes.
pub const MIN_RADIAL_SEGMENTS: u32 = 2;

/// Maximum segment count allowed for radial symmetry modes.
pub const MAX_RADIAL_SEGMENTS: u32 = 64;

/// Symmetry mode applied around a [`Symmetry`] center and axis angle.
///
/// For mirror modes, axes are rotated by [`Symmetry::angle_rad`]:
/// - `MirrorX` negates the local X coordinate (reflects across the local Y axis).
/// - `MirrorY` negates the local Y coordinate (reflects across the local X axis).
/// - `MirrorXY` emits the original plus `MirrorX`, `MirrorY`, and the 180-degree copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymmetryMode {
    None,
    MirrorX,
    MirrorY,
    MirrorXY,
    Radial { segments: u32 },
    RadialMirror { segments: u32 },
}

/// Validation errors returned by [`Symmetry::new`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymmetryError {
    NonFinite,
    BadSegments(u32),
}

impl fmt::Display for SymmetryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => f.write_str("symmetry center and angle must be finite"),
            Self::BadSegments(segments) => write!(
                f,
                "radial symmetry segments must be in {MIN_RADIAL_SEGMENTS}..={MAX_RADIAL_SEGMENTS}, got {segments}"
            ),
        }
    }
}

impl std::error::Error for SymmetryError {}

/// Symmetry transform defined by a mode, pivot center, and local axis angle in radians.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Symmetry {
    pub mode: SymmetryMode,
    pub center: [f64; 2],
    pub angle_rad: f64,
}

impl Symmetry {
    /// Creates a validated symmetry configuration.
    ///
    /// Both center coordinates and `angle_rad` must be finite. For
    /// [`SymmetryMode::Radial`] and [`SymmetryMode::RadialMirror`], `segments`
    /// must be in `2..=64`.
    pub fn new(
        mode: SymmetryMode,
        center: [f64; 2],
        angle_rad: f64,
    ) -> Result<Self, SymmetryError> {
        if !center[0].is_finite() || !center[1].is_finite() || !angle_rad.is_finite() {
            return Err(SymmetryError::NonFinite);
        }
        match mode {
            SymmetryMode::Radial { segments } | SymmetryMode::RadialMirror { segments }
                if !(MIN_RADIAL_SEGMENTS..=MAX_RADIAL_SEGMENTS).contains(&segments) =>
            {
                return Err(SymmetryError::BadSegments(segments));
            }
            _ => {}
        }
        Ok(Self {
            mode,
            center,
            angle_rad,
        })
    }

    /// Returns the number of instances emitted for each input point.
    pub fn copy_count(&self) -> usize {
        match self.mode {
            SymmetryMode::None => 1,
            SymmetryMode::MirrorX | SymmetryMode::MirrorY => 2,
            SymmetryMode::MirrorXY => 4,
            SymmetryMode::Radial { segments } => segments as usize,
            SymmetryMode::RadialMirror { segments } => (segments as usize).saturating_mul(2),
        }
    }

    /// Emits all symmetric copies of `p` in deterministic order, with `p` first.
    pub fn instances(&self, p: [f64; 2]) -> Vec<[f64; 2]> {
        let mut out = Vec::with_capacity(self.copy_count());
        self.for_each_instance(p, 0.0, |point, _| out.push(point));
        out
    }

    /// Emits all symmetric copies of `(p, dab_angle)` in deterministic order,
    /// with `(p, dab_angle)` first.
    ///
    /// Mirror copies reflect `dab_angle` across the corresponding symmetry axis,
    /// and radial copies rotate `dab_angle` by the same angle as the position.
    pub fn instances_with_angle(&self, p: [f64; 2], dab_angle: f64) -> Vec<([f64; 2], f64)> {
        let mut out = Vec::with_capacity(self.copy_count());
        self.for_each_instance(p, dab_angle, |point, angle| out.push((point, angle)));
        out
    }

    fn for_each_instance<F>(&self, p: [f64; 2], dab_angle: f64, mut f: F)
    where
        F: FnMut([f64; 2], f64),
    {
        let [cx, cy] = self.center;
        let dx = p[0] - cx;
        let dy = p[1] - cy;
        let (sin_t, cos_t) = self.angle_rad.sin_cos();

        let to_world = |lx: f64, ly: f64| -> [f64; 2] {
            [cx + lx * cos_t - ly * sin_t, cy + lx * sin_t + ly * cos_t]
        };

        let lx = dx * cos_t + dy * sin_t;
        let ly = -dx * sin_t + dy * cos_t;

        // Always emit the exact original first.
        f(p, dab_angle);

        match self.mode {
            SymmetryMode::None => {}
            SymmetryMode::MirrorX => {
                f(to_world(-lx, ly), 2.0 * self.angle_rad + PI - dab_angle);
            }
            SymmetryMode::MirrorY => {
                f(to_world(lx, -ly), 2.0 * self.angle_rad - dab_angle);
            }
            SymmetryMode::MirrorXY => {
                f(to_world(-lx, ly), 2.0 * self.angle_rad + PI - dab_angle);
                f(to_world(lx, -ly), 2.0 * self.angle_rad - dab_angle);
                f(to_world(-lx, -ly), dab_angle + PI);
            }
            SymmetryMode::Radial { segments } => {
                for k in 1..segments {
                    let phi = TAU * f64::from(k) / f64::from(segments);
                    let (sin_p, cos_p) = phi.sin_cos();
                    let rx = dx * cos_p - dy * sin_p;
                    let ry = dx * sin_p + dy * cos_p;
                    f([cx + rx, cy + ry], dab_angle + phi);
                }
            }
            SymmetryMode::RadialMirror { segments } => {
                for k in 1..segments {
                    let phi = TAU * f64::from(k) / f64::from(segments);
                    let (sin_p, cos_p) = phi.sin_cos();
                    let rx = dx * cos_p - dy * sin_p;
                    let ry = dx * sin_p + dy * cos_p;
                    f([cx + rx, cy + ry], dab_angle + phi);
                }
                for k in 0..segments {
                    let phi = TAU * f64::from(k) / f64::from(segments);
                    let (sin_p, cos_p) = phi.sin_cos();
                    // Reflect across the local X axis, then rotate by sector angle phi.
                    let rx = lx * cos_p + ly * sin_p;
                    let ry = lx * sin_p - ly * cos_p;
                    f(to_world(rx, ry), 2.0 * self.angle_rad + phi - dab_angle);
                }
            }
        }
    }
}
