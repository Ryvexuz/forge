use crate::block::Block;
use crate::processor::{DspError, Processor};

/// Interpolation mode for an outgoing automation segment `[p0.sample, p1.sample)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interpolation {
    Step,
    Linear,
}

/// Single sample-indexed automation breakpoint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutomationPoint {
    pub sample: u64,
    pub value: f32,
    pub mode: Interpolation,
}

/// Sorted collection of sample-accurate automation breakpoints.
#[derive(Debug, Clone, PartialEq)]
pub struct AutomationCurve {
    points: Vec<AutomationPoint>,
    initial_value: f32,
}

impl AutomationCurve {
    /// Creates an automation curve defaulting to `1.0` before the first point.
    pub fn new(points: Vec<AutomationPoint>) -> Result<Self, DspError> {
        Self::with_initial_value(1.0, points)
    }

    /// Creates an automation curve with an explicit initial value before the first point.
    pub fn with_initial_value(
        initial_value: f32,
        mut points: Vec<AutomationPoint>,
    ) -> Result<Self, DspError> {
        if !initial_value.is_finite() {
            return Err(DspError::InvalidConfig(
                "automation initial_value must be finite".into(),
            ));
        }
        for p in &points {
            if !p.value.is_finite() {
                return Err(DspError::InvalidConfig(
                    "automation point value must be finite".into(),
                ));
            }
        }
        // Stable sort preserves insertion order for duplicate sample indices.
        points.sort_by_key(|p| p.sample);
        Ok(Self {
            points,
            initial_value,
        })
    }

    /// Returns the sorted points of this curve.
    pub fn points(&self) -> &[AutomationPoint] {
        &self.points
    }

    /// Evaluates the curve at an exact integer sample index.
    pub fn value_at(&self, sample: u64) -> f32 {
        if self.points.is_empty() || sample < self.points[0].sample {
            return self.initial_value;
        }
        // `idx` is the first index with `p.sample > sample`.
        // Therefore `idx - 1` is the LAST point with `p.sample <= sample`.
        let idx = self.points.partition_point(|p| p.sample <= sample);
        let p0 = &self.points[idx - 1];
        if idx == self.points.len() || p0.sample == sample {
            return p0.value;
        }
        let p1 = &self.points[idx];
        match p0.mode {
            Interpolation::Step => p0.value,
            Interpolation::Linear => {
                let span = (p1.sample - p0.sample) as f64;
                let offset = (sample - p0.sample) as f64;
                let t = offset / span;
                (p0.value as f64 + (p1.value as f64 - p0.value as f64) * t) as f32
            }
        }
    }
}

/// Sample-accurate gain processor driven by an `AutomationCurve`.
#[derive(Debug, Clone)]
pub struct GainAutomation {
    curve: AutomationCurve,
    sample_cursor: u64,
}

impl GainAutomation {
    pub fn new(curve: AutomationCurve) -> Self {
        Self {
            curve,
            sample_cursor: 0,
        }
    }

    pub fn curve(&self) -> &AutomationCurve {
        &self.curve
    }

    pub fn sample_cursor(&self) -> u64 {
        self.sample_cursor
    }

    pub fn set_sample_cursor(&mut self, sample: u64) {
        self.sample_cursor = sample;
    }

    pub fn reset(&mut self) {
        self.sample_cursor = 0;
    }
}

impl Processor for GainAutomation {
    fn prepare(&mut self, _sample_rate: u32, _max_frames: usize) -> Result<(), DspError> {
        self.sample_cursor = 0;
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        let frames = block.frames();
        if frames == 0 {
            return Ok(());
        }
        let channels = block.channels();
        let start = self.sample_cursor;
        let samples = block.samples_mut();
        let Some(end) = start.checked_add(frames as u64) else {
            for frame in 0..frames {
                let gain = self.curve.value_at(start.saturating_add(frame as u64));
                let base = frame * channels;
                for ch in 0..channels {
                    samples[base + ch] *= gain;
                }
            }
            self.sample_cursor = start.saturating_add(frames as u64);
            return Ok(());
        };

        let pts = &self.curve.points;
        let mut frame = 0usize;
        if pts.is_empty() {
            scale_const(samples, self.curve.initial_value);
            self.sample_cursor = end;
            return Ok(());
        }

        // Before the first point
        if start < pts[0].sample {
            let take = ((pts[0].sample - start) as usize).min(frames);
            scale_const(&mut samples[..take * channels], self.curve.initial_value);
            frame = take;
        }

        if frame < frames {
            let mut cur_sample = start + frame as u64;
            let mut idx = pts.partition_point(|p| p.sample <= cur_sample);
            while frame < frames {
                // `idx` is the first point with `p.sample > cur_sample`.
                let p0 = &pts[idx - 1];
                if idx == pts.len() {
                    scale_const(&mut samples[frame * channels..], p0.value);
                    break;
                }
                let p1 = &pts[idx];
                let seg_frames = ((p1.sample - cur_sample) as usize).min(frames - frame);
                let seg_slice = &mut samples[frame * channels..(frame + seg_frames) * channels];
                match p0.mode {
                    Interpolation::Step => scale_const(seg_slice, p0.value),
                    Interpolation::Linear => {
                        let span = (p1.sample - p0.sample) as f64;
                        let step = (p1.value as f64 - p0.value as f64) / span;
                        let base_val = p0.value as f64 + (cur_sample - p0.sample) as f64 * step;
                        scale_linear(seg_slice, channels, base_val, step);
                    }
                }
                frame += seg_frames;
                cur_sample += seg_frames as u64;
                while idx < pts.len() && pts[idx].sample <= cur_sample {
                    idx += 1;
                }
            }
        }

        self.sample_cursor = end;
        Ok(())
    }
}

#[inline]
fn scale_const(samples: &mut [f32], gain: f32) {
    if gain == 1.0 {
        return;
    }
    for s in samples.iter_mut() {
        *s *= gain;
    }
}

#[inline]
fn scale_linear(samples: &mut [f32], channels: usize, base: f64, step: f64) {
    if channels == 2 {
        let (frames, _) = samples.as_chunks_mut::<2>();
        for (i, frame) in frames.iter_mut().enumerate() {
            let g = (base + (i as f64) * step) as f32;
            frame[0] *= g;
            frame[1] *= g;
        }
    } else if channels == 1 {
        for (i, s) in samples.iter_mut().enumerate() {
            let g = (base + (i as f64) * step) as f32;
            *s *= g;
        }
    } else {
        for (i, frame) in samples.chunks_exact_mut(channels).enumerate() {
            let g = (base + (i as f64) * step) as f32;
            for s in frame.iter_mut() {
                *s *= g;
            }
        }
    }
}
