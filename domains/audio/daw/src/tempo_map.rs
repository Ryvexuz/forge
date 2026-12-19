//! Tempo map, linear tempo ramps, compound time signatures, bar:beat:tick conversion,
//! metronome click-track synthesis, tempo-mapped MIDI rendering, and swing quantization.

use std::fmt;

use crate::midi::MidiClip;
use crate::smf::Smf;

/// Default BPM when importing an SMF with no tempo event at tick 0.
const DEFAULT_BPM: f64 = 120.0;
/// Threshold below which a linear tempo ramp uses its smooth constant-tempo limit.
const RAMP_EPS: f64 = 1e-12;

/// Errors returned by tempo-map construction, conversion, rendering, and quantization.
#[derive(Debug, Clone, PartialEq)]
pub enum TempoError {
    /// PPQ (ticks per quarter note) was zero.
    InvalidPpq(u16),
    /// BPM was non-finite or non-positive.
    InvalidBpm(f64),
    /// Time signature had zero numerator or unsupported denominator (must be in `{1,2,4,8,16,32}`).
    InvalidTimeSignature { numerator: u8, denominator: u8 },
    /// An event tick was strictly less than the previous event tick.
    NonMonotonicTick { previous: u64, tick: u64 },
    /// A tempo ramp had `start_tick >= end_tick`.
    InvalidRampRange { start_tick: u64, end_tick: u64 },
    /// Sample rate was zero.
    InvalidSampleRate,
    /// Time value (seconds) was negative or non-finite.
    InvalidTime(f64),
    /// Bar:beat:tick position was out of range or used zero-based bar/beat.
    InvalidBarBeatTick(&'static str),
    /// Quantize parameter (`grid_ticks`, `swing`, or `strength`) was out of range.
    InvalidQuantize(&'static str),
    /// Metronome parameter was invalid.
    InvalidMetronomeConfig(&'static str),
    /// Clip `ticks_per_beat` did not match the tempo map `ppq`.
    TickResolutionMismatch { clip_ppq: u32, map_ppq: u16 },
    /// Arithmetic overflow during conversion.
    Overflow,
}

impl fmt::Display for TempoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPpq(ppq) => write!(f, "invalid PPQ: {ppq} (must be >= 1)"),
            Self::InvalidBpm(bpm) => write!(f, "invalid BPM: {bpm} (must be finite and > 0)"),
            Self::InvalidTimeSignature {
                numerator,
                denominator,
            } => write!(
                f,
                "invalid time signature: {numerator}/{denominator} (numerator >= 1, denominator in {{1,2,4,8,16,32}})"
            ),
            Self::NonMonotonicTick { previous, tick } => {
                write!(f, "non-monotonic tick {tick} < previous tick {previous}")
            }
            Self::InvalidRampRange {
                start_tick,
                end_tick,
            } => write!(
                f,
                "invalid ramp range [{start_tick}, {end_tick}) (start_tick must be < end_tick)"
            ),
            Self::InvalidSampleRate => write!(f, "invalid sample rate: 0"),
            Self::InvalidTime(t) => write!(f, "invalid time value: {t} (must be finite and >= 0)"),
            Self::InvalidBarBeatTick(m) => write!(f, "invalid bar:beat:tick: {m}"),
            Self::InvalidQuantize(m) => write!(f, "invalid quantize parameter: {m}"),
            Self::InvalidMetronomeConfig(m) => write!(f, "invalid metronome config: {m}"),
            Self::TickResolutionMismatch { clip_ppq, map_ppq } => write!(
                f,
                "MIDI clip ticks_per_beat ({clip_ppq}) does not match tempo map PPQ ({map_ppq})"
            ),
            Self::Overflow => write!(f, "arithmetic overflow in tempo conversion"),
        }
    }
}

impl std::error::Error for TempoError {}

fn validate_ppq(ppq: u16) -> Result<(), TempoError> {
    if ppq == 0 {
        return Err(TempoError::InvalidPpq(ppq));
    }
    Ok(())
}

fn validate_bpm(bpm: f64) -> Result<(), TempoError> {
    if !bpm.is_finite() || bpm <= 0.0 {
        return Err(TempoError::InvalidBpm(bpm));
    }
    Ok(())
}

fn validate_sample_rate(sample_rate: u32) -> Result<(), TempoError> {
    if sample_rate == 0 {
        return Err(TempoError::InvalidSampleRate);
    }
    Ok(())
}

/// Musical time signature `numerator / denominator`.
///
/// `numerator` must be `>= 1` and `denominator` must be in `{1, 2, 4, 8, 16, 32}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeSignature {
    pub numerator: u8,
    pub denominator: u8,
}

impl TimeSignature {
    /// Creates a validated time signature.
    pub fn new(numerator: u8, denominator: u8) -> Result<Self, TempoError> {
        let sig = Self {
            numerator,
            denominator,
        };
        sig.validate()?;
        Ok(sig)
    }

    /// Validates that `numerator >= 1` and `denominator` is in `{1, 2, 4, 8, 16, 32}`.
    pub fn validate(&self) -> Result<(), TempoError> {
        if self.numerator == 0 || !matches!(self.denominator, 1 | 2 | 4 | 8 | 16 | 32) {
            return Err(TempoError::InvalidTimeSignature {
                numerator: self.numerator,
                denominator: self.denominator,
            });
        }
        Ok(())
    }
}

impl Default for TimeSignature {
    fn default() -> Self {
        Self {
            numerator: 4,
            denominator: 4,
        }
    }
}

/// A time signature change taking effect at `tick`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeSignatureChange {
    pub tick: u64,
    pub sig: TimeSignature,
}

/// Musical position with 1-based `bar` and `beat`, and 0-based `tick` within the beat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarBeatTick {
    pub bar: u32,
    pub beat: u32,
    pub tick: u32,
}

/// Tempo profile within a single segment of a [`TempoMap`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TempoSegment {
    /// Constant BPM throughout the segment.
    Step { bpm: f64 },
    /// BPM interpolated linearly in tick/beat space from `start_bpm` to `end_bpm`.
    LinearRamp { start_bpm: f64, end_bpm: f64 },
}

/// One entry in a [`TempoMap`]'s sorted segment list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TempoEntry {
    pub start_tick: u64,
    pub start_seconds: f64,
    pub segment: TempoSegment,
}

/// Exact elapsed duration in seconds for `d_ticks` from the start of a segment of total length
/// `seg_len_ticks`.
fn segment_duration(seg: TempoSegment, d_ticks: u64, seg_len_ticks: u64, ppq: u16) -> f64 {
    if d_ticks == 0 {
        return 0.0;
    }
    match seg {
        TempoSegment::Step { bpm } => {
            // Exact expression order matching `MidiClip::render_stereo` for bit-parity.
            let ticks_per_sec = f64::from(ppq) * (bpm / 60.0);
            d_ticks as f64 / ticks_per_sec
        }
        TempoSegment::LinearRamp { start_bpm, end_bpm } => {
            let d_beats = d_ticks as f64 / f64::from(ppq);
            let u = d_ticks as f64 / seg_len_ticks as f64;
            let db = end_bpm - start_bpm;
            let r = (db / start_bpm) * u;
            if db.abs() < RAMP_EPS || r.abs() < RAMP_EPS {
                (d_beats * 60.0 / start_bpm) * (1.0 - 0.5 * r)
            } else {
                // Algebraically equal to `(d_beats * 60.0 / (b_at - start_bpm)) * ln(b_at / start_bpm)`
                // without cancellation when `b_at` is close to `start_bpm`.
                (d_beats * 60.0 / start_bpm) * (r.ln_1p() / r)
            }
        }
    }
}

/// Closed-form inverse of [`segment_duration`], returning fractional ticks from segment start.
fn segment_seconds_to_ticks(seg: TempoSegment, dt: f64, seg_len_ticks: u64, ppq: u16) -> f64 {
    if dt <= 0.0 {
        return 0.0;
    }
    match seg {
        TempoSegment::Step { bpm } => {
            let ticks_per_sec = f64::from(ppq) * (bpm / 60.0);
            dt * ticks_per_sec
        }
        TempoSegment::LinearRamp { start_bpm, end_bpm } => {
            let seg_beats = seg_len_ticks as f64 / f64::from(ppq);
            let db = end_bpm - start_bpm;
            let k = db / seg_beats;
            let z = (k * dt) / 60.0;
            let d_beats = if db.abs() < RAMP_EPS || z.abs() < RAMP_EPS {
                (start_bpm * dt / 60.0) * (1.0 + 0.5 * z)
            } else {
                (start_bpm / k) * z.exp_m1()
            };
            d_beats * f64::from(ppq)
        }
    }
}

/// Piecewise tempo and time-signature map supporting step changes, analytic linear BPM ramps,
/// exact forward/inverse time conversions, sample conversions, and compound meter bar:beat:tick.
#[derive(Debug, Clone, PartialEq)]
pub struct TempoMap {
    ppq: u16,
    entries: Vec<TempoEntry>,
    time_signatures: Vec<TimeSignatureChange>,
    /// 0-based cumulative bar index at each entry of `time_signatures`.
    bar_starts: Vec<u64>,
}

impl TempoMap {
    /// Creates a constant-tempo map with 4/4 time signature starting at tick 0.
    pub fn constant(ppq: u16, bpm: f64) -> Result<Self, TempoError> {
        validate_ppq(ppq)?;
        validate_bpm(bpm)?;
        Ok(Self {
            ppq,
            entries: vec![TempoEntry {
                start_tick: 0,
                start_seconds: 0.0,
                segment: TempoSegment::Step { bpm },
            }],
            time_signatures: vec![TimeSignatureChange {
                tick: 0,
                sig: TimeSignature::default(),
            }],
            bar_starts: vec![0],
        })
    }

    /// Imports a tempo map from a decoded [`Smf`].
    ///
    /// Defaults to 120 BPM and 4/4 at tick 0 when no tempo change is present at tick 0.
    /// Multiple tempo changes sharing the same tick keep the last one (matching `Smf::tempo_at`).
    /// Strictly decreasing ticks or zero `ticks_per_quarter` / `micros_per_quarter` are rejected.
    pub fn from_smf(smf: &Smf) -> Result<Self, TempoError> {
        let mut map = Self::constant(smf.ticks_per_quarter, DEFAULT_BPM)?;
        for tc in &smf.tempo {
            let bpm = 60_000_000.0 / f64::from(tc.micros_per_quarter);
            map.add_tempo_change(tc.tick, bpm)?;
        }
        Ok(map)
    }

    /// Ticks per quarter note (PPQ).
    #[must_use]
    pub fn ppq(&self) -> u16 {
        self.ppq
    }

    /// Ordered tempo segments (always starts at tick 0 and ends with a `Step` segment).
    #[must_use]
    pub fn segments(&self) -> &[TempoEntry] {
        &self.entries
    }

    /// Ordered time-signature changes (always starts at tick 0).
    #[must_use]
    pub fn time_signatures(&self) -> &[TimeSignatureChange] {
        &self.time_signatures
    }

    /// Appends a step tempo change at `tick`.
    ///
    /// If `tick` equals the last entry's start tick (including tick 0's default), it replaces
    /// that entry's segment. Strictly decreasing ticks return [`TempoError::NonMonotonicTick`].
    pub fn add_tempo_change(&mut self, tick: u64, bpm: f64) -> Result<(), TempoError> {
        validate_bpm(bpm)?;
        let last_idx = self.entries.len() - 1;
        let last_tick = self.entries[last_idx].start_tick;
        if tick < last_tick {
            return Err(TempoError::NonMonotonicTick {
                previous: last_tick,
                tick,
            });
        }
        if tick == last_tick {
            self.entries[last_idx].segment = TempoSegment::Step { bpm };
        } else {
            let prev = self.entries[last_idx];
            let seg_len = tick - prev.start_tick;
            let start_seconds =
                prev.start_seconds + segment_duration(prev.segment, seg_len, seg_len, self.ppq);
            if !start_seconds.is_finite() {
                return Err(TempoError::Overflow);
            }
            self.entries.push(TempoEntry {
                start_tick: tick,
                start_seconds,
                segment: TempoSegment::Step { bpm },
            });
        }
        Ok(())
    }

    /// Appends a linear BPM ramp across `[start_tick, end_tick)` followed by a constant
    /// `Step { bpm: end_bpm }` segment starting at `end_tick` so tempo remains continuous.
    ///
    /// If `start_tick` equals the last entry's start tick (including tick 0's default), that
    /// entry is replaced with the ramp.
    pub fn add_tempo_ramp(
        &mut self,
        start_tick: u64,
        end_tick: u64,
        start_bpm: f64,
        end_bpm: f64,
    ) -> Result<(), TempoError> {
        validate_bpm(start_bpm)?;
        validate_bpm(end_bpm)?;
        if start_tick >= end_tick {
            return Err(TempoError::InvalidRampRange {
                start_tick,
                end_tick,
            });
        }
        let last_idx = self.entries.len() - 1;
        let last_tick = self.entries[last_idx].start_tick;
        if start_tick < last_tick {
            return Err(TempoError::NonMonotonicTick {
                previous: last_tick,
                tick: start_tick,
            });
        }
        let ramp = TempoSegment::LinearRamp { start_bpm, end_bpm };
        let ramp_len = end_tick - start_tick;
        let ramp_dt = segment_duration(ramp, ramp_len, ramp_len, self.ppq);

        if start_tick == last_tick {
            let end_sec = self.entries[last_idx].start_seconds + ramp_dt;
            if !end_sec.is_finite() {
                return Err(TempoError::Overflow);
            }
            self.entries[last_idx].segment = ramp;
            self.entries.push(TempoEntry {
                start_tick: end_tick,
                start_seconds: end_sec,
                segment: TempoSegment::Step { bpm: end_bpm },
            });
        } else {
            let prev = self.entries[last_idx];
            let prev_len = start_tick - prev.start_tick;
            let ramp_start_sec =
                prev.start_seconds + segment_duration(prev.segment, prev_len, prev_len, self.ppq);
            let end_sec = ramp_start_sec + ramp_dt;
            if !ramp_start_sec.is_finite() || !end_sec.is_finite() {
                return Err(TempoError::Overflow);
            }
            self.entries.push(TempoEntry {
                start_tick,
                start_seconds: ramp_start_sec,
                segment: ramp,
            });
            self.entries.push(TempoEntry {
                start_tick: end_tick,
                start_seconds: end_sec,
                segment: TempoSegment::Step { bpm: end_bpm },
            });
        }
        Ok(())
    }

    /// Appends a time signature change at `tick`.
    ///
    /// If `tick` equals the last change's tick (including tick 0's default 4/4), it replaces
    /// that change. Strictly decreasing ticks return [`TempoError::NonMonotonicTick`].
    pub fn add_time_signature(&mut self, tick: u64, sig: TimeSignature) -> Result<(), TempoError> {
        sig.validate()?;
        let last_idx = self.time_signatures.len() - 1;
        let last = self.time_signatures[last_idx];
        if tick < last.tick {
            return Err(TempoError::NonMonotonicTick {
                previous: last.tick,
                tick,
            });
        }
        if tick == last.tick {
            self.time_signatures[last_idx].sig = sig;
            return Ok(());
        }
        let region_ticks = u128::from(tick - last.tick);
        let num = u128::from(last.sig.numerator);
        let den = u128::from(last.sig.denominator);
        let bar_ticks_num = num * u128::from(self.ppq) * 4;
        let bars_in_region = (region_ticks * den).div_ceil(bar_ticks_num);
        let bars_in_region_u64 = u64::try_from(bars_in_region).map_err(|_| TempoError::Overflow)?;
        let next_start_bar = self.bar_starts[last_idx]
            .checked_add(bars_in_region_u64)
            .ok_or(TempoError::Overflow)?;
        self.time_signatures.push(TimeSignatureChange { tick, sig });
        self.bar_starts.push(next_start_bar);
        Ok(())
    }

    /// Elapsed time in seconds from tick 0 to `tick`.
    #[must_use]
    pub fn tick_to_seconds(&self, tick: u64) -> f64 {
        let idx = self.entries.partition_point(|e| e.start_tick <= tick) - 1;
        let entry = self.entries[idx];
        let d_ticks = tick - entry.start_tick;
        let seg_len = self
            .entries
            .get(idx + 1)
            .map_or(d_ticks, |next| next.start_tick - entry.start_tick);
        if entry.start_seconds == 0.0 {
            segment_duration(entry.segment, d_ticks, seg_len, self.ppq)
        } else {
            entry.start_seconds + segment_duration(entry.segment, d_ticks, seg_len, self.ppq)
        }
    }

    /// Nearest tick corresponding to `seconds` from tick 0.
    pub fn seconds_to_tick(&self, seconds: f64) -> Result<u64, TempoError> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err(TempoError::InvalidTime(seconds));
        }
        let idx = self.entries.partition_point(|e| e.start_seconds <= seconds) - 1;
        let entry = self.entries[idx];
        let dt = seconds - entry.start_seconds;
        let seg_len = self
            .entries
            .get(idx + 1)
            .map_or(0, |next| next.start_tick - entry.start_tick);
        let d_ticks = segment_seconds_to_ticks(entry.segment, dt, seg_len, self.ppq);
        let tick_f = (entry.start_tick as f64 + d_ticks).round();
        if !tick_f.is_finite() || tick_f < 0.0 || tick_f >= 18_446_744_073_709_551_616.0 {
            return Err(TempoError::Overflow);
        }
        Ok(tick_f as u64)
    }

    /// Nearest sample frame index at `sample_rate` for `tick`.
    pub fn tick_to_sample(&self, tick: u64, sample_rate: u32) -> Result<u64, TempoError> {
        validate_sample_rate(sample_rate)?;
        let sec = self.tick_to_seconds(tick);
        if !sec.is_finite() || sec < 0.0 {
            return Err(TempoError::Overflow);
        }
        let sample_f = (sec * f64::from(sample_rate)).round();
        if !sample_f.is_finite() || sample_f < 0.0 || sample_f >= 18_446_744_073_709_551_616.0 {
            return Err(TempoError::Overflow);
        }
        Ok(sample_f as u64)
    }

    /// Nearest tick corresponding to `sample` at `sample_rate`.
    pub fn sample_to_tick(&self, sample: u64, sample_rate: u32) -> Result<u64, TempoError> {
        validate_sample_rate(sample_rate)?;
        let sec = sample as f64 / f64::from(sample_rate);
        self.seconds_to_tick(sec)
    }

    /// Instantaneous BPM in force at `tick`.
    #[must_use]
    pub fn bpm_at_tick(&self, tick: u64) -> f64 {
        let idx = self.entries.partition_point(|e| e.start_tick <= tick) - 1;
        let entry = self.entries[idx];
        match entry.segment {
            TempoSegment::Step { bpm } => bpm,
            TempoSegment::LinearRamp { start_bpm, end_bpm } => {
                let seg_len = self
                    .entries
                    .get(idx + 1)
                    .map_or(0, |next| next.start_tick - entry.start_tick);
                if seg_len == 0 {
                    end_bpm
                } else {
                    let u = (tick - entry.start_tick) as f64 / seg_len as f64;
                    start_bpm + (end_bpm - start_bpm) * u
                }
            }
        }
    }

    /// Converts an absolute tick into a 1-based bar/beat, 0-based tick position.
    #[must_use]
    pub fn tick_to_bar_beat(&self, tick: u64) -> BarBeatTick {
        let idx = self.time_signatures.partition_point(|ts| ts.tick <= tick) - 1;
        let ts = self.time_signatures[idx];
        let rel_tick = u128::from(tick - ts.tick);
        let num = u128::from(ts.sig.numerator);
        let den = u128::from(ts.sig.denominator);
        let ppq_x4 = u128::from(self.ppq) * 4;
        let mut total_beats = (rel_tick * den) / ppq_x4;
        if ((total_beats + 1) * ppq_x4) / den <= rel_tick {
            total_beats += 1;
        }
        let beat_start = (total_beats * ppq_x4) / den;
        let tick_in_beat = rel_tick - beat_start;
        let bar_offset = total_beats / num;
        let beat_in_bar = total_beats % num;
        let bar_u64 = self.bar_starts[idx]
            .saturating_add(u64::try_from(bar_offset).unwrap_or(u64::MAX))
            .saturating_add(1);
        BarBeatTick {
            bar: u32::try_from(bar_u64).unwrap_or(u32::MAX),
            beat: (beat_in_bar + 1) as u32,
            tick: u32::try_from(tick_in_beat).unwrap_or(u32::MAX),
        }
    }

    /// Converts a 1-based bar/beat, 0-based tick position back into an absolute tick.
    pub fn bar_beat_to_tick(&self, bbt: BarBeatTick) -> Result<u64, TempoError> {
        if bbt.bar == 0 {
            return Err(TempoError::InvalidBarBeatTick("bar must be >= 1"));
        }
        if bbt.beat == 0 {
            return Err(TempoError::InvalidBarBeatTick("beat must be >= 1"));
        }
        let bar0 = u64::from(bbt.bar - 1);
        let idx = self.bar_starts.partition_point(|&b| b <= bar0) - 1;
        let ts = self.time_signatures[idx];
        if bbt.beat > u32::from(ts.sig.numerator) {
            return Err(TempoError::InvalidBarBeatTick(
                "beat exceeds time signature numerator",
            ));
        }
        let bar_offset = u128::from(bar0 - self.bar_starts[idx]);
        let beat_offset = u128::from(bbt.beat - 1);
        let num = u128::from(ts.sig.numerator);
        let den = u128::from(ts.sig.denominator);
        let ppq_x4 = u128::from(self.ppq) * 4;
        let total_beats = bar_offset * num + beat_offset;
        let beat_start = (total_beats * ppq_x4) / den;
        let next_beat_start = ((total_beats + 1) * ppq_x4) / den;
        let beat_len = next_beat_start - beat_start;
        if u128::from(bbt.tick) >= beat_len {
            return Err(TempoError::InvalidBarBeatTick("tick exceeds beat length"));
        }
        let rel_tick = beat_start + u128::from(bbt.tick);
        let rel_tick_u64 = u64::try_from(rel_tick).map_err(|_| TempoError::Overflow)?;
        let tick = ts
            .tick
            .checked_add(rel_tick_u64)
            .ok_or(TempoError::Overflow)?;
        if let Some(next_ts) = self.time_signatures.get(idx + 1)
            && tick >= next_ts.tick
        {
            return Err(TempoError::InvalidBarBeatTick(
                "position falls past next time signature change",
            ));
        }
        Ok(tick)
    }
}

/// Renders a [`MidiClip`] through a [`TempoMap`] into stereo `[L, R]` `f64` samples.
///
/// Matches [`MidiClip::render_stereo`] bit-for-bit when given a constant [`TempoMap`] with
/// matching PPQ.
pub fn render_midi_with_tempo_map(
    clip: &MidiClip,
    tempo_map: &TempoMap,
    total_frames: usize,
    sample_rate: u32,
) -> Result<Vec<[f64; 2]>, TempoError> {
    validate_sample_rate(sample_rate)?;
    if clip.ticks_per_beat == 0 {
        return Err(TempoError::InvalidPpq(0));
    }
    if clip.ticks_per_beat != u32::from(tempo_map.ppq) {
        return Err(TempoError::TickResolutionMismatch {
            clip_ppq: clip.ticks_per_beat,
            map_ppq: tempo_map.ppq,
        });
    }
    let mut out = vec![[0.0_f64; 2]; total_frames];
    let sr = f64::from(sample_rate);
    for n in &clip.notes {
        let end_tick = n
            .start_tick
            .checked_add(n.duration_ticks)
            .ok_or(TempoError::Overflow)?;
        let s0_f = (tempo_map.tick_to_seconds(n.start_tick) * sr).round();
        let s1_f = (tempo_map.tick_to_seconds(end_tick) * sr).round();
        if !s0_f.is_finite() || !s1_f.is_finite() || s0_f < 0.0 || s1_f < 0.0 {
            return Err(TempoError::Overflow);
        }
        let s0 = s0_f.min(usize::MAX as f64) as usize;
        let s1 = s1_f.min(usize::MAX as f64) as usize;
        let freq = 440.0 * 2.0_f64.powf((f64::from(n.pitch) - 69.0) / 12.0);
        let amp = (f64::from(n.velocity) / 127.0) * 0.25;
        let len = s1.saturating_sub(s0).max(1);
        let atk = (sr * 0.005) as usize;
        let rel = (sr * 0.015) as usize;
        for (idx, s) in (s0..s1.min(total_frames)).enumerate() {
            let t = idx as f64 / sr;
            let mut env = 1.0_f64;
            if idx < atk.max(1) {
                env *= idx as f64 / atk.max(1) as f64;
            }
            let tail = len.saturating_sub(idx);
            if tail < rel.max(1) {
                env *= tail as f64 / rel.max(1) as f64;
            }
            let sig = ((std::f64::consts::TAU * freq * t).sin()
                + 0.3 * (std::f64::consts::TAU * 2.0 * freq * t).sin())
                * 0.77
                * amp
                * env;
            out[s][0] += sig;
            out[s][1] += sig;
        }
    }
    Ok(out)
}

/// Configuration for [`render_click_track`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetronomeConfig {
    /// Sine frequency in Hz for bar downbeats (beat 1).
    pub accent_hz: f64,
    /// Sine frequency in Hz for non-accented beats.
    pub beat_hz: f64,
    /// Click duration in milliseconds.
    pub click_ms: f64,
    /// Peak click gain (`>= 0.0`). Non-accented beats play at `0.7 * gain`.
    pub gain: f64,
}

impl Default for MetronomeConfig {
    fn default() -> Self {
        Self {
            accent_hz: 1200.0,
            beat_hz: 800.0,
            click_ms: 25.0,
            gain: 0.5,
        }
    }
}

/// Synthesizes a stereo `[L, R]` `f64` metronome click track across all compound time
/// signatures and tempo changes in `tempo_map`.
pub fn render_click_track(
    tempo_map: &TempoMap,
    total_frames: usize,
    sample_rate: u32,
    cfg: MetronomeConfig,
) -> Result<Vec<[f64; 2]>, TempoError> {
    validate_sample_rate(sample_rate)?;
    if !cfg.accent_hz.is_finite() || cfg.accent_hz <= 0.0 {
        return Err(TempoError::InvalidMetronomeConfig(
            "accent_hz must be finite and > 0",
        ));
    }
    if !cfg.beat_hz.is_finite() || cfg.beat_hz <= 0.0 {
        return Err(TempoError::InvalidMetronomeConfig(
            "beat_hz must be finite and > 0",
        ));
    }
    if !cfg.click_ms.is_finite() || cfg.click_ms <= 0.0 {
        return Err(TempoError::InvalidMetronomeConfig(
            "click_ms must be finite and > 0",
        ));
    }
    if !cfg.gain.is_finite() || cfg.gain < 0.0 {
        return Err(TempoError::InvalidMetronomeConfig(
            "gain must be finite and >= 0",
        ));
    }

    let mut out = vec![[0.0_f64; 2]; total_frames];
    if total_frames == 0 {
        return Ok(out);
    }

    let sr = f64::from(sample_rate);
    let click_frames = ((cfg.click_ms / 1000.0) * sr).round().max(1.0) as usize;
    let ppq_x4 = u128::from(tempo_map.ppq) * 4;

    for (idx, ts) in tempo_map.time_signatures.iter().enumerate() {
        let region_end = tempo_map.time_signatures.get(idx + 1).map(|n| n.tick);
        let num = u128::from(ts.sig.numerator);
        let den = u128::from(ts.sig.denominator);
        let mut beat_idx = 0_u128;

        loop {
            let rel_tick = (beat_idx * ppq_x4) / den;
            let rel_tick_u64 = match u64::try_from(rel_tick) {
                Ok(v) => v,
                Err(_) => break,
            };
            let tick = match ts.tick.checked_add(rel_tick_u64) {
                Some(v) => v,
                None => break,
            };
            if let Some(end) = region_end
                && tick >= end
            {
                break;
            }
            let onset_f = (tempo_map.tick_to_seconds(tick) * sr).round();
            if !onset_f.is_finite() || onset_f >= total_frames as f64 {
                break;
            }
            let onset = onset_f.max(0.0) as usize;
            if onset >= total_frames {
                break;
            }
            let is_accent = beat_idx.is_multiple_of(num);
            let freq = if is_accent {
                cfg.accent_hz
            } else {
                cfg.beat_hz
            };
            let amp = if is_accent { cfg.gain } else { cfg.gain * 0.7 };
            let end_frame = onset.saturating_add(click_frames).min(total_frames);
            for (i, frame) in out[onset..end_frame].iter_mut().enumerate() {
                let frac = i as f64 / click_frames as f64;
                let env = (-5.0 * frac).exp() * (1.0 - frac);
                let sample = (std::f64::consts::TAU * freq * (i as f64 / sr)).sin() * amp * env;
                frame[0] += sample;
                frame[1] += sample;
            }
            beat_idx += 1;
        }
    }

    Ok(out)
}

/// Quantizes note start ticks in `clip` to multiples of `grid_ticks`, delaying odd subdivisions
/// by `(swing - 0.5) * 2.0 * grid_ticks`, blended toward the swung grid by `strength`.
///
/// Requires `grid_ticks > 0`, `swing in [0.5, 0.75]`, and `strength in [0.0, 1.0]`.
/// `strength == 0.0` is an exact no-op. Note durations, pitches, and velocities are preserved.
pub fn quantize_with_swing(
    clip: &mut MidiClip,
    grid_ticks: u64,
    swing: f64,
    strength: f64,
) -> Result<(), TempoError> {
    if grid_ticks == 0 {
        return Err(TempoError::InvalidQuantize("grid_ticks must be > 0"));
    }
    if !swing.is_finite() || !(0.5..=0.75).contains(&swing) {
        return Err(TempoError::InvalidQuantize("swing must be in [0.5, 0.75]"));
    }
    if !strength.is_finite() || !(0.0..=1.0).contains(&strength) {
        return Err(TempoError::InvalidQuantize(
            "strength must be in [0.0, 1.0]",
        ));
    }
    if strength == 0.0 {
        return Ok(());
    }

    let swing_offset = (swing - 0.5) * 2.0 * grid_ticks as f64;
    let mut new_starts = Vec::with_capacity(clip.notes.len());
    for n in &clip.notes {
        let rem = n.start_tick % grid_ticks;
        let idx = if u128::from(rem) * 2 >= u128::from(grid_ticks) {
            (n.start_tick / grid_ticks)
                .checked_add(1)
                .ok_or(TempoError::Overflow)?
        } else {
            n.start_tick / grid_ticks
        };
        let grid_pos = idx.checked_mul(grid_ticks).ok_or(TempoError::Overflow)?;
        let target = if idx % 2 == 1 {
            grid_pos as f64 + swing_offset
        } else {
            grid_pos as f64
        };
        let blended = n.start_tick as f64 + (target - n.start_tick as f64) * strength;
        let rounded = blended.round().max(0.0);
        if !rounded.is_finite() || rounded >= 18_446_744_073_709_551_616.0 {
            return Err(TempoError::Overflow);
        }
        let start = rounded as u64;
        if start.checked_add(n.duration_ticks).is_none() {
            return Err(TempoError::Overflow);
        }
        new_starts.push(start);
    }

    for (n, start) in clip.notes.iter_mut().zip(new_starts) {
        n.start_tick = start;
    }
    Ok(())
}
