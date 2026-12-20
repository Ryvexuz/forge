//! One-dimensional tolerance stack-up analysis.
//!
//! A stack is a chain of [`Contributor`]s whose nominal sizes add up (with a
//! direction and a sensitivity coefficient) to a closing dimension such as a
//! gap. This module computes the closing dimension with three classic methods:
//!
//! * [`worst_case`]: every contributor sits at its extreme at the same time.
//! * [`rss`]: root-sum-square statistical stack. Asymmetric tolerances are
//!   centred first (mean shift `(plus - minus) / 2`), each contributor gets
//!   `sigma_i = half_band / sigmas` (Normal) or `half_band / sqrt(3)`
//!   (Uniform), and the result band is reported at ±3σ.
//! * [`modified_rss`]: Bender's inflated RSS, which scales the RSS sigma by a
//!   factor ≥ 1 (typically 1.5).
//!
//! [`contributions`] reports each contributor's share of the stack variance,
//! and [`check`] compares a result with lower/upper limits and gives margins
//! and Cpk.
//!
//! All functions are pure, deterministic and fail closed on invalid input.

use std::collections::BTreeSet;
use std::fmt;

/// Errors produced by tolerance stack analysis.
#[derive(Debug, Clone, PartialEq)]
pub enum ToleranceStackError {
    /// The contributor list is empty.
    Empty,
    /// A numeric field is NaN or infinite.
    NonFinite {
        /// Contributor name, or the input that carried the value.
        context: String,
        /// Field name.
        field: &'static str,
    },
    /// A `plus` or `minus` tolerance magnitude is negative.
    InvalidTolerance {
        /// Contributor name.
        name: String,
    },
    /// A contributor sensitivity is zero.
    InvalidSensitivity {
        /// Contributor name.
        name: String,
    },
    /// A method parameter is out of range (sigmas ≤ 0, modified-RSS factor < 1,
    /// negative result sigma).
    InvalidParameter(String),
    /// A stack specification is unusable (no limits, or lower ≥ upper).
    InvalidSpec(String),
    /// Two contributors share the same name.
    DuplicateName(String),
    /// Contributions were requested but every contributor has a zero band.
    ZeroVariance,
}

impl fmt::Display for ToleranceStackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "tolerance stack has no contributors"),
            Self::NonFinite { context, field } => {
                write!(f, "non-finite value in field `{field}` of `{context}`")
            }
            Self::InvalidTolerance { name } => {
                write!(f, "contributor `{name}` has a negative tolerance magnitude")
            }
            Self::InvalidSensitivity { name } => {
                write!(f, "contributor `{name}` has zero sensitivity")
            }
            Self::InvalidParameter(msg) => write!(f, "invalid parameter: {msg}"),
            Self::InvalidSpec(msg) => write!(f, "invalid stack specification: {msg}"),
            Self::DuplicateName(name) => write!(f, "duplicate contributor name `{name}`"),
            Self::ZeroVariance => write!(f, "tolerance stack has zero total variance"),
        }
    }
}

impl std::error::Error for ToleranceStackError {}

/// Whether a contributor adds to or subtracts from the closing dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Adds to the closing dimension.
    Positive,
    /// Subtracts from the closing dimension.
    Negative,
}

impl Direction {
    fn sign(self) -> f64 {
        match self {
            Self::Positive => 1.0,
            Self::Negative => -1.0,
        }
    }
}

/// Assumed statistical distribution of a contributor within its tolerance band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Distribution {
    /// Normal distribution where the half band equals `sigmas` standard deviations.
    Normal {
        /// Number of standard deviations spanned by the half band (must be > 0).
        sigmas: f64,
    },
    /// Uniform distribution over the band (sigma = half band / √3).
    Uniform,
}

impl Default for Distribution {
    fn default() -> Self {
        Self::Normal { sigmas: 3.0 }
    }
}

/// One dimension in a tolerance chain.
#[derive(Debug, Clone, PartialEq)]
pub struct Contributor {
    /// Unique name within the stack.
    pub name: String,
    /// Nominal size.
    pub nominal: f64,
    /// Upper tolerance magnitude (≥ 0).
    pub plus: f64,
    /// Lower tolerance magnitude (≥ 0).
    pub minus: f64,
    /// Whether the contributor adds or subtracts.
    pub direction: Direction,
    /// Sensitivity coefficient (non-zero; a negative value flips the direction).
    pub sensitivity: f64,
    /// Assumed distribution for statistical methods.
    pub distribution: Distribution,
}

impl Contributor {
    /// Creates a contributor with sensitivity 1.0 and the default distribution
    /// (`Normal { sigmas: 3.0 }`).
    pub fn new(
        name: impl Into<String>,
        nominal: f64,
        plus: f64,
        minus: f64,
        direction: Direction,
    ) -> Self {
        Self {
            name: name.into(),
            nominal,
            plus,
            minus,
            direction,
            sensitivity: 1.0,
            distribution: Distribution::default(),
        }
    }

    /// Creates a contributor with an equal `±tol` band.
    pub fn symmetric(
        name: impl Into<String>,
        nominal: f64,
        tol: f64,
        direction: Direction,
    ) -> Self {
        Self::new(name, nominal, tol, tol, direction)
    }

    /// Returns the contributor with a different sensitivity.
    pub fn with_sensitivity(mut self, sensitivity: f64) -> Self {
        self.sensitivity = sensitivity;
        self
    }

    /// Returns the contributor with a different distribution.
    pub fn with_distribution(mut self, distribution: Distribution) -> Self {
        self.distribution = distribution;
        self
    }

    /// Signed coefficient applied to this contributor (direction × sensitivity).
    fn coefficient(&self) -> f64 {
        self.direction.sign() * self.sensitivity
    }

    /// Half of the scaled tolerance band.
    fn half_band(&self) -> f64 {
        // Halve before adding so two near-`f64::MAX` magnitudes cannot overflow.
        self.sensitivity.abs() * (self.plus / 2.0 + self.minus / 2.0)
    }

    /// Centred (mean) contribution to the closing dimension.
    fn centred(&self) -> f64 {
        self.coefficient() * (self.nominal + (self.plus / 2.0 - self.minus / 2.0))
    }

    /// Standard deviation of this contributor's effect on the closing dimension.
    fn sigma(&self) -> f64 {
        let divisor = match self.distribution {
            Distribution::Normal { sigmas } => sigmas,
            Distribution::Uniform => 3.0_f64.sqrt(),
        };
        self.half_band() / divisor
    }
}

/// Lower and/or upper limits for the closing dimension.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StackSpec {
    /// Lower specification limit.
    pub lower_limit: Option<f64>,
    /// Upper specification limit.
    pub upper_limit: Option<f64>,
}

/// Result of a stack calculation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StackResult {
    /// Sum of signed nominal sizes.
    pub nominal: f64,
    /// Centre of the result band (nominal shifted by asymmetric tolerances).
    pub mean: f64,
    /// Lowest value of the closing dimension.
    pub min: f64,
    /// Highest value of the closing dimension.
    pub max: f64,
    /// Standard deviation of the closing dimension (`None` for worst case).
    pub sigma: Option<f64>,
}

/// Outcome of comparing a [`StackResult`] with a [`StackSpec`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StackVerdict {
    /// True when every margin is ≥ 0.
    pub passes: bool,
    /// `min - lower_limit` (negative when the result falls below the limit).
    pub margin_low: Option<f64>,
    /// `upper_limit - max` (negative when the result exceeds the limit).
    pub margin_high: Option<f64>,
    /// Process capability index; `None` without a positive sigma.
    pub cpk: Option<f64>,
}

fn finite(value: f64, context: &str, field: &'static str) -> Result<(), ToleranceStackError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(ToleranceStackError::NonFinite {
            context: context.to_string(),
            field,
        })
    }
}

fn validate(contributors: &[Contributor]) -> Result<(), ToleranceStackError> {
    if contributors.is_empty() {
        return Err(ToleranceStackError::Empty);
    }
    let mut names = BTreeSet::new();
    for c in contributors {
        finite(c.nominal, &c.name, "nominal")?;
        finite(c.plus, &c.name, "plus")?;
        finite(c.minus, &c.name, "minus")?;
        finite(c.sensitivity, &c.name, "sensitivity")?;
        if let Distribution::Normal { sigmas } = c.distribution {
            finite(sigmas, &c.name, "sigmas")?;
            if sigmas <= 0.0 {
                return Err(ToleranceStackError::InvalidParameter(format!(
                    "contributor `{}` has sigmas {sigmas} (must be > 0)",
                    c.name
                )));
            }
        }
        if c.plus < 0.0 || c.minus < 0.0 {
            return Err(ToleranceStackError::InvalidTolerance {
                name: c.name.clone(),
            });
        }
        if c.sensitivity == 0.0 {
            return Err(ToleranceStackError::InvalidSensitivity {
                name: c.name.clone(),
            });
        }
        if !names.insert(c.name.as_str()) {
            return Err(ToleranceStackError::DuplicateName(c.name.clone()));
        }
    }
    Ok(())
}

fn finite_result(result: StackResult) -> Result<StackResult, ToleranceStackError> {
    let context = "stack result";
    finite(result.nominal, context, "nominal")?;
    finite(result.mean, context, "mean")?;
    finite(result.min, context, "min")?;
    finite(result.max, context, "max")?;
    if let Some(sigma) = result.sigma {
        finite(sigma, context, "sigma")?;
    }
    Ok(result)
}

fn nominal_sum(contributors: &[Contributor]) -> f64 {
    contributors
        .iter()
        .map(|c| c.coefficient() * c.nominal)
        .sum()
}

/// Worst-case (arithmetic) stack: every contributor at its extreme.
pub fn worst_case(contributors: &[Contributor]) -> Result<StackResult, ToleranceStackError> {
    validate(contributors)?;
    let nominal = nominal_sum(contributors);
    let mut max = nominal;
    let mut min = nominal;
    for c in contributors {
        let k = c.coefficient();
        if k > 0.0 {
            max += k * c.plus;
            min -= k * c.minus;
        } else {
            max += -k * c.minus;
            min -= -k * c.plus;
        }
    }
    finite_result(StackResult {
        nominal,
        mean: (min + max) / 2.0,
        min,
        max,
        sigma: None,
    })
}

/// Per-contributor sigmas plus the largest of them.
///
/// Fails closed when a sigma is not finite (for example when a huge band is
/// divided by a subnormal `sigmas`).
fn sigmas(contributors: &[Contributor]) -> Result<(Vec<f64>, f64), ToleranceStackError> {
    let mut out = Vec::with_capacity(contributors.len());
    let mut max_sigma = 0.0_f64;
    for c in contributors {
        let sigma = c.sigma();
        finite(sigma, &c.name, "sigma")?;
        max_sigma = max_sigma.max(sigma);
        out.push(sigma);
    }
    Ok((out, max_sigma))
}

/// Variances normalised by `max_sigma²`, so each term lies in `[0, 1]` and
/// squaring can neither overflow (huge sigmas) nor underflow (tiny sigmas).
/// Returns all zeros when `max_sigma` is zero.
fn scaled_variances(sigmas: &[f64], max_sigma: f64) -> Vec<f64> {
    if max_sigma > 0.0 {
        sigmas.iter().map(|s| (s / max_sigma).powi(2)).collect()
    } else {
        vec![0.0; sigmas.len()]
    }
}

fn rss_parts(contributors: &[Contributor]) -> Result<(f64, f64, f64), ToleranceStackError> {
    validate(contributors)?;
    let nominal = nominal_sum(contributors);
    let mean = contributors.iter().map(Contributor::centred).sum();
    let (sigmas, max_sigma) = sigmas(contributors)?;
    let scaled: f64 = scaled_variances(&sigmas, max_sigma).iter().sum();
    Ok((nominal, mean, max_sigma * scaled.sqrt()))
}

/// Root-sum-square statistical stack, reported at ±3σ about the centred mean.
pub fn rss(contributors: &[Contributor]) -> Result<StackResult, ToleranceStackError> {
    let (nominal, mean, sigma) = rss_parts(contributors)?;
    finite_result(StackResult {
        nominal,
        mean,
        min: mean - 3.0 * sigma,
        max: mean + 3.0 * sigma,
        sigma: Some(sigma),
    })
}

/// Bender modified RSS: the RSS sigma is multiplied by `factor` (≥ 1, typically 1.5).
pub fn modified_rss(
    contributors: &[Contributor],
    factor: f64,
) -> Result<StackResult, ToleranceStackError> {
    finite(factor, "modified_rss", "factor")?;
    if factor < 1.0 {
        return Err(ToleranceStackError::InvalidParameter(format!(
            "modified RSS factor {factor} must be >= 1"
        )));
    }
    let (nominal, mean, sigma) = rss_parts(contributors)?;
    let sigma = sigma * factor;
    finite_result(StackResult {
        nominal,
        mean,
        min: mean - 3.0 * sigma,
        max: mean + 3.0 * sigma,
        sigma: Some(sigma),
    })
}

/// Percentage of the RSS variance contributed by each contributor.
///
/// Sorted by descending percentage, then ascending name for ties.
pub fn contributions(
    contributors: &[Contributor],
) -> Result<Vec<(String, f64)>, ToleranceStackError> {
    validate(contributors)?;
    let (sigmas, max_sigma) = sigmas(contributors)?;
    if max_sigma <= 0.0 {
        return Err(ToleranceStackError::ZeroVariance);
    }
    // Every scaled variance is in [0, 1] and the largest is exactly 1, so the
    // scaled total is in [1, n] and the ratio below cannot overflow.
    let scaled = scaled_variances(&sigmas, max_sigma);
    let total: f64 = scaled.iter().sum();
    finite(total, "contributions", "total variance")?;
    let mut out: Vec<(String, f64)> = contributors
        .iter()
        .zip(&scaled)
        .map(|(c, v)| (c.name.clone(), 100.0 * (v / total)))
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(out)
}

/// Compares a stack result with its specification limits.
pub fn check(result: &StackResult, spec: &StackSpec) -> Result<StackVerdict, ToleranceStackError> {
    let result = finite_result(*result)?;
    if result.min > result.max {
        return Err(ToleranceStackError::InvalidParameter(format!(
            "result min {} exceeds max {}",
            result.min, result.max
        )));
    }
    if result.mean < result.min || result.mean > result.max {
        return Err(ToleranceStackError::InvalidParameter(format!(
            "result mean {} lies outside [{}, {}]",
            result.mean, result.min, result.max
        )));
    }
    if let Some(sigma) = result.sigma
        && sigma < 0.0
    {
        return Err(ToleranceStackError::InvalidParameter(format!(
            "result sigma {sigma} is negative"
        )));
    }
    if let Some(lower) = spec.lower_limit {
        finite(lower, "stack spec", "lower_limit")?;
    }
    if let Some(upper) = spec.upper_limit {
        finite(upper, "stack spec", "upper_limit")?;
    }
    match (spec.lower_limit, spec.upper_limit) {
        (None, None) => {
            return Err(ToleranceStackError::InvalidSpec(
                "no limits specified".to_string(),
            ));
        }
        (Some(lower), Some(upper)) if lower >= upper => {
            return Err(ToleranceStackError::InvalidSpec(format!(
                "lower limit {lower} is not below upper limit {upper}"
            )));
        }
        _ => {}
    }

    let context = "stack verdict";
    let margin_low = spec.lower_limit.map(|lower| result.min - lower);
    let margin_high = spec.upper_limit.map(|upper| upper - result.max);
    if let Some(m) = margin_low {
        finite(m, context, "margin_low")?;
    }
    if let Some(m) = margin_high {
        finite(m, context, "margin_high")?;
    }
    let passes = margin_low.is_none_or(|m| m >= 0.0) && margin_high.is_none_or(|m| m >= 0.0);

    let cpk = match result.sigma {
        Some(sigma) if sigma > 0.0 => {
            // Divide by sigma first and by 3 afterwards so a huge sigma cannot
            // overflow `3 * sigma` into a spurious Cpk of 0.
            let low = spec
                .lower_limit
                .map(|lower| ((result.mean - lower) / sigma) / 3.0);
            let high = spec
                .upper_limit
                .map(|upper| ((upper - result.mean) / sigma) / 3.0);
            // Check each side before `min` so a NaN or infinity on one side
            // cannot be masked by the other.
            if let Some(v) = low {
                finite(v, context, "cpk")?;
            }
            if let Some(v) = high {
                finite(v, context, "cpk")?;
            }
            match (low, high) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        }
        _ => None,
    };

    Ok(StackVerdict {
        passes,
        margin_low,
        margin_high,
        cpk,
    })
}
