//! Strict `audio_device_record v1` schema parser and acceptance verdict judge.
//!
//! Rejects incomplete, stale, uncalibrated, missing-footer, duplicate-key, quoted fake PASS strings,
//! wrong-profile, non-finite, or insufficient-duration records before emitting a verdict.

use std::collections::BTreeMap;
use std::fmt;

use crate::config::{
    AudioDeviceConfig, MAX_ALLOWED_DROPOUTS, MAX_ALLOWED_ROUND_TRIP_LIMIT_NS,
    MIN_REQUIRED_SOAK_SECONDS,
};

pub const RECORD_HEADER: &str = "audio_device_record v1";
pub const RECORD_FOOTER: &str = "END audio_device_record v1";

const REQUIRED_FIELDS: [&str; 29] = [
    "run_id",
    "profile_id",
    "source_revision",
    "dirty",
    "backend",
    "driver",
    "device",
    "sample_rate",
    "channels",
    "buffer_frames",
    "round_trip_limit_ns",
    "required_soak_seconds",
    "allowed_dropouts",
    "calibrated",
    "telemetry_complete",
    "quiet_board",
    "measured_duration_ns",
    "expected_frames",
    "observed_frames",
    "probe_count",
    "min_delay_ns",
    "median_delay_ns",
    "max_delay_ns",
    "max_uncertainty_ns",
    "max_upper_bound_ns",
    "xruns",
    "ring_underflows",
    "ring_overflows",
    "probe_faults",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceRecord {
    pub run_id: String,
    pub profile_id: String,
    pub source_revision: String,
    pub dirty: bool,
    pub backend: String,
    pub driver: String,
    pub device: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub buffer_frames: u32,
    pub round_trip_limit_ns: u64,
    pub required_soak_seconds: u64,
    pub allowed_dropouts: u64,
    pub calibrated: bool,
    pub telemetry_complete: bool,
    pub quiet_board: bool,
    pub measured_duration_ns: u64,
    pub expected_frames: u64,
    pub observed_frames: u64,
    pub probe_count: u64,
    pub min_delay_ns: u64,
    pub median_delay_ns: u64,
    pub max_delay_ns: u64,
    pub max_uncertainty_ns: u64,
    pub max_upper_bound_ns: u64,
    pub xruns: u64,
    pub ring_underflows: u64,
    pub ring_overflows: u64,
    pub probe_faults: u64,
    pub timestamp_gaps: u64,
    pub device_resets: u64,
    pub affected_events: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerdictError {
    MalformedHeaderOrFooter,
    DuplicateField(String),
    MissingField(String),
    BadFieldValue(String),
    StaleOrMismatchedRun(String),
    UncalibratedOrIncomplete(String),
    FailedThreshold(String),
}

impl fmt::Display for VerdictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedHeaderOrFooter => write!(f, "evidence missing header or END footer"),
            Self::DuplicateField(k) => write!(f, "duplicate evidence field `{k}`"),
            Self::MissingField(k) => write!(f, "missing evidence field `{k}`"),
            Self::BadFieldValue(m) => write!(f, "invalid evidence value: {m}"),
            Self::StaleOrMismatchedRun(m) => write!(f, "stale or mismatched run: {m}"),
            Self::UncalibratedOrIncomplete(m) => {
                write!(f, "uncalibrated or incomplete evidence: {m}")
            }
            Self::FailedThreshold(m) => write!(f, "evidence failed acceptance gate: {m}"),
        }
    }
}

impl std::error::Error for VerdictError {}

impl EvidenceRecord {
    #[must_use]
    pub fn to_wire(&self) -> String {
        format!(
            "{RECORD_HEADER}\n\
run_id={}\n\
profile_id={}\n\
source_revision={}\n\
dirty={}\n\
backend={}\n\
driver={}\n\
device={}\n\
sample_rate={}\n\
channels={}\n\
buffer_frames={}\n\
round_trip_limit_ns={}\n\
required_soak_seconds={}\n\
allowed_dropouts={}\n\
calibrated={}\n\
telemetry_complete={}\n\
quiet_board={}\n\
measured_duration_ns={}\n\
expected_frames={}\n\
observed_frames={}\n\
probe_count={}\n\
min_delay_ns={}\n\
median_delay_ns={}\n\
max_delay_ns={}\n\
max_uncertainty_ns={}\n\
max_upper_bound_ns={}\n\
xruns={}\n\
ring_underflows={}\n\
ring_overflows={}\n\
probe_faults={}\n\
timestamp_gaps={}\n\
device_resets={}\n\
affected_events={}\n\
{RECORD_FOOTER}\n",
            self.run_id,
            self.profile_id,
            self.source_revision,
            self.dirty,
            self.backend,
            self.driver,
            self.device,
            self.sample_rate,
            self.channels,
            self.buffer_frames,
            self.round_trip_limit_ns,
            self.required_soak_seconds,
            self.allowed_dropouts,
            self.calibrated,
            self.telemetry_complete,
            self.quiet_board,
            self.measured_duration_ns,
            self.expected_frames,
            self.observed_frames,
            self.probe_count,
            self.min_delay_ns,
            self.median_delay_ns,
            self.max_delay_ns,
            self.max_uncertainty_ns,
            self.max_upper_bound_ns,
            self.xruns,
            self.ring_underflows,
            self.ring_overflows,
            self.probe_faults,
            self.timestamp_gaps,
            self.device_resets,
            self.affected_events,
        )
    }

    pub fn parse_wire(text: &str) -> Result<Self, VerdictError> {
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.len() < 3 || lines[0] != RECORD_HEADER || lines[lines.len() - 1] != RECORD_FOOTER {
            return Err(VerdictError::MalformedHeaderOrFooter);
        }
        // Only the final line may equal the footer; an interior truncated footer fails.
        if lines[1..lines.len() - 1].contains(&RECORD_FOOTER) {
            return Err(VerdictError::MalformedHeaderOrFooter);
        }

        let mut map = BTreeMap::new();
        for &line in &lines[1..lines.len() - 1] {
            let Some((k, v)) = line.split_once('=') else {
                return Err(VerdictError::BadFieldValue(format!("bad line `{line}`")));
            };
            let key = k.trim();
            let val = v.trim();
            if val.is_empty() || val.contains('"') || val.contains('\r') {
                return Err(VerdictError::BadFieldValue(format!("unsafe field `{key}`")));
            }
            if map.insert(key.to_string(), val.to_string()).is_some() {
                return Err(VerdictError::DuplicateField(key.to_string()));
            }
        }
        for req in REQUIRED_FIELDS
            .iter()
            .chain(["timestamp_gaps", "device_resets", "affected_events"].iter())
        {
            if !map.contains_key(*req) {
                return Err(VerdictError::MissingField((*req).to_string()));
            }
        }

        let get_bool = |k: &str| -> Result<bool, VerdictError> {
            match map[k].as_str() {
                "true" => Ok(true),
                "false" => Ok(false),
                other => Err(VerdictError::BadFieldValue(format!("{k}={other}"))),
            }
        };
        let get_u64 = |k: &str| -> Result<u64, VerdictError> {
            map[k]
                .parse::<u64>()
                .map_err(|_| VerdictError::BadFieldValue(format!("{k}={}", map[k])))
        };

        Ok(Self {
            run_id: map["run_id"].clone(),
            profile_id: map["profile_id"].clone(),
            source_revision: map["source_revision"].clone(),
            dirty: get_bool("dirty")?,
            backend: map["backend"].clone(),
            driver: map["driver"].clone(),
            device: map["device"].clone(),
            sample_rate: u32::try_from(get_u64("sample_rate")?)
                .map_err(|_| VerdictError::BadFieldValue("sample_rate".into()))?,
            channels: u16::try_from(get_u64("channels")?)
                .map_err(|_| VerdictError::BadFieldValue("channels".into()))?,
            buffer_frames: u32::try_from(get_u64("buffer_frames")?)
                .map_err(|_| VerdictError::BadFieldValue("buffer_frames".into()))?,
            round_trip_limit_ns: get_u64("round_trip_limit_ns")?,
            required_soak_seconds: get_u64("required_soak_seconds")?,
            allowed_dropouts: get_u64("allowed_dropouts")?,
            calibrated: get_bool("calibrated")?,
            telemetry_complete: get_bool("telemetry_complete")?,
            quiet_board: get_bool("quiet_board")?,
            measured_duration_ns: get_u64("measured_duration_ns")?,
            expected_frames: get_u64("expected_frames")?,
            observed_frames: get_u64("observed_frames")?,
            probe_count: get_u64("probe_count")?,
            min_delay_ns: get_u64("min_delay_ns")?,
            median_delay_ns: get_u64("median_delay_ns")?,
            max_delay_ns: get_u64("max_delay_ns")?,
            max_uncertainty_ns: get_u64("max_uncertainty_ns")?,
            max_upper_bound_ns: get_u64("max_upper_bound_ns")?,
            xruns: get_u64("xruns")?,
            ring_underflows: get_u64("ring_underflows")?,
            ring_overflows: get_u64("ring_overflows")?,
            probe_faults: get_u64("probe_faults")?,
            timestamp_gaps: get_u64("timestamp_gaps")?,
            device_resets: get_u64("device_resets")?,
            affected_events: get_u64("affected_events")?,
        })
    }
}

/// Evaluates whether `record` strictly proves conformance against `cfg` and expected provenance.
pub fn judge_soak_evidence(
    record: &EvidenceRecord,
    cfg: &AudioDeviceConfig,
    expected_run_id: &str,
    expected_profile_id: &str,
    expected_revision: &str,
) -> Result<(), VerdictError> {
    if record.run_id != expected_run_id {
        return Err(VerdictError::StaleOrMismatchedRun(format!(
            "run_id `{}` != `{expected_run_id}`",
            record.run_id
        )));
    }
    if record.profile_id != expected_profile_id {
        return Err(VerdictError::StaleOrMismatchedRun(format!(
            "profile_id `{}` != `{expected_profile_id}`",
            record.profile_id
        )));
    }
    if record.source_revision != expected_revision || record.dirty {
        return Err(VerdictError::StaleOrMismatchedRun(
            "mismatched or dirty source_revision".into(),
        ));
    }
    if record.backend != cfg.backend
        || record.sample_rate != cfg.sample_rate
        || record.channels != cfg.channels
        || record.buffer_frames != cfg.buffer_frames
        || record.round_trip_limit_ns != cfg.round_trip_limit_ns
        || record.required_soak_seconds != cfg.soak_seconds
        || record.allowed_dropouts != cfg.allowed_dropouts
        || record.round_trip_limit_ns > MAX_ALLOWED_ROUND_TRIP_LIMIT_NS
        || record.required_soak_seconds < MIN_REQUIRED_SOAK_SECONDS
        || record.allowed_dropouts > MAX_ALLOWED_DROPOUTS
    {
        return Err(VerdictError::StaleOrMismatchedRun(
            "negotiated format or limits mismatch configured profile".into(),
        ));
    }
    if record.device.trim().is_empty() || record.driver.trim().is_empty() {
        return Err(VerdictError::UncalibratedOrIncomplete(
            "unknown device or driver".into(),
        ));
    }
    if !record.calibrated || !record.telemetry_complete || !record.quiet_board {
        return Err(VerdictError::UncalibratedOrIncomplete(format!(
            "calibrated={} telemetry_complete={} quiet_board={}",
            record.calibrated, record.telemetry_complete, record.quiet_board
        )));
    }
    let min_dur_ns = u128::from(cfg.soak_seconds) * 1_000_000_000;
    if u128::from(record.measured_duration_ns) < min_dur_ns {
        return Err(VerdictError::FailedThreshold(format!(
            "measured_duration_ns={} < required {min_dur_ns}",
            record.measured_duration_ns
        )));
    }
    if record.expected_frames == 0 || record.observed_frames != record.expected_frames {
        return Err(VerdictError::FailedThreshold(format!(
            "observed_frames={} != expected_frames={}",
            record.observed_frames, record.expected_frames
        )));
    }
    // Compare frames * ns/s against elapsed ns * frames/s without dividing.
    // Allow the configured clock drift and one frame of endpoint quantization.
    let nominal = u128::from(record.measured_duration_ns) * u128::from(cfg.sample_rate);
    let observed = u128::from(record.observed_frames) * 1_000_000_000;
    let allowance = nominal * u128::from(cfg.drift_ppm_max) / 1_000_000 + 1_000_000_000;
    if cfg.drift_ppm_max >= 1_000_000 || nominal.abs_diff(observed) > allowance {
        return Err(VerdictError::FailedThreshold(
            "frame count inconsistent with duration".into(),
        ));
    }
    if record.probe_count < u64::from(cfg.min_probes) || record.probe_count > record.observed_frames
    {
        return Err(VerdictError::FailedThreshold(format!(
            "probe_count={} outside {}..={}",
            record.probe_count, cfg.min_probes, record.observed_frames
        )));
    }
    if record.max_upper_bound_ns >= cfg.round_trip_limit_ns {
        return Err(VerdictError::FailedThreshold(format!(
            "max_upper_bound_ns={} >= limit {}",
            record.max_upper_bound_ns, cfg.round_trip_limit_ns
        )));
    }
    // Peak uncertainty and delay need not be from the same probe. The
    // reported delay is floored, whereas uncertainty and the bound round up.
    let min = u128::from(record.min_delay_ns);
    let max = u128::from(record.max_delay_ns);
    let uncertainty = u128::from(record.max_uncertainty_ns);
    let upper = u128::from(record.max_upper_bound_ns);
    if !(record.min_delay_ns..=record.max_delay_ns).contains(&record.median_delay_ns)
        || upper < max.max(min + uncertainty)
        || upper > max + uncertainty + 1
    {
        return Err(VerdictError::FailedThreshold(
            "inconsistent latency summary".into(),
        ));
    }
    // Zero dropouts are required. Some counters overlap, so don't sum them.
    if [
        record.xruns,
        record.ring_underflows,
        record.ring_overflows,
        record.probe_faults,
        record.timestamp_gaps,
        record.device_resets,
        record.affected_events,
    ]
    .into_iter()
    .any(|n| n != 0)
    {
        return Err(VerdictError::FailedThreshold(
            "non-zero dropouts recorded".into(),
        ));
    }
    Ok(())
}

/// Application-to-SDL observations only. No capture, driver xrun counter,
/// DAC timestamp or probe delay is available. Never a soak EvidenceRecord.
#[derive(Debug)]
pub struct PlaybackEvidence {
    pub driver: String,
    pub device: String,
    pub device_rate: u32,
    pub device_buffer_frames: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames_submitted: u64,
    pub frames_written: u64,
    pub callbacks: u64,
    /// Times relative to the first resume call.
    pub first_callback_ns: u64,
    pub last_callback_ns: u64,
    pub ring_underflows: u64,
    pub ring_overflows: u64,
}

impl PlaybackEvidence {
    /// Checks only the producer and device callback. Cannot certify physical continuity.
    #[must_use]
    pub fn transport_continuity(&self) -> crate::continuity::ContinuityReport {
        let mut faults = Vec::new();
        let mut affected_events = 0;
        crate::continuity::check_transport(
            &mut faults,
            &mut affected_events,
            self.frames_submitted,
            self.frames_written,
            self.ring_underflows,
            self.ring_overflows,
        );
        crate::continuity::ContinuityReport {
            faults,
            affected_events,
        }
    }
}

/// SDL-to-application capture observations only. Like [`PlaybackEvidence`],
/// it has no driver xrun counter or DAC/ADC timestamp and never qualifies a
/// soak. `frames_pending` were captured but not read before `finish`.
#[derive(Debug)]
pub struct CaptureEvidence {
    pub driver: String,
    pub device: String,
    pub device_rate: u32,
    pub device_buffer_frames: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames_captured: u64,
    pub frames_dropped: u64,
    pub frames_read: u64,
    pub frames_pending: u64,
    pub callbacks: u64,
    /// Times relative to the start call.
    pub first_callback_ns: u64,
    pub last_callback_ns: u64,
    pub ring_underflows: u64,
    pub ring_overflows: u64,
}

impl CaptureEvidence {
    /// Every frame the device delivered must reach the application or remain
    /// pending. Dropped frames, overflows and consumer underflows are faults.
    #[must_use]
    pub fn transport_continuity(&self) -> crate::continuity::ContinuityReport {
        let mut faults = Vec::new();
        let mut affected_events = 0;
        crate::continuity::check_transport(
            &mut faults,
            &mut affected_events,
            self.frames_captured.saturating_add(self.frames_dropped),
            self.frames_read.saturating_add(self.frames_pending),
            self.ring_underflows,
            self.ring_overflows,
        );
        crate::continuity::ContinuityReport {
            faults,
            affected_events,
        }
    }
}
