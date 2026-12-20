//! Discrete nonlinear signal blocks: slew-rate limiter, saturation, dead-zone,
//! backlash, and uniform quantizer.
//!
//! All blocks are pure `std`, deterministic across platforms, and fail closed:
//! non-finite parameters or inputs, invalid ranges/rates/steps/widths, and
//! non-positive `dt` return [`BlockError`] without mutating block state, and no
//! block ever returns a non-finite output.

use std::fmt;

/// Errors returned when constructing or evaluating nonlinear signal blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockError {
    /// A parameter, input, state, or intermediate result was `NaN` or infinite.
    NonFinite,
    /// Range bounds were inverted (`lo > hi`).
    InvertedRange,
    /// Slew rate (`rise` or `fall`) was not strictly positive (`<= 0.0`).
    NonPositiveRate,
    /// Quantizer step size was not strictly positive (`<= 0.0`).
    NonPositiveStep,
    /// Backlash deadband width was negative (`< 0.0`).
    NegativeWidth,
    /// Sampling interval `dt` was not strictly positive (`<= 0.0`).
    NonPositiveDt,
}

impl fmt::Display for BlockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite value encountered"),
            Self::InvertedRange => write!(f, "range bounds are inverted (lo > hi)"),
            Self::NonPositiveRate => write!(f, "slew rate must be strictly positive"),
            Self::NonPositiveStep => write!(f, "quantizer step must be strictly positive"),
            Self::NegativeWidth => write!(f, "backlash width must be non-negative"),
            Self::NonPositiveDt => write!(f, "sampling interval dt must be strictly positive"),
        }
    }
}

impl std::error::Error for BlockError {}

#[inline]
fn ensure_finite(value: f64) -> Result<f64, BlockError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(BlockError::NonFinite)
    }
}

#[inline]
fn validate_dt(dt: f64) -> Result<(), BlockError> {
    ensure_finite(dt)?;
    if dt <= 0.0 {
        return Err(BlockError::NonPositiveDt);
    }
    Ok(())
}

#[inline]
fn validate_range(lo: f64, hi: f64) -> Result<(), BlockError> {
    ensure_finite(lo)?;
    ensure_finite(hi)?;
    if lo > hi {
        return Err(BlockError::InvertedRange);
    }
    Ok(())
}

#[inline]
fn validate_rates(rise: f64, fall: f64) -> Result<(), BlockError> {
    ensure_finite(rise)?;
    ensure_finite(fall)?;
    if rise <= 0.0 || fall <= 0.0 {
        return Err(BlockError::NonPositiveRate);
    }
    Ok(())
}

#[inline]
fn validate_width(width: f64) -> Result<(), BlockError> {
    ensure_finite(width)?;
    if width < 0.0 {
        return Err(BlockError::NegativeWidth);
    }
    Ok(())
}

#[inline]
fn validate_quantizer(step: f64, offset: f64) -> Result<(), BlockError> {
    ensure_finite(step)?;
    ensure_finite(offset)?;
    if step <= 0.0 {
        return Err(BlockError::NonPositiveStep);
    }
    Ok(())
}

/// Asymmetric discrete slew-rate limiter.
///
/// The first sample passes through unchanged. Each subsequent step changes the
/// output by at most `rise * dt` upward and at most `fall * dt` downward.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlewLimiter {
    pub rise: f64,
    pub fall: f64,
    pub state: Option<f64>,
}

impl SlewLimiter {
    /// Construct a new [`SlewLimiter`] with strictly positive finite `rise` and `fall` rates.
    pub fn new(rise: f64, fall: f64) -> Result<Self, BlockError> {
        validate_rates(rise, fall)?;
        Ok(Self {
            rise,
            fall,
            state: None,
        })
    }

    /// Advance the limiter by one sample `u` over time step `dt`.
    ///
    /// Returns an error without modifying `self.state` on invalid inputs or overflow.
    pub fn step(&mut self, u: f64, dt: f64) -> Result<f64, BlockError> {
        validate_rates(self.rise, self.fall)?;
        ensure_finite(u)?;
        validate_dt(dt)?;

        let Some(prev) = self.state else {
            self.state = Some(u);
            return Ok(u);
        };
        ensure_finite(prev)?;

        let y = if u > prev {
            limit_up(prev, u, self.rise, dt)
        } else if u < prev {
            limit_down(prev, u, self.fall, dt)
        } else {
            prev
        };

        let y = ensure_finite(y)?;
        self.state = Some(y);
        Ok(y)
    }

    /// Clear the internal state so the next sample passes through unchanged.
    pub fn reset(&mut self) {
        self.state = None;
    }
}

fn limit_up(prev: f64, target: f64, rate: f64, dt: f64) -> f64 {
    let max_step = rate * dt;
    if max_step.is_finite() {
        let candidate = prev + max_step;
        if candidate.is_finite() {
            target.min(candidate)
        } else {
            // prev + max_step > f64::MAX >= target, so the rate limit does not bind.
            target
        }
    } else {
        // Compare in halved space so neither side overflows for finite prev/target.
        let half_delta = 0.5 * target - 0.5 * prev;
        let half_max = if rate >= dt {
            (0.5 * rate) * dt
        } else {
            rate * (0.5 * dt)
        };
        if !half_max.is_finite() || half_delta <= half_max {
            target
        } else {
            // Here target > prev with half_delta > half_max, so prev < 0 and half_max is finite.
            (prev + half_max) + half_max
        }
    }
}

fn limit_down(prev: f64, target: f64, rate: f64, dt: f64) -> f64 {
    let max_step = rate * dt;
    if max_step.is_finite() {
        let candidate = prev - max_step;
        if candidate.is_finite() {
            target.max(candidate)
        } else {
            // prev - max_step < -f64::MAX <= target, so the rate limit does not bind.
            target
        }
    } else {
        let half_delta = 0.5 * prev - 0.5 * target;
        let half_max = if rate >= dt {
            (0.5 * rate) * dt
        } else {
            rate * (0.5 * dt)
        };
        if !half_max.is_finite() || half_delta <= half_max {
            target
        } else {
            (prev - half_max) - half_max
        }
    }
}

/// Stateless amplitude saturation block clamping inputs to `[lo, hi]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Saturation {
    pub lo: f64,
    pub hi: f64,
}

impl Saturation {
    /// Construct a new [`Saturation`] block with finite `lo <= hi`.
    pub fn new(lo: f64, hi: f64) -> Result<Self, BlockError> {
        validate_range(lo, hi)?;
        Ok(Self { lo, hi })
    }

    /// Clamp `u` into `[lo, hi]`.
    pub fn apply(&self, u: f64) -> Result<f64, BlockError> {
        validate_range(self.lo, self.hi)?;
        ensure_finite(u)?;
        ensure_finite(u.clamp(self.lo, self.hi))
    }

    /// No-op for API consistency with stateful blocks.
    pub fn reset(&mut self) {}
}

/// Stateless continuous dead-zone block.
///
/// Returns `0.0` for `u` in `[lo, hi]`, `u - hi` for `u > hi`, and `u - lo` for `u < lo`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeadZone {
    pub lo: f64,
    pub hi: f64,
}

impl DeadZone {
    /// Construct a new [`DeadZone`] block with finite `lo <= hi`.
    pub fn new(lo: f64, hi: f64) -> Result<Self, BlockError> {
        validate_range(lo, hi)?;
        Ok(Self { lo, hi })
    }

    /// Evaluate the dead-zone nonlinearity at `u`.
    pub fn apply(&self, u: f64) -> Result<f64, BlockError> {
        validate_range(self.lo, self.hi)?;
        ensure_finite(u)?;
        let y = if u > self.hi {
            u - self.hi
        } else if u < self.lo {
            u - self.lo
        } else {
            0.0
        };
        ensure_finite(y)
    }

    /// No-op for API consistency with stateful blocks.
    pub fn reset(&mut self) {}
}

/// Discrete backlash (play/hysteresis) block with total deadband `width` and output `state`.
///
/// The output follows the input only once `|u - state| > width / 2`, remaining
/// within `width / 2` of the input when engaged and holding constant during
/// reversals inside the band. Initial and reset output state is `0.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Backlash {
    pub width: f64,
    pub state: f64,
}

impl Backlash {
    /// Construct a new [`Backlash`] block with finite `width >= 0.0` and initial state `0.0`.
    pub fn new(width: f64) -> Result<Self, BlockError> {
        validate_width(width)?;
        Ok(Self { width, state: 0.0 })
    }

    /// Advance the backlash block by one sample `u` over time step `dt`.
    ///
    /// `dt` is validated to be finite and strictly positive even though backlash
    /// is rate-independent. State is unchanged if an error is returned.
    pub fn step(&mut self, u: f64, dt: f64) -> Result<f64, BlockError> {
        validate_width(self.width)?;
        ensure_finite(self.state)?;
        ensure_finite(u)?;
        validate_dt(dt)?;

        let half = 0.5 * self.width;
        let prev = self.state;
        let y = if u > prev {
            let candidate = u - half;
            if candidate > prev { candidate } else { prev }
        } else if u < prev {
            let candidate = u + half;
            if candidate < prev { candidate } else { prev }
        } else {
            prev
        };

        let y = ensure_finite(y)?;
        self.state = y;
        Ok(y)
    }

    /// Reset the output state to `0.0`.
    pub fn reset(&mut self) {
        self.state = 0.0;
    }
}

/// Stateless uniform quantizer rounding half away from zero onto `offset + k * step`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quantizer {
    pub step: f64,
    pub offset: f64,
}

impl Quantizer {
    /// Construct a new [`Quantizer`] with finite `step > 0.0` and finite `offset`.
    pub fn new(step: f64, offset: f64) -> Result<Self, BlockError> {
        validate_quantizer(step, offset)?;
        Ok(Self { step, offset })
    }

    /// Quantize `u` to the nearest `offset + k * step`, rounding halfway cases away from zero.
    pub fn apply(&self, u: f64) -> Result<f64, BlockError> {
        validate_quantizer(self.step, self.offset)?;
        ensure_finite(u)?;

        let scaled = (u - self.offset) / self.step;
        ensure_finite(scaled)?;
        let k = scaled.round();
        let y = self.offset + k * self.step;
        let y = ensure_finite(y)?;
        // Avoid returning negative zero when the quantized level is exactly zero.
        Ok(if y == 0.0 { 0.0 } else { y })
    }

    /// No-op for API consistency with stateful blocks.
    pub fn reset(&mut self) {}
}

/// Common discrete-step interface so [`run`] can execute any block over a signal slice.
pub trait SignalBlock {
    /// Advance the block by one sample `u` with sampling interval `dt`.
    fn step(&mut self, u: f64, dt: f64) -> Result<f64, BlockError>;

    /// Reset internal state (no-op for stateless blocks).
    fn reset(&mut self);
}

/// Common instantaneous interface so [`run_stateless`] can execute stateless blocks without `dt`.
pub trait StatelessBlock {
    /// Evaluate the block at sample `u`.
    fn apply(&self, u: f64) -> Result<f64, BlockError>;
}

impl SignalBlock for SlewLimiter {
    fn step(&mut self, u: f64, dt: f64) -> Result<f64, BlockError> {
        SlewLimiter::step(self, u, dt)
    }

    fn reset(&mut self) {
        SlewLimiter::reset(self);
    }
}

impl SignalBlock for Backlash {
    fn step(&mut self, u: f64, dt: f64) -> Result<f64, BlockError> {
        Backlash::step(self, u, dt)
    }

    fn reset(&mut self) {
        Backlash::reset(self);
    }
}

impl SignalBlock for Saturation {
    fn step(&mut self, u: f64, dt: f64) -> Result<f64, BlockError> {
        validate_dt(dt)?;
        self.apply(u)
    }

    fn reset(&mut self) {
        Saturation::reset(self);
    }
}

impl SignalBlock for DeadZone {
    fn step(&mut self, u: f64, dt: f64) -> Result<f64, BlockError> {
        validate_dt(dt)?;
        self.apply(u)
    }

    fn reset(&mut self) {
        DeadZone::reset(self);
    }
}

impl SignalBlock for Quantizer {
    fn step(&mut self, u: f64, dt: f64) -> Result<f64, BlockError> {
        validate_dt(dt)?;
        self.apply(u)
    }

    fn reset(&mut self) {
        Quantizer::reset(self);
    }
}

impl StatelessBlock for Saturation {
    fn apply(&self, u: f64) -> Result<f64, BlockError> {
        Saturation::apply(self, u)
    }
}

impl StatelessBlock for DeadZone {
    fn apply(&self, u: f64) -> Result<f64, BlockError> {
        DeadZone::apply(self, u)
    }
}

impl StatelessBlock for Quantizer {
    fn apply(&self, u: f64) -> Result<f64, BlockError> {
        Quantizer::apply(self, u)
    }
}

/// Drive any [`SignalBlock`] across `inputs` at constant sampling interval `dt`.
///
/// Validates `dt` even when `inputs` is empty, and stops immediately on the first error.
pub fn run<B: SignalBlock>(block: &mut B, inputs: &[f64], dt: f64) -> Result<Vec<f64>, BlockError> {
    validate_dt(dt)?;
    let mut outputs = Vec::with_capacity(inputs.len());
    for &u in inputs {
        outputs.push(SignalBlock::step(block, u, dt)?);
    }
    Ok(outputs)
}

/// Evaluate any [`StatelessBlock`] across `inputs` without requiring a time step.
pub fn run_stateless<B: StatelessBlock>(block: &B, inputs: &[f64]) -> Result<Vec<f64>, BlockError> {
    let mut outputs = Vec::with_capacity(inputs.len());
    for &u in inputs {
        outputs.push(StatelessBlock::apply(block, u)?);
    }
    Ok(outputs)
}
