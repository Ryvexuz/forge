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

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod probe {
    //! Live default-route probes. These open ordinary SDL3 streams only and
    //! never the calibrated measurement endpoints.
    use audio_device::backend::{
        AudioDeviceBackend, DeviceDirection, DeviceInfo, Sdl3Backend, enumerate_devices,
    };
    use audio_device::config::AudioDeviceConfig;
    use audio_device::latency::{
        ProbeSample, estimate_correlation_delay, frames_ns_floor, summarize_probes,
    };
    use std::time::{Duration, Instant};

    fn row(kind: &str, d: &DeviceInfo) {
        println!(
            "inspect {kind} id={} physical={} rate={} channels={} buffer_frames={} name={:?}",
            d.id, d.physical, d.sample_rate, d.channels, d.buffer_frames, d.name
        );
    }

    /// Lists every endpoint of the active SDL3 driver. Headless drivers are
    /// reported as such and never presented as hardware.
    pub fn inspect() -> Result<(), String> {
        let inv = enumerate_devices()?;
        println!(
            "inspect backend={} driver={} compiled_drivers={}",
            inv.backend,
            inv.driver,
            inv.compiled_drivers.join(",")
        );
        for d in &inv.defaults {
            let kind = match d.direction {
                DeviceDirection::Playback => "default-playback",
                DeviceDirection::Recording => "default-recording",
            };
            row(kind, d);
        }
        for d in &inv.devices {
            let kind = match d.direction {
                DeviceDirection::Playback => "playback",
                DeviceDirection::Recording => "recording",
            };
            row(kind, d);
        }
        let playback = inv.devices(DeviceDirection::Playback).count();
        let recording = inv.devices(DeviceDirection::Recording).count();
        // Headless drivers expose stand-in endpoints, never hardware.
        let hardware = if inv.is_headless_driver() {
            0
        } else {
            inv.devices.iter().filter(|d| d.physical).count()
        };
        if playback == 0 {
            return Err(format!("driver {} lists no playback device", inv.driver));
        }
        println!(
            "inspect: PASS driver={} headless={} playback={playback} recording={recording} hardware={hardware} calibrated=false",
            inv.driver,
            inv.is_headless_driver()
        );
        Ok(())
    }

    const PROBE_FRAMES: usize = 64;
    const SLOTS: usize = 16;

    /// Plays 16 seeded bipolar bursts on the default output while capturing
    /// the default input, then correlates each slot. Without a loopback path
    /// (cable, monitor source or acoustic) no slot is detected and the
    /// physical round trip stays unmeasured.
    pub fn latency(cfg: &AudioDeviceConfig) -> Result<(), String> {
        let rate = cfg.sample_rate as usize;
        let channels = usize::from(cfg.channels);
        let slot = rate / 10;
        let total = SLOTS * slot;
        let tail = rate / 5;
        // Trailing silence keeps playback fed until the capture window closes.
        let mut render = vec![0.0_f32; (total + tail + slot) * channels];
        let mut reference = Vec::with_capacity(PROBE_FRAMES);
        let mut seq = cfg.probe_seed;
        for _ in 0..PROBE_FRAMES {
            seq = seq.wrapping_mul(6364136223846793005).wrapping_add(1);
            reference.push(if seq >> 63 == 0 {
                cfg.probe_level
            } else {
                -cfg.probe_level
            });
        }
        for s in render[..total * channels].chunks_exact_mut(slot * channels) {
            for (frame, &v) in s.chunks_exact_mut(channels).zip(&reference) {
                frame.fill(v as f32);
            }
        }
        let timeout = Duration::from_secs(cfg.latency_timeout_seconds);
        let backend = Sdl3Backend;
        let mut capture = backend.open_capture(cfg)?;
        let mut playback = backend.open_playback(cfg)?;
        let mut captured = vec![0.0_f32; (total + tail) * channels];
        capture.start()?;
        let prime = (playback.writable_frames() * channels).min(render.len());
        playback.write_paused(&render[..prime])?;
        // Discard input captured before playback resumes. The remaining start
        // skew is bounded by one device buffer in each direction.
        let mut sink = vec![0.0_f32; 1024 * channels];
        loop {
            let n = (capture.available_frames() * channels).min(sink.len());
            if n == 0 {
                break;
            }
            capture.read(&mut sink[..n])?;
        }
        playback.start()?;
        let mut filled = 0;
        let mut sent = prime;
        let wait = Instant::now();
        while filled < captured.len() {
            if sent < render.len() {
                let n = (playback.writable_frames() * channels).min(render.len() - sent);
                if n > 0 {
                    playback.write(&render[sent..sent + n])?;
                    sent += n;
                }
            }
            let ready = capture.available_frames() * channels;
            if ready > 0 {
                let n = ready.min(captured.len() - filled);
                filled += capture.read(&mut captured[filled..filled + n])? * channels;
            } else if wait.elapsed() >= timeout {
                return Err("default route stopped streaming".into());
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        // Pause input first so draining the output cannot overflow its ring.
        let inp = capture.finish()?;
        let out = playback.finish(timeout)?;
        let mono: Vec<f64> = captured
            .chunks_exact(channels)
            .map(|f| f.iter().map(|&v| f64::from(v)).sum::<f64>() / channels as f64)
            .collect();
        let align = u64::from(out.device_buffer_frames) + u64::from(inp.device_buffer_frames);
        let mut probes = Vec::new();
        for k in 0..SLOTS {
            // One slot only: the next slot repeats the same burst, so a wider
            // window would always hold two equal peaks. Delays must stay
            // below one slot (100 ms).
            let window = &mono[k * slot..(k + 1) * slot];
            if let Ok(lag) = estimate_correlation_delay(&reference, window, cfg.corr_min_ratio) {
                probes.push(ProbeSample {
                    slot: k as u32,
                    delay_samples: lag,
                    align_unc_samples: align,
                    clock_unc_ns: 1_000_000,
                });
            }
        }
        let buffers_ns = frames_ns_floor(align, cfg.sample_rate).map_err(|e| e.to_string())?;
        let play = out.transport_continuity();
        let rec = inp.transport_continuity();
        println!(
            "latency_probe playback driver={} device={:?} rate={} buffer_frames={} written={}/{} callbacks={} transport={:?}",
            out.driver,
            out.device,
            out.device_rate,
            out.device_buffer_frames,
            out.frames_written,
            out.frames_submitted,
            out.callbacks,
            play.faults
        );
        println!(
            "latency_probe capture driver={} device={:?} rate={} buffer_frames={} captured={} dropped={} read={} callbacks={} transport={:?}",
            inp.driver,
            inp.device,
            inp.device_rate,
            inp.device_buffer_frames,
            inp.frames_captured,
            inp.frames_dropped,
            inp.frames_read,
            inp.callbacks,
            rec.faults
        );
        println!("latency_probe device_buffers_ns_floor={buffers_ns} align_unc_frames={align}");
        let detected = probes.len();
        if detected > 0 {
            let summary = summarize_probes(&probes, cfg.sample_rate, cfg.round_trip_limit_ns)
                .map_err(|e| e.to_string())?;
            println!(
                "latency_probe detected={detected}/{SLOTS} min_ns={} median_ns={} max_ns={} max_upper_bound_ns={} within_limit={}",
                summary.min_delay_ns,
                summary.median_delay_ns,
                summary.max_delay_ns,
                summary.max_upper_bound_ns,
                summary.all_within_limit
            );
        } else {
            println!(
                "latency_probe detected=0/{SLOTS} physical_round_trip=unmeasured (no loopback path)"
            );
        }
        if out.frames_written != out.frames_submitted || !rec.is_clean() {
            return Err("default route transport fault".into());
        }
        println!(
            "latency_probe: ok driver={} detected={detected}/{SLOTS} calibrated=false",
            out.driver
        );
        Ok(())
    }
}

/// Qualification gate for live cases without recorded physical evidence.
fn fail_closed(live: &str) -> ExitCode {
    let cfg_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("broadsword.toml");
    match load_from_path(&cfg_path) {
        Ok(cfg) => {
            eprintln!(
                "configured={} rate={} channels={} format={} buffer_frames={} physical_io=false",
                cfg.backend, cfg.sample_rate, cfg.channels, cfg.sample_format, cfg.buffer_frames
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
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        Some("inspect") => match probe::inspect() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("inspect: FAIL {error}");
                ExitCode::FAILURE
            }
        },
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        Some("latency") => {
            let cfg_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("broadsword.toml");
            let cfg = match load_from_path(&cfg_path) {
                Ok(cfg) => cfg,
                Err(e) => {
                    eprintln!("latency: FAIL {e}");
                    return ExitCode::FAILURE;
                }
            };
            if let Err(error) = probe::latency(&cfg) {
                eprintln!("latency_probe: FAIL {error}");
                return ExitCode::FAILURE;
            }
            // The probe measures the default route. Qualification still needs
            // the calibrated loopback endpoints and a recorded soak.
            match verify_loopback_endpoints(&cfg) {
                Err(err) => eprintln!("latency: FAIL {err}"),
                Ok(()) => eprintln!("latency: FAIL no physical capture recorded"),
            }
            ExitCode::from(1)
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        Some(live @ "soak") => fail_closed(live),
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        Some(live @ ("latency" | "soak" | "inspect")) => fail_closed(live),
        _ => {
            eprintln!(
                "usage: devicecheck --case <synthetic|negative-controls|latency|soak|inspect>"
            );
            ExitCode::from(2)
        }
    }
}
