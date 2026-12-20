//! Cusp (scallop) height and stepover for ball, bull-nose and flat cutters.
//!
//! All quantities are lengths in one consistent unit. The model is the 2D
//! cross-section perpendicular to the feed direction: adjacent passes are two
//! copies of the cutter profile whose reference points are `s` (the stepover)
//! apart, measured as the straight-line distance between the cutter-centre
//! positions of neighbouring passes. The scallop height `h` is the depth of
//! the material ridge left between them, measured along the surface normal.
//!
//! **Ball of radius `R`.** With `q = (s/2)^2` the cusp height is
//!
//! ```text
//! flat surface:        h = R - sqrt(R^2 - q)
//! convex, radius rho:  h = (R - sqrt(R^2 - q)) - (D - sqrt(D^2 - q)),  D = rho + R
//! concave, radius rho: h = (R - sqrt(R^2 - q)) + (D - sqrt(D^2 - q)),  D = rho - R
//! ```
//!
//! The convex/concave forms come from intersecting the two cutter circles,
//! whose centres sit on a circle of radius `D` around the surface centre of
//! curvature: the cusp lies at `sqrt(D^2 - q) -/+ sqrt(R^2 - q)` from that
//! centre. For small stepovers they reduce to the familiar effective-radius
//! approximation `h ~ s^2 / (8 R_eff)` with `R_eff = R (rho + R) / rho`
//! (convex) and `R_eff = R (rho - R) / rho` (concave), so at equal stepover a
//! convex surface leaves a lower cusp than a flat one, and a concave surface a
//! higher one. Every `a - sqrt(a^2 - q)` term is evaluated through the
//! dimensionless ratio `u = (s/2) / a` as `(s/2) u / (1 + sqrt(1 - u^2))`, so
//! tiny stepovers keep full relative precision and no intermediate squares a
//! length: inputs anywhere in the finite `f64` range neither overflow nor
//! underflow before the result itself would.
//!
//! **Bull-nose of radius `R`, corner radius `r`.** The flat bottom of width
//! `2 (R - r)` leaves no scallop, so `h = 0` while `s <= 2 (R - r)`. Beyond
//! that, the neighbouring corner tori form the cusp, which is the ball formula
//! with radius `r` applied to the remaining stepover `s - 2 (R - r)`. A
//! bull-nose with `r == R` is therefore exactly a ball.
//!
//! **Flat end mill of radius `R`.** Overlapping flat bottoms leave no scallop:
//! `h = 0` for `0 < s <= 2 R`. Faceting (chord error) of a flat end mill on a
//! curved surface is a different quantity and is not modelled here.
//!
//! **Limits.** A stepover must be positive and strictly below the cutter's
//! maximum (`2 R` for ball and bull-nose; on a concave surface also the
//! geometric limit `2 (rho - r)` of the corner circle, with `r = R` for a
//! ball), and a flat end mill
//! accepts `s <= 2 R`. A concave surface needs `rho > R`, otherwise the cutter
//! cannot fit and [`ScallopError::ConcaveRadiusTooSmall`] is returned. A target
//! scallop must be positive and strictly below the supremum the cutter can
//! produce on that surface (`R` for a ball on a flat surface).
//!
//! [`stepover_from_scallop`] returns the largest stepover whose scallop does
//! not exceed the target. For ball and bull-nose cutters on a flat surface it
//! is closed form; on curved surfaces the strictly increasing `h(s)` is
//! inverted by bisection until the bracket collapses (well below `1e-12`
//! relative). For a flat end mill it is `2 R`. The result is then stepped
//! down by whole ulps, if rounding requires it, until [`scallop_from_stepover`]
//! accepts it and returns a cusp no higher than the target. A result too large
//! to represent as a finite `f64` is reported as
//! [`ScallopError::StepoverOverflow`].

use std::fmt;

/// Cutter geometry. All radii must be finite and positive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cutter {
    /// Ball-end mill of tool radius `radius`.
    Ball {
        /// Tool radius.
        radius: f64,
    },
    /// Bull-nose (toroidal) mill: tool radius `radius`, corner radius
    /// `corner_radius <= radius`.
    BullNose {
        /// Tool radius.
        radius: f64,
        /// Corner (insert) radius.
        corner_radius: f64,
    },
    /// Flat-end mill of tool radius `radius`.
    Flat {
        /// Tool radius.
        radius: f64,
    },
}

/// Local shape of the machined surface across the pass direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SurfaceKind {
    /// Planar surface.
    Flat,
    /// Convex surface (cutter outside the centre of curvature) of radius
    /// `radius`.
    Convex {
        /// Surface radius of curvature.
        radius: f64,
    },
    /// Concave surface (cutter inside the centre of curvature) of radius
    /// `radius`; must exceed the cutter radius.
    Concave {
        /// Surface radius of curvature.
        radius: f64,
    },
}

/// Validation failure for a scallop computation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScallopError {
    /// An input was NaN or infinite.
    NonFinite,
    /// The named input was zero or negative.
    NonPositive(&'static str),
    /// A bull-nose corner radius exceeded its tool radius.
    CornerExceedsRadius,
    /// The stepover was at or beyond the cutter's maximum.
    StepoverTooLarge,
    /// The target scallop was at or beyond the largest the cutter can leave.
    ScallopTooLarge,
    /// A concave surface radius was not larger than the cutter radius.
    ConcaveRadiusTooSmall,
    /// The resulting stepover is too large to represent as a finite `f64`.
    StepoverOverflow,
}

impl fmt::Display for ScallopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "input must be finite"),
            Self::NonPositive(name) => write!(f, "{name} must be positive"),
            Self::CornerExceedsRadius => write!(f, "corner_radius must not exceed radius"),
            Self::StepoverTooLarge => write!(f, "stepover exceeds the cutter's maximum"),
            Self::ScallopTooLarge => {
                write!(f, "scallop height exceeds what the cutter can leave")
            }
            Self::ConcaveRadiusTooSmall => {
                write!(f, "concave surface radius must exceed the cutter radius")
            }
            Self::StepoverOverflow => write!(f, "stepover is not representable as a finite f64"),
        }
    }
}

impl std::error::Error for ScallopError {}

/// Validated cross-section geometry shared by both directions.
///
/// Limits are stored as radii (half stepovers) so they never overflow; a
/// doubled limit that rounds to infinity is still a correct upper bound for
/// any finite stepover.
#[derive(Debug, Clone, Copy)]
enum Model {
    /// Zero scallop up to and including a stepover of `2 * radius`.
    FlatEnd { radius: f64 },
    /// Zero scallop for `s <= flat_width`, then a ball of `ball_radius` on
    /// `surface` for the remaining stepover, whose half must stay below
    /// `max_half`.
    Rounded {
        flat_width: f64,
        ball_radius: f64,
        surface: Curvature,
        max_half: f64,
    },
}

#[derive(Debug, Clone, Copy)]
enum Curvature {
    Flat,
    /// Surface radius `rho`; the cutter centres run at `rho + r`.
    Convex(f64),
    /// Centre-path radius `rho - r`.
    Concave(f64),
}

fn finite(values: &[f64]) -> Result<(), ScallopError> {
    if values.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(ScallopError::NonFinite)
    }
}

fn positive(value: f64, name: &'static str) -> Result<(), ScallopError> {
    if value > 0.0 {
        Ok(())
    } else {
        Err(ScallopError::NonPositive(name))
    }
}

impl Model {
    fn new(cutter: Cutter, surface: SurfaceKind, extra: f64) -> Result<Self, ScallopError> {
        let (radius, corner) = match cutter {
            Cutter::Ball { radius } => (radius, Some(radius)),
            Cutter::BullNose {
                radius,
                corner_radius,
            } => (radius, Some(corner_radius)),
            Cutter::Flat { radius } => (radius, None),
        };
        let surface_radius = match surface {
            SurfaceKind::Flat => None,
            SurfaceKind::Convex { radius } | SurfaceKind::Concave { radius } => Some(radius),
        };
        finite(&[
            radius,
            corner.unwrap_or(1.0),
            surface_radius.unwrap_or(1.0),
            extra,
        ])?;
        positive(radius, "radius")?;
        if let Some(corner) = corner {
            positive(corner, "corner_radius")?;
            if corner > radius {
                return Err(ScallopError::CornerExceedsRadius);
            }
        }
        if let Some(rho) = surface_radius {
            positive(rho, "surface radius")?;
        }
        if let SurfaceKind::Concave { radius: rho } = surface
            && rho <= radius
        {
            return Err(ScallopError::ConcaveRadiusTooSmall);
        }
        let Some(r) = corner else {
            return Ok(Self::FlatEnd { radius });
        };
        let (curvature, max_half) = match surface {
            SurfaceKind::Flat => (Curvature::Flat, r),
            SurfaceKind::Convex { radius: rho } => (Curvature::Convex(rho), r),
            SurfaceKind::Concave { radius: rho } => {
                let d = rho - r;
                (Curvature::Concave(d), r.min(d))
            }
        };
        Ok(Self::Rounded {
            flat_width: 2.0 * (radius - r),
            ball_radius: r,
            surface: curvature,
            max_half,
        })
    }

    /// Forward map for an already validated positive `stepover`.
    fn scallop(self, stepover: f64) -> Result<f64, ScallopError> {
        match self {
            Self::FlatEnd { radius } => {
                if stepover > 2.0 * radius {
                    Err(ScallopError::StepoverTooLarge)
                } else {
                    Ok(0.0)
                }
            }
            Self::Rounded {
                flat_width,
                ball_radius,
                surface,
                max_half,
            } => {
                if stepover <= flat_width {
                    return Ok(0.0);
                }
                let ball_stepover = stepover - flat_width;
                if ball_stepover >= 2.0 * max_half {
                    return Err(ScallopError::StepoverTooLarge);
                }
                Ok(ball_scallop(ball_radius, surface, 0.5 * ball_stepover))
            }
        }
    }
}

/// `a - sqrt(a^2 - half^2)` from `half` and `u = half / a <= 1`, without
/// cancellation and without squaring a length.
fn sagitta(half: f64, u: f64) -> f64 {
    half * u / (1.0 + (1.0 - u * u).max(0.0).sqrt())
}

/// `half / (rho + r)`, rescaled when the sum overflows.
fn convex_ratio(half: f64, rho: f64, r: f64) -> f64 {
    let d = rho + r;
    if d.is_finite() {
        half / d
    } else {
        (0.5 * half) / (0.5 * rho + 0.5 * r)
    }
}

/// Cusp height of a ball of `radius` for half stepover `half <= radius`.
fn ball_scallop(radius: f64, surface: Curvature, half: f64) -> f64 {
    let base = sagitta(half, half / radius);
    match surface {
        Curvature::Flat => base,
        Curvature::Convex(rho) => (base - sagitta(half, convex_ratio(half, rho, radius))).max(0.0),
        Curvature::Concave(d) => base + sagitta(half, half / d),
    }
}

/// Cusp height left by adjacent passes `stepover` apart.
///
/// Returns `Ok(0.0)` inside a flat-bottom region (bull-nose `s <= 2 (R - r)`,
/// flat end mill `s <= 2 R`).
///
/// # Errors
///
/// Fails closed on non-finite or non-positive inputs, a corner radius above
/// the tool radius, a concave surface radius not above the tool radius, or a
/// stepover at or beyond the cutter's maximum.
pub fn scallop_from_stepover(
    cutter: Cutter,
    surface: SurfaceKind,
    stepover: f64,
) -> Result<f64, ScallopError> {
    let model = Model::new(cutter, surface, stepover)?;
    positive(stepover, "stepover")?;
    model.scallop(stepover)
}

/// Largest stepover whose cusp height does not exceed `scallop_height`.
///
/// For ball and bull-nose cutters this is the inverse of
/// [`scallop_from_stepover`], rounded down so that feeding the result back
/// always succeeds with a cusp no higher than `scallop_height`; for a flat end
/// mill it is the full `2 R`.
///
/// # Errors
///
/// Fails closed on non-finite or non-positive inputs, a corner radius above
/// the tool radius, a concave surface radius not above the tool radius, a
/// target at or beyond the largest scallop the cutter can leave on the
/// surface (the tool radius for a flat end mill), or a result too large to
/// represent as a finite `f64`.
pub fn stepover_from_scallop(
    cutter: Cutter,
    surface: SurfaceKind,
    scallop_height: f64,
) -> Result<f64, ScallopError> {
    let model = Model::new(cutter, surface, scallop_height)?;
    positive(scallop_height, "scallop_height")?;
    let stepover = match model {
        Model::FlatEnd { radius } => {
            if scallop_height >= radius {
                return Err(ScallopError::ScallopTooLarge);
            }
            2.0 * radius
        }
        Model::Rounded {
            flat_width,
            ball_radius,
            surface,
            max_half,
        } => {
            let sup = ball_scallop(ball_radius, surface, max_half);
            if scallop_height >= sup {
                return Err(ScallopError::ScallopTooLarge);
            }
            let half = match surface {
                Curvature::Flat => {
                    // sqrt(h (2 R - h)) without forming 2 R or h R.
                    let h = scallop_height;
                    h.sqrt() * ball_radius.sqrt() * (2.0 - h / ball_radius).sqrt()
                }
                Curvature::Convex(_) | Curvature::Concave(_) => {
                    bisect(ball_radius, surface, max_half, scallop_height)
                }
            };
            let mut stepover = flat_width + 2.0 * half;
            // Rounding in the closed form or the sum may leave the result a
            // few ulps past the target or on the stepover limit. Stepping
            // down terminates: at or below `flat_width` the cusp is zero.
            while stepover.is_finite()
                && stepover > flat_width
                && !matches!(model.scallop(stepover), Ok(h) if h <= scallop_height)
            {
                stepover = stepover.next_down();
            }
            stepover
        }
    };
    if stepover.is_finite() {
        Ok(stepover)
    } else {
        Err(ScallopError::StepoverOverflow)
    }
}

/// Largest half stepover in `[0, max_half)` found by bisection whose cusp
/// does not exceed `target`, given `target < ball_scallop(max_half)`.
fn bisect(radius: f64, surface: Curvature, max_half: f64, target: f64) -> f64 {
    let (mut lo, mut hi) = (0.0_f64, max_half);
    // Each step halves `hi - lo`; 2200 steps cover the whole f64 range.
    for _ in 0..2200 {
        let mid = lo + 0.5 * (hi - lo);
        if mid <= lo || mid >= hi {
            break;
        }
        if ball_scallop(radius, surface, mid) <= target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}
