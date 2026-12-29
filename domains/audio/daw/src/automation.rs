//! Sample-accurate automation lanes with linear interpolation.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoPoint {
    pub sample: u64,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoError {
    NonFiniteValue,
    UnsortedOrDuplicateSample,
}

impl fmt::Display for AutoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteValue => write!(f, "non-finite automation value"),
            Self::UnsortedOrDuplicateSample => {
                write!(f, "automation sample points must strictly increase")
            }
        }
    }
}

impl std::error::Error for AutoError {}

#[derive(Debug, Clone, PartialEq)]
pub struct AutomationLane {
    pub default_value: f64,
    points: Vec<AutoPoint>,
}

impl AutomationLane {
    #[must_use]
    pub fn new(default_value: f64) -> Self {
        Self {
            default_value,
            points: Vec::new(),
        }
    }

    pub(crate) fn points(&self) -> &[AutoPoint] {
        &self.points
    }

    pub fn add_point(&mut self, sample: u64, value: f64) -> Result<(), AutoError> {
        if !value.is_finite() {
            return Err(AutoError::NonFiniteValue);
        }
        if let Some(last) = self.points.last()
            && sample <= last.sample
        {
            return Err(AutoError::UnsortedOrDuplicateSample);
        }
        self.points.push(AutoPoint { sample, value });
        Ok(())
    }

    #[must_use]
    pub fn value_at(&self, sample: u64) -> f64 {
        if self.points.is_empty() {
            return self.default_value;
        }
        if sample <= self.points[0].sample {
            return self.points[0].value;
        }
        let last = self.points[self.points.len() - 1];
        if sample >= last.sample {
            return last.value;
        }
        let idx = self.points.partition_point(|p| p.sample <= sample);
        let p0 = self.points[idx - 1];
        let p1 = self.points[idx];
        let u = (sample - p0.sample) as f64 / (p1.sample - p0.sample) as f64;
        p0.value + (p1.value - p0.value) * u
    }
}
