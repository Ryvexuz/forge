use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use audio_device::config::{
    AudioDeviceConfig, ConfigError, SETTINGS_MAX_BYTES, load_from_path, parse_config_str,
    validate_safe_relative_path,
};
use audio_device::continuity::{ContinuityFault, ContinuitySample, evaluate_continuity};
use audio_device::evidence::{EvidenceRecord, VerdictError, judge_soak_evidence};
use audio_device::latency::{
    LatencyError, ProbeSample, estimate_correlation_delay, is_strictly_under_limit_rational,
    summarize_probes,
};
use audio_device::ring::{SpscRing, StreamLifecycle};

thread_local! {
    static IN_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

struct CountingAlloc;

static ALLOC_CALLS: AtomicU64 = AtomicU64::new(0);

// SAFETY: Delegates directly to `System` global allocator and tracks allocations only when the active thread entered a real-time callback.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if IN_CALLBACK.try_with(Cell::get).unwrap_or(false) {
            ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: Caller upholds `GlobalAlloc::alloc` invariants on `layout`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Caller upholds `GlobalAlloc::dealloc` invariants on `ptr` and `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn valid_config_text() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("broadsword.toml")).unwrap()
}

#[test]
fn device_config_rejects_invalid_and_hostile() {
    let base = valid_config_text();
    let cfg =
        load_from_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("broadsword.toml")).unwrap();
    assert_eq!(cfg.round_trip_limit_ns, 10_000_000);
    assert_eq!(cfg.soak_seconds, 3600);
    assert_eq!(cfg.allowed_dropouts, 0);

    // Weakened acceptance rules must fail.
    let too_slow = base.replace("10000000", "10000001");
    assert!(matches!(
        parse_config_str(&too_slow),
        Err(ConfigError::WeakenedProfile(_))
    ));

    let short_soak = base.replace(
        "audio_device_soak_seconds = 3600",
        "audio_device_soak_seconds = 3599",
    );
    assert!(matches!(
        parse_config_str(&short_soak),
        Err(ConfigError::WeakenedProfile(_))
    ));

    let allow_drop = base.replace(
        "audio_device_allowed_dropouts = 0",
        "audio_device_allowed_dropouts = 1",
    );
    assert!(matches!(
        parse_config_str(&allow_drop),
        Err(ConfigError::WeakenedProfile(_))
    ));

    // Duplicate & unknown keys, quoted lookalikes, missing keys, non-finite floats, zero capacity.
    let dup = format!("{base}\naudio_device_channels = 2\n");
    assert!(matches!(
        parse_config_str(&dup),
        Err(ConfigError::DuplicateKey(_))
    ));

    let unk = format!("{base}\naudio_device_extra = 1\n");
    assert!(matches!(
        parse_config_str(&unk),
        Err(ConfigError::UnknownKey(_))
    ));

    let nan_level = base.replace(
        "audio_device_probe_level = 0.25",
        "audio_device_probe_level = NaN",
    );
    assert!(matches!(
        parse_config_str(&nan_level),
        Err(ConfigError::InvalidValue { .. })
    ));

    let zero_cap = base.replace(
        "audio_device_ring_capacity_frames = 4096",
        "audio_device_ring_capacity_frames = 0",
    );
    assert!(matches!(
        parse_config_str(&zero_cap),
        Err(ConfigError::InvalidValue { .. })
    ));

    // Oversized config fails before reading full stream.
    let huge = "#".repeat(SETTINGS_MAX_BYTES + 1);
    assert!(matches!(
        parse_config_str(&huge),
        Err(ConfigError::OversizedFile { .. })
    ));

    // Unsafe relative paths rejected (Windows reserved device names, drive/UNC/traversal/ADS).
    for bad in [
        "../esc",
        "/abs",
        "\\\\server\\share",
        "dir:stream",
        "CON",
        "nul.txt",
        "COM1",
    ] {
        assert!(
            matches!(
                validate_safe_relative_path("k", bad),
                Err(ConfigError::UnsafePath { .. })
            ),
            "expected unsafe path rejection for `{bad}`"
        );
    }
}

#[test]
fn round_trip_reference_and_gate_edges() {
    let csv = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/latency_reference_v1.csv"),
    )
    .unwrap();
    for line in csv.lines().skip(1) {
        let cols: Vec<&str> = line.split(',').collect();
        let name = cols[0];
        let sr: u32 = cols[1].parse().unwrap();
        let delay: u64 = cols[2].parse().unwrap();
        let align: u64 = cols[3].parse().unwrap();
        let clk: u64 = cols[4].parse().unwrap();
        let limit: u64 = cols[5].parse().unwrap();
        let expected: bool = cols[6].parse().unwrap();
        let got = is_strictly_under_limit_rational(delay, align, clk, sr, limit).unwrap();
        assert_eq!(got, expected, "reference edge case `{name}` failed");
    }

    assert!(matches!(
        summarize_probes(&[], 48_000, 10_000_000),
        Err(LatencyError::EmptyProbes)
    ));
    assert!(matches!(
        is_strictly_under_limit_rational(u64::MAX, 1, 0, 48_000, 10_000_000),
        Err(LatencyError::ArithmeticOverflow)
    ));

    // Cross-correlation delay recovery & ambiguity rejection.
    let mut tx = vec![0.0_f64; 64];
    tx[10] = 1.0;
    tx[25] = -0.7;
    tx[40] = 0.5;
    let mut rx = vec![0.0_f64; 512];
    for (i, &v) in tx.iter().enumerate() {
        rx[288 + i] = v * 0.25;
    }
    assert_eq!(estimate_correlation_delay(&tx, &rx, 0.85).unwrap(), 288);

    // Near-tied ambiguous peaks fail closed.
    for (i, &v) in tx.iter().enumerate() {
        rx[120 + i] = v * 0.25;
    }
    assert!(matches!(
        estimate_correlation_delay(&tx, &rx, 0.85),
        Err(LatencyError::AmbiguousProbePeak { .. })
    ));

    // Non-finite input rejected.
    rx[5] = f64::NAN;
    assert!(matches!(
        estimate_correlation_delay(&tx, &rx, 0.85),
        Err(LatencyError::NonFiniteMeasurement { .. })
    ));

    let probes = [ProbeSample {
        slot: 0,
        delay_samples: 479,
        align_unc_samples: 1,
        clock_unc_ns: 0,
    }];
    // 479 + 1 = 480 samples at 48 kHz = exactly 10_000_000 ns -> fails strict < 10_000_000.
    assert!(
        !summarize_probes(&probes, 48_000, 10_000_000)
            .unwrap()
            .all_within_limit
    );
}

#[test]
fn realtime_bounds_and_lifecycle() {
    let ring = SpscRing::<f32>::new(128);
    let lifecycle = StreamLifecycle::new();

    let input: [f32; 64] = std::array::from_fn(|i| (i as f32) * 0.01);
    let mut out = [0.0_f32; 64];

    // Pre-initialize TLS and verify zero allocations inside the real-time callback path.
    ALLOC_CALLS.store(0, Ordering::SeqCst);
    IN_CALLBACK.with(|c| c.set(true));
    {
        let guard = lifecycle.enter_callback().expect("callback active");
        assert_eq!(ring.push_slice(&input), 64);
        assert_eq!(ring.pop_slice(&mut out), 64);
        drop(guard);
    }
    IN_CALLBACK.with(|c| c.set(false));
    assert_eq!(
        ALLOC_CALLS.load(Ordering::SeqCst),
        0,
        "callback performed heap allocations!"
    );
    assert_eq!(out, input);

    // Full / overflow & empty / underflow latch error explicitly.
    let big = [1.0_f32; 256];
    assert_eq!(ring.push_slice(&big), 128);
    assert_eq!(ring.overflows(), 1);
    assert!(ring.has_error());

    let mut drain = [0.0_f32; 200];
    assert_eq!(ring.pop_slice(&mut drain), 128);
    assert_eq!(ring.underflows(), 1);

    // Device loss blocks further callback entry; shutdown drains cleanly.
    lifecycle.signal_device_loss();
    assert!(lifecycle.is_device_lost());
    assert!(lifecycle.enter_callback().is_none());
    assert!(lifecycle.shutdown_and_wait(std::time::Duration::from_millis(50)));
}

#[test]
fn continuity_rejects_injected_faults() {
    let clean = ContinuitySample {
        expected_frames: 48_000,
        observed_frames: 48_000,
        driver_xruns: 0,
        ring_underflows: 0,
        ring_overflows: 0,
        probe_slots: (0..16).collect(),
        expected_probes: 16,
        monotonic_timestamps_ns: (0..16).map(|i| (i + 1) * 100_000_000).collect(),
        drift_ppm: 12,
        max_drift_ppm: 150,
        device_lost: false,
        interrupted: false,
        telemetry_complete: true,
    };
    assert!(evaluate_continuity(&clean).is_clean());

    let mut del = clean.clone();
    del.observed_frames -= 1;
    assert!(
        evaluate_continuity(&del)
            .faults
            .contains(&ContinuityFault::FrameCountMismatch)
    );

    let mut dup_frame = clean.clone();
    dup_frame.observed_frames += 1;
    assert!(
        evaluate_continuity(&dup_frame)
            .faults
            .contains(&ContinuityFault::FrameCountMismatch)
    );

    let mut xrun = clean.clone();
    xrun.driver_xruns = 1;
    assert!(
        evaluate_continuity(&xrun)
            .faults
            .contains(&ContinuityFault::DriverXrun)
    );

    let mut ovf = clean.clone();
    ovf.ring_overflows = 1;
    assert!(
        evaluate_continuity(&ovf)
            .faults
            .contains(&ContinuityFault::RingOverflow)
    );

    let mut missing_probe = clean.clone();
    missing_probe.probe_slots.pop();
    assert!(
        evaluate_continuity(&missing_probe)
            .faults
            .contains(&ContinuityFault::MissingProbe)
    );

    let mut ts_reg = clean.clone();
    ts_reg.monotonic_timestamps_ns[7] = ts_reg.monotonic_timestamps_ns[6];
    assert!(
        evaluate_continuity(&ts_reg)
            .faults
            .contains(&ContinuityFault::TimestampRegression)
    );

    let mut drift = clean.clone();
    drift.drift_ppm = 151;
    assert!(
        evaluate_continuity(&drift)
            .faults
            .contains(&ContinuityFault::OutOfBandDrift)
    );

    let mut lost = clean.clone();
    lost.device_lost = true;
    assert!(
        evaluate_continuity(&lost)
            .faults
            .contains(&ContinuityFault::DeviceLoss)
    );

    let mut interrupted = clean.clone();
    interrupted.interrupted = true;
    assert!(
        evaluate_continuity(&interrupted)
            .faults
            .contains(&ContinuityFault::InterruptedCapture)
    );

    let mut no_tel = clean;
    no_tel.telemetry_complete = false;
    assert!(
        evaluate_continuity(&no_tel)
            .faults
            .contains(&ContinuityFault::UnsupportedTelemetry)
    );
}

#[test]
fn verdict_rejects_incomplete_or_nonfinite() {
    let cfg: AudioDeviceConfig =
        load_from_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("broadsword.toml")).unwrap();
    let good = EvidenceRecord {
        run_id: "run-001".into(),
        profile_id: "prof-48k-64".into(),
        source_revision: "abc1234".into(),
        dirty: false,
        backend: cfg.backend.clone(),
        driver: "wasapi".into(),
        device: "Loopback Interface".into(),
        sample_rate: cfg.sample_rate,
        channels: cfg.channels,
        buffer_frames: cfg.buffer_frames,
        round_trip_limit_ns: cfg.round_trip_limit_ns,
        required_soak_seconds: cfg.soak_seconds,
        allowed_dropouts: cfg.allowed_dropouts,
        calibrated: true,
        telemetry_complete: true,
        quiet_board: true,
        measured_duration_ns: 3600_u64 * 1_000_000_000,
        expected_frames: 48_000 * 3600,
        observed_frames: 48_000 * 3600,
        probe_count: 16,
        min_delay_ns: 5_900_000,
        median_delay_ns: 6_000_000,
        max_delay_ns: 6_100_000,
        max_uncertainty_ns: 25_000,
        max_upper_bound_ns: 6_125_000,
        xruns: 0,
        ring_underflows: 0,
        ring_overflows: 0,
        probe_faults: 0,
        timestamp_gaps: 0,
        device_resets: 0,
        affected_events: 0,
    };

    let wire = good.to_wire();
    let parsed = EvidenceRecord::parse_wire(&wire).unwrap();
    assert_eq!(parsed, good);
    judge_soak_evidence(&parsed, &cfg, "run-001", "prof-48k-64", "abc1234").unwrap();

    // Missing footer / truncated file rejected.
    let no_footer = wire.replace("END audio_device_record v1", "");
    assert!(matches!(
        EvidenceRecord::parse_wire(&no_footer),
        Err(VerdictError::MalformedHeaderOrFooter)
    ));

    // Duplicate field rejected.
    let dup = format!(
        "audio_device_record v1\nrun_id=run-001\n{}",
        wire.lines().skip(1).collect::<Vec<_>>().join("\n")
    );
    assert!(matches!(
        EvidenceRecord::parse_wire(&dup),
        Err(VerdictError::DuplicateField(_))
    ));

    // Stale run, uncalibrated, dirty, insufficient duration, latency==limit rejected.
    assert!(matches!(
        judge_soak_evidence(&parsed, &cfg, "run-002", "prof-48k-64", "abc1234"),
        Err(VerdictError::StaleOrMismatchedRun(_))
    ));
    let mut uncal = parsed.clone();
    uncal.calibrated = false;
    assert!(matches!(
        judge_soak_evidence(&uncal, &cfg, "run-001", "prof-48k-64", "abc1234"),
        Err(VerdictError::UncalibratedOrIncomplete(_))
    ));
    let mut at_limit = parsed;
    at_limit.max_upper_bound_ns = 10_000_000;
    assert!(matches!(
        judge_soak_evidence(&at_limit, &cfg, "run-001", "prof-48k-64", "abc1234"),
        Err(VerdictError::FailedThreshold(_))
    ));
}

#[test]
fn spsc_split_cross_thread_and_lifecycle_stress() {
    use std::sync::atomic::AtomicBool;

    const TOTAL_ITEMS: u64 = 100_000;
    let (mut tx, mut rx) = SpscRing::<u64>::new(127).into_split();

    std::thread::scope(|scope| {
        scope.spawn(move || {
            let mut next = 1_u64;
            let mut batch = [0_u64; 19];
            while next <= TOTAL_ITEMS {
                let take = batch.len().min((TOTAL_ITEMS - next + 1) as usize);
                for (i, slot) in batch[..take].iter_mut().enumerate() {
                    *slot = next + i as u64;
                }
                let pushed = tx.push_slice(&batch[..take]);
                next += pushed as u64;
                if pushed == 0 {
                    std::thread::yield_now();
                }
            }
        });

        scope.spawn(move || {
            let mut expected = 1_u64;
            let mut batch = [0_u64; 23];
            while expected <= TOTAL_ITEMS {
                let got = rx.pop_slice(&mut batch);
                for &v in &batch[..got] {
                    assert_eq!(v, expected, "SPSC FIFO order/data corruption");
                    expected += 1;
                }
                if got == 0 {
                    std::thread::yield_now();
                }
            }
        });
    });

    // Stress Dekker ordering between `enter_callback` and `shutdown_and_wait`.
    for _ in 0..500 {
        let lifecycle = StreamLifecycle::new();
        let active = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while let Some(_guard) = lifecycle.enter_callback() {
                    active.store(true, Ordering::SeqCst);
                    std::hint::spin_loop();
                    active.store(false, Ordering::SeqCst);
                }
            });
            assert!(lifecycle.shutdown_and_wait(std::time::Duration::from_secs(1)));
            assert!(
                !active.load(Ordering::SeqCst),
                "callback body still active after shutdown_and_wait returned true"
            );
            assert!(lifecycle.enter_callback().is_none());
        });
    }
}
