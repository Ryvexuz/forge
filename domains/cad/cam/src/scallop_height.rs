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
//! higher one. Every `a - sqrt(a^2 - q)` term is evaluated as
//! `q / (a + sqrt(a^2 - q))` so tiny stepovers keep full relative precision.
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
//! geometric limit `2 (rho - R)` of the corner circle), and a flat end mill
//! accepts `s <= 2 R`. A concave surface needs `rho > R`, otherwise the cutter
//! cannot fit and [`ScallopError::ConcaveRadiusTooSmall`] is returned. A target
//! scallop must be positive and strictly below the supremum the cutter can
//! produce on that surface (`R` for a ball on a flat surface).
//!
//! [`stepover_from_scallop`] returns the largest stepover whose scallop does
//! not exceed the target. For ball and bull-nose cutters on a flat surface it
//! is closed form; on curved surfaces the strictly increasing `h(s)` is
//! inverted by bisection until the bracket collapses (well below `1e-12`
//! relative). For a flat end mill it is `2 R`.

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
        }
    }
}

impl std::error::Error for ScallopError {}

/// Validated cross-section geometry shared by both directions.
#[derive(Debug, Clone, Copy)]
enum Model {
    /// Zero scallop up to and including `max_stepover`.
    FlatEnd { max_stepover: f64 },
    /// Zero scallop for `s <= flat_width`, then a ball of `ball_radius` on
    /// `surface` for the remaining stepover, which must stay below
    /// `max_ball_stepover`.
    Rounded {
        flat_width: f64,
        ball_radius: f64,
        surface: Curvature,
        max_ball_stepover: f64,
    },
}

#[derive(Debug, Clone, Copy)]
enum Curvature {
    Flat,
    /// Centre-path radius `rho + r`.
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
            return Ok(Self::FlatEnd {
                max_stepover: 2.0 * radius,
            });
        };
        let (curvature, max_ball_stepover) = match surface {
            SurfaceKind::Flat => (Curvature::Flat, 2.0 * r),
            SurfaceKind::Convex { radius: rho } => (Curvature::Convex(rho + r), 2.0 * r),
            SurfaceKind::Concave { radius: rho } => {
                let d = rho - r;
                (Curvature::Concave(d), (2.0 * r).min(2.0 * d))
            }
        };
        Ok(Self::Rounded {
            flat_width: 2.0 * (radius - r),
            ball_radius: r,
            surface: curvature,
            max_ball_stepover,
        })
    }
}

/// `a - sqrt(a^2 - q)` without cancellation; requires `q <= a^2`.
fn sagitta(a: f64, q: f64) -> f64 {
    q / (a + (a * a - q).max(0.0).sqrt())
}

fn ball_scallop(radius: f64, surface: Curvature, stepover: f64) -> f64 {
    let half = 0.5 * stepover;
    let q = half * half;
    let base = sagitta(radius, q);
    match surface {
        Curvature::Flat => base,
        Curvature::Convex(d) => (base - sagitta(d, q)).max(0.0),
        Curvature::Concave(d) => base + sagitta(d, q),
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
    match model {
        Model::FlatEnd { max_stepover } => {
            if stepover > max_stepover {
                Err(ScallopError::StepoverTooLarge)
            } else {
                Ok(0.0)
            }
        }
        Model::Rounded {
            flat_width,
            ball_radius,
            surface,
            max_ball_stepover,
        } => {
            if stepover <= flat_width {
                return Ok(0.0);
            }
            let ball_stepover = stepover - flat_width;
            if ball_stepover >= max_ball_stepover {
                return Err(ScallopError::StepoverTooLarge);
            }
            Ok(ball_scallop(ball_radius, surface, ball_stepover))
        }
    }
}

/// Largest stepover whose cusp height does not exceed `scallop_height`.
///
/// For ball and bull-nose cutters this is the exact inverse of
/// [`scallop_from_stepover`]; for a flat end mill it is the full `2 R`.
///
/// # Errors
///
/// Fails closed on non-finite or non-positive inputs, a corner radius above
/// the tool radius, a concave surface radius not above the tool radius, or a
/// target at or beyond the largest scallop the cutter can leave on the
/// surface (the tool radius for a flat end mill).
pub fn stepover_from_scallop(
    cutter: Cutter,
    surface: SurfaceKind,
    scallop_height: f64,
) -> Result<f64, ScallopError> {
    let model = Model::new(cutter, surface, scallop_height)?;
    positive(scallop_height, "scallop_height")?;
    match model {
        Model::FlatEnd { max_stepover } => {
            if scallop_height >= 0.5 * max_stepover {
                Err(ScallopError::ScallopTooLarge)
            } else {
                Ok(max_stepover)
            }
        }
        Model::Rounded {
            flat_width,
            ball_radius,
            surface,
            max_ball_stepover,
        } => {
            let sup = ball_scallop(ball_radius, surface, max_ball_stepover);
            if scallop_height >= sup {
                return Err(ScallopError::ScallopTooLarge);
            }
            let ball_stepover = match surface {
                Curvature::Flat => {
                    let h = scallop_height;
                    2.0 * (h * (2.0 * ball_radius - h)).sqrt()
                }
                Curvature::Convex(_) | Curvature::Concave(_) => {
                    bisect(ball_radius, surface, max_ball_stepover, scallop_height)
                }
            };
            Ok(flat_width + ball_stepover)
        }
    }
}

/// Inverts the strictly increasing `ball_scallop` on `(0, hi)` until the
/// bracket can no longer be split in `f64`.
fn bisect(radius: f64, surface: Curvature, hi: f64, target: f64) -> f64 {
    let (mut lo, mut hi) = (0.0_f64, hi);
    for _ in 0..2100 {
        let mid = 0.5 * (lo + hi);
        if mid <= lo || mid >= hi {
            break;
        }
        if ball_scallop(radius, surface, mid) < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}
