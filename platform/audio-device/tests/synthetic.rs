use std::path::Path;

use audio_device::backend::{BackendError, Request, select};
use audio_device::config::{AudioDeviceConfig, load_from_path};
use audio_device::continuity::{ContinuityFault as F, ContinuitySample, evaluate_continuity};
use audio_device::synthetic::{Fault, run};

fn config() -> AudioDeviceConfig {
    load_from_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("broadsword.toml")).unwrap()
}

#[test]
fn physical_route_fails_closed_without_substituting_memory_io() {
    let mut cfg = config();
    assert!(matches!(
        select(&cfg, Request::Configured),
        Err(BackendError::UncalibratedEndpoints { .. })
    ));
    cfg.input_endpoint = "explicit-input".into();
    cfg.output_endpoint = "explicit-output".into();
    assert!(
        matches!(select(&cfg, Request::Configured), Err(BackendError::UnsupportedBackend(name)) if name == "wasapi-exclusive")
    );
    cfg.backend = "synthetic-interleaved-f32".into();
    assert!(matches!(
        select(&cfg, Request::Configured),
        Err(BackendError::UnsupportedBackend(_))
    ));
    let backend = select(&cfg, Request::Synthetic).unwrap();
    assert_eq!(backend.name, "synthetic-interleaved-f32");
    assert_eq!(
        (backend.input, backend.output),
        ("memory-capture", "memory-render")
    );
    cfg.sample_format = "i16".into();
    assert_eq!(
        select(&cfg, Request::Synthetic),
        Err(BackendError::InvalidSyntheticProfile)
    );
}

#[test]
fn measure_interleaved_probes_across_callbacks_and_ring_wraps() {
    let cfg = config();
    let clean = run(&cfg, 77, 0, Fault::None).unwrap();
    assert!(clean.clean());
    assert_eq!(
        (clean.backend.sample_rate, clean.backend.channels),
        (48_000, 2)
    );
    assert_eq!(
        (
            clean.backend.buffer_frames,
            clean.backend.ring_capacity_frames
        ),
        (64, 4096)
    );
    assert_eq!(clean.sample.observed_frames, 4096);
    assert_eq!(clean.sample.monotonic_timestamps_ns.len(), 65);
    assert_eq!(clean.sample.monotonic_timestamps_ns[64], 85_333_333);
    assert_eq!(clean.probes.len(), 16);
    for (i, p) in clean.probes.iter().enumerate() {
        assert_eq!((p.slot as usize, p.delay_samples), (i, 77));
    }
    let latency = clean.latency.unwrap();
    assert_eq!(
        (latency.median_delay_ns, latency.max_upper_bound_ns),
        (1_604_166, 1_625_001)
    );

    let second = AudioDeviceConfig {
        sample_rate: 44_100,
        channels: 3,
        buffer_frames: 32,
        ring_capacity_frames: 101,
        probe_seed: 37,
        ..cfg
    };
    let other = run(&second, 45, -75, Fault::None).unwrap();
    assert!(other.clean());
    assert_eq!(other.sample.drift_ppm, -75);
    assert_eq!(other.sample.observed_frames, 2048);
    assert_eq!(other.probes.len(), 16);
    assert!(other.probes.iter().all(|p| p.delay_samples == 45));
    let latency = other.latency.unwrap();
    assert_eq!(
        (latency.median_delay_ns, latency.max_upper_bound_ns),
        (1_020_408, 1_043_085)
    );
}

#[test]
fn clock_and_latency_limits_are_independent() {
    let cfg = config();
    for skew in [-151, -150, 150, 151] {
        let r = run(&cfg, 3, skew, Fault::None).unwrap();
        assert_eq!(r.sample.drift_ppm, i64::from(skew));
        assert_eq!(r.clean(), skew.abs() == 150);
        assert_eq!(
            r.continuity.faults.contains(&F::OutOfBandDrift),
            skew.abs() == 151
        );
    }
    let cfg = AudioDeviceConfig {
        buffer_frames: 256,
        ..cfg
    };
    let late = run(&cfg, 479, 0, Fault::None).unwrap();
    assert!(late.continuity.is_clean());
    assert!(!late.clean());
    assert_eq!(late.latency.unwrap().max_upper_bound_ns, 10_000_001);
}

#[test]
fn starvation_discards_one_slot_without_reordering_later_probes() {
    let r = run(&config(), 77, 0, Fault::Underflow).unwrap();
    assert!(!r.clean());
    // 192 withheld frames minus the 77 primed frames = 115 unavailable.
    assert_eq!(r.sample.observed_frames, 3981);
    assert_eq!(r.sample.ring_underflows, 2);
    assert_eq!(r.sample.ring_overflows, 0);
    assert_eq!(
        r.sample.probe_slots,
        [0, 1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13, 14, 15]
    );
    assert_eq!(
        r.continuity.faults,
        [F::RingUnderflow, F::FrameCountMismatch, F::MissingProbe]
    );
    assert_eq!(r.continuity.affected_events, 118);
}

#[test]
fn detect_overflow_and_device_loss_at_the_callback_boundary() {
    let cfg = config();
    let full = run(&cfg, 77, 0, Fault::Overflow).unwrap();
    assert_eq!(full.sample.observed_frames, 4096);
    assert_eq!(full.sample.ring_overflows, 2);
    assert_eq!(full.continuity.faults, [F::RingOverflow, F::MissingProbe]);
    let lost = run(&cfg, 77, 0, Fault::Disconnect).unwrap();
    assert_eq!(lost.sample.observed_frames, 2048);
    assert_eq!(lost.sample.monotonic_timestamps_ns.len(), 33);
    assert_eq!(lost.probes.len(), 8);
    assert!(lost.sample.device_lost);
    assert_eq!(
        lost.continuity.faults,
        [F::FrameCountMismatch, F::MissingProbe, F::DeviceLoss]
    );
}

#[test]
fn distinguish_missing_duplicate_reordered_and_unexpected_slots() {
    let clean = run(&config(), 0, 0, Fault::None).unwrap().sample;
    for (slots, faults) in [
        (vec![0, 2], vec![F::MissingProbe]),
        (vec![0, 2, 1], vec![F::DuplicatedOrReorderedProbe]),
        (
            vec![0, 0, 2],
            vec![F::MissingProbe, F::DuplicatedOrReorderedProbe],
        ),
        (vec![0, 2, 3], vec![F::MissingProbe, F::UnexpectedProbe]),
        (vec![0, 1, 2, 3], vec![F::UnexpectedProbe]),
    ] {
        let report = evaluate_continuity(&ContinuitySample {
            probe_slots: slots,
            expected_probes: 3,
            ..clean.clone()
        });
        assert_eq!(report.faults, faults);
    }
}

#[test]
fn reject_impossible_windows_before_large_allocations() {
    let cfg = config();
    assert!(run(&cfg, 129, 0, Fault::None).is_err());
    assert!(run(&cfg, 77, i32::MIN, Fault::None).is_err());
    for bad in [
        AudioDeviceConfig {
            ring_capacity_frames: usize::MAX,
            ..cfg.clone()
        },
        AudioDeviceConfig {
            min_probes: u32::MAX,
            ..cfg.clone()
        },
        AudioDeviceConfig {
            capture_max_bytes: 4,
            ..cfg.clone()
        },
        AudioDeviceConfig {
            telemetry_capacity: 8,
            ..cfg.clone()
        },
        AudioDeviceConfig {
            buffer_frames: u32::MAX,
            ..cfg.clone()
        },
    ] {
        assert!(run(&bad, 0, 0, Fault::None).is_err());
    }
}
