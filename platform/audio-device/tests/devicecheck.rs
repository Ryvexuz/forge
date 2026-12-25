//! Runs the `devicecheck` example as a user would. Headless SDL drivers make
//! the live `inspect` and `latency` cases deterministic; the real default
//! driver is exercised only when a PipeWire session exists.
#![cfg(any(target_os = "linux", target_os = "windows"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn example() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            exe.ancestors()
                .find(|a| {
                    a.file_name()
                        .is_some_and(|n| n == "debug" || n == "release")
                })
                .and_then(Path::parent)
                .map(Path::to_path_buf)
        })
        .expect("locate the Cargo target directory");
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let path = target
        .join(profile)
        .join("examples")
        .join(format!("devicecheck{}", std::env::consts::EXE_SUFFIX));
    assert!(path.is_file(), "build examples first: {}", path.display());
    path
}

fn run(case: &str, driver: Option<&str>, env: &[(&str, &Path)]) -> (Output, String) {
    let mut cmd = Command::new(example());
    cmd.args(["--case", case])
        .env_remove("SDL_DYNAMIC_API")
        .env_remove("SDL3_DYNAMIC_API");
    match driver {
        Some(d) => cmd.env("SDL_AUDIO_DRIVER", d),
        None => cmd.env_remove("SDL_AUDIO_DRIVER"),
    };
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    println!("--- devicecheck --case {case} driver={driver:?}\n{text}");
    (out, text)
}

#[test]
fn inspect_reports_the_headless_driver_honestly() {
    let (out, text) = run("inspect", Some("dummy"), &[]);
    assert!(out.status.success());
    assert!(text.contains("inspect backend=sdl3 driver=dummy"));
    assert!(text.contains("inspect playback id="));
    assert!(text.contains("inspect recording id="));
    assert!(text.contains("inspect: PASS driver=dummy headless=true"));
    assert!(text.contains("hardware=0 calibrated=false"));
}

#[test]
fn inspect_lists_real_endpoints_when_a_session_exists() {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    if !runtime.is_some_and(|d| d.join("pipewire-0").exists()) {
        println!("SKIP: no PipeWire session (XDG_RUNTIME_DIR/pipewire-0), real devices absent");
        return;
    }
    let (out, text) = run("inspect", None, &[]);
    assert!(out.status.success());
    assert!(
        text.contains("headless=false"),
        "SDL used a headless driver"
    );
    assert!(
        !text.contains(" hardware=0 "),
        "no hardware endpoint listed"
    );
}

#[test]
fn latency_probe_measures_a_known_disk_loopback_then_stays_fail_closed() {
    // Seeded bursts identical to the probe's, 37 frames into every 100 ms slot.
    let cfg = audio_device::config::parse_config_str(include_str!("../broadsword.toml")).unwrap();
    let mut seq = cfg.probe_seed;
    let burst: Vec<f32> = (0..64)
        .map(|_| {
            seq = seq.wrapping_mul(6364136223846793005).wrapping_add(1);
            (if seq >> 63 == 0 {
                cfg.probe_level
            } else {
                -cfg.probe_level
            }) as f32
        })
        .collect();
    let slot = cfg.sample_rate as usize / 10;
    let mut frames = vec![0.0_f32; slot * 60];
    for k in 0..60 {
        frames[k * slot + 37..k * slot + 37 + burst.len()].copy_from_slice(&burst);
    }
    let dir = std::env::temp_dir().join(format!("forge-devicecheck-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    let input = dir.join("in.raw");
    let bytes: Vec<u8> = frames
        .iter()
        .flat_map(|v| [v.to_le_bytes(), v.to_le_bytes()].concat())
        .collect();
    fs::write(&input, bytes).unwrap();
    let output = dir.join("out.raw");
    let (out, text) = run(
        "latency",
        Some("disk"),
        &[
            ("SDL_AUDIO_DISK_INPUT_FILE", &input),
            ("SDL_AUDIO_DISK_OUTPUT_FILE", &output),
        ],
    );
    // The played stream reached SDL in full.
    let played = fs::metadata(&output).unwrap().len();
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "qualification must stay fail-closed"
    );
    assert!(text.contains("latency_probe: ok driver=disk detected=16/16 calibrated=false"));
    // 37 frames at 48 kHz, floored to whole nanoseconds.
    assert!(text.contains("min_ns=770833 median_ns=770833 max_ns=770833"));
    assert!(text.contains("latency: FAIL refusing live audio I/O"));
    assert!(played > 0);

    // With nothing on the input path the probe still runs but measures nothing.
    let (out, text) = run("latency", Some("dummy"), &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text.contains("latency_probe detected=0/16 physical_round_trip=unmeasured"));
    assert!(text.contains("latency_probe: ok driver=dummy"));
}

#[test]
fn soak_stays_fail_closed() {
    let (out, text) = run("soak", Some("dummy"), &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text.contains("soak: FAIL refusing live audio I/O"));
}
