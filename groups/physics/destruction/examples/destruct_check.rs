//! Node 3.4 `destruct_check` runner verifying Voronoi fracture, handoff, joints, and deterministic wall settle.

use std::path::PathBuf;
use std::process;

use destruction::config::{DestructionConfig, find_broadsword_scratch_dir, write_scratch_artifact};
use destruction::handoff::{RigidWorldState, handoff_fracture_transactional};
use destruction::settle::simulate_and_verify_settle;
use destruction::voronoi::{Vec3, fracture_box_voronoi};

fn main() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = DestructionConfig::load_from_crate_dir(&crate_dir).unwrap_or_else(|e| {
        eprintln!("destruct_check: FAIL config error: {e}");
        process::exit(1);
    });
    let scratch = find_broadsword_scratch_dir(&crate_dir).unwrap_or_else(|e| {
        eprintln!("destruct_check: FAIL scratch error: {e}");
        process::exit(1);
    });

    let bmin = Vec3::new(-1.5, 0.02, -0.2);
    let bmax = Vec3::new(1.5, 2.02, 0.2);
    let seeds = vec![
        Vec3::new(-0.9, 0.5, -0.05),
        Vec3::new(0.0, 0.6, 0.06),
        Vec3::new(0.9, 0.55, -0.02),
        Vec3::new(-0.4, 1.5, 0.04),
        Vec3::new(0.6, 1.45, -0.04),
    ];
    let cells = fracture_box_voronoi(bmin, bmax, &seeds, cfg.density, &cfg).expect("voronoi");
    let mut world = RigidWorldState::new();
    let pid = world
        .spawn_box_body(bmin, bmax, Vec3::new(0.35, 0.0, 0.0), Vec3::ZERO, cfg.density)
        .unwrap();
    let cids = handoff_fracture_transactional(&mut world, pid, &cells, &cfg).unwrap();
    for (idx, &cid) in cids.iter().enumerate() {
        let s = if idx % 2 == 0 { 1.0 } else { -1.0 };
        world.bodies.get_mut(&cid).unwrap().vel.z += 0.65 * s;
        world.bodies.get_mut(&cid).unwrap().vel.x += 0.45 * ((idx as f64) - 2.0);
    }
    let tel = simulate_and_verify_settle(&mut world, &cfg).unwrap_or_else(|e| {
        eprintln!("destruct_check: FAIL settle: {e}");
        process::exit(1);
    });
    let report = format!(
        "run_id={}\nchunks={}\nsteps={}\ncontact_steps={}\nmax_obs_speed={:.6}\nmax_obs_ang={:.6}\nmax_obs_pen={:.6}\nmax_obs_drift={:.6}\n",
        cfg.run_id,
        tel.retain_count,
        tel.total_steps,
        tel.nonzero_contact_steps,
        tel.max_obs_speed,
        tel.max_obs_ang_speed,
        tel.max_obs_penetration,
        tel.max_obs_drift
    );
    let path = write_scratch_artifact(&scratch, &cfg.artifact_subdir, "settle_manifest.txt", report.as_bytes()).unwrap();
    println!(
        "DESTRUCTION_CHECK_OK run_id={} chunks={} max_speed={:.6} max_pen={:.6} manifest={}",
        cfg.run_id,
        tel.retain_count,
        tel.max_obs_speed,
        tel.max_obs_penetration,
        path.display()
    );
}
