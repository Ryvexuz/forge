use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use rigging_tools::{
    default_biped_mesh_vertices, default_biped_skeleton, verify_authored_walk, RigProject,
    RiggingConfig, SkinWeightTable, WalkClip,
};

fn main() -> ExitCode {
    let interactive = env::args().any(|a| a == "--interactive");
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = RiggingConfig::load_from_crate_dir(&crate_dir).expect("load config");
    let skel = default_biped_skeleton();
    let verts = default_biped_mesh_vertices(&skel);
    let weights = SkinWeightTable::bind_by_distance(&skel, &verts, cfg.max_vertices).expect("bind weights");
    let clip = WalkClip::authored_biped_walk(cfg.walk_period_sec);
    let report = verify_authored_walk(&skel, &weights, &clip, &cfg, 0.0).expect("walk verify");

    let proj = RigProject { skeleton: skel, weights, clip };
    let out_dir = crate_dir
        .join("..")
        .join("..")
        .join("..")
        .join("..")
        .join("scratch")
        .join(&cfg.artifact_subdir);
    fs::create_dir_all(&out_dir).expect("mkdir scratch");
    fs::write(out_dir.join("biped_walk.rigproj"), proj.to_canonical_string()).expect("write rigproj");

    if interactive {
        eprintln!(
            "rig_biped: FAIL --interactive requires live desktop viewport session (headless walk verified: drift={:.6}, clearance={:.4})",
            report.max_foot_drift, report.max_swing_clearance
        );
        return ExitCode::from(1);
    }

    println!(
        "rig_biped: cpu_ok bones={} verts={} steps={} drift={:.6} clearance={:.4} loop_jump={:.6}",
        proj.skeleton.bones.len(),
        proj.weights.vertex_count,
        report.steps,
        report.max_foot_drift,
        report.max_swing_clearance,
        report.max_loop_deriv_jump
    );
    ExitCode::SUCCESS
}
