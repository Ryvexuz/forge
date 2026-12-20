//! Screen-space-error LOD selection with hysteresis and a deterministic triangle-budget planner.
//!
//! A [`LodChain`] orders discrete levels from finest (index 0) to coarsest (last index). Each
//! level's world-space geometric error is projected to pixels with the pinhole closed form
//! `err * viewport_height_px / (2 * distance * tan(vertical_fov_rad / 2))`.
//!
//! * [`select`] picks the coarsest level whose projected error stays within the policy threshold,
//!   with a hysteresis band that holds the previous level to prevent popping.
//! * [`plan_budget`] greedily refines a set of objects from all-coarsest under a triangle budget.
//!
//! Every entry point validates its inputs and returns a [`LodError`] instead of panicking.

use std::fmt;

/// One discrete level of detail.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LodLevel {
    /// World-space geometric error of this level relative to the source surface (>= 0).
    pub geometric_error: f64,
    /// Triangle count of this level.
    pub triangle_count: u64,
}

/// A validated LOD chain ordered finest (index 0) to coarsest (last index).
///
/// Invariants: at least one level, all geometric errors finite and >= 0, geometric error strictly
/// increasing and triangle count strictly decreasing with level index.
#[derive(Clone, Debug, PartialEq)]
pub struct LodChain {
    levels: Vec<LodLevel>,
}

/// Camera projection parameters used to convert world-space error into pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewParams {
    /// Viewport height in pixels (> 0).
    pub viewport_height_px: f64,
    /// Vertical field of view in radians, in the open interval (0, π).
    pub vertical_fov_rad: f64,
}

/// Selection policy for [`select`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LodPolicy {
    /// Maximum tolerated projected error in pixels (> 0).
    pub max_pixel_error: f64,
    /// Relative width of the hysteresis band below the threshold, in [0, 1).
    ///
    /// A previously selected level is only coarsened once the coarser level's projected error
    /// drops to `max_pixel_error * (1 - hysteresis)` or below.
    pub hysteresis: f64,
}

/// Validation failures reported by the LOD selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LodError {
    /// The chain has no levels.
    EmptyChain,
    /// A numeric input was NaN or infinite.
    NonFinite,
    /// A geometric error was negative, or errors were not strictly increasing with level index.
    NonMonotonicError,
    /// Triangle counts were not strictly decreasing with level index.
    NonMonotonicTriangles,
    /// The vertical field of view was outside (0, π).
    BadFov,
    /// The viewport height was not > 0.
    BadViewport,
    /// The pixel-error threshold was not > 0.
    BadThreshold,
    /// The hysteresis fraction was outside [0, 1).
    BadHysteresis,
    /// A distance was negative.
    NegativeDistance,
}

impl fmt::Display for LodError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::EmptyChain => "LOD chain has no levels",
            Self::NonFinite => "input is NaN or infinite",
            Self::NonMonotonicError => {
                "geometric error must be >= 0 and strictly increasing with level index"
            }
            Self::NonMonotonicTriangles => {
                "triangle count must be strictly decreasing with level index"
            }
            Self::BadFov => "vertical field of view must be in (0, pi)",
            Self::BadViewport => "viewport height must be > 0",
            Self::BadThreshold => "max pixel error must be > 0",
            Self::BadHysteresis => "hysteresis must be in [0, 1)",
            Self::NegativeDistance => "distance must be >= 0",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for LodError {}

impl LodChain {
    /// Validates and builds a chain ordered finest (index 0) to coarsest.
    ///
    /// # Errors
    /// [`LodError::EmptyChain`], [`LodError::NonFinite`], [`LodError::NonMonotonicError`] or
    /// [`LodError::NonMonotonicTriangles`] when the invariants documented on [`LodChain`] fail.
    pub fn new(levels: Vec<LodLevel>) -> Result<Self, LodError> {
        if levels.is_empty() {
            return Err(LodError::EmptyChain);
        }
        for level in &levels {
            validate_geometric_error(level.geometric_error)?;
        }
        for pair in levels.windows(2) {
            if pair[1].geometric_error <= pair[0].geometric_error {
                return Err(LodError::NonMonotonicError);
            }
            if pair[1].triangle_count >= pair[0].triangle_count {
                return Err(LodError::NonMonotonicTriangles);
            }
        }
        Ok(Self { levels })
    }

    /// Levels ordered finest to coarsest.
    #[must_use]
    pub fn levels(&self) -> &[LodLevel] {
        &self.levels
    }

    /// Number of levels (always >= 1).
    #[must_use]
    pub fn len(&self) -> usize {
        self.levels.len()
    }

    /// Always `false`: a validated chain has at least one level.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.levels.is_empty()
    }

    /// Index of the coarsest level.
    #[must_use]
    pub fn coarsest(&self) -> usize {
        self.levels.len() - 1
    }
}

fn validate_geometric_error(geom_err: f64) -> Result<(), LodError> {
    if !geom_err.is_finite() {
        return Err(LodError::NonFinite);
    }
    if geom_err < 0.0 {
        return Err(LodError::NonMonotonicError);
    }
    Ok(())
}

fn validate_view(view: &ViewParams) -> Result<(), LodError> {
    if !view.viewport_height_px.is_finite() || !view.vertical_fov_rad.is_finite() {
        return Err(LodError::NonFinite);
    }
    if !(view.vertical_fov_rad > 0.0 && view.vertical_fov_rad < std::f64::consts::PI) {
        return Err(LodError::BadFov);
    }
    if view.viewport_height_px <= 0.0 {
        return Err(LodError::BadViewport);
    }
    Ok(())
}

fn validate_distance(distance: f64) -> Result<(), LodError> {
    if !distance.is_finite() {
        return Err(LodError::NonFinite);
    }
    if distance < 0.0 {
        return Err(LodError::NegativeDistance);
    }
    Ok(())
}

fn validate_policy(policy: &LodPolicy) -> Result<(), LodError> {
    if !policy.max_pixel_error.is_finite() || !policy.hysteresis.is_finite() {
        return Err(LodError::NonFinite);
    }
    if policy.max_pixel_error <= 0.0 {
        return Err(LodError::BadThreshold);
    }
    if !(0.0..1.0).contains(&policy.hysteresis) {
        return Err(LodError::BadHysteresis);
    }
    Ok(())
}

/// Projection core for already-validated inputs.
fn projected_unchecked(geom_err: f64, distance: f64, view: &ViewParams) -> f64 {
    if geom_err == 0.0 {
        return 0.0;
    }
    if distance == 0.0 {
        return f64::INFINITY;
    }
    let half_tan = (view.vertical_fov_rad * 0.5).tan();
    if half_tan == 0.0 {
        // A subnormal FOV whose half-angle tangent underflows: the view is infinitely narrow.
        return f64::INFINITY;
    }
    let num = geom_err * view.viewport_height_px;
    let denom = 2.0 * distance * half_tan;
    if num.is_normal() && denom.is_normal() {
        // Both intermediates are representable without overflow or precision loss, so the
        // quotient (including a final overflow to `+INF` or underflow to `0`) is correctly rounded.
        return num / denom;
    }
    // An intermediate overflowed, underflowed or went subnormal (e.g. `INF / INF` or `0 / 0`).
    // All factors are positive and finite here, so recompute in the log domain; `exp2` saturates
    // to `+INF` or `0` only when the true result is out of range.
    (geom_err.log2() + view.viewport_height_px.log2() - 1.0 - distance.log2() - half_tan.log2())
        .exp2()
}

/// Projects a world-space geometric error at `distance` to screen-space pixels.
///
/// Uses `geom_err * h / (2 * d * tan(fov / 2))`. A zero distance yields `+INF` for any positive
/// error (so the finest level is selected); a zero error always projects to `0`.
///
/// # Errors
/// [`LodError::NonFinite`] for NaN/infinite inputs, [`LodError::NonMonotonicError`] for a
/// negative error, [`LodError::NegativeDistance`], [`LodError::BadFov`] or
/// [`LodError::BadViewport`].
pub fn projected_error_px(
    geom_err: f64,
    distance: f64,
    view: &ViewParams,
) -> Result<f64, LodError> {
    validate_geometric_error(geom_err)?;
    validate_distance(distance)?;
    validate_view(view)?;
    Ok(projected_unchecked(geom_err, distance, view))
}

/// Coarsest level whose projected error is `<= limit`, or `None` if no level qualifies.
///
/// Projected error is proportional to geometric error, which strictly increases with level
/// index, so the qualifying levels always form a prefix of the chain.
fn coarsest_within(
    chain: &LodChain,
    distance: f64,
    view: &ViewParams,
    limit: f64,
) -> Option<usize> {
    chain
        .levels
        .iter()
        .rposition(|level| projected_unchecked(level.geometric_error, distance, view) <= limit)
}

/// Selects a level for `chain` at `distance`.
///
/// Without history this is the coarsest level whose projected error is `<= max_pixel_error`
/// (inclusive), falling back to the finest level when none qualifies. With a `previous` level:
///
/// * if the previous level now exceeds the threshold, the selection refines immediately;
/// * otherwise the selection only coarsens to levels whose projected error is
///   `<= max_pixel_error * (1 - hysteresis)`, so a previous level inside the band
///   `[threshold * (1 - h), threshold]` is held.
///
/// A `previous` index outside the chain is treated as no history.
///
/// # Errors
/// [`LodError::NonFinite`], [`LodError::NegativeDistance`], [`LodError::BadFov`],
/// [`LodError::BadViewport`], [`LodError::BadThreshold`] or [`LodError::BadHysteresis`].
pub fn select(
    chain: &LodChain,
    distance: f64,
    view: &ViewParams,
    policy: &LodPolicy,
    previous: Option<usize>,
) -> Result<usize, LodError> {
    validate_distance(distance)?;
    validate_view(view)?;
    validate_policy(policy)?;

    let threshold = policy.max_pixel_error;
    let base = coarsest_within(chain, distance, view, threshold).unwrap_or(0);
    let Some(prev) = previous.filter(|&p| p < chain.len()) else {
        return Ok(base);
    };
    if prev > base {
        // The previous level's error now exceeds the threshold: refine immediately.
        return Ok(base);
    }
    let release = threshold * (1.0 - policy.hysteresis);
    let coarsen_to = coarsest_within(chain, distance, view, release);
    Ok(coarsen_to.map_or(prev, |level| level.max(prev)))
}

/// Error reduction (pixels) gained by refining `level` to `level - 1`.
fn refinement_gain(chain: &LodChain, level: usize, distance: f64, view: &ViewParams) -> f64 {
    let coarse = projected_unchecked(chain.levels[level].geometric_error, distance, view);
    let fine = projected_unchecked(chain.levels[level - 1].geometric_error, distance, view);
    let gain = coarse - fine;
    // INF - INF (zero distance or overflow on both levels): treat the refinement as unbounded.
    if gain.is_nan() {
        f64::INFINITY
    } else {
        gain.max(0.0)
    }
}

/// Plans one level per object under a total triangle budget.
///
/// Starts with every object at its coarsest level. Each step takes the refinement (one level
/// finer on one object) with the largest projected-error reduction per added triangle, breaking
/// ties by lowest object index. Planning stops at the first step whose best refinement would
/// exceed `budget_tris`, so the refinement order is independent of the budget and a larger budget
/// never coarsens any object. If all-coarsest already exceeds the budget, all-coarsest is returned.
///
/// # Errors
/// [`LodError::NonFinite`], [`LodError::NegativeDistance`], [`LodError::BadFov`] or
/// [`LodError::BadViewport`].
pub fn plan_budget(
    objects: &[(&LodChain, f64)],
    view: &ViewParams,
    budget_tris: u64,
) -> Result<Vec<usize>, LodError> {
    validate_view(view)?;
    for &(_, distance) in objects {
        validate_distance(distance)?;
    }

    let mut levels: Vec<usize> = objects.iter().map(|(chain, _)| chain.coarsest()).collect();
    let budget = u128::from(budget_tris);
    let mut total: u128 = objects
        .iter()
        .map(|(chain, _)| u128::from(chain.levels[chain.coarsest()].triangle_count))
        .sum();
    if total > budget {
        return Ok(levels);
    }

    loop {
        let mut best: Option<(usize, f64, u128)> = None;
        for (index, (&(chain, distance), &level)) in objects.iter().zip(&levels).enumerate() {
            if level == 0 {
                continue;
            }
            let added = u128::from(chain.levels[level - 1].triangle_count)
                - u128::from(chain.levels[level].triangle_count);
            // `added` > 0 by the chain invariant, so the ratio is never NaN.
            let ratio = refinement_gain(chain, level, distance, view) / added as f64;
            if best.is_none_or(|(_, best_ratio, _)| ratio > best_ratio) {
                best = Some((index, ratio, added));
            }
        }
        let Some((index, _, added)) = best else {
            break;
        };
        if total + added > budget {
            break;
        }
        total += added;
        levels[index] -= 1;
    }
    Ok(levels)
}
