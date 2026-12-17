//! GAP3-01: lossless FFV1/Matroska replay path through `mediaio::pipeline` and in-process
//! container probing (no `ffprobe` on `PATH`).

use crash_sim_core::vec3::Vec3;
use crash_sim_io::replay::{
    Camera, VideoContainerProbe, decode_video_auto, decode_video_auto_with_limits, encode_ffv1_mkv,
    probe_video_container,
};
use mediaio::limits::DecodeLimits;

/// Deterministic xorshift RGB24 frames that use the full 0..=255 range in every channel.
fn noisy_frames(width: u32, height: u32, count: usize, seed: u32) -> Vec<Vec<u8>> {
    let mut state = seed.max(1);
    (0..count)
        .map(|f| {
            (0..width as usize * height as usize * 3)
                .map(|i| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    // Mix a gradient in so frames differ structurally, not just in noise.
                    (state as usize ^ (i + f * 7)) as u8
                })
                .collect()
        })
        .collect()
}

fn max_abs_error(a: &[Vec<u8>], b: &[Vec<u8>]) -> u8 {
    a.iter()
        .zip(b)
        .flat_map(|(x, y)| x.iter().zip(y).map(|(p, q)| p.abs_diff(*q)))
        .max()
        .unwrap_or(0)
}

fn round_trip(width: u32, height: u32, frames: &[Vec<u8>]) {
    let mkv = encode_ffv1_mkv(frames, width, height, 24).expect("encode FFV1 replay");
    assert_eq!(
        &mkv[..4],
        &[0x1A, 0x45, 0xDF, 0xA3],
        "not an EBML/Matroska stream"
    );

    let probe: VideoContainerProbe = probe_video_container(&mkv).expect("probe in-process");
    assert!(probe.format_name.contains("matroska"), "{probe:?}");
    assert_eq!(probe.codec, "ffv1");
    let even = |v: u32| v + (v & 1);
    assert_eq!((probe.width, probe.height), (even(width), even(height * 3)));
    assert_eq!(probe.frame_count, frames.len() as u64);

    let decoded = decode_video_auto(&mkv, width, height).expect("decode FFV1 replay");
    assert_eq!(decoded.len(), frames.len());
    assert_eq!(
        max_abs_error(frames, &decoded),
        0,
        "pixel error after round trip"
    );
    assert!(decoded == frames);
}

#[test]
fn ffv1_mkv_round_trips_rgb24_losslessly() {
    round_trip(64, 48, &noisy_frames(64, 48, 6, 0x9E37_79B9));
}

#[test]
fn ffv1_mkv_round_trips_odd_dimensions() {
    round_trip(33, 17, &noisy_frames(33, 17, 3, 7));
}

#[test]
fn ffv1_mkv_round_trips_rendered_replay_frames() {
    let cam = Camera::new(
        Vec3::new(0.0, 0.0, 10.0),
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        96,
        64,
        45.0,
    )
    .unwrap();
    let frames: Vec<Vec<u8>> = (0..5)
        .map(|f| {
            let t = f as f64 * 0.3;
            let pts: Vec<Vec3> = (0..20)
                .map(|i| Vec3::new((i as f64 * 0.4 - 4.0) + t, (i as f64 * 0.7 + t).sin(), 0.0))
                .collect();
            cam.render(&pts).unwrap()
        })
        .collect();
    assert!(
        frames.iter().all(|f| f.iter().any(|&b| b != 0)),
        "rendered frames are blank"
    );
    round_trip(96, 64, &frames);
}

#[test]
fn ffv1_replay_rejects_bad_input() {
    let good = noisy_frames(8, 8, 1, 3);
    assert!(encode_ffv1_mkv(&[], 8, 8, 24).is_err());
    assert!(encode_ffv1_mkv(&good, 8, 8, 0).is_err());
    assert!(encode_ffv1_mkv(&good, 0, 8, 24).is_err());
    assert!(encode_ffv1_mkv(&[vec![0; 10]], 8, 8, 24).is_err());

    let mkv = encode_ffv1_mkv(&good, 8, 8, 24).unwrap();
    assert!(decode_video_auto(&mkv, 0, 8).is_err());
    // Size mismatch is reported, never silently reinterpreted.
    assert!(decode_video_auto(&mkv, 8, 4).is_err());
    assert!(decode_video_auto(&[], 8, 8).is_err());
    assert!(decode_video_auto(b"definitely not a media container", 8, 8).is_err());
    assert!(probe_video_container(b"garbage bytes").is_err());
    assert!(probe_video_container(&[]).is_err());
}

/// Re-runs the round trip in a child process whose `PATH` holds no executables at all, proving
/// probe/encode/decode never shell out to `ffprobe`/`ffmpeg`.
#[cfg(unix)]
#[test]
fn ffv1_replay_needs_no_ffprobe_on_path() {
    let empty = std::env::temp_dir().join(format!(
        "crash-sim-io-empty-path-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&empty).unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "ffv1_mkv_round_trips_rgb24_losslessly",
            "--exact",
            "--test-threads=1",
        ])
        .env("PATH", &empty)
        .output()
        .expect("spawn test binary");
    let _ = std::fs::remove_dir_all(&empty);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "round trip failed with an empty PATH:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("1 passed"),
        "child did not run the round trip:\n{stdout}"
    );
}

/// Cumulative decoded RGB24 output is capped at `DecodeLimits::max_bytes`.
#[test]
fn decode_video_auto_caps_cumulative_output_bytes() {
    // Flat frames compress far below their decoded size, like a hostile many-cheap-frames file.
    let (w, h) = (64_u32, 48_u32);
    let frame_bytes = (w * h * 3) as usize;
    let frames: Vec<Vec<u8>> = (0..6_u8).map(|i| vec![i * 40; frame_bytes]).collect();
    let mkv = encode_ffv1_mkv(&frames, w, h, 24).expect("encode");

    let mut limits = DecodeLimits::standard_4k();
    limits.max_bytes = frame_bytes * 6;
    assert!(
        limits.max_bytes >= mkv.len(),
        "fixture must fit the input cap"
    );
    let all = decode_video_auto_with_limits(&mkv, w, h, &limits).expect("exactly at the cap");
    assert!(all == frames);

    limits.max_bytes = frame_bytes * 6 - 1;
    assert!(limits.max_bytes >= mkv.len());
    let err = decode_video_auto_with_limits(&mkv, w, h, &limits).expect_err("over the cap");
    assert!(err.contains("max_bytes"), "{err}");
}

/// Input larger than `DecodeLimits::max_bytes` is refused before anything is written to disk.
#[test]
fn decode_video_auto_rejects_oversized_input_before_temp_write() {
    let (w, h) = (32_u32, 16_u32);
    let mkv = encode_ffv1_mkv(&noisy_frames(w, h, 2, 5), w, h, 24).expect("encode");
    let mut limits = DecodeLimits::standard_4k();
    limits.max_bytes = mkv.len() - 1;
    let err = decode_video_auto_with_limits(&mkv, w, h, &limits).expect_err("oversized input");
    assert!(err.contains("video byte stream"), "{err}");
}
