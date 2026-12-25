#![cfg(any(target_os = "linux", target_os = "windows"))]

use audio_device::backend::{
    BackendError, PLAYBACK_RING_MAX_BYTES, Playback, Request, select, verify_loopback_endpoints,
};
use audio_device::config::{AudioDeviceConfig, parse_config_str};
use audio_device::continuity::ContinuityFault;
use std::fs;
use std::process::Command;
use std::time::Duration;

fn config() -> AudioDeviceConfig {
    parse_config_str(include_str!("../broadsword.toml")).unwrap()
}

#[test]
fn playback_is_not_a_calibrated_route() {
    let mut cfg = config();
    let route = select(&cfg, Request::Playback).unwrap();
    assert_eq!(
        (route.name, route.input, route.output),
        ("sdl3-playback", "none", "default")
    );
    assert!(matches!(
        verify_loopback_endpoints(&cfg),
        Err(BackendError::UncalibratedEndpoints { .. })
    ));
    cfg.backend = route.name.into();
    assert!(verify_loopback_endpoints(&cfg).is_err());
    // Playback ring size is bounded by PLAYBACK_RING_MAX_BYTES, not capture_max_bytes.
    let small_capture = AudioDeviceConfig {
        capture_max_bytes: 4,
        ..cfg.clone()
    };
    assert!(select(&small_capture, Request::Playback).is_ok());
    for bad in [
        AudioDeviceConfig {
            channels: 0,
            ..cfg.clone()
        },
        AudioDeviceConfig {
            sample_rate: u32::MAX,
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
            ring_capacity_frames: usize::MAX,
            ..cfg
        },
    ] {
        assert_eq!(
            select(&bad, Request::Playback),
            Err(BackendError::InvalidPlaybackProfile)
        );
    }
}

// Isolate SDL's process-global driver selection without mutating libtest's
// environment or ever probing the runner's default audio device.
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

#[test]
fn disk_samples() {
    let case = "disk_samples";
    if std::env::var("FORGE_SDL_AUDIO_TEST_CASE").as_deref() != Ok(case) {
        let dir = std::env::temp_dir().join(format!("forge-audio-disk-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("out.raw");
        let status = child(case, "disk")
            .env("SDL_AUDIO_DISK_OUTPUT_FILE", &file)
            .status()
            .unwrap();
        assert!(status.success());
        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
        return;
    }
    assert_eq!(std::env::var("SDL_AUDIO_DRIVER").unwrap(), "disk");
    let cfg = config();
    let mut out = Playback::open(&cfg).unwrap();
    let samples: Vec<f32> = (1..=6002)
        .map(|i| if i % 2 == 0 { -(i as f32) } else { i as f32 })
        .map(|v| v / 8192.0)
        .collect();
    assert!(out.write(&[0.0]).is_err());
    assert!(out.write(&[f32::NAN, 0.0]).is_err());
    out.write(&samples).unwrap();
    let ev = out
        .finish(Duration::from_secs(cfg.test_timeout_seconds))
        .unwrap();
    assert_eq!(ev.driver, "disk");
    assert_eq!(ev.frames_written, 3001);
    assert!(ev.callbacks > 1 && ev.first_callback_ns < ev.last_callback_ns);
    assert!(ev.transport_continuity().is_clean(), "{ev:?}");
    let raw = fs::read(std::env::var_os("SDL_AUDIO_DISK_OUTPUT_FILE").unwrap()).unwrap();
    // Device startup and shutdown may contribute whole silent frames.
    // Every byte in between must match, including the partial last block.
    let (frames, partial) = raw.as_chunks::<8>();
    assert!(partial.is_empty());
    let start = frames.iter().position(|frame| *frame != [0; 8]).unwrap() * 8;
    let bytes: Vec<_> = samples.iter().flat_map(|v| v.to_ne_bytes()).collect();
    assert_eq!(&raw[start..start + bytes.len()], bytes);
    assert!(raw[start + bytes.len()..].iter().all(|&byte| byte == 0));
    println!("disk matched {} bytes sample-exactly, {ev:?}", bytes.len());
}

#[test]
fn dummy_pcm_and_overflow() {
    let case = "dummy_pcm_and_overflow";
    if std::env::var("FORGE_SDL_AUDIO_TEST_CASE").as_deref() != Ok(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    assert_eq!(std::env::var("SDL_AUDIO_DRIVER").unwrap(), "dummy");
    let cfg = config();
    let mut out = Playback::try_open(44_100, 2).unwrap();
    assert!(
        out.write(&vec![0.25; cfg.ring_capacity_frames * 2 + 2])
            .is_err()
    );
    assert_eq!(out.writable_frames(), cfg.ring_capacity_frames);
    assert!(out.write_pcm16(&[i16::MIN, i16::MAX].repeat(735 * 4)));
    let ev = out
        .finish(Duration::from_secs(cfg.test_timeout_seconds))
        .unwrap();
    assert_eq!(ev.driver, "dummy");
    assert_eq!((ev.frames_submitted, ev.frames_written), (2940, 2940));
    assert_eq!(
        ev.transport_continuity().faults,
        [ContinuityFault::RingOverflow]
    );
    // Deliberately offer less than one callback quantum. Wait for SDL to
    // consume it before declaring end-of-stream, without guessing its timing.
    let mut starved = Playback::open(&cfg).unwrap();
    starved.write(&[0.25, -0.25]).unwrap();
    let wait = std::time::Instant::now();
    let timeout = Duration::from_secs(cfg.test_timeout_seconds);
    while starved.writable_frames() != cfg.ring_capacity_frames {
        assert!(wait.elapsed() < timeout);
        std::thread::sleep(Duration::from_millis(1));
    }
    let ev = starved.finish(timeout).unwrap();
    assert_eq!(ev.frames_written, 1);
    assert_eq!(
        ev.transport_continuity().faults,
        [ContinuityFault::RingUnderflow]
    );

    let mut again = Playback::open(&cfg).unwrap();
    again.write(&[0.25; 2048]).unwrap();
    drop(again);

    // Verify process-wide SDL3 retention stays cleanly reusable across drop + reopen.
    let mut reopened = Playback::open(&cfg).unwrap();
    reopened.write(&[0.125; 1024]).unwrap();
    let ev = reopened.finish(timeout).unwrap();
    assert_eq!(ev.driver, "dummy");
    assert_eq!((ev.frames_submitted, ev.frames_written), (512, 512));
    assert!(ev.transport_continuity().is_clean(), "{ev:?}");
}

#[test]
fn confined_sdk() {
    let case = "confined_sdk";
    if std::env::var("FORGE_SDL_AUDIO_TEST_CASE").as_deref() == Ok(case) {
        let expected = std::env::var("EXPECTED_AUDIO_ERROR").unwrap();
        // Repeat twice to prove failed confined loads are never cached.
        for _ in 0..2 {
            let error = Playback::open(&config())
                .err()
                .expect("untrusted SDK accepted");
            assert!(error.contains(&expected), "{error}");
        }
        return;
    }
    let empty_sdk =
        std::env::temp_dir().join(format!("forge-audio-empty-sdk-{}", std::process::id()));
    let _ = fs::remove_dir_all(&empty_sdk);
    fs::create_dir(&empty_sdk).unwrap();
    assert!(
        child(case, "dummy")
            .env_remove("FORGE_SDL3_DIR")
            .env("BROADSWORD_SDK_PREFIX", &empty_sdk)
            .env("FORGE_NATIVE_ROOT", &empty_sdk)
            .env("EXPECTED_AUDIO_ERROR", "set FORGE_SDL3_DIR")
            .status()
            .unwrap()
            .success()
    );
    fs::remove_dir(&empty_sdk).unwrap();
    let dir = std::env::temp_dir().join(format!("forge-audio-links-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    #[cfg(target_os = "linux")]
    let link = {
        let link = dir.join("libSDL3.so.0");
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &link).unwrap();
        assert!(
            child(case, "dummy")
                .env("FORGE_SDL3_DIR", dir.as_os_str())
                .env("SDL_DYNAMIC_API", "")
                .env("EXPECTED_AUDIO_ERROR", "outside FORGE_SDL3_DIR")
                .status()
                .unwrap()
                .success()
        );
        link
    };
    for (path, key, redirect, message) in [
        (
            dir.as_os_str(),
            "SDL_DYNAMIC_API",
            "other.so",
            "unset SDL_DYNAMIC_API",
        ),
        (
            dir.as_os_str(),
            "SDL3_DYNAMIC_API",
            "other.so",
            "unset SDL3_DYNAMIC_API",
        ),
        (
            std::ffi::OsStr::new("."),
            "SDL_DYNAMIC_API",
            "",
            "absolute SDK",
        ),
    ] {
        assert!(
            child(case, "dummy")
                .env("FORGE_SDL3_DIR", path)
                .env(key, redirect)
                .env("EXPECTED_AUDIO_ERROR", message)
                .status()
                .unwrap()
                .success()
        );
    }
    #[cfg(target_os = "linux")]
    fs::remove_file(link).unwrap();
    fs::remove_dir(dir).unwrap();
}
