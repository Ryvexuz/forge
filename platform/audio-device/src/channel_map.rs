//! Pure deterministic speaker layouts, ITU-R BS.775 downmix/upmix matrices,
//! frame-interleaved mixing, and lossless speaker-order remapping.

use std::fmt;

/// Maximum permitted gain coefficient for [`MixOptions`].
const MAX_GAIN: f32 = 4.0;

/// Standard speaker positions supported by [`ChannelLayout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Speaker {
    FL,
    FR,
    FC,
    LFE,
    BL,
    BR,
    SL,
    SR,
}

impl Speaker {
    /// Returns the fixed canonical ordinal (0..=7) for this speaker.
    pub const fn ordinal(self) -> usize {
        match self {
            Self::FL => 0,
            Self::FR => 1,
            Self::FC => 2,
            Self::LFE => 3,
            Self::BL => 4,
            Self::BR => 5,
            Self::SL => 6,
            Self::SR => 7,
        }
    }
}

/// Errors returned by channel layout construction, mix matrix building, mixing, and remapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelMapError {
    /// Layout contains no speakers.
    Empty,
    /// Layout contains the same speaker more than once.
    DuplicateSpeaker,
    /// A mix gain is non-finite or outside `[0.0, 4.0]`.
    InvalidGain,
    /// Input/output buffer length or matrix dimensions are inconsistent with channel counts.
    InvalidLayout,
    /// A sample or matrix coefficient is NaN or infinite.
    NonFinite,
    /// Source and destination layouts do not contain the same set of speakers.
    LayoutMismatch,
}

impl fmt::Display for ChannelMapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "channel layout must not be empty"),
            Self::DuplicateSpeaker => write!(f, "channel layout contains a duplicate speaker"),
            Self::InvalidGain => write!(f, "mix gain must be finite and within [0.0, 4.0]"),
            Self::InvalidLayout => write!(f, "buffer or matrix length does not match layout"),
            Self::NonFinite => write!(f, "non-finite sample or matrix coefficient"),
            Self::LayoutMismatch => {
                write!(
                    f,
                    "source and destination layouts have different speaker sets"
                )
            }
        }
    }
}

impl std::error::Error for ChannelMapError {}

/// Ordered, duplicate-free sequence of speakers describing an interleaved audio frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelLayout {
    speakers: Vec<Speaker>,
}

impl ChannelLayout {
    /// Validates and constructs a layout from an ordered list of speakers.
    pub fn new(speakers: Vec<Speaker>) -> Result<Self, ChannelMapError> {
        if speakers.is_empty() {
            return Err(ChannelMapError::Empty);
        }
        let mut seen: u8 = 0;
        for &speaker in &speakers {
            let bit = 1u8 << speaker.ordinal();
            if seen & bit != 0 {
                return Err(ChannelMapError::DuplicateSpeaker);
            }
            seen |= bit;
        }
        Ok(Self { speakers })
    }

    /// Standard 1-channel mono layout (`FC`).
    pub fn mono() -> Self {
        Self {
            speakers: vec![Speaker::FC],
        }
    }

    /// Standard 2-channel stereo layout (`FL, FR`).
    pub fn stereo() -> Self {
        Self {
            speakers: vec![Speaker::FL, Speaker::FR],
        }
    }

    /// Standard 4-channel quadraphonic layout (`FL, FR, BL, BR`).
    pub fn quad() -> Self {
        Self {
            speakers: vec![Speaker::FL, Speaker::FR, Speaker::BL, Speaker::BR],
        }
    }

    /// Standard 6-channel 5.1 surround layout (`FL, FR, FC, LFE, BL, BR`).
    pub fn surround_5_1() -> Self {
        Self {
            speakers: vec![
                Speaker::FL,
                Speaker::FR,
                Speaker::FC,
                Speaker::LFE,
                Speaker::BL,
                Speaker::BR,
            ],
        }
    }

    /// Standard 8-channel 7.1 surround layout (`FL, FR, FC, LFE, BL, BR, SL, SR`).
    pub fn surround_7_1() -> Self {
        Self {
            speakers: vec![
                Speaker::FL,
                Speaker::FR,
                Speaker::FC,
                Speaker::LFE,
                Speaker::BL,
                Speaker::BR,
                Speaker::SL,
                Speaker::SR,
            ],
        }
    }

    /// Number of channels in this layout.
    pub fn channels(&self) -> usize {
        self.speakers.len()
    }

    /// Returns the channel index of `s` if present in this layout.
    pub fn index_of(&self, s: Speaker) -> Option<usize> {
        self.speakers.iter().position(|&speaker| speaker == s)
    }

    fn speaker_mask(&self) -> u8 {
        self.speakers
            .iter()
            .fold(0u8, |mask, &s| mask | (1u8 << s.ordinal()))
    }
}

/// Parameters controlling matrix coefficient generation in [`build_matrix`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixOptions {
    /// Gain applied when folding `FC` into left/right front channels.
    pub center_gain: f32,
    /// Gain applied when folding surround (`BL, BR, SL, SR`) channels.
    pub surround_gain: f32,
    /// Gain applied when folding `LFE` into main channels.
    pub lfe_gain: f32,
    /// When `true`, scales any output row whose absolute coefficient sum exceeds `1.0`.
    pub normalize: bool,
}

impl Default for MixOptions {
    /// ITU-R BS.775 defaults: `1/sqrt(2)` center and surround gains, `0.0` LFE gain, normalized.
    fn default() -> Self {
        Self {
            center_gain: std::f32::consts::FRAC_1_SQRT_2,
            surround_gain: std::f32::consts::FRAC_1_SQRT_2,
            lfe_gain: 0.0,
            normalize: true,
        }
    }
}

/// Row-major mixing matrix mapping `in_channels` input samples to `out_channels` output samples.
///
/// Coefficient for `(out_ch, in_ch)` is stored at `coeffs[out_ch * in_channels + in_ch]`.
#[derive(Debug, Clone, PartialEq)]
pub struct MixMatrix {
    pub out_channels: usize,
    pub in_channels: usize,
    pub coeffs: Vec<f32>,
}

fn validate_gain(gain: f32) -> Result<f64, ChannelMapError> {
    if !gain.is_finite() || !(0.0..=MAX_GAIN).contains(&gain) {
        return Err(ChannelMapError::InvalidGain);
    }
    Ok(f64::from(gain))
}

/// Builds a deterministic mixing matrix from `from` to `to` using `opts`.
pub fn build_matrix(
    from: &ChannelLayout,
    to: &ChannelLayout,
    opts: MixOptions,
) -> Result<MixMatrix, ChannelMapError> {
    let center_gain = validate_gain(opts.center_gain)?;
    let surround_gain = validate_gain(opts.surround_gain)?;
    let lfe_gain = validate_gain(opts.lfe_gain)?;

    let in_channels = from.channels();
    let out_channels = to.channels();
    let total = out_channels
        .checked_mul(in_channels)
        .ok_or(ChannelMapError::InvalidLayout)?;

    let mut acc = vec![0.0_f64; total];
    let add = |acc: &mut [f64], out_idx: usize, in_idx: usize, val: f64| {
        acc[out_idx * in_channels + in_idx] += val;
    };

    let out_fl = to.index_of(Speaker::FL);
    let out_fr = to.index_of(Speaker::FR);
    let out_fc = to.index_of(Speaker::FC);
    let out_bl = to.index_of(Speaker::BL);
    let out_br = to.index_of(Speaker::BR);
    let out_sl = to.index_of(Speaker::SL);
    let out_sr = to.index_of(Speaker::SR);

    for (in_idx, &speaker) in from.speakers.iter().enumerate() {
        if let Some(out_idx) = to.index_of(speaker) {
            add(&mut acc, out_idx, in_idx, 1.0);
            continue;
        }

        match speaker {
            Speaker::FL | Speaker::FR => {
                if let Some(fc) = out_fc {
                    add(&mut acc, fc, in_idx, 0.5);
                }
            }
            Speaker::FC => match (out_fl, out_fr) {
                (Some(fl), Some(fr)) => {
                    let gain = if in_channels == 1 {
                        f64::from(std::f32::consts::FRAC_1_SQRT_2)
                    } else {
                        center_gain
                    };
                    add(&mut acc, fl, in_idx, gain);
                    add(&mut acc, fr, in_idx, gain);
                }
                (Some(fl), None) => add(&mut acc, fl, in_idx, center_gain),
                (None, Some(fr)) => add(&mut acc, fr, in_idx, center_gain),
                (None, None) => {}
            },
            Speaker::LFE => {
                if lfe_gain > 0.0 {
                    match (out_fl, out_fr) {
                        (Some(fl), Some(fr)) => {
                            add(&mut acc, fl, in_idx, lfe_gain);
                            add(&mut acc, fr, in_idx, lfe_gain);
                        }
                        _ => {
                            if let Some(target) = out_fc.or(out_fl).or(out_fr) {
                                add(&mut acc, target, in_idx, lfe_gain);
                            }
                        }
                    }
                }
            }
            Speaker::BL => {
                if let Some(target) = out_sl.or(out_fl).or(out_fc) {
                    add(&mut acc, target, in_idx, surround_gain);
                }
            }
            Speaker::BR => {
                if let Some(target) = out_sr.or(out_fr).or(out_fc) {
                    add(&mut acc, target, in_idx, surround_gain);
                }
            }
            Speaker::SL => {
                if let Some(target) = out_bl.or(out_fl).or(out_fc) {
                    add(&mut acc, target, in_idx, surround_gain);
                }
            }
            Speaker::SR => {
                if let Some(target) = out_br.or(out_fr).or(out_fc) {
                    add(&mut acc, target, in_idx, surround_gain);
                }
            }
        }
    }

    if opts.normalize {
        for row in acc.chunks_exact_mut(in_channels) {
            let abs_sum: f64 = row.iter().map(|v| v.abs()).sum();
            if abs_sum > 1.0 {
                let scale = 1.0 / abs_sum;
                for v in row {
                    *v *= scale;
                }
            }
        }
    }

    let coeffs = acc.into_iter().map(|v| v as f32).collect();
    Ok(MixMatrix {
        out_channels,
        in_channels,
        coeffs,
    })
}

/// Applies `m` to interleaved `input` frames, writing into `output`, and returns the frame count.
///
/// Accumulates each output sample in `f64` for numerical stability. Rejects non-finite inputs
/// or matrix coefficients without writing partial output.
pub fn apply(m: &MixMatrix, input: &[f32], output: &mut [f32]) -> Result<usize, ChannelMapError> {
    if m.in_channels == 0 || m.out_channels == 0 {
        return Err(ChannelMapError::InvalidLayout);
    }
    let expected_coeffs = m
        .out_channels
        .checked_mul(m.in_channels)
        .ok_or(ChannelMapError::InvalidLayout)?;
    if m.coeffs.len() != expected_coeffs {
        return Err(ChannelMapError::InvalidLayout);
    }
    if !input.len().is_multiple_of(m.in_channels) {
        return Err(ChannelMapError::InvalidLayout);
    }
    let frames = input.len() / m.in_channels;
    let expected_out = frames
        .checked_mul(m.out_channels)
        .ok_or(ChannelMapError::InvalidLayout)?;
    if output.len() != expected_out {
        return Err(ChannelMapError::InvalidLayout);
    }
    if m.coeffs.iter().any(|c| !c.is_finite()) || input.iter().any(|s| !s.is_finite()) {
        return Err(ChannelMapError::NonFinite);
    }

    for (in_frame, out_frame) in input
        .chunks_exact(m.in_channels)
        .zip(output.chunks_exact_mut(m.out_channels))
    {
        for (out_ch, out_sample) in out_frame.iter_mut().enumerate() {
            let row = &m.coeffs[out_ch * m.in_channels..(out_ch + 1) * m.in_channels];
            let mut sum = 0.0_f64;
            for (&coeff, &sample) in row.iter().zip(in_frame.iter()) {
                sum += f64::from(coeff) * f64::from(sample);
            }
            let result = sum as f32;
            if !result.is_finite() {
                return Err(ChannelMapError::NonFinite);
            }
            *out_sample = result;
        }
    }

    Ok(frames)
}

/// Losslessly reorders interleaved frames from `from` to `to` when both contain the same speakers.
pub fn remap(
    input: &[f32],
    from: &ChannelLayout,
    to: &ChannelLayout,
) -> Result<Vec<f32>, ChannelMapError> {
    if from.speaker_mask() != to.speaker_mask() {
        return Err(ChannelMapError::LayoutMismatch);
    }
    let channels = from.channels();
    if !input.len().is_multiple_of(channels) {
        return Err(ChannelMapError::InvalidLayout);
    }
    if input.iter().any(|s| !s.is_finite()) {
        return Err(ChannelMapError::NonFinite);
    }

    let mut src_for_dst = Vec::with_capacity(channels);
    for &speaker in &to.speakers {
        let src_idx = from
            .index_of(speaker)
            .ok_or(ChannelMapError::LayoutMismatch)?;
        src_for_dst.push(src_idx);
    }

    let mut output = vec![0.0_f32; input.len()];
    for (in_frame, out_frame) in input
        .chunks_exact(channels)
        .zip(output.chunks_exact_mut(channels))
    {
        for (dst_idx, &src_idx) in src_for_dst.iter().enumerate() {
            out_frame[dst_idx] = in_frame[src_idx];
        }
    }

    Ok(output)
}
