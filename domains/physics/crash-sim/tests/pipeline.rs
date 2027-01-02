//! Stage 12: model the nose, run the car, render the steps, and export the video.

use crash_sim::pipeline::run;
use crash_sim::replay::{decode_mp4, Camera};
use crash_sim::vec3::Vec3;
use crash_sim::Config;
use std::process::Command;

mod staged_ffprobe;
use staged_ffprobe::staged_ffprobe;

fn camera() -> Camera {
    Camera::new(
        Vec3::new(0.0, 1.2, 8.0),
        Vec3::new(0.5, 1.2, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        64,
        64,
        50.0,
    )
    .unwrap()
}

fn cfg() -> Config {
    Config {
        duration: 0.01,
        dt: 0.001,
        substeps: 10,
        gravity: 0.0,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    }
}

#[test]
fn accent_pipeline_models_crashes_and_exports() {
    let ffprobe = staged_ffprobe();
    let report = run(
        "scenarios/validation_wall.bsn",
        cfg(),
        5,
        &camera(),
        10,
        0.05,
    )
    .expect("pipeline");
    assert!(report.mesh_text.starts_with("bsm 1\n"));
    assert!(
        (report.nose_m - 2.153).abs() < 1.0e-3,
        "nose {}",
        report.nose_m
    );
    assert!(!report.nose_nodes.is_empty());
    for &i in &report.nose_nodes {
        let x = report.start_positions[i].x;
        assert!(
            (x - report.nose_m).abs() < 1.0e-9,
            "sim node {i} starts at {x}, not the edited nose {}",
            report.nose_m
        );
        // The nose is built on the barrier. Restitution 0 holds a node that
        // starts there, so dx can be 0. It must not pass through the wall.
        assert!(
            report.end_positions[i].x <= x + 1.0e-6,
            "nose node {i} went through the wall: {x} -> {}",
            report.end_positions[i].x
        );
        assert!(report.end_positions[i].x.is_finite());
    }
    let filmed = camera()
        .render(&report.start_positions)
        .expect("render the sim nodes");
    assert_eq!(
        report.frames[0], filmed,
        "the first frame is not the sim nodes"
    );
    let mut without_nose = report.start_positions.clone();
    for &i in report.nose_nodes.iter().rev() {
        without_nose.remove(i);
    }
    let bare = camera().render(&without_nose).unwrap();
    assert_ne!(
        report.frames[0], bare,
        "removing the nose nodes did not change the frame"
    );
    assert_eq!(report.frames.len(), 6);
    assert_eq!(&report.mp4[4..8], b"ftyp");
    let (y0, y1) = report.min_y_m;
    let (x0, x1) = report.max_x_m;
    assert!((y0 - 0.550).abs() < 1.0e-3, "min_y start {y0}");
    assert!((y1 - 0.550).abs() < 1.0e-3, "min_y end {y1}");
    // The nose is the max-x and the barrier holds it, so max_x can stay put.
    // Some node behind it has to move, or the sim did not step the body.
    let moved = report
        .start_positions
        .iter()
        .zip(&report.end_positions)
        .any(|(a, b)| (a.x - b.x).abs() > 1.0e-4);
    assert!(moved, "no node moved in x: max_x {x0} -> {x1}");
    assert!(
        report.model_ms >= 0.0
            && report.sim_ms >= 0.0
            && report.render_ms >= 0.0
            && report.encode_ms > 0.0
    );

    let path = std::env::temp_dir().join(format!("crash-sim-pipeline-{}.mp4", std::process::id()));
    std::fs::write(&path, &report.mp4).unwrap();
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
    assert_eq!(lines.next(), Some("h264"));
    assert_eq!(lines.next(), Some("64"));
    assert_eq!(lines.next(), Some("64"));
    assert_eq!(lines.next(), Some("6"));

    let decoded = decode_mp4(&report.mp4, 64, 64).unwrap();
    assert_eq!(decoded.len(), 6);
    let brightest = decoded[0].iter().copied().max().unwrap_or(0);
    assert!(
        brightest > 32,
        "decoded frame is blank, brightest {brightest}"
    );
}
