//! Offline qualification runner and physical-loopback gate guard for `audio-device` (Node 1.10).

use std::path::Path;
use std::process::ExitCode;

use audio_device::backend::verify_loopback_endpoints;
use audio_device::config::load_from_path;
use audio_device::continuity::{ContinuityFault, ContinuitySample, evaluate_continuity};
use audio_device::evidence::{EvidenceRecord, judge_soak_evidence};
use audio_device::latency::is_strictly_under_limit_rational;
use audio_device::synthetic::{self, Fault};

fn run_synthetic() -> Result<(), String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cfg = load_from_path(&dir.join("broadsword.toml")).map_err(|e| e.to_string())?;
    let block = cfg.buffer_frames as usize;
    let delay = (block + 13).min(cfg.ring_capacity_frames - block);
    let drift = i32::try_from(cfg.drift_ppm_max)
        .ok()
        .and_then(|v| v.checked_add(1))
        .ok_or("drift profile exceeds exercise range")?;
    for (fault, skew, expected) in [
        (Fault::None, 0, None),
        (Fault::None, -drift, Some(ContinuityFault::OutOfBandDrift)),
        (Fault::Underflow, 0, Some(ContinuityFault::RingUnderflow)),
        (Fault::Overflow, 0, Some(ContinuityFault::RingOverflow)),
        (Fault::Disconnect, 0, Some(ContinuityFault::DeviceLoss)),
    ] {
        let report = synthetic::run(&cfg, delay, skew, fault).map_err(|e| format!("{e:?}"))?;
        let sample = &report.sample;
        let offsets: Vec<_> = report
            .probes
            .iter()
            .map(|p| (p.slot, p.delay_samples))
            .collect();
        println!(
            "synthetic physical_io=false configured={} selected={:?}",
            cfg.backend, report.backend
        );
        println!(
            "injection={fault:?} skew={skew} measured_ppm={} frames={}/{} underflows={} overflows={} lost={} events={} faults={:?}",
            sample.drift_ppm,
            sample.observed_frames,
            sample.expected_frames,
            sample.ring_underflows,
            sample.ring_overflows,
            sample.device_lost,
            report.continuity.affected_events,
            report.continuity.faults
        );
        println!(
            "probe_slot_offset_frames={offsets:?} latency={:?}",
            report.latency
        );
        let valid = match expected {
            None => {
                report.clean()
                    && report
                        .probes
                        .iter()
                        .all(|p| p.delay_samples == delay as u64)
            }
            Some(want) => !report.clean() && report.continuity.faults.contains(&want),
        };
        if !valid {
            return Err(format!("unexpected result for {fault:?} at {skew} ppm"));
        }
    }
    Ok(())
}

fn run_negative_controls() -> Result<(), String> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cfg = load_from_path(&manifest_dir.join("broadsword.toml")).map_err(|e| e.to_string())?;

    // 1. Validate independent latency fixture (clean passes under limit, exact/straddling fail).
    let lat_csv = std::fs::read_to_string(
        manifest_dir
            .join(&cfg.fixture_dir)
            .join("latency_reference_v1.csv"),
    )
    .map_err(|e| e.to_string())?;
    for line in lat_csv.lines().skip(1) {
        let cols: Vec<&str> = line.split(',').collect();
        let name = cols[0];
        let sr: u32 = cols[1].parse().map_err(|_| "bad sr")?;
        let delay: u64 = cols[2].parse().map_err(|_| "bad delay")?;
        let align: u64 = cols[3].parse().map_err(|_| "bad align")?;
        let clk: u64 = cols[4].parse().map_err(|_| "bad clk")?;
        let limit: u64 = cols[5].parse().map_err(|_| "bad limit")?;
        let expected: bool = cols[6].parse().map_err(|_| "bad expected")?;
        let got = is_strictly_under_limit_rational(delay, align, clk, sr, limit)
            .map_err(|e| e.to_string())?;
        if got != expected {
            return Err(format!(
                "FAIL fault_accepted: latency case {name} expected {expected} got {got}"
            ));
        }
    }

    // 2. Validate continuity fixture (clean passes, each fault rejected).
    let cont_csv = std::fs::read_to_string(
        manifest_dir
            .join(&cfg.fixture_dir)
            .join("continuity_v1.csv"),
    )
    .map_err(|e| e.to_string())?;
    for line in cont_csv.lines().skip(1) {
        let cols: Vec<&str> = line.split(',').collect();
        let name = cols[0];
        let exp_f: u64 = cols[1].parse().map_err(|_| "bad exp")?;
        let obs_f: u64 = cols[2].parse().map_err(|_| "bad obs")?;
        let xruns: u64 = cols[3].parse().map_err(|_| "bad xruns")?;
        let uflow: u64 = cols[4].parse().map_err(|_| "bad uflow")?;
        let oflow: u64 = cols[5].parse().map_err(|_| "bad oflow")?;
        let p_miss: u32 = cols[6].parse().map_err(|_| "bad p_miss")?;
        let p_dup: u32 = cols[7].parse().map_err(|_| "bad p_dup")?;
        let ts_reg: bool = cols[8].parse().map_err(|_| "bad ts_reg")?;
        let tel_ok: bool = cols[9].parse().map_err(|_| "bad tel_ok")?;
        let want_fault = cols[10];

        let mut slots: Vec<u32> = (0..16 - p_miss).collect();
        if p_dup > 0 && !slots.is_empty() {
            slots[1] = slots[0];
        }
        let mut ts: Vec<u64> = (0..8).map(|i| (i + 1) * 1_000_000).collect();
        if ts_reg {
            ts[4] = ts[3];
        }
        let rep = evaluate_continuity(&ContinuitySample {
            expected_frames: exp_f,
            observed_frames: obs_f,
            driver_xruns: xruns,
            ring_underflows: uflow,
            ring_overflows: oflow,
            probe_slots: slots,
            expected_probes: 16,
            monotonic_timestamps_ns: ts,
            drift_ppm: 0,
            max_drift_ppm: cfg.drift_ppm_max,
            device_lost: false,
            interrupted: false,
            telemetry_complete: tel_ok,
        });
        if want_fault == "none" {
            if !rep.is_clean() {
                return Err(format!(
                    "FAIL clean case `{name}` rejected: {:?}",
                    rep.faults
                ));
            }
        } else if !rep.faults.iter().any(|f| f.tag() == want_fault) {
            return Err(format!(
                "FAIL fault_accepted `{name}`: expected {want_fault}, got {:?}",
                rep.faults
            ));
        }
    }

    // 3. Truncated soak retaining forged PASS text inside a field must be rejected.
    let base = EvidenceRecord {
        run_id: "nc-1".into(),
        profile_id: "prof-nc".into(),
        source_revision: "rev1".into(),
        dirty: false,
        backend: cfg.backend.clone(),
        driver: "fixture".into(),
        device: "fixture".into(),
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
        min_delay_ns: 6_000_000,
        median_delay_ns: 6_000_000,
        max_delay_ns: 6_000_000,
        max_uncertainty_ns: 10_000,
        max_upper_bound_ns: 6_010_000,
        xruns: 0,
        ring_underflows: 0,
        ring_overflows: 0,
        probe_faults: 0,
        timestamp_gaps: 0,
        device_resets: 0,
        affected_events: 0,
    };
    let clean_wire = base.to_wire();
    let parsed_clean = EvidenceRecord::parse_wire(&clean_wire).map_err(|e| e.to_string())?;
    judge_soak_evidence(&parsed_clean, &cfg, "nc-1", "prof-nc", "rev1")
        .map_err(|e| e.to_string())?;

    let forged_truncated = format!(
        "{}\nPASS simulated footer",
        clean_wire.replace("END audio_device_record v1", "")
    );
    if EvidenceRecord::parse_wire(&forged_truncated).is_ok() {
        return Err("FAIL fault_accepted: truncated/forged soak record accepted".into());
    }
    Ok(())
}

fn main() -> ExitCode {
    let mut it = std::env::args().skip(1);
    let mut case = None;
    while let Some(arg) = it.next() {
        if arg == "--case" {
            case = it.next();
        } else {
            eprintln!("devicecheck: unknown arg {arg}");
            return ExitCode::from(2);
        }
    }

    match case.as_deref() {
        Some("synthetic") => match run_synthetic() {
            Ok(()) => {
                println!("synthetic: PASS offline transport only, physical soak unverified");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("synthetic: FAIL {error}");
                ExitCode::FAILURE
            }
        },
        Some("negative-controls") => match run_negative_controls() {
            Ok(()) => {
                println!("negative-controls: PASS clean_accepted faults_rejected");
                ExitCode::SUCCESS
            }
            Err(msg) => {
                eprintln!("negative-controls: {msg}");
                ExitCode::from(1)
            }
        },
        Some(live @ ("latency" | "soak" | "inspect")) => {
            let cfg_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("broadsword.toml");
            match load_from_path(&cfg_path) {
                Ok(cfg) => {
                    eprintln!(
                        "configured={} rate={} channels={} format={} buffer_frames={} physical_io=false",
                        cfg.backend,
                        cfg.sample_rate,
                        cfg.channels,
                        cfg.sample_format,
                        cfg.buffer_frames
                    );
                    match verify_loopback_endpoints(&cfg) {
                        Err(err) => eprintln!("{live}: FAIL {err}"),
                        Ok(()) => eprintln!("{live}: FAIL no physical capture recorded"),
                    }
                }
                Err(e) => eprintln!("{live}: FAIL {e}"),
            }
            ExitCode::from(1)
        }
        _ => {
            eprintln!(
                "usage: devicecheck --case <synthetic|negative-controls|latency|soak|inspect>"
            );
            ExitCode::from(2)
        }
    }
}
