//! Arc-length dab spacing along polyline strokes with carry-over remainder across segments.
//!
//! Each stroke begins with a dab emitted at the first accepted point (`distance_along == 0.0`,
//! `index == 0`). Subsequent points extend the polyline; pressure is linearly interpolated along
//! each segment, and each emitted dab schedules the next dab at arc-length distance
//! `max(min_spacing_px, spacing_ratio * base_radius_px * pressure_at_dab)`, clamped to at least
//! [`MIN_EFFECTIVE_SPACING_PX`]. Per-segment dab emission is bounded by [`MAX_DABS_PER_SEGMENT`],
//! and segments whose worst-case dab count exceeds that cap or where floating-point spacing stops
//! advancing fail with [`SpacingError::TooManyDabs`] before mutating spacer state. Unconsumed
//! distance carries across segment boundaries so collinear subdivision yields identical dab
//! placements up to floating-point rounding.

use std::fmt;

/// Lower bound on effective dab spacing in pixels to avoid zero-distance dab steps.
pub const MIN_EFFECTIVE_SPACING_PX: f64 = 1e-6;

/// Upper bound on dabs emitted by a single [`StrokeSpacer::add_point`] segment.
///
/// Segments whose worst-case dab count exceeds this limit, or where floating-point spacing stops
/// advancing `remaining`, return [`SpacingError::TooManyDabs`] without modifying spacer state.
pub const MAX_DABS_PER_SEGMENT: usize = 1_000_000;

/// One input vertex along a polyline stroke.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrokePoint {
    pub x: f64,
    pub y: f64,
    pub pressure: f64,
}

/// Configuration controlling arc-length dab spacing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpacingConfig {
    pub spacing_ratio: f64,
    pub min_spacing_px: f64,
    pub base_radius_px: f64,
}

/// One placed brush dab along the accumulated stroke arc length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DabPlacement {
    pub x: f64,
    pub y: f64,
    pub pressure: f64,
    pub distance_along: f64,
    pub index: u64,
}

/// Validation errors returned by [`StrokeSpacer::new`] and [`StrokeSpacer::add_point`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpacingError {
    /// A configuration parameter, coordinate, pressure, or derived length was NaN or infinite.
    NonFinite,
    /// Input pressure was outside `[0.0, 1.0]`.
    PressureOutOfRange,
    /// `spacing_ratio` was `<= 0.0`.
    NonPositiveRatio,
    /// `base_radius_px` was `<= 0.0`.
    NonPositiveRadius,
    /// `min_spacing_px` was `< 0.0`.
    NegativeMin,
    /// Segment would exceed [`MAX_DABS_PER_SEGMENT`] or spacing stopped advancing in `f64`.
    TooManyDabs,
}

impl fmt::Display for SpacingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NonFinite => "stroke spacing value must be finite",
            Self::PressureOutOfRange => "stroke point pressure must be in [0.0, 1.0]",
            Self::NonPositiveRatio => "spacing_ratio must be strictly positive",
            Self::NonPositiveRadius => "base_radius_px must be strictly positive",
            Self::NegativeMin => "min_spacing_px must be non-negative",
            Self::TooManyDabs => "segment would emit too many dabs or spacing stopped advancing",
        })
    }
}

impl std::error::Error for SpacingError {}

/// Incremental arc-length dab placer for polyline strokes.
#[derive(Clone, Debug)]
pub struct StrokeSpacer {
    config: SpacingConfig,
    last_point: Option<StrokePoint>,
    remaining: f64,
    total_length: f64,
    next_index: u64,
}

impl StrokeSpacer {
    /// Validates `config` and creates a new spacer ready for a stroke.
    pub fn new(config: SpacingConfig) -> Result<Self, SpacingError> {
        validate_config(config)?;
        Ok(Self {
            config,
            last_point: None,
            remaining: 0.0,
            total_length: 0.0,
            next_index: 0,
        })
    }

    /// Appends a stroke point and returns any dabs placed along the new segment.
    ///
    /// The first accepted point always emits one dab at `distance_along == 0.0` with `index == 0`.
    /// Zero-length segments are absorbed with no dabs and no error.
    /// On error, internal state is left unchanged.
    pub fn add_point(&mut self, point: StrokePoint) -> Result<Vec<DabPlacement>, SpacingError> {
        let point = validate_point(point)?;

        let Some(prev) = self.last_point else {
            let dab = DabPlacement {
                x: point.x,
                y: point.y,
                pressure: point.pressure,
                distance_along: 0.0,
                index: 0,
            };
            self.last_point = Some(point);
            self.total_length = 0.0;
            self.next_index = 1;
            self.remaining = self.effective_spacing(point.pressure);
            return Ok(vec![dab]);
        };

        let dx = point.x - prev.x;
        let dy = point.y - prev.y;
        let seg_len = dx.hypot(dy);
        if !dx.is_finite() || !dy.is_finite() || !seg_len.is_finite() {
            return Err(SpacingError::NonFinite);
        }

        if seg_len == 0.0 {
            return Ok(Vec::new());
        }

        let new_total_length = self.total_length + seg_len;
        if !new_total_length.is_finite() {
            return Err(SpacingError::NonFinite);
        }

        let mut remaining = self.remaining;
        if remaining <= seg_len {
            let min_spacing = self.effective_spacing(prev.pressure.min(point.pressure));
            let worst_case_dabs = seg_len / min_spacing;
            if !worst_case_dabs.is_finite() || worst_case_dabs > MAX_DABS_PER_SEGMENT as f64 {
                return Err(SpacingError::TooManyDabs);
            }
        }

        let mut dabs = Vec::new();
        let mut next_index = self.next_index;
        let base_dist = self.total_length;
        let dp = point.pressure - prev.pressure;

        while remaining <= seg_len {
            if dabs.len() >= MAX_DABS_PER_SEGMENT {
                return Err(SpacingError::TooManyDabs);
            }
            let t = (remaining / seg_len).clamp(0.0, 1.0);
            let x = prev.x + dx * t;
            let y = prev.y + dy * t;
            let pressure = (prev.pressure + dp * t).clamp(0.0, 1.0);
            let distance_along = base_dist + remaining;

            dabs.push(DabPlacement {
                x,
                y,
                pressure,
                distance_along,
                index: next_index,
            });
            next_index += 1;
            let spacing = self.effective_spacing(pressure);
            let next_remaining = remaining + spacing;
            if !next_remaining.is_finite() || next_remaining <= remaining {
                return Err(SpacingError::TooManyDabs);
            }
            remaining = next_remaining;
        }

        self.remaining = remaining - seg_len;
        self.total_length = new_total_length;
        self.last_point = Some(point);
        self.next_index = next_index;
        Ok(dabs)
    }

    /// Completes the current stroke.
    ///
    /// No tail dab is emitted for multi-point strokes, and a single-point stroke already emitted
    /// its sole dab on the first [`Self::add_point`] call, so this returns an empty `Vec`.
    /// [`Self::total_length`] remains readable until [`Self::reset`] is called.
    pub fn finish(&mut self) -> Vec<DabPlacement> {
        Vec::new()
    }

    /// Returns the total accumulated polyline arc length since creation or the last [`Self::reset`].
    pub fn total_length(&self) -> f64 {
        self.total_length
    }

    /// Clears stroke state while retaining the validated [`SpacingConfig`].
    pub fn reset(&mut self) {
        self.last_point = None;
        self.remaining = 0.0;
        self.total_length = 0.0;
        self.next_index = 0;
    }

    fn effective_spacing(&self, pressure: f64) -> f64 {
        let raw = self.config.spacing_ratio * self.config.base_radius_px * pressure;
        let spaced = raw.max(self.config.min_spacing_px);
        if !spaced.is_finite() || spaced <= MIN_EFFECTIVE_SPACING_PX {
            MIN_EFFECTIVE_SPACING_PX
        } else {
            spaced
        }
    }
}

fn validate_config(config: SpacingConfig) -> Result<(), SpacingError> {
    if !config.spacing_ratio.is_finite()
        || !config.min_spacing_px.is_finite()
        || !config.base_radius_px.is_finite()
    {
        return Err(SpacingError::NonFinite);
    }
    if config.spacing_ratio <= 0.0 {
        return Err(SpacingError::NonPositiveRatio);
    }
    if config.base_radius_px <= 0.0 {
        return Err(SpacingError::NonPositiveRadius);
    }
    if config.min_spacing_px < 0.0 {
        return Err(SpacingError::NegativeMin);
    }
    if !(config.spacing_ratio * config.base_radius_px).is_finite() {
        return Err(SpacingError::NonFinite);
    }
    Ok(())
}

fn validate_point(point: StrokePoint) -> Result<StrokePoint, SpacingError> {
    if !point.x.is_finite() || !point.y.is_finite() || !point.pressure.is_finite() {
        return Err(SpacingError::NonFinite);
    }
    if !(0.0..=1.0).contains(&point.pressure) {
        return Err(SpacingError::PressureOutOfRange);
    }
    let pressure = if point.pressure == 0.0 {
        0.0
    } else {
        point.pressure
    };
    Ok(StrokePoint {
        x: point.x,
        y: point.y,
        pressure,
    })
}
