//! SDL3 capture, enumeration and duplex ring fault injection. Every case
//! runs in a child process so SDL's driver choice never leaks between tests
//! and the runner's real devices are only touched by the explicit
//! `default_driver_inspect` case.
#![cfg(any(target_os = "linux", target_os = "windows"))]

use audio_device::backend::{
    AudioDeviceBackend, BackendError, Capture, DeviceDirection, PLAYBACK_RING_MAX_BYTES, Playback,
    Request, Sdl3Backend, enumerate_devices, select, verify_loopback_endpoints,
};
use audio_device::config::{AudioDeviceConfig, parse_config_str};
use audio_device::continuity::ContinuityFault;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn config() -> AudioDeviceConfig {
    parse_config_str(include_str!("../broadsword.toml")).unwrap()
}

fn timeout() -> Duration {
    Duration::from_secs(config().test_timeout_seconds)
}

fn child(case: &str, driver: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", case, "--nocapture"])
        .env("FORGE_SDL_AUDIO_TEST_CASE", case)
        .env_remove("SDL_DYNAMIC_API")
        .env_remove("SDL3_DYNAMIC_API")
        .env("SDL_AUDIO_DRIVER", driver)
        .env("SDL_AUDIO_DEVICE_SAMPLE_FRAMES", "256");
    cmd
}

fn in_child(case: &str) -> bool {
    std::env::var("FORGE_SDL_AUDIO_TEST_CASE").as_deref() == Ok(case)
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("forge-capture-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Distinct, exactly representable stereo frames: frame `i` is `(i, -i) / 2^20`.
fn ramp(frames: usize) -> Vec<f32> {
    (0..frames)
        .flat_map(|i| {
            let v = (i + 1) as f32 / 1_048_576.0;
            [v, -v]
        })
        .collect()
}

fn write_raw(path: &Path, samples: &[f32]) {
    fs::write(
        path,
        samples
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<u8>>(),
    )
    .unwrap();
}

/// Index of the first captured frame inside `source`, then require every
/// later captured frame to follow it with no gap, repeat or reorder.
fn assert_contiguous(source: &[f32], captured: &[f32]) -> usize {
    let first = captured
        .as_chunks::<2>()
        .0
        .iter()
        .position(|f| *f != [0.0, 0.0])
        .expect("capture held only silence");
    let start = source
        .as_chunks::<2>()
        .0
        .iter()
        .position(|f| f[..] == captured[first * 2..first * 2 + 2])
        .expect("first captured frame not in the source");
    let got = &captured[first * 2..];
    let want = &source[start * 2..start * 2 + got.len()];
    assert_eq!(
        got, want,
        "captured frames are not contiguous source frames"
    );
    start
}

#[test]
fn capture_route_is_not_a_calibrated_route() {
    let cfg = config();
    let route = select(&cfg, Request::Capture).unwrap();
    assert_eq!(
        (route.name, route.input, route.output),
        ("sdl3-capture", "default", "none")
    );
    assert!(matches!(
        verify_loopback_endpoints(&cfg),
        Err(BackendError::UncalibratedEndpoints { .. })
    ));
    for bad in [
        AudioDeviceConfig {
            channels: 9,
            ..cfg.clone()
        },
        AudioDeviceConfig {
            sample_format: "i16".into(),
            ..cfg.clone()
        },
        AudioDeviceConfig {
            ring_capacity_frames: PLAYBACK_RING_MAX_BYTES / (2 * size_of::<f32>()) + 1,
            ..cfg.clone()
        },
        AudioDeviceConfig {
            buffer_frames: 4096,
            ..cfg
        },
    ] {
        assert_eq!(
            select(&bad, Request::Capture),
            Err(BackendError::InvalidCaptureProfile)
        );
    }
}

#[test]
fn dummy_enumeration_is_honest() {
    let case = "dummy_enumeration_is_honest";
    if !in_child(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    let inv = enumerate_devices().unwrap();
    assert_eq!(Sdl3Backend.name(), "sdl3");
    assert_eq!((inv.backend, inv.driver.as_str()), ("sdl3", "dummy"));
    assert!(inv.is_headless_driver());
    assert!(inv.compiled_drivers.iter().any(|d| d == "dummy"));
    assert!(inv.devices(DeviceDirection::Playback).count() >= 1);
    assert!(inv.devices(DeviceDirection::Recording).count() >= 1);
    for d in inv.devices.iter().chain(&inv.defaults) {
        assert!(
            d.sample_rate > 0 && d.channels > 0 && !d.name.is_empty(),
            "{d:?}"
        );
    }
    assert!(inv.defaults.iter().all(|d| !d.physical));
    println!("{inv:#?}");
}

#[test]
fn disk_capture_is_sample_exact_and_contiguous() {
    let case = "disk_capture_is_sample_exact_and_contiguous";
    if !in_child(case) {
        let dir = Scratch::new("disk");
        let input = dir.0.join("in.raw");
        write_raw(&input, &ramp(48_000));
        let status = child(case, "disk")
            .env("SDL_AUDIO_DISK_INPUT_FILE", &input)
            .env("SDL_AUDIO_DISK_OUTPUT_FILE", dir.0.join("unused.raw"))
            .env("SOURCE_FILE", &input)
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let source: Vec<f32> = fs::read(std::env::var("SOURCE_FILE").unwrap())
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    let cfg = config();
    let cap = Sdl3Backend.open_capture(&cfg).unwrap();
    assert_eq!(cap.backend().name, "sdl3-capture");
    assert!(cap.finish().is_err(), "finish before start must fail");
    let mut cap = Capture::open(&cfg).unwrap();
    cap.start().unwrap();
    let mut got = vec![0.0_f32; 9_000 * 2];
    // Odd-sized reads cross ring wraps and callback chunk boundaries.
    for chunk in got.chunks_mut(2 * 997) {
        cap.read_exact(chunk, timeout()).unwrap();
    }
    assert!(cap.read_exact(&mut [0.0; 3], timeout()).is_err());
    let ev = cap.finish().unwrap();
    assert_eq!(ev.driver, "disk");
    assert_eq!(ev.frames_read, 9_000);
    assert!(ev.callbacks > 1 && ev.first_callback_ns <= ev.last_callback_ns);
    assert!(ev.transport_continuity().is_clean(), "{ev:?}");
    let start = assert_contiguous(&source, &got);
    println!("disk capture matched 9000 frames from source frame {start}, {ev:?}");
}

#[test]
fn capture_ring_fault_injection() {
    let case = "capture_ring_fault_injection";
    if !in_child(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    // A stalled consumer: the smallest legal ring overflows within a few
    // callbacks and each rejected chunk is counted, never split.
    let cfg = AudioDeviceConfig {
        buffer_frames: 64,
        ring_capacity_frames: 128,
        ..config()
    };
    let mut cap = Capture::open(&cfg).unwrap();
    cap.start().unwrap();
    let wait = Instant::now();
    while cap.overflows() == 0 {
        assert!(wait.elapsed() < timeout(), "no overflow");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(cap.frames_dropped() > 0);
    cap.stop().unwrap();
    let before = cap.frames_dropped();
    // A consumer that asks for more than is queued gets a short read and one
    // counted underflow, and keeps whole frames.
    let mut big = vec![0.0_f32; 2 * 4096];
    let first = cap.read(&mut big).unwrap();
    assert!(first <= 128);
    assert!(cap.read(&mut big[..3]).unwrap() <= 1);
    let ev = cap.finish().unwrap();
    let faults = ev.transport_continuity().faults;
    assert!(
        faults.contains(&ContinuityFault::RingOverflow),
        "{faults:?}"
    );
    assert!(
        faults.contains(&ContinuityFault::RingUnderflow),
        "{faults:?}"
    );
    assert!(
        faults.contains(&ContinuityFault::FrameCountMismatch),
        "{faults:?}"
    );
    assert!(ev.ring_overflows > 0 && ev.frames_dropped > 0);
    assert_eq!(ev.frames_dropped, before);

    // A healthy consumer on the same driver stays clean.
    let mut cap = Capture::open(&config()).unwrap();
    cap.start().unwrap();
    let mut buf = vec![0.0_f32; 2 * 2048];
    cap.read_exact(&mut buf, timeout()).unwrap();
    let ev = cap.finish().unwrap();
    assert!(ev.transport_continuity().is_clean(), "{ev:?}");
    assert_eq!(ev.driver, "dummy");
}

#[test]
fn stopped_capture_keeps_only_its_pending_input_and_cannot_restart() {
    let case = "stopped_capture_keeps_only_its_pending_input_and_cannot_restart";
    if !in_child(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    let mut cap = Capture::open(&config()).unwrap();
    assert!(cap.stop().is_err());
    cap.start().unwrap();
    cap.start().unwrap();
    let wait = Instant::now();
    while cap.available_frames() == 0 {
        assert!(wait.elapsed() < timeout(), "no input");
        std::thread::sleep(Duration::from_millis(1));
    }
    cap.stop().unwrap();
    let pending = cap.available_frames();
    assert!(pending > 0);
    assert_eq!(cap.frames_captured(), pending as u64);
    cap.stop().unwrap();
    assert!(cap.start().is_err());
    let mut buf = vec![0_f32; 2 * pending];
    cap.read_exact(&mut buf, timeout()).unwrap();
    assert_eq!(cap.available_frames(), 0);
    assert!(cap.read_exact(&mut buf[..2], timeout()).is_err());
    let ev = cap.finish().unwrap();
    assert_eq!(ev.frames_read, pending as u64);
    assert_eq!(ev.frames_pending, 0);
    assert!(ev.transport_continuity().is_clean(), "{ev:?}");
}

#[test]
fn duplex_disk_round_trip_through_both_rings() {
    let case = "duplex_disk_round_trip_through_both_rings";
    if !in_child(case) {
        let dir = Scratch::new("duplex");
        let file = dir.0.join("loop.raw");
        let status = child(case, "disk")
            .env("SDL_AUDIO_DISK_OUTPUT_FILE", &file)
            .env("SDL_AUDIO_DISK_INPUT_FILE", &file)
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let cfg = config();
    let played = ramp(12_000);
    let mut out = Playback::open(&cfg).unwrap();
    // Prime while paused, then stream the rest as space frees up.
    let prime = out.writable_frames() * 2;
    out.write_paused(&played[..prime]).unwrap();
    assert_eq!(out.frames_written(), 0);
    out.start().unwrap();
    let mut sent = prime;
    let wait = Instant::now();
    while sent < played.len() {
        let n = (out.writable_frames() * 2).min(played.len() - sent);
        if n > 0 {
            out.write(&played[sent..sent + n]).unwrap();
            sent += n;
        } else {
            assert!(wait.elapsed() < timeout());
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    assert_eq!(out.underflows(), 0, "producer kept the ring fed");
    let ev = out.finish(timeout()).unwrap();
    assert_eq!(ev.frames_written, 12_000);
    assert!(ev.transport_continuity().is_clean(), "{ev:?}");

    // The disk driver now replays what playback wrote. Capture must return
    // the same frames, contiguous, after any leading device silence.
    let mut cap = Capture::open(&cfg).unwrap();
    cap.start().unwrap();
    let mut got = vec![0.0_f32; 2 * 8_000];
    cap.read_exact(&mut got, timeout()).unwrap();
    let ev = cap.finish().unwrap();
    assert!(ev.transport_continuity().is_clean(), "{ev:?}");
    let start = assert_contiguous(&played, &got);
    println!("duplex round trip matched from played frame {start}");
}

/// Real endpoints only when a PipeWire session is genuinely present.
#[test]
fn default_driver_inspect() {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    if !runtime.is_some_and(|d| d.join("pipewire-0").exists()) {
        println!("SKIP default_driver_inspect: no PipeWire session (XDG_RUNTIME_DIR/pipewire-0)");
        return;
    }
    let case = "default_driver_inspect";
    if !in_child(case) {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", case, "--nocapture"])
            .env("FORGE_SDL_AUDIO_TEST_CASE", case)
            .env_remove("SDL_AUDIO_DRIVER")
            .output()
            .unwrap();
        report(&out);
        assert!(out.status.success());
        return;
    }
    let inv = enumerate_devices().unwrap();
    println!("{inv:#?}");
    assert!(!inv.is_headless_driver(), "SDL fell back to {}", inv.driver);
    assert!(
        inv.devices(DeviceDirection::Playback).any(|d| d.physical),
        "no physical playback endpoint"
    );
}

fn report(out: &Output) {
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
}
