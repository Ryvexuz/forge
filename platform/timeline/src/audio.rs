//! Mono synthetic audio. Tick positions round to the nearest sample, with exact
//! halves rounded down (toward negative infinity), for both clip boundaries.
//! Clips are half-open; phase is computed in f64 from the clip-local sample
//! index, never carried between blocks. Fades use min(i / in, (len - 1 - i) / out,
//! 1), omitting a ratio when its fade length is zero. Tracks sum without clipping.

use std::ops::Range;

use crate::driver::{DriverError, TrackDriver};
use crate::time::{TICKS_PER_SECOND, Time};

/// A validated sine source. Frequency is nonnegative and at most Nyquist when
/// attached to a driver; amplitude is in [-1, 1], bounding each summand.
#[derive(Clone, Copy, Debug)]
pub struct Tone {
    frequency: f64,
    amplitude: f64,
}

/// Construct a source, rejecting non-finite or out-of-band parameters.
pub fn tone(freq_hz: f64, amplitude: f64) -> Result<Tone, DriverError> {
    if !freq_hz.is_finite() || freq_hz < 0.0 || !amplitude.is_finite() || amplitude.abs() > 1.0 {
        return Err(DriverError::EvaluationFailed);
    }
    Ok(Tone {
        frequency: freq_hz,
        amplitude,
    })
}

#[derive(Debug)]
struct Clip {
    start: i64,
    end: i64,
    source: Tone,
    fade_in: u64,
    fade_out: u64,
}

/// A mono mixer; clips from any tracks may be added in stable summation order.
#[derive(Debug)]
pub struct AudioDriver {
    sample_rate: u32,
    clips: Vec<Clip>,
}

impl AudioDriver {
    /// The sample rate must be nonzero.
    pub fn new(sample_rate: u32) -> Result<Self, DriverError> {
        if sample_rate == 0 {
            return Err(DriverError::EvaluationFailed);
        }
        Ok(Self {
            sample_rate,
            clips: Vec::new(),
        })
    }

    /// The sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Evaluate and return all samples for a half-open tick range.
    pub fn render_range(&self, range: Range<Time>) -> Result<Vec<f64>, DriverError> {
        if range.start.0 > range.end.0 {
            return Err(DriverError::InvalidRange);
        }
        let start = self.sample(range.start)?;
        let end = self.sample(range.end)?;
        let length = usize::try_from(i128::from(end) - i128::from(start))
            .map_err(|_| DriverError::InvalidRange)?;
        let mut out = vec![0.0; length];
        self.render(start, &mut out)?;
        Ok(out)
    }

    fn sample(&self, time: Time) -> Result<i64, DriverError> {
        let ticks = i128::from(TICKS_PER_SECOND);
        let numerator = i128::from(time.0) * i128::from(self.sample_rate);
        let floor = numerator.div_euclid(ticks);
        let rounded = floor + i128::from(numerator.rem_euclid(ticks) * 2 > ticks);
        i64::try_from(rounded).map_err(|_| DriverError::InvalidRange)
    }

    /// Add a clip with absolute tick boundaries and fade lengths in samples.
    /// Reversed boundaries, above-Nyquist tones, and fades longer than the
    /// rounded clip are rejected before changing the mixer.
    pub fn add_clip(
        &mut self,
        range: Range<Time>,
        source: Tone,
        fade_in: u64,
        fade_out: u64,
    ) -> Result<(), DriverError> {
        if range.start.0 > range.end.0 {
            return Err(DriverError::InvalidRange);
        }
        let start = self.sample(range.start)?;
        let end = self.sample(range.end)?;
        let length = i128::from(end) - i128::from(start);
        if source.frequency > f64::from(self.sample_rate) / 2.0
            || i128::from(fade_in.max(fade_out)) > length
        {
            return Err(DriverError::EvaluationFailed);
        }
        self.clips.push(Clip {
            start,
            end,
            source,
            fade_in,
            fade_out,
        });
        Ok(())
    }

    /// Render consecutive absolute sample indices. Every value is validated
    /// before any caller storage is changed, including on summation overflow.
    pub fn render(&self, start: i64, output: &mut [f64]) -> Result<(), DriverError> {
        let len = output.len();
        let end = i128::from(start) + len as i128;
        if end > i128::from(i64::MAX) {
            return Err(DriverError::InvalidRange);
        }
        if len == 0 {
            return Ok(());
        }
        if self.clips.is_empty() {
            output.fill(0.0);
            return Ok(());
        }
        // Render once into a stack buffer for typical audio blocks (<= 512 samples) so
        // every sample is validated before touching `output` with zero heap allocations.
        const STACK_CAP: usize = 512;
        if len <= STACK_CAP {
            let mut tmp = [0.0_f64; STACK_CAP];
            self.render_into(start, &mut tmp[..len])?;
            output.copy_from_slice(&tmp[..len]);
            return Ok(());
        }
        // Each validated clip contributes at most `|amplitude| <= 1.0`, so for realistic
        // clip counts the sum is bounded well below `f64::MAX` and cannot overflow.
        if self.clips.len() <= 1_000_000 {
            output.fill(0.0);
            self.render_into(start, output)?;
            return Ok(());
        }
        let mut tmp = vec![0.0_f64; len];
        self.render_into(start, &mut tmp)?;
        output.copy_from_slice(&tmp);
        Ok(())
    }

    fn render_into(&self, start: i64, dst: &mut [f64]) -> Result<(), DriverError> {
        let sr = f64::from(self.sample_rate);
        let start_i128 = i128::from(start);
        let end_i128 = start_i128 + dst.len() as i128;

        for clip in &self.clips {
            let clip_start = i128::from(clip.start);
            let clip_end = i128::from(clip.end);
            let lo = start_i128.max(clip_start);
            let hi = end_i128.min(clip_end);
            if lo >= hi {
                continue;
            }
            let off_start = (lo - start_i128) as usize;
            let off_end = (hi - start_i128) as usize;
            let local_base = lo - clip_start;
            let clip_len = clip_end - clip_start;
            let step = clip.source.frequency / sr;
            let amp = clip.source.amplitude;
            let fade_in = clip.fade_in;
            let fade_out = clip.fade_out;

            if fade_in == 0 && fade_out == 0 {
                if let (Ok(base_i64), true) = (
                    i64::try_from(local_base),
                    local_base + (off_end - off_start) as i128 <= i128::from(i64::MAX),
                ) {
                    for (k, slot) in dst[off_start..off_end].iter_mut().enumerate() {
                        let local = (base_i64 + k as i64) as f64;
                        let raw = local * step;
                        let cycles = raw - raw.floor();
                        *slot += (std::f64::consts::TAU * cycles).sin() * amp;
                    }
                } else {
                    for (k, slot) in dst[off_start..off_end].iter_mut().enumerate() {
                        let local = (local_base + k as i128) as f64;
                        let raw = local * step;
                        let cycles = raw - raw.floor();
                        *slot += (std::f64::consts::TAU * cycles).sin() * amp;
                    }
                }
            } else {
                let fade_in_f = fade_in as f64;
                let fade_out_f = fade_out as f64;
                let fade_in_end = i128::from(fade_in);
                let fade_out_start = clip_len - i128::from(fade_out);
                for (k, slot) in dst[off_start..off_end].iter_mut().enumerate() {
                    let local_i = local_base + k as i128;
                    let local = local_i as f64;
                    let mut gain = 1.0_f64;
                    if fade_in != 0 && local_i < fade_in_end {
                        gain = gain.min(local / fade_in_f);
                    }
                    if fade_out != 0 && local_i >= fade_out_start {
                        let remaining = (clip_len - 1 - local_i) as f64;
                        gain = gain.min(remaining / fade_out_f);
                    }
                    let raw = local * step;
                    let cycles = raw - raw.floor();
                    *slot += (std::f64::consts::TAU * cycles).sin() * amp * gain;
                }
            }
        }

        if dst.iter().any(|v| !v.is_finite()) {
            return Err(DriverError::EvaluationFailed);
        }
        Ok(())
    }
}

impl TrackDriver for AudioDriver {
    fn kind(&self) -> &str {
        "audio"
    }

    fn evaluate(&self, range: Range<Time>, output: &mut [f64]) -> Result<(), DriverError> {
        if range.start.0 > range.end.0 {
            return Err(DriverError::InvalidRange);
        }
        let start = self.sample(range.start)?;
        let end = self.sample(range.end)?;
        let length = usize::try_from(i128::from(end) - i128::from(start))
            .map_err(|_| DriverError::InvalidRange)?;
        if output.len() < length {
            return Err(DriverError::BufferTooSmall);
        }
        self.render(start, &mut output[..length])
    }
}
