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
        let channels = block.channels();
        let start = self.sample_cursor;
        let samples = block.samples_mut();
        for frame in 0..frames {
            let gain = self.curve.value_at(start.saturating_add(frame as u64));
            let base = frame * channels;
            for ch in 0..channels {
                samples[base + ch] *= gain;
            }
        }
        self.sample_cursor = start.saturating_add(frames as u64);
        Ok(())
    }
}
