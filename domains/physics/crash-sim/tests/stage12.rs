//! Stage 12: the pipeline command, and the yield/settle speedup leaving the same numbers.

use crash_sim::format::parse;
use crash_sim::max_strain_unbroken;
use crash_sim::{Config, Sim};
use std::process::Command;

fn crash_sim_bin() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("CARGO_BIN_EXE_crash-sim") {
        return std::path::PathBuf::from(p);
    }
    let exe = std::env::current_exe().expect("current_exe");
    let name = format!("crash-sim{}", std::env::consts::EXE_SUFFIX);
    let dir = exe.parent().and_then(|p| p.parent()).expect("target dir");
    dir.join(name)
}

#[test]
fn pipeline_command_writes_the_mesh_and_the_video() {
    let out = std::env::temp_dir().join(format!("crash-sim-stage12-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let run = Command::new(crash_sim_bin())
        .args([
            "pipeline",
            "--body",
            "scenarios/validation_wall.bsn",
            "--out",
            out.to_str().unwrap(),
            "--steps",
            "2",
            "--extrude",
            "0.05",
            "--fps",
            "10",
            "--dt",
            "0.001",
            "--substeps",
            "10",
            "--gravity",
            "0",
        ])
        .output()
        .expect("pipeline");
    assert!(
        run.status.success(),
        "stderr {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let text = String::from_utf8(run.stdout).unwrap();
    assert!(text.contains("model_ms="), "{text}");
    assert!(text.contains("sim_ms="), "{text}");
    assert!(text.contains("encode_ms="), "{text}");
    assert!(text.contains("frames=3"), "{text}");
    let mesh = std::fs::read_to_string(out.join("skin.bsm")).unwrap();
    assert!(mesh.starts_with("bsm 1\n"), "{mesh}");
    let mp4 = std::fs::read(out.join("crash.mp4")).unwrap();
    assert_eq!(&mp4[4..8], b"ftyp");
    let _ = std::fs::remove_dir_all(&out);

    let bad = Command::new(crash_sim_bin())
        .args(["pipeline", "--steps", "1"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    let err = String::from_utf8_lossy(&bad.stderr);
    assert!(err.contains("--body is required"), "{err}");
}

#[test]
fn repeated_car_run_matches_and_strain_matches_the_old_fold() {
    let text = std::fs::read_to_string("scenarios/pad_and_wall.bsn").unwrap();
    let body = parse(&text).unwrap();
    let cfg = Config {
        duration: 0.05,
        dt: 0.01,
        substeps: 10,
        gravity: 9.81,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    };
    let mut a = Sim::from_car(cfg.clone(), &body).unwrap();
    let mut b = Sim::from_car(cfg, &body).unwrap();
    for _ in 0..5 {
        a.advance();
        b.advance();
        let (energy, strain) = a.total_energy_and_strain();
        assert_eq!(energy.to_bits(), a.total_energy().to_bits());
        assert_eq!(
            strain.to_bits(),
            max_strain_unbroken(&a.beams, &a.pos, &a.broken).to_bits()
        );
        for (p, q) in a.pos.iter().zip(&b.pos) {
            assert_eq!(p.x.to_bits(), q.x.to_bits());
            assert_eq!(p.y.to_bits(), q.y.to_bits());
            assert_eq!(p.z.to_bits(), q.z.to_bits());
        }
        for (beam_a, beam_b) in a.beams.iter().zip(&b.beams) {
            assert_eq!(beam_a.rest.to_bits(), beam_b.rest.to_bits());
        }
    }
}
