//! Arithmetic controls only: none of these records is a hardware measurement.
use std::path::Path;

use audio_device::config::{AudioDeviceConfig, load_from_path};
use audio_device::continuity::{ContinuityFault, ContinuitySample, evaluate_continuity};
use audio_device::evidence::{EvidenceRecord, judge_soak_evidence};
use audio_device::latency::{ProbeSample, summarize_probes};

fn config() -> AudioDeviceConfig {
    load_from_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("broadsword.toml")).unwrap()
}

fn record(cfg: &AudioDeviceConfig) -> EvidenceRecord {
    EvidenceRecord {
        run_id: "arithmetic".into(),
        profile_id: "fixture".into(),
        source_revision: "fixture-only".into(),
        dirty: false,
        backend: cfg.backend.clone(),
        driver: "test".into(),
        device: "unconnected".into(),
        sample_rate: cfg.sample_rate,
        channels: cfg.channels,
        buffer_frames: cfg.buffer_frames,
        round_trip_limit_ns: cfg.round_trip_limit_ns,
        required_soak_seconds: cfg.soak_seconds,
        allowed_dropouts: cfg.allowed_dropouts,
        calibrated: true,
        telemetry_complete: true,
        quiet_board: true,
        measured_duration_ns: 3_600_000_000_000,
        expected_frames: 172_800_000,
        observed_frames: 172_800_000,
        probe_count: 40,
        min_delay_ns: 5_750_000,
        median_delay_ns: 6_125_000,
        max_delay_ns: 6_250_000,
        max_uncertainty_ns: 50_000,
        max_upper_bound_ns: 6_300_000,
        xruns: 0,
        ring_underflows: 0,
        ring_overflows: 0,
        probe_faults: 0,
        timestamp_gaps: 0,
        device_resets: 0,
        affected_events: 0,
    }
}

fn accepted(r: &EvidenceRecord, cfg: &AudioDeviceConfig) -> bool {
    let parsed = EvidenceRecord::parse_wire(&r.to_wire()).unwrap();
    judge_soak_evidence(&parsed, cfg, "arithmetic", "fixture", "fixture-only").is_ok()
}

#[test]
fn profile_identity_and_thresholds_must_match() {
    let cfg = config();
    let good = record(&cfg);
    assert!(accepted(&good, &cfg));
    for wrong in [
        EvidenceRecord {
            backend: "synthetic".into(),
            ..good.clone()
        },
        EvidenceRecord {
            required_soak_seconds: 3_601,
            ..good.clone()
        },
        EvidenceRecord {
            round_trip_limit_ns: 5_000_000,
            ..good.clone()
        },
    ] {
        assert!(!accepted(&wrong, &cfg));
    }
}

#[test]
fn elapsed_time_must_support_the_claimed_frames() {
    let cfg = config();
    let mut r = record(&cfg);
    for frames in [1, 86_400_000, 345_600_000, u64::MAX] {
        r.observed_frames = frames;
        r.expected_frames = frames;
        assert!(!accepted(&r, &cfg), "{frames}");
    }
    let mut r = record(&cfg);
    r.measured_duration_ns = u64::MAX;
    assert!(!accepted(&r, &cfg));
}

#[test]
fn frame_budget_uses_profile_drift_and_one_boundary_frame() {
    let cfg = config();
    // 150 ppm of an hour at 48 kHz is 25,920 frames.
    for delta in [-25_922_i64, -25_921, 25_921, 25_922] {
        let mut r = record(&cfg);
        r.expected_frames = 172_800_000_u64.checked_add_signed(delta).unwrap();
        r.observed_frames = r.expected_frames;
        assert_eq!(accepted(&r, &cfg), delta.unsigned_abs() <= 25_921);
    }
    let mut r = record(&cfg);
    r.probe_count = r.expected_frames + 1;
    assert!(!accepted(&r, &cfg));
}

#[test]
fn delay_summary_requires_ordered_extrema_and_a_possible_upper_bound() {
    let cfg = config();
    let good = record(&cfg);
    for wrong in [
        EvidenceRecord {
            max_delay_ns: 11_125_000,
            ..good.clone()
        },
        EvidenceRecord {
            max_upper_bound_ns: 1,
            ..good.clone()
        },
        EvidenceRecord {
            median_delay_ns: 5_000_000,
            ..good.clone()
        },
        EvidenceRecord {
            max_uncertainty_ns: 700_000,
            ..good.clone()
        },
        EvidenceRecord {
            max_uncertainty_ns: u64::MAX,
            ..good.clone()
        },
        EvidenceRecord {
            max_upper_bound_ns: 6_300_002,
            ..good.clone()
        },
    ] {
        assert!(!accepted(&wrong, &cfg));
    }
    // Different probes can have the largest delay and uncertainty, and
    // measured sample delay rounds down while its upper bound rounds up.
    let mut probes: Vec<_> = (0..40)
        .map(|slot| ProbeSample {
            slot,
            delay_samples: 201,
            align_unc_samples: 0,
            clock_unc_ns: 0,
        })
        .collect();
    probes[0].delay_samples = 100;
    probes[0].clock_unc_ns = 100_000;
    let mut r = good;
    for samples in [201, 100] {
        for p in &mut probes[1..] {
            p.delay_samples = samples;
        }
        let summary = summarize_probes(&probes, cfg.sample_rate, cfg.round_trip_limit_ns).unwrap();
        r.min_delay_ns = summary.min_delay_ns;
        r.median_delay_ns = summary.median_delay_ns;
        r.max_delay_ns = summary.max_delay_ns;
        r.max_uncertainty_ns = summary.max_uncertainty_ns;
        r.max_upper_bound_ns = summary.max_upper_bound_ns;
        assert!(accepted(&r, &cfg), "{summary:?}");
    }
}

#[test]
fn evidence_counters_cannot_wrap_to_zero() {
    let cfg = config();
    let mut r = record(&cfg);
    r.xruns = u64::MAX;
    r.ring_underflows = 1;
    assert!(!accepted(&r, &cfg));
}

fn sample() -> ContinuitySample {
    ContinuitySample {
        expected_frames: 48_000,
        observed_frames: 48_000,
        driver_xruns: 0,
        ring_underflows: 0,
        ring_overflows: 0,
        probe_slots: vec![0, 1, 2],
        expected_probes: 3,
        monotonic_timestamps_ns: vec![5_000, 10_000, 15_000],
        drift_ppm: -150,
        max_drift_ppm: 150,
        device_lost: false,
        interrupted: false,
        telemetry_complete: true,
    }
}

#[test]
fn continuity_requires_exact_probe_coverage_and_an_observable_clock() {
    assert!(evaluate_continuity(&sample()).is_clean());
    for broken in [
        ContinuitySample {
            probe_slots: vec![0, 1, 2, 3],
            ..sample()
        },
        ContinuitySample {
            probe_slots: vec![],
            expected_probes: 0,
            ..sample()
        },
        ContinuitySample {
            monotonic_timestamps_ns: vec![],
            ..sample()
        },
        ContinuitySample {
            monotonic_timestamps_ns: vec![1],
            ..sample()
        },
        ContinuitySample {
            expected_frames: 0,
            observed_frames: 0,
            ..sample()
        },
    ] {
        assert!(!evaluate_continuity(&broken).is_clean(), "{broken:?}");
    }
}

#[test]
fn saturated_event_count_still_reports_each_fault() {
    let report = evaluate_continuity(&ContinuitySample {
        driver_xruns: u64::MAX,
        ring_underflows: 1,
        device_lost: true,
        ..sample()
    });
    assert_eq!(report.affected_events, u64::MAX);
    assert_eq!(
        report.faults,
        [
            ContinuityFault::DriverXrun,
            ContinuityFault::RingUnderflow,
            ContinuityFault::DeviceLoss
        ]
    );
}
