//! Deterministic fragment size distributions for brittle and dynamic fracture.
//!
//! Provides pure-`std`, cross-platform deterministic implementations of:
//! - **Weibull** distribution (`scale`, `shape`)
//! - **Truncated power-law** distribution (`min`, `max`, `exponent`, including the `exponent = -1` log case)
//! - **Grady-Kipp** dynamic fragmentation distribution, where the characteristic fragment size
//!   `s = (sqrt(24) * K_ic / (rho * c * eps_dot))^(2/3)` feeds an exponential (`Weibull(shape = 1)`) law
//!
//! All sampling uses inverse-CDF transforms driven by a module-local [`SplitMix64`] PRNG
//! with open-interval `(0, 1)` draws derived from a 53-bit mantissa.

use std::fmt;

/// Hard upper bound on fragment count returned by [`FragmentSampler::sample_mass_budget`].
pub const MAX_FRAGMENTS: usize = 100_000;

/// Threshold below which `|exponent + 1.0|` uses the exact logarithmic power-law branch.
const LOG_EXPONENT_EPS: f64 = 1e-12;

/// `sqrt(24)` constant appearing in the Grady-Kipp characteristic fragment size formula.
const SQRT_24: f64 = 4.898_979_485_566_356;

/// Errors produced by distribution validation, evaluation, and budget sampling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistError {
    /// A parameter is non-finite or fails strict positivity / range requirements.
    InvalidParameter(&'static str),
    /// Truncated power-law bounds do not satisfy `0 < min < max`.
    InvalidBounds,
    /// Mass-budget volume or shape factor is non-finite or not strictly positive.
    InvalidBudget(&'static str),
    /// An intermediate calculation overflowed, underflowed to zero where forbidden, or yielded NaN.
    NumericalOverflow(&'static str),
    /// Fragment generation exceeded [`MAX_FRAGMENTS`].
    FragmentCountExceeded { cap: usize },
    /// Input `x` or probability `u` lies outside the function's valid domain.
    DomainError(&'static str),
}

impl fmt::Display for DistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidParameter(name) => write!(f, "invalid distribution parameter `{name}`"),
            Self::InvalidBounds => write!(f, "power-law bounds must satisfy 0 < min < max"),
            Self::InvalidBudget(name) => write!(f, "invalid mass-budget parameter `{name}`"),
            Self::NumericalOverflow(ctx) => write!(f, "numerical overflow/underflow in {ctx}"),
            Self::FragmentCountExceeded { cap } => {
                write!(f, "fragment count exceeded cap of {cap}")
            }
            Self::DomainError(msg) => write!(f, "domain error: {msg}"),
        }
    }
}

impl std::error::Error for DistError {}

/// Fragment linear-size probability distribution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SizeDistribution {
    /// Two-parameter Weibull distribution with `scale > 0` and `shape > 0`.
    Weibull { scale: f64, shape: f64 },
    /// Truncated power-law distribution `p(x) ∝ x^exponent` on `[min, max]` with `0 < min < max`.
    PowerLaw { min: f64, max: f64, exponent: f64 },
    /// Grady-Kipp dynamic fragmentation distribution.
    ///
    /// Computes the characteristic fragment size
    /// `s = (sqrt(24) * fracture_toughness / (density * sound_speed * energy_density))^(2/3)`
    /// (where `energy_density` represents the effective strain rate `eps_dot`) and uses it as
    /// the mean/scale of an exponential (`Weibull { scale: s, shape: 1.0 }`) distribution.
    GradyKipp {
        energy_density: f64,
        fracture_toughness: f64,
        density: f64,
        sound_speed: f64,
    },
}

impl SizeDistribution {
    /// Validates all distribution parameters (fail-closed: rejects NaN, Inf, non-positive values,
    /// and invalid bounds).
    pub fn validate(&self) -> Result<(), DistError> {
        match *self {
            Self::Weibull { scale, shape } => {
                require_pos_finite(scale, "scale")?;
                require_pos_finite(shape, "shape")?;
                Ok(())
            }
            Self::PowerLaw { min, max, exponent } => {
                require_pos_finite(min, "min")?;
                require_pos_finite(max, "max")?;
                if min >= max {
                    return Err(DistError::InvalidBounds);
                }
                if !exponent.is_finite() {
                    return Err(DistError::InvalidParameter("exponent"));
                }
                Ok(())
            }
            Self::GradyKipp {
                energy_density,
                fracture_toughness,
                density,
                sound_speed,
            } => {
                let _ = grady_kipp_scale(energy_density, fracture_toughness, density, sound_speed)?;
                Ok(())
            }
        }
    }

    /// Returns the characteristic fragment size for the distribution.
    ///
    /// - For [`SizeDistribution::Weibull`], returns `scale`.
    /// - For [`SizeDistribution::GradyKipp`], returns `(sqrt(24) * K_ic / (rho * c * eps_dot))^(2/3)`.
    /// - For [`SizeDistribution::PowerLaw`], returns the analytic mean size.
    pub fn characteristic_size(&self) -> Result<f64, DistError> {
        self.validate()?;
        match *self {
            Self::Weibull { scale, .. } => Ok(scale),
            Self::GradyKipp {
                energy_density,
                fracture_toughness,
                density,
                sound_speed,
            } => grady_kipp_scale(energy_density, fracture_toughness, density, sound_speed),
            Self::PowerLaw { .. } => self.mean(),
        }
    }

    /// Analytic mean `E[X]`.
    pub fn mean(&self) -> Result<f64, DistError> {
        self.validate()?;
        match *self {
            Self::Weibull { scale, shape } => {
                let m = if (shape - 1.0).abs() == 0.0 {
                    scale
                } else {
                    scale * lanczos_gamma(1.0 + 1.0 / shape)
                };
                if !m.is_finite() {
                    return Err(DistError::NumericalOverflow("weibull mean"));
                }
                Ok(m)
            }
            Self::GradyKipp {
                energy_density,
                fracture_toughness,
                density,
                sound_speed,
            } => grady_kipp_scale(energy_density, fracture_toughness, density, sound_speed),
            Self::PowerLaw { min, max, exponent } => power_law_moment(min, max, exponent, 1.0),
        }
    }

    /// Analytic variance `Var(X)`.
    pub fn variance(&self) -> Result<f64, DistError> {
        self.validate()?;
        match *self {
            Self::Weibull { scale, shape } => {
                let v = if (shape - 1.0).abs() == 0.0 {
                    scale * scale
                } else {
                    let g1 = lanczos_gamma(1.0 + 1.0 / shape);
                    let g2 = lanczos_gamma(1.0 + 2.0 / shape);
                    scale * scale * (g2 - g1 * g1)
                };
                if !v.is_finite() {
                    return Err(DistError::NumericalOverflow("weibull variance"));
                }
                Ok(v.max(0.0))
            }
            Self::GradyKipp {
                energy_density,
                fracture_toughness,
                density,
                sound_speed,
            } => {
                let s = grady_kipp_scale(energy_density, fracture_toughness, density, sound_speed)?;
                let v = s * s;
                if !v.is_finite() {
                    return Err(DistError::NumericalOverflow("grady-kipp variance"));
                }
                Ok(v)
            }
            Self::PowerLaw { min, max, exponent } => {
                let m1 = power_law_moment(min, max, exponent, 1.0)?;
                let m2 = power_law_moment(min, max, exponent, 2.0)?;
                let v = m2 - m1 * m1;
                if !v.is_finite() {
                    return Err(DistError::NumericalOverflow("power-law variance"));
                }
                Ok(v.max(0.0))
            }
        }
    }

    /// Analytic cumulative distribution function `F(x) = P(X <= x)`.
    pub fn cdf(&self, x: f64) -> Result<f64, DistError> {
        self.validate()?;
        if !x.is_finite() {
            return Err(DistError::DomainError("x must be finite"));
        }
        match *self {
            Self::Weibull { scale, shape } => Ok(weibull_cdf(x, scale, shape)),
            Self::GradyKipp {
                energy_density,
                fracture_toughness,
                density,
                sound_speed,
            } => {
                let s = grady_kipp_scale(energy_density, fracture_toughness, density, sound_speed)?;
                Ok(weibull_cdf(x, s, 1.0))
            }
            Self::PowerLaw { min, max, exponent } => Ok(power_law_cdf(x, min, max, exponent)),
        }
    }

    /// Analytic probability density function `f(x)`.
    pub fn pdf(&self, x: f64) -> Result<f64, DistError> {
        self.validate()?;
        if !x.is_finite() {
            return Err(DistError::DomainError("x must be finite"));
        }
        match *self {
            Self::Weibull { scale, shape } => Ok(weibull_pdf(x, scale, shape)),
            Self::GradyKipp {
                energy_density,
                fracture_toughness,
                density,
                sound_speed,
            } => {
                let s = grady_kipp_scale(energy_density, fracture_toughness, density, sound_speed)?;
                Ok(weibull_pdf(x, s, 1.0))
            }
            Self::PowerLaw { min, max, exponent } => Ok(power_law_pdf(x, min, max, exponent)),
        }
    }

    /// Analytic inverse cumulative distribution function `F^-1(u)`.
    ///
    /// For [`SizeDistribution::Weibull`] and [`SizeDistribution::GradyKipp`], `u` must lie in
    /// `[0, 1)`. For [`SizeDistribution::PowerLaw`], `u` must lie in `[0, 1]`.
    pub fn inverse_cdf(&self, u: f64) -> Result<f64, DistError> {
        self.validate()?;
        if !u.is_finite() {
            return Err(DistError::DomainError("u must be finite"));
        }
        match *self {
            Self::Weibull { scale, shape } => {
                if !(0.0..1.0).contains(&u) {
                    return Err(DistError::DomainError("u must be in [0, 1)"));
                }
                weibull_inverse_cdf(u, scale, shape)
            }
            Self::GradyKipp {
                energy_density,
                fracture_toughness,
                density,
                sound_speed,
            } => {
                if !(0.0..1.0).contains(&u) {
                    return Err(DistError::DomainError("u must be in [0, 1)"));
                }
                let s = grady_kipp_scale(energy_density, fracture_toughness, density, sound_speed)?;
                weibull_inverse_cdf(u, s, 1.0)
            }
            Self::PowerLaw { min, max, exponent } => {
                if !(0.0..=1.0).contains(&u) {
                    return Err(DistError::DomainError("u must be in [0, 1]"));
                }
                power_law_inverse_cdf(u, min, max, exponent)
            }
        }
    }
}

/// Deterministic module-local `SplitMix64` pseudorandom number generator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// Creates a new generator seeded with `seed`.
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Advances the state and returns the next pseudorandom `u64`.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Draws a uniform `f64` strictly inside the open interval `(0, 1)` from a 53-bit mantissa.
    pub fn next_open_01(&mut self) -> f64 {
        const SCALE: f64 = 1.0 / ((1u64 << 53) as f64);
        loop {
            let mantissa = self.next_u64() >> 11;
            if mantissa != 0 {
                return (mantissa as f64) * SCALE;
            }
        }
    }
}

/// Deterministic sampler drawing fragment sizes or volume-budgeted fragment sets.
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentSampler {
    pub dist: SizeDistribution,
    pub rng: SplitMix64,
}

impl FragmentSampler {
    /// Constructs a validated sampler initialized with `seed`.
    pub fn new(dist: SizeDistribution, seed: u64) -> Result<Self, DistError> {
        dist.validate()?;
        Ok(Self {
            dist,
            rng: SplitMix64::new(seed),
        })
    }

    /// Draws a single fragment linear size using inverse-CDF sampling.
    ///
    /// Returns `f64::NAN` only if `self.dist` was mutated to an invalid state after construction
    /// or the inverse CDF overflowed.
    pub fn sample(&mut self) -> f64 {
        let u = self.rng.next_open_01();
        self.dist.inverse_cdf(u).unwrap_or(f64::NAN)
    }

    /// Draws `count` fragment linear sizes deterministically.
    pub fn sample_n(&mut self, count: usize) -> Vec<f64> {
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.sample());
        }
        out
    }

    /// Draws fragments with volumes `shape_factor * size^3` until `total_volume` is met.
    ///
    /// The final fragment is trimmed so the total volume matches `total_volume` (tracked with
    /// Kahan compensated summation). Returns [`DistError::FragmentCountExceeded`] if more than
    /// [`MAX_FRAGMENTS`] fragments would be required.
    pub fn sample_mass_budget(
        &mut self,
        total_volume: f64,
        shape_factor: f64,
    ) -> Result<Vec<f64>, DistError> {
        self.dist.validate()?;
        if !total_volume.is_finite() || total_volume <= 0.0 {
            return Err(DistError::InvalidBudget("total_volume"));
        }
        if !shape_factor.is_finite() || shape_factor <= 0.0 {
            return Err(DistError::InvalidBudget("shape_factor"));
        }

        let mut fragments = Vec::new();
        let mut accumulated = 0.0_f64;
        let mut compensation = 0.0_f64;

        loop {
            let remaining = (total_volume - accumulated) + compensation;
            if remaining <= 0.0 {
                break;
            }
            if fragments.len() >= MAX_FRAGMENTS {
                return Err(DistError::FragmentCountExceeded { cap: MAX_FRAGMENTS });
            }
            let u = self.rng.next_open_01();
            let size = match self.dist.inverse_cdf(u) {
                Ok(s) => s,
                Err(DistError::NumericalOverflow(_)) => f64::INFINITY,
                Err(e) => return Err(e),
            };
            let vol = shape_factor * size * size * size;
            if vol.is_nan() {
                return Err(DistError::NumericalOverflow("fragment volume"));
            }
            if vol >= remaining {
                fragments.push(remaining);
                break;
            }
            fragments.push(vol);
            let y = vol - compensation;
            let t = accumulated + y;
            compensation = (t - accumulated) - y;
            accumulated = t;
        }

        Ok(fragments)
    }
}

/// Evaluates the Gamma function `Γ(z)` via the `g = 7, n = 9` Lanczos approximation with the
/// Euler reflection formula for `z < 0.5`.
pub fn lanczos_gamma(z: f64) -> f64 {
    const G: f64 = 7.0;
    const COEFFS: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    if !z.is_finite() {
        return f64::NAN;
    }
    if z < 0.5 {
        let sin_pi_z = (std::f64::consts::PI * z).sin();
        if sin_pi_z == 0.0 {
            return f64::INFINITY;
        }
        return std::f64::consts::PI / (sin_pi_z * lanczos_gamma(1.0 - z));
    }
    let zm1 = z - 1.0;
    let mut x = COEFFS[0];
    for (i, &c) in COEFFS.iter().enumerate().skip(1) {
        x += c / (zm1 + i as f64);
    }
    let t = zm1 + G + 0.5;
    (2.0 * std::f64::consts::PI).sqrt() * t.powf(zm1 + 0.5) * (-t).exp() * x
}

fn require_pos_finite(value: f64, name: &'static str) -> Result<(), DistError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(DistError::InvalidParameter(name));
    }
    Ok(())
}

fn grady_kipp_scale(
    energy_density: f64,
    fracture_toughness: f64,
    density: f64,
    sound_speed: f64,
) -> Result<f64, DistError> {
    require_pos_finite(energy_density, "energy_density")?;
    require_pos_finite(fracture_toughness, "fracture_toughness")?;
    require_pos_finite(density, "density")?;
    require_pos_finite(sound_speed, "sound_speed")?;

    let denom = density * sound_speed * energy_density;
    if !denom.is_finite() || denom <= 0.0 {
        return Err(DistError::NumericalOverflow("grady-kipp denominator"));
    }
    let ratio = (SQRT_24 * fracture_toughness) / denom;
    if !ratio.is_finite() || ratio <= 0.0 {
        return Err(DistError::NumericalOverflow("grady-kipp ratio"));
    }
    let s = ratio.powf(2.0 / 3.0);
    if !s.is_finite() || s <= 0.0 {
        return Err(DistError::NumericalOverflow(
            "grady-kipp characteristic size",
        ));
    }
    Ok(s)
}

fn weibull_cdf(x: f64, scale: f64, shape: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    let z = (x / scale).powf(shape);
    if z.is_infinite() {
        1.0
    } else {
        (-(-z).exp_m1()).clamp(0.0, 1.0)
    }
}

fn weibull_pdf(x: f64, scale: f64, shape: f64) -> f64 {
    if x < 0.0 {
        return 0.0;
    }
    if x == 0.0 {
        if shape < 1.0 {
            return f64::INFINITY;
        } else if (shape - 1.0).abs() == 0.0 {
            return 1.0 / scale;
        } else {
            return 0.0;
        }
    }
    let r = x / scale;
    let rk = r.powf(shape);
    if rk.is_infinite() {
        return 0.0;
    }
    let log_p = shape.ln() - scale.ln() + (shape - 1.0) * r.ln() - rk;
    log_p.exp()
}

fn weibull_inverse_cdf(u: f64, scale: f64, shape: f64) -> Result<f64, DistError> {
    if u == 0.0 {
        return Ok(0.0);
    }
    let neg_ln_1mu = -(-u).ln_1p();
    let x = scale * neg_ln_1mu.powf(1.0 / shape);
    if !x.is_finite() {
        return Err(DistError::NumericalOverflow("weibull inverse_cdf"));
    }
    Ok(x)
}

/// Computes `ln(∫_a^b x^alpha dx)` stably for any finite `alpha` and `0 < a < b`.
fn log_integral_pow(a: f64, b: f64, alpha: f64) -> f64 {
    let ln_a = a.ln();
    let ln_b = b.ln();
    let t = ln_b - ln_a;
    let p = alpha + 1.0;
    let pt = p * t;
    if p.abs() < LOG_EXPONENT_EPS || pt.abs() < LOG_EXPONENT_EPS {
        let factor = 1.0 + pt * (0.5 + pt / 6.0);
        p * ln_a + (t * factor).ln()
    } else if pt > 0.0 {
        p * ln_b + ((-(-pt).exp_m1()) / p).ln()
    } else {
        p * ln_a + (pt.exp_m1() / p).ln()
    }
}

fn power_law_moment(min: f64, max: f64, exponent: f64, order: f64) -> Result<f64, DistError> {
    let log_num = log_integral_pow(min, max, exponent + order);
    let log_den = log_integral_pow(min, max, exponent);
    let m = (log_num - log_den).exp();
    if !m.is_finite() {
        return Err(DistError::NumericalOverflow("power-law moment"));
    }
    Ok(m)
}

fn power_law_cdf(x: f64, min: f64, max: f64, exponent: f64) -> f64 {
    if x <= min {
        return 0.0;
    }
    if x >= max {
        return 1.0;
    }
    let ln_a = min.ln();
    let ln_b = max.ln();
    let ln_x = x.ln();
    let t = ln_b - ln_a;
    let p = exponent + 1.0;
    let pt = p * t;
    let cdf = if p.abs() < LOG_EXPONENT_EPS || pt.abs() < LOG_EXPONENT_EPS {
        (ln_x - ln_a) / t
    } else if pt > 700.0 {
        let q = -p * (ln_b - ln_x);
        1.0 - (q.exp_m1() / (-pt).exp_m1())
    } else {
        let px = p * (ln_x - ln_a);
        px.exp_m1() / pt.exp_m1()
    };
    cdf.clamp(0.0, 1.0)
}

fn power_law_pdf(x: f64, min: f64, max: f64, exponent: f64) -> f64 {
    if x < min || x > max {
        return 0.0;
    }
    let log_norm = log_integral_pow(min, max, exponent);
    let log_p = exponent * x.ln() - log_norm;
    log_p.exp()
}

fn power_law_inverse_cdf(u: f64, min: f64, max: f64, exponent: f64) -> Result<f64, DistError> {
    if u == 0.0 {
        return Ok(min);
    }
    if u == 1.0 {
        return Ok(max);
    }
    let ln_a = min.ln();
    let ln_b = max.ln();
    let t = ln_b - ln_a;
    let p = exponent + 1.0;
    let pt = p * t;
    let x = if p.abs() < LOG_EXPONENT_EPS || pt.abs() < LOG_EXPONENT_EPS {
        (ln_a + u * t).exp()
    } else if pt > 700.0 {
        let term = (1.0 - u) * (-pt).exp_m1();
        (ln_b + term.ln_1p() / p).exp()
    } else {
        let term = u * pt.exp_m1();
        (ln_a + term.ln_1p() / p).exp()
    };
    if !x.is_finite() {
        return Err(DistError::NumericalOverflow("power-law inverse_cdf"));
    }
    Ok(x.clamp(min, max))
}
