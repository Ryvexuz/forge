//! Deterministic, offline duplex exercise. No host streams or physical evidence.
//! Each slot carries a different bipolar probe on every channel. The renderer
//! feeds a split SPSC ring. Capture reads it one callback block at a time.

use crate::backend::{Backend, BackendError, Request, select};
use crate::config::AudioDeviceConfig;
use crate::continuity::{ContinuityReport, ContinuitySample, evaluate_continuity};
use crate::latency::{
    LatencyError, LatencySummary, ProbeSample, estimate_correlation_delay, summarize_probes,
};
use crate::ring::{SpscRing, StreamLifecycle};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    None,
    Underflow,
    Overflow,
    Disconnect,
}

#[derive(Debug)]
pub enum RunError {
    Backend(BackendError),
    UnsupportedWorkload,
    Shutdown,
    Latency(LatencyError),
}

#[derive(Debug)]
pub struct SyntheticRun {
    pub backend: Backend,
    pub sample: ContinuitySample,
    pub continuity: ContinuityReport,
    pub probes: Vec<ProbeSample>,
    pub latency: Option<LatencySummary>,
}

impl SyntheticRun {
    #[must_use]
    pub fn clean(&self) -> bool {
        self.continuity.is_clean() && self.latency.as_ref().is_some_and(|s| s.all_within_limit)
    }
}

const PROBE_FRAMES: usize = 31;
const BLOCKS_PER_SLOT: usize = 4;

// Search an independent window of two blocks on each channel. A slot with
// missing data, ambiguous correlation or channel disagreement is not counted.
fn measure_slot(tx: &[f32], rx: &[f32], channels: usize, min_corr: f64) -> Option<u64> {
    let mut offset = None;
    for channel in 0..channels {
        let extract = |data: &[f32]| {
            data.chunks_exact(channels)
                .map(|frame| f64::from(frame[channel]))
                .collect::<Vec<_>>()
        };
        let reference = extract(&tx[..PROBE_FRAMES * channels]);
        let captured = extract(&rx[..rx.len() / 2 + PROBE_FRAMES * channels]);
        let lag = estimate_correlation_delay(&reference, &captured, min_corr).ok()?;
        if offset.is_some_and(|other| lag != other) {
            return None;
        }
        offset = Some(lag);
    }
    offset
}

fn measure_drift(timestamps: &[u64], block: usize, rate: u32) -> i64 {
    let frames = (timestamps.len() - 1) * block;
    let expected = frames as i128 * 1_000_000_000;
    let elapsed = timestamps[timestamps.len() - 1] - timestamps[0];
    let error = i128::from(elapsed) * i128::from(rate) - expected;
    // Signed nearest ppm of elapsed capture time versus render time.
    ((error * 1_000_000 + error.signum() * expected / 2) / expected) as i64
}

/// Simulate a known frame delay by priming the ring. The returned delays come
/// from captured signal correlation, and drift from observed callback times.
/// Clock skew changes the virtual capture clock only, without resampling.
pub fn run(
    cfg: &AudioDeviceConfig,
    delay_frames: usize,
    clock_skew_ppm: i32,
    fault: Fault,
) -> Result<SyntheticRun, RunError> {
    let backend = select(cfg, Request::Synthetic).map_err(RunError::Backend)?;
    let channels = usize::from(backend.channels);
    let block = backend.buffer_frames as usize;
    let slots = cfg.min_probes.max(2) as usize;
    let capacity = backend.ring_capacity_frames;
    // At least two probe lengths fit in a slot outside the lag window.
    // Bound all count products before allocating, even for caller-built configs.
    let max_samples = cfg.capture_max_bytes.min(64 * 1024 * 1024) / size_of::<f32>();
    if !(16..=4096).contains(&block)
        || slots > (cfg.telemetry_capacity.saturating_sub(1) / BLOCKS_PER_SLOT)
        || capacity > max_samples / channels
        || slots > max_samples / channels / block / BLOCKS_PER_SLOT
        || delay_frames > 2 * block
        || delay_frames > capacity - block
        || clock_skew_ppm.unsigned_abs() >= 1_000_000
        || !(0.001..=0.95).contains(&cfg.probe_level)
        || !(0.1..=1.0).contains(&cfg.corr_min_ratio)
    {
        return Err(RunError::UnsupportedWorkload);
    }
    let samples = block * channels;
    let slot_samples = samples * BLOCKS_PER_SLOT;
    let mut render = vec![0.0_f32; slots * slot_samples];
    let mut capture = vec![0.0_f32; render.len()];
    let mut sequence = cfg.probe_seed;
    for slot in render.chunks_exact_mut(slot_samples) {
        for value in &mut slot[..PROBE_FRAMES * channels] {
            sequence = sequence.wrapping_mul(6364136223846793005).wrapping_add(1);
            let polarity = if sequence >> 63 == 0 { 1.0 } else { -1.0 };
            *value = cfg.probe_level as f32 * polarity;
        }
    }

    let (mut output, mut input) = SpscRing::<f32>::new(capacity * channels).into_split();
    output.push_slice(&capture[..delay_frames * channels]);
    let excess = (fault == Fault::Overflow).then(|| vec![0.0; capacity * channels]);
    let lifecycle = StreamLifecycle::new();
    let mut observed = 0_u64;
    let mut times = Vec::with_capacity(slots * BLOCKS_PER_SLOT + 1);
    times.push(0);
    let inject = (slots / 2) * BLOCKS_PER_SLOT;
    for (i, (tx, rx)) in render
        .chunks_exact(samples)
        .zip(capture.chunks_exact_mut(samples))
        .enumerate()
    {
        if fault == Fault::Disconnect && i == inject {
            lifecycle.signal_device_loss();
        }
        let Some(_guard) = lifecycle.enter_callback() else {
            break;
        };
        if i == inject
            && let Some(extra) = &excess
        {
            output.push_slice(extra);
        }
        // Withhold three blocks to exhaust even a two-block priming delay.
        if fault != Fault::Underflow || !(inject..inject + 3).contains(&i) {
            output.push_slice(tx);
        }
        observed += (input.pop_slice(rx) / channels) as u64;
        let frames = ((i + 1) * block) as u128;
        let period = (1_000_000 + clock_skew_ppm) as u128 * 1000;
        times.push((frames * period / u128::from(backend.sample_rate)) as u64);
    }
    if !lifecycle.shutdown_and_wait(std::time::Duration::ZERO)
        || lifecycle.enter_callback().is_some()
    {
        return Err(RunError::Shutdown);
    }

    let mut probes = Vec::with_capacity(slots);
    for (slot, (tx, rx)) in render
        .chunks_exact(slot_samples)
        .zip(capture.chunks_exact(slot_samples))
        .enumerate()
    {
        if let Some(delay_samples) = measure_slot(tx, rx, channels, cfg.corr_min_ratio) {
            probes.push(ProbeSample {
                slot: slot as u32,
                delay_samples,
                align_unc_samples: 1,
                clock_unc_ns: 1,
            });
        }
    }
    let sample = ContinuitySample {
        expected_frames: (render.len() / channels) as u64,
        observed_frames: observed,
        driver_xruns: 0,
        ring_underflows: input.underflows(),
        ring_overflows: output.overflows(),
        probe_slots: probes.iter().map(|p| p.slot).collect(),
        expected_probes: slots as u32,
        drift_ppm: measure_drift(&times, block, backend.sample_rate),
        max_drift_ppm: cfg.drift_ppm_max,
        monotonic_timestamps_ns: times,
        device_lost: lifecycle.is_device_lost(),
        interrupted: false,
        telemetry_complete: true,
    };
    let continuity = evaluate_continuity(&sample);
    let latency = if probes.is_empty() {
        None
    } else {
        Some(
            summarize_probes(&probes, backend.sample_rate, cfg.round_trip_limit_ns)
                .map_err(RunError::Latency)?,
        )
    };
    Ok(SyntheticRun {
        backend,
        sample,
        continuity,
        probes,
        latency,
    })
}
