//! Continuous dropout, probe-sequence, and clock-drift monitor for `audio-device`.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuityFault {
    DriverXrun,
    RingUnderflow,
    RingOverflow,
    FrameCountMismatch,
    MissingProbe,
    UnexpectedProbe,
    DuplicatedOrReorderedProbe,
    TimestampRegression,
    OutOfBandDrift,
    DeviceLoss,
    InterruptedCapture,
    UnsupportedTelemetry,
}

impl ContinuityFault {
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::DriverXrun => "driver_xrun",
            Self::RingUnderflow => "ring_underflow",
            Self::RingOverflow => "ring_overflow",
            Self::FrameCountMismatch => "frame_count_mismatch",
            Self::MissingProbe => "missing_probe",
            Self::UnexpectedProbe => "unexpected_probe",
            Self::DuplicatedOrReorderedProbe => "probe_order_fault",
            Self::TimestampRegression => "timestamp_regression",
            Self::OutOfBandDrift => "out_of_band_drift",
            Self::DeviceLoss => "device_loss",
            Self::InterruptedCapture => "interrupted_capture",
            Self::UnsupportedTelemetry => "unsupported_telemetry",
        }
    }
}

impl fmt::Display for ContinuityFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.tag())
    }
}

/// Snapshot of interval counters & chunk observations for streaming continuity verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContinuitySample {
    pub expected_frames: u64,
    pub observed_frames: u64,
    pub driver_xruns: u64,
    pub ring_underflows: u64,
    pub ring_overflows: u64,
    pub probe_slots: Vec<u32>,
    pub expected_probes: u32,
    pub monotonic_timestamps_ns: Vec<u64>,
    pub drift_ppm: i64,
    pub max_drift_ppm: u32,
    pub device_lost: bool,
    pub interrupted: bool,
    pub telemetry_complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContinuityReport {
    pub faults: Vec<ContinuityFault>,
    pub affected_events: u64,
}

impl ContinuityReport {
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.faults.is_empty() && self.affected_events == 0
    }
}

/// Evaluates continuity across every fault class independently (overlapping classes never cancel).
#[must_use]
pub fn evaluate_continuity(sample: &ContinuitySample) -> ContinuityReport {
    let mut faults = Vec::new();
    let mut events = 0_u64;

    if !sample.telemetry_complete
        || sample.expected_frames == 0
        || sample.expected_probes == 0
        || sample.monotonic_timestamps_ns.len() < 2
    {
        faults.push(ContinuityFault::UnsupportedTelemetry);
        events = events.saturating_add(1);
    }
    if sample.driver_xruns > 0 {
        faults.push(ContinuityFault::DriverXrun);
        events = events.saturating_add(sample.driver_xruns);
    }
    if sample.ring_underflows > 0 {
        faults.push(ContinuityFault::RingUnderflow);
        events = events.saturating_add(sample.ring_underflows);
    }
    if sample.ring_overflows > 0 {
        faults.push(ContinuityFault::RingOverflow);
        events = events.saturating_add(sample.ring_overflows);
    }
    if sample.observed_frames != sample.expected_frames {
        faults.push(ContinuityFault::FrameCountMismatch);
        events = events.saturating_add(sample.observed_frames.abs_diff(sample.expected_frames));
    }

    // Check monotonic exact 0..expected_probes sequence without missing, duplicate, or out-of-order slots.
    if sample.probe_slots.len() < sample.expected_probes as usize {
        faults.push(ContinuityFault::MissingProbe);
        events = events.saturating_add((sample.expected_probes as usize - sample.probe_slots.len()) as u64);
    }
    let expected = sample.expected_probes as usize;
    if sample.probe_slots.len() > expected {
        faults.push(ContinuityFault::UnexpectedProbe);
        events = events.saturating_add((sample.probe_slots.len() - expected) as u64);
    }
    let mut seen_order_fault = false;
    for (idx, &slot) in sample.probe_slots.iter().take(expected).enumerate() {
        if slot as usize != idx {
            seen_order_fault = true;
            events = events.saturating_add(1);
        }
    }
    if seen_order_fault {
        faults.push(ContinuityFault::DuplicatedOrReorderedProbe);
    }

    for pair in sample.monotonic_timestamps_ns.windows(2) {
        if pair[1] <= pair[0] {
            faults.push(ContinuityFault::TimestampRegression);
            events = events.saturating_add(1);
            break;
        }
    }

    if sample.drift_ppm.unsigned_abs() > u64::from(sample.max_drift_ppm) {
        faults.push(ContinuityFault::OutOfBandDrift);
        events = events.saturating_add(1);
    }
    if sample.device_lost {
        faults.push(ContinuityFault::DeviceLoss);
        events = events.saturating_add(1);
    }
    if sample.interrupted {
        faults.push(ContinuityFault::InterruptedCapture);
        events = events.saturating_add(1);
    }

    ContinuityReport {
        faults,
        affected_events: events,
    }
}
