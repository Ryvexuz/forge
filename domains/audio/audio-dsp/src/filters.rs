//! RBJ (Audio EQ Cookbook) biquad filter family and a multi-band EQ chain.
//!
//! All coefficient math runs in `f64` and produces the existing normalized
//! [`BiquadCoeffs`] type (`a0 = 1`). Filtering uses a per-channel Transposed
//! Direct Form II state, like [`crate::effect::BiquadEffect`].
//!
//! # Real-time contract
//!
//! Per-channel state is allocated in `prepare` for the channel count set at
//! construction (default 2, see [`FilterEffect::with_channels`]); `process`
//! never allocates. A block with a different channel count is rejected with
//! [`DspError::BlockMismatch`].
//!
//! # Non-finite input
//!
//! `process` scans the block first. If any sample is NaN or infinite it returns
//! [`DspError::InvalidConfig`] and leaves both the block and the filter state
//! untouched, so one bad block cannot poison the recursive state.

use crate::block::Block;
use crate::effect::BiquadCoeffs;
use crate::processor::{DspError, Processor};
use core::f64::consts::PI;

/// Largest boost or cut (in dB) accepted by the gain-bearing filter kinds.
pub const MAX_FILTER_GAIN_DB: f64 = 48.0;

/// Maximum number of bands in an [`EqChain`].
pub const MAX_EQ_BANDS: usize = 32;

/// Default channel count for filters built with [`FilterEffect::new`].
pub const DEFAULT_FILTER_CHANNELS: usize = 2;

/// Robert Bristow-Johnson cookbook filter shapes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RbjKind {
    /// 2nd-order low-pass.
    LowPass,
    /// 2nd-order high-pass.
    HighPass,
    /// Band-pass with a constant 0 dB peak gain at `f0`.
    BandPassConstantPeak,
    /// Notch (band-reject) with a zero on the unit circle at `f0`.
    Notch,
    /// All-pass (unity magnitude, phase shift centred on `f0`).
    AllPass,
    /// Peaking EQ bell; `gain_db` is the gain at `f0`.
    Peaking { gain_db: f64 },
    /// Low shelf; `gain_db` is the gain at DC.
    LowShelf { gain_db: f64 },
    /// High shelf; `gain_db` is the gain at Nyquist.
    HighShelf { gain_db: f64 },
}

impl RbjKind {
    /// Shelf/peak gain in dB for gain-bearing kinds.
    pub fn gain_db(&self) -> Option<f64> {
        match *self {
            Self::Peaking { gain_db }
            | Self::LowShelf { gain_db }
            | Self::HighShelf { gain_db } => Some(gain_db),
            _ => None,
        }
    }

    fn validate(&self) -> Result<(), DspError> {
        if let Some(g) = self.gain_db()
            && (!g.is_finite() || !(-MAX_FILTER_GAIN_DB..=MAX_FILTER_GAIN_DB).contains(&g))
        {
            return Err(DspError::InvalidConfig(format!(
                "filter gain_db ({g}) must be finite and in [-{MAX_FILTER_GAIN_DB}, {MAX_FILTER_GAIN_DB}]"
            )));
        }
        Ok(())
    }
}

fn validate_f0_q(f0: f64, q: f64) -> Result<(), DspError> {
    if !f0.is_finite() || f0 <= 0.0 {
        return Err(DspError::InvalidConfig(format!(
            "filter f0 ({f0}) must be finite and > 0"
        )));
    }
    if !q.is_finite() || q <= 0.0 {
        return Err(DspError::InvalidConfig(format!(
            "filter Q ({q}) must be finite and > 0"
        )));
    }
    Ok(())
}

/// Computes normalized RBJ cookbook coefficients for `kind`.
///
/// Requires a finite `sample_rate > 0`, `f0` in `(0, sample_rate / 2)`, a finite
/// `q > 0` and (for peaking/shelf kinds) a finite `gain_db` in `[-48, 48]`.
/// Shelves use the cookbook's Q form, `alpha = sin(w0) / (2 Q)`.
pub fn rbj_coeffs(
    kind: RbjKind,
    sample_rate: f64,
    f0: f64,
    q: f64,
) -> Result<BiquadCoeffs, DspError> {
    if !sample_rate.is_finite() || sample_rate <= 0.0 {
        return Err(DspError::InvalidConfig(format!(
            "filter sample_rate ({sample_rate}) must be finite and > 0"
        )));
    }
    validate_f0_q(f0, q)?;
    if f0 >= sample_rate * 0.5 {
        return Err(DspError::InvalidConfig(format!(
            "filter f0 ({f0}) must be in (0, sample_rate/2 = {})",
            sample_rate * 0.5
        )));
    }
    kind.validate()?;

    let w0 = 2.0 * PI * f0 / sample_rate;
    let cos_w0 = w0.cos();
    let alpha = w0.sin() / (2.0 * q);

    // Un-normalized (b0, b1, b2, a0, a1, a2).
    let (b0, b1, b2, a0, a1, a2) = match kind {
        RbjKind::LowPass => {
            let b = (1.0 - cos_w0) * 0.5;
            (b, 1.0 - cos_w0, b, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha)
        }
        RbjKind::HighPass => {
            let b = (1.0 + cos_w0) * 0.5;
            (
                b,
                -(1.0 + cos_w0),
                b,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            )
        }
        RbjKind::BandPassConstantPeak => {
            (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha)
        }
        RbjKind::Notch => (
            1.0,
            -2.0 * cos_w0,
            1.0,
            1.0 + alpha,
            -2.0 * cos_w0,
            1.0 - alpha,
        ),
        RbjKind::AllPass => (
            1.0 - alpha,
            -2.0 * cos_w0,
            1.0 + alpha,
            1.0 + alpha,
            -2.0 * cos_w0,
            1.0 - alpha,
        ),
        RbjKind::Peaking { gain_db } => {
            let a = 10f64.powf(gain_db / 40.0);
            (
                1.0 + alpha * a,
                -2.0 * cos_w0,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos_w0,
                1.0 - alpha / a,
            )
        }
        RbjKind::LowShelf { gain_db } => {
            let a = 10f64.powf(gain_db / 40.0);
            let k = 2.0 * a.sqrt() * alpha;
            (
                a * ((a + 1.0) - (a - 1.0) * cos_w0 + k),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                a * ((a + 1.0) - (a - 1.0) * cos_w0 - k),
                (a + 1.0) + (a - 1.0) * cos_w0 + k,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                (a + 1.0) + (a - 1.0) * cos_w0 - k,
            )
        }
        RbjKind::HighShelf { gain_db } => {
            let a = 10f64.powf(gain_db / 40.0);
            let k = 2.0 * a.sqrt() * alpha;
            (
                a * ((a + 1.0) + (a - 1.0) * cos_w0 + k),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                a * ((a + 1.0) + (a - 1.0) * cos_w0 - k),
                (a + 1.0) - (a - 1.0) * cos_w0 + k,
                2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                (a + 1.0) - (a - 1.0) * cos_w0 - k,
            )
        }
    };

    let coeffs = BiquadCoeffs {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: a1 / a0,
        a2: a2 / a0,
    };
    // Extreme-but-finite inputs (e.g. a subnormal `q`) can overflow `alpha`
    // to `inf` (`inf / inf = NaN`), or round `a2` to exactly `-1` so a pole
    // lands on/outside the unit circle. Exactly evaluated, every valid RBJ
    // design is strictly stable, so reject anything non-finite or outside the
    // stability triangle `|a2| < 1, |a1| < 1 + a2` rather than hand out a
    // filter that would blow up or poison the TDF-II state.
    let finite = alpha.is_finite()
        && [coeffs.b0, coeffs.b1, coeffs.b2, coeffs.a1, coeffs.a2]
            .iter()
            .all(|c| c.is_finite());
    if !finite {
        return Err(DspError::InvalidConfig(format!(
            "filter coefficients are not finite for f0 = {f0}, q = {q} at sample_rate {sample_rate}"
        )));
    }
    if !(coeffs.a2.abs() < 1.0 && coeffs.a1.abs() < 1.0 + coeffs.a2) {
        return Err(DspError::InvalidConfig(format!(
            "filter is not strictly stable after rounding for f0 = {f0}, q = {q} \
             at sample_rate {sample_rate} (a1 = {}, a2 = {})",
            coeffs.a1, coeffs.a2
        )));
    }
    Ok(coeffs)
}

/// Evaluates `|H(e^{jω})|` of `c` at frequency `f` (Hz) for sample rate `sr`, in `f64`.
pub fn magnitude_at(c: &BiquadCoeffs, f: f64, sr: f64) -> f64 {
    let w = 2.0 * PI * f / sr;
    // z^-1 = e^{-jw}, z^-2 = e^{-2jw}.
    let (s1, c1) = w.sin_cos();
    let (s2, c2) = (2.0 * w).sin_cos();
    let num_re = c.b0 + c.b1 * c1 + c.b2 * c2;
    let num_im = -(c.b1 * s1 + c.b2 * s2);
    let den_re = 1.0 + c.a1 * c1 + c.a2 * c2;
    let den_im = -(c.a1 * s1 + c.a2 * s2);
    num_re.hypot(num_im) / den_re.hypot(den_im)
}

pub(crate) fn reject_non_finite(samples: &[f32], who: &str) -> Result<(), DspError> {
    const EXP_MASK: u32 = 0x7F80_0000;
    let (chunks, rem) = samples.as_chunks::<8>();
    for c in chunks {
        let any_bad = ((c[0].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[1].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[2].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[3].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[4].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[5].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[6].to_bits() & EXP_MASK) == EXP_MASK)
            | ((c[7].to_bits() & EXP_MASK) == EXP_MASK);
        if any_bad {
            let i = samples.iter().position(|s| !s.is_finite()).unwrap_or(0);
            return Err(DspError::InvalidConfig(format!(
                "{who}: non-finite input sample at interleaved index {i}"
            )));
        }
    }
    if let Some(rel) = rem.iter().position(|s| !s.is_finite()) {
        let i = samples.len() - rem.len() + rel;
        return Err(DspError::InvalidConfig(format!(
            "{who}: non-finite input sample at interleaved index {i}"
        )));
    }
    Ok(())
}

/// One RBJ biquad section implementing [`Processor`] with `f64` TDF-II state per channel.
#[derive(Debug, Clone)]
pub struct FilterEffect {
    kind: RbjKind,
    f0: f64,
    q: f64,
    channels: usize,
    sample_rate: f64,
    coeffs: Option<BiquadCoeffs>,
    states: Vec<[f64; 2]>,
}

impl FilterEffect {
    /// Creates a stereo filter. `f0 < sample_rate / 2` is checked in `prepare`.
    pub fn new(kind: RbjKind, f0: f64, q: f64) -> Result<Self, DspError> {
        Self::with_channels(kind, f0, q, DEFAULT_FILTER_CHANNELS)
    }

    /// Creates a filter for an explicit interleaved channel count (`> 0`).
    pub fn with_channels(
        kind: RbjKind,
        f0: f64,
        q: f64,
        channels: usize,
    ) -> Result<Self, DspError> {
        validate_f0_q(f0, q)?;
        kind.validate()?;
        if channels == 0 {
            return Err(DspError::InvalidConfig(
                "filter channel count must be > 0".into(),
            ));
        }
        Ok(Self {
            kind,
            f0,
            q,
            channels,
            sample_rate: 0.0,
            coeffs: None,
            states: Vec::new(),
        })
    }

    pub fn kind(&self) -> RbjKind {
        self.kind
    }

    pub fn f0(&self) -> f64 {
        self.f0
    }

    pub fn q(&self) -> f64 {
        self.q
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Coefficients computed by the last successful `prepare`/`set_params`.
    pub fn coeffs(&self) -> Option<BiquadCoeffs> {
        self.coeffs
    }

    /// Changes the filter shape without clearing its state (no allocation).
    ///
    /// When prepared, the new coefficients are validated against the prepared
    /// sample rate; on error the previous parameters stay in effect.
    pub fn set_params(&mut self, kind: RbjKind, f0: f64, q: f64) -> Result<(), DspError> {
        validate_f0_q(f0, q)?;
        kind.validate()?;
        if self.coeffs.is_some() {
            self.coeffs = Some(rbj_coeffs(kind, self.sample_rate, f0, q)?);
        }
        self.kind = kind;
        self.f0 = f0;
        self.q = q;
        Ok(())
    }

    /// Clears the recursive state without touching coefficients.
    pub fn reset(&mut self) {
        self.states.fill([0.0, 0.0]);
    }

    /// Magnitude response at `f` Hz, available once prepared.
    pub fn magnitude_at(&self, f: f64) -> Option<f64> {
        self.coeffs.map(|c| magnitude_at(&c, f, self.sample_rate))
    }

    fn check_ready(&self, block: &Block) -> Result<BiquadCoeffs, DspError> {
        let c = self.coeffs.ok_or_else(|| {
            DspError::InvalidConfig("FilterEffect::process called before prepare".into())
        })?;
        if (block.sample_rate() as f64 - self.sample_rate).abs() > f64::EPSILON {
            return Err(DspError::BlockMismatch(format!(
                "FilterEffect prepared for {} Hz, got {} Hz",
                self.sample_rate,
                block.sample_rate()
            )));
        }
        if block.channels() != self.channels {
            return Err(DspError::BlockMismatch(format!(
                "FilterEffect configured for {} channels, got {}",
                self.channels,
                block.channels()
            )));
        }
        Ok(c)
    }

    fn run(&mut self, c: BiquadCoeffs, samples: &mut [f32]) {
        crate::effect::run_biquad(c, &mut self.states[..self.channels], samples);
    }
}

impl Processor for FilterEffect {
    fn prepare(&mut self, sample_rate: u32, _max_frames: usize) -> Result<(), DspError> {
        let sr = sample_rate as f64;
        let coeffs = rbj_coeffs(self.kind, sr, self.f0, self.q)?;
        self.sample_rate = sr;
        self.coeffs = Some(coeffs);
        self.states.clear();
        self.states.resize(self.channels, [0.0, 0.0]);
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        let c = self.check_ready(block)?;
        reject_non_finite(block.samples(), "FilterEffect")?;
        self.run(c, block.samples_mut());
        Ok(())
    }
}

/// Serial chain of up to [`MAX_EQ_BANDS`] RBJ filters.
#[derive(Debug, Clone, Default)]
pub struct EqChain {
    bands: Vec<FilterEffect>,
    prepared: bool,
}

impl EqChain {
    /// Builds a chain; all bands must share one channel count.
    pub fn new(bands: Vec<FilterEffect>) -> Result<Self, DspError> {
        if bands.len() > MAX_EQ_BANDS {
            return Err(DspError::InvalidConfig(format!(
                "EqChain supports at most {MAX_EQ_BANDS} bands, got {}",
                bands.len()
            )));
        }
        if let Some(first) = bands.first()
            && bands.iter().any(|b| b.channels != first.channels)
        {
            return Err(DspError::InvalidConfig(
                "EqChain bands must share one channel count".into(),
            ));
        }
        Ok(Self {
            bands,
            prepared: false,
        })
    }

    /// Appends a band (not real-time safe: may allocate). Call `prepare` afterwards.
    pub fn push_band(&mut self, band: FilterEffect) -> Result<(), DspError> {
        if self.bands.len() >= MAX_EQ_BANDS {
            return Err(DspError::InvalidConfig(format!(
                "EqChain supports at most {MAX_EQ_BANDS} bands"
            )));
        }
        if let Some(first) = self.bands.first()
            && first.channels != band.channels
        {
            return Err(DspError::InvalidConfig(
                "EqChain bands must share one channel count".into(),
            ));
        }
        self.bands.push(band);
        self.prepared = false;
        Ok(())
    }

    pub fn bands(&self) -> &[FilterEffect] {
        &self.bands
    }

    pub fn bands_mut(&mut self) -> &mut [FilterEffect] {
        &mut self.bands
    }

    pub fn len(&self) -> usize {
        self.bands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bands.is_empty()
    }

    /// Combined magnitude response (product of all bands), available once prepared.
    pub fn magnitude_at(&self, f: f64) -> Option<f64> {
        self.bands
            .iter()
            .try_fold(1.0, |acc, b| b.magnitude_at(f).map(|m| acc * m))
    }
}

impl Processor for EqChain {
    fn prepare(&mut self, sample_rate: u32, max_frames: usize) -> Result<(), DspError> {
        for band in &mut self.bands {
            band.prepare(sample_rate, max_frames)?;
        }
        self.prepared = true;
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        if !self.prepared {
            return Err(DspError::InvalidConfig(
                "EqChain::process called before prepare".into(),
            ));
        }
        // Validate every band before touching any state so errors are atomic.
        let mut ready = [None; MAX_EQ_BANDS];
        for (slot, band) in ready.iter_mut().zip(self.bands.iter()) {
            *slot = Some(band.check_ready(block)?);
        }
        reject_non_finite(block.samples(), "EqChain")?;
        let channels = block.channels();
        let samples = block.samples_mut();
        let n = self.bands.len();
        #[cfg(target_arch = "x86_64")]
        if channels == 2 && n >= 4 {
            let mut idx = 0usize;
            while idx + 4 <= n {
                let cs = [
                    ready[idx].unwrap(),
                    ready[idx + 1].unwrap(),
                    ready[idx + 2].unwrap(),
                    ready[idx + 3].unwrap(),
                ];
                let [b0, b1, b2, b3] = &mut self.bands[idx..idx + 4] else {
                    unreachable!()
                };
                crate::effect::run_biquad_stereo_4bands_sse2(
                    cs,
                    [
                        &mut b0.states[..2],
                        &mut b1.states[..2],
                        &mut b2.states[..2],
                        &mut b3.states[..2],
                    ],
                    samples,
                );
                idx += 4;
            }
            for (band, c) in self.bands[idx..]
                .iter_mut()
                .zip(ready[idx..n].iter().flatten())
            {
                band.run(*c, samples);
            }
            return Ok(());
        }
        let _ = channels;
        for (band, c) in self.bands.iter_mut().zip(ready.iter().flatten()) {
            band.run(*c, samples);
        }
        Ok(())
    }
}
