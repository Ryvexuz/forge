//! Stage 9: record a crash, play it from two cameras, and export an MP4 with FFmpeg.

use crash_sim::replay::{decode_mp4, encode_mp4, parse_replay, write_replay, Camera, Replay};
use crash_sim::vec3::Vec3;
use crash_sim::{Config, Sim};
use std::process::Command;

mod staged_ffprobe;
use staged_ffprobe::staged_ffprobe;

fn cam(eye: Vec3) -> Camera {
    Camera::new(eye, Vec3::ZERO, Vec3::new(0.0, 1.0, 0.0), 64, 64, 60.0).unwrap()
}

#[test]
fn two_cameras_see_the_same_replay_differently() {
    let point = Vec3::new(1.0, 0.0, 0.0);
    let along_z = cam(Vec3::new(0.0, 0.0, 5.0));
    let along_x = cam(Vec3::new(5.0, 0.0, 0.0));
    let pz = along_z.project(point).unwrap().unwrap();
    let px = along_x.project(point).unwrap().unwrap();
    assert!(
        (pz.0 - px.0).abs() > 5.0 || (pz.1 - px.1).abs() > 5.0,
        "cameras agree: {pz:?} and {px:?}"
    );
    // Looking along -z, the point is to the right of centre.
    assert!(pz.0 > 40.0, "expected the point on the right, got {pz:?}");
    // Looking along -x from +x, the point sits on the optical axis.
    assert!((px.0 - 31.5).abs() < 1.0e-6, "on-axis x {px:?}");
    assert!((px.1 - 31.5).abs() < 1.0e-6, "on-axis y {px:?}");

    let frame = along_z.render(&[point]).unwrap();
    let x = pz.0.round() as usize;
    let y = pz.1.round() as usize;
    let i = (y * 64 + x) * 3;
    assert_eq!(&frame[i..i + 3], &[255, 255, 255]);
    assert_eq!(&frame[0..3], &[0, 0, 0], "the corner is background");
}

#[test]
fn a_cube_fall_records_and_reloads() {
    let mut sim = Sim::new(Config::default());
    let start = sim.pos.clone();
    let mut replay = Replay::new(sim.cfg.dt).unwrap();
    replay.push(&start).unwrap();
    for _ in 0..4 {
        sim.advance();
        replay.push(&sim.pos).unwrap();
    }
    assert_eq!(replay.frames.len(), 5);
    assert_eq!(replay.frame(0).unwrap(), start.as_slice());
    let drop = replay.frame(0).unwrap()[0].y - replay.frame(4).unwrap()[0].y;
    assert!(drop > 0.005, "the cube did not fall: {drop} m");
    let text = write_replay(&replay);
    assert_eq!(write_replay(&parse_replay(&text).unwrap()), text);
    assert!(parse_replay("rpl 1\n").is_err());
}

#[test]
fn ffmpeg_exports_an_h264_mp4_of_the_replay() {
    let ffprobe = staged_ffprobe();
    let camera = cam(Vec3::new(0.0, 0.0, 5.0));
    let point = Vec3::new(1.0, 0.0, 0.0);
    let frame = camera.render(&[point]).unwrap();
    let (px, py) = camera.project(point).unwrap().unwrap();
    let frames = vec![frame.clone(), frame.clone(), frame.clone(), frame];
    let mp4 = encode_mp4(&frames, 64, 64, 10).expect("encode");
    assert_eq!(&mp4[4..8], b"ftyp");

    let path = std::env::temp_dir().join(format!("crash-sim-replay-{}.mp4", std::process::id()));
    std::fs::write(&path, &mp4).unwrap();
    let probe = Command::new(&ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,width,height,nb_frames",
            "-of",
            "default=nw=1:nk=1",
            path.to_str().unwrap(),
        ])
        .output()
        .expect("run the staged ffprobe");
    let _ = std::fs::remove_file(&path);
    assert!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let info = String::from_utf8(probe.stdout).unwrap();
    let mut lines = info.lines();
    let codec = lines.next().unwrap_or("");
    let width = lines.next().unwrap_or("");
    let height = lines.next().unwrap_or("");
    let count = lines.next().unwrap_or("");
    eprintln!(
        "mp4 codec={codec} size={width}x{height} frames={count} bytes={}",
        mp4.len()
    );
    assert_eq!(codec, "h264");
    assert_eq!(width, "64");
    assert_eq!(height, "64");
    assert_eq!(count, "4");

    let decoded = decode_mp4(&mp4, 64, 64).expect("decode");
    assert_eq!(decoded.len(), 4);
    let x = px.round() as usize;
    let y = py.round() as usize;
    let mut brightest = 0u8;
    for dy in 0..3 {
        for dx in 0..3 {
            let xx = x as i32 + dx - 1;
            let yy = y as i32 + dy - 1;
            if xx < 0 || yy < 0 || xx >= 64 || yy >= 64 {
                continue;
            }
            let i = (yy as usize * 64 + xx as usize) * 3;
            brightest = brightest.max(decoded[0][i]);
        }
    }
    assert!(
        brightest > 32,
        "the encoded frame lost the point at ({px:.1}, {py:.1}), brightest {brightest}"
    );
}

#[test]
fn empty_and_bad_video_are_refused() {
    assert!(encode_mp4(&[], 64, 64, 10).is_err());
    assert!(encode_mp4(&[vec![0; 9]], 64, 64, 10).is_err());
    assert!(Camera::new(
        Vec3::ZERO,
        Vec3::ZERO,
        Vec3::new(0.0, 1.0, 0.0),
        64,
        64,
        60.0
    )
    .is_err());
}
