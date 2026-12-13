use std::path::PathBuf;

use destruction::config::{ConfigError, DestructionConfig};
use destruction::handoff::{HandoffError, RigidWorldState, handoff_fracture_transactional};
use destruction::joints::{add_weld_joint, connected_components, evaluate_joint_failures};
use destruction::settle::{simulate_and_verify_settle, step_world};
use destruction::voronoi::{Vec3, VoronoiError, fracture_box_voronoi};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn destruction_fixture_contract() {
    let cfg = DestructionConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert_eq!(
        DestructionConfig::from_bytes(b""),
        Err(ConfigError::EmptyOrOversized)
    );
    assert_eq!(
        DestructionConfig::from_bytes(b"destruct34_max_seeds = 4\rnext = 1\n"),
        Err(ConfigError::BareCr)
    );
    let raw = std::fs::read_to_string(crate_dir().join("broadsword.toml")).unwrap();
    assert!(matches!(
        DestructionConfig::from_bytes(format!("{raw}destruct34_max_seeds = 4\n").as_bytes()),
        Err(ConfigError::DuplicateKey(_))
    ));
    assert!(matches!(
        DestructionConfig::from_bytes(raw.replace("\"1e-9\"", "\"NaN\"").as_bytes()),
        Err(ConfigError::InvalidValue(_))
    ));
    assert_eq!(
        fracture_box_voronoi(
            Vec3::ZERO,
            Vec3::new(2.0, 2.0, 1.0),
            &[Vec3::new(0.5, 0.5, 0.5), Vec3::new(0.5, 0.5, 0.5)],
            cfg.density,
            &cfg,
        ),
        Err(VoronoiError::DuplicateSeeds)
    );
}

#[test]
fn destruction_voronoi_partition() {
    let cfg = DestructionConfig::load_from_crate_dir(&crate_dir()).unwrap();
    // Translated convex wall slab `[10..14, 1..4, 2..2.5]` with asymmetric oblique 3D seeds:
    let bmin = Vec3::new(10.0, 1.0, 2.0);
    let bmax = Vec3::new(14.0, 4.0, 2.5);
    let seeds = vec![
        Vec3::new(10.7, 1.5, 2.12),
        Vec3::new(12.2, 1.9, 2.38),
        Vec3::new(13.5, 1.4, 2.25),
        Vec3::new(11.1, 3.2, 2.35),
        Vec3::new(12.8, 3.5, 2.15),
        Vec3::new(13.6, 2.9, 2.40),
    ];
    let cells = fracture_box_voronoi(bmin, bmax, &seeds, cfg.density, &cfg).unwrap();
    assert_eq!(cells.len(), seeds.len());

    let ext = bmax - bmin;
    let ref_vol = ext.x * ext.y * ext.z;
    let ref_mass = ref_vol * cfg.density;
    let ref_com = (bmin + bmax) * 0.5;
    let ref_ixx = ref_mass * (ext.y * ext.y + ext.z * ext.z) / 12.0;
    let ref_iyy = ref_mass * (ext.x * ext.x + ext.z * ext.z) / 12.0;
    let ref_izz = ref_mass * (ext.x * ext.x + ext.y * ext.y) / 12.0;

    let mut tot_vol = 0.0_f64;
    let mut tot_mass = 0.0_f64;
    let mut mr = Vec3::ZERO;
    let mut i_par = [0.0_f64; 3];
    for c in &cells {
        assert!(c.volume > 0.0 && !c.faces.is_empty());
        // All vertices remain inside parent wall bounds within tolerance:
        for &v in &c.vertices {
            assert!(v.x >= bmin.x - 1e-8 && v.x <= bmax.x + 1e-8);
            assert!(v.y >= bmin.y - 1e-8 && v.y <= bmax.y + 1e-8);
            assert!(v.z >= bmin.z - 1e-8 && v.z <= bmax.z + 1e-8);
        }
        tot_vol += c.volume;
        tot_mass += c.mass;
        mr = mr + c.com * c.mass;
    }
    let com = mr * (1.0 / tot_mass);
    for c in &cells {
        let d = c.com - com;
        i_par[0] += c.inertia_sym[0] + c.mass * (d.y * d.y + d.z * d.z);
        i_par[1] += c.inertia_sym[1] + c.mass * (d.x * d.x + d.z * d.z);
        i_par[2] += c.inertia_sym[2] + c.mass * (d.x * d.x + d.y * d.y);
    }

    assert!((tot_vol - ref_vol).abs() / ref_vol <= cfg.reference_error);
    assert!((tot_mass - ref_mass).abs() / ref_mass <= cfg.reference_error);
    assert!((com - ref_com).length() / 4.0 <= cfg.reference_error);
    assert!((i_par[0] - ref_ixx).abs() / ref_ixx <= cfg.reference_error);
    assert!((i_par[1] - ref_iyy).abs() / ref_iyy <= cfg.reference_error);
    assert!((i_par[2] - ref_izz).abs() / ref_izz <= cfg.reference_error);
}

#[test]
fn destruction_handoff_conserves_state() {
    let cfg = DestructionConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let bmin = Vec3::new(-2.0, 1.0, -0.25);
    let bmax = Vec3::new(2.0, 4.0, 0.25);
    let seeds = vec![
        Vec3::new(-1.1, 1.6, -0.05),
        Vec3::new(0.1, 2.3, 0.08),
        Vec3::new(1.3, 1.7, -0.02),
        Vec3::new(-0.5, 3.4, 0.05),
    ];
    let cells = fracture_box_voronoi(bmin, bmax, &seeds, cfg.density, &cfg).unwrap();

    let mut world = RigidWorldState::new();
    let parent_id = world
        .spawn_box_body(bmin, bmax, Vec3::new(2.5, -1.2, 0.4), Vec3::new(0.2, -0.3, 0.15), cfg.density)
        .unwrap();
    let (lin_before, ang_before) = world.total_momentum();

    // Negative transactional test: corrupt final cell's volume/mass -> prior world remains byte-identical!
    let snap = world.canonical_bytes();
    let mut bad_cells = cells.clone();
    bad_cells.last_mut().unwrap().mass = f64::NAN;
    assert!(matches!(
        handoff_fracture_transactional(&mut world, parent_id, &bad_cells, &cfg),
        Err(HandoffError::InvalidChunkState(_))
    ));
    assert_eq!(world.canonical_bytes(), snap, "failed handoff modified world");

    let ids = handoff_fracture_transactional(&mut world, parent_id, &cells, &cfg).unwrap();
    assert_eq!(ids.len(), cells.len());
    assert!(!world.bodies.contains_key(&parent_id));
    let (lin_after, ang_after) = world.total_momentum();

    println!(
        "handoff fragments={} relative_linear_error={:.9e} relative_angular_error={:.9e}",
        ids.len(),
        (lin_after - lin_before).length() / lin_before.length(),
        (ang_after - ang_before).length() / ang_before.length()
    );
    assert!((lin_after - lin_before).length() / lin_before.length() <= cfg.momentum_error);
    assert!((ang_after - ang_before).length() / ang_before.length() <= cfg.momentum_error);
}

#[test]
fn rejected_wall_fragments_preserve_parent_and_joint() {
    let cfg = DestructionConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let min = Vec3::new(-1.0, 1.0, -0.25);
    let max = Vec3::new(1.0, 3.0, 0.25);
    let seeds = [Vec3::new(-0.5, 2.0, 0.0), Vec3::new(0.5, 2.0, 0.0)];
    let cells = fracture_box_voronoi(min, max, &seeds, cfg.density, &cfg).unwrap();
    let mut world = RigidWorldState::new();
    let id = world
        .spawn_box_body(min, max, Vec3::ZERO, Vec3::ZERO, cfg.density)
        .unwrap();
    let other = world
        .spawn_box_body(
            min + Vec3::Y * 2.0,
            max + Vec3::Y * 2.0,
            Vec3::ZERO,
            Vec3::ZERO,
            cfg.density,
        )
        .unwrap();
    let joint = add_weld_joint(&mut world, id, other, 100.0, 5.0, &cfg).unwrap();

    let mut accepted = Vec::new();
    for fault in [
        "missing",
        "duplicate",
        "mass",
        "volume",
        "inertia",
        "com",
        "vertex",
        "face",
        "extents",
        "overflow",
        "collision",
    ] {
        let mut candidate = world.clone();
        let mut bad = cells.clone();
        match fault {
            "missing" => bad.truncate(1),
            "duplicate" => bad[1].seed_id = bad[0].seed_id,
            "mass" => bad[1].mass *= 1.01,
            "volume" => bad[1].volume *= 0.5,
            "inertia" => bad[1].inertia_sym[5] += 0.1,
            "com" => bad[1].com.y += 0.1,
            "vertex" => bad[1].vertices[0].z = f64::NAN,
            "face" => bad[1].faces[0].indices[0] = usize::MAX,
            "extents" => bad[1].half_extents_local.x = -0.5,
            "overflow" => candidate.next_id = u64::MAX - 1,
            "collision" => candidate.next_id = other,
            _ => unreachable!(),
        }
        let before = candidate.clone();
        if handoff_fracture_transactional(&mut candidate, id, &bad, &cfg).is_ok() {
            accepted.push(fault);
        } else {
            assert_eq!(candidate, before, "mutated world on {fault}");
        }
    }
    assert!(
        accepted.is_empty(),
        "accepted invalid wall transfers: {accepted:?}"
    );

    let children = handoff_fracture_transactional(&mut world, id, &cells, &cfg).unwrap();
    assert!(!world.joints.contains_key(&joint));
    assert!(!world.bodies.contains_key(&id));
    assert!(world.bodies.contains_key(&other));
    assert_eq!(children.len(), 2);
    for (index, child) in children.iter().enumerate() {
        let body = &world.bodies[child];
        assert_eq!(body.seed_id, index as u32);
        assert!((body.volume - 1.0).abs() < 1e-10);
        assert!((body.mass - cfg.density).abs() < 1e-8);
        assert!((body.pos - seeds[index]).length() < 1e-10);
    }
}

#[test]
fn invalid_box_never_allocates_a_body() {
    let mut world = RigidWorldState::new();
    let min = Vec3::ZERO;
    let max = Vec3::splat(2.0);
    for density in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::MAX] {
        let before = world.clone();
        assert!(
            world
                .spawn_box_body(min, max, Vec3::ZERO, Vec3::ZERO, density)
                .is_err(),
            "density={density}"
        );
        assert_eq!(world, before);
    }
    world.next_id = u64::MAX;
    let before = world.clone();
    assert_eq!(
        world.spawn_box_body(min, max, Vec3::ZERO, Vec3::ZERO, 1.0),
        Err(HandoffError::CapacityExceeded)
    );
    assert_eq!(world, before);
}

#[test]
fn destruction_joint_components() {
    let cfg = DestructionConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut world = RigidWorldState::new();
    let b0 = world.spawn_box_body(Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 1.0, 1.0), Vec3::new(1.0, 0.0, 0.0), Vec3::ZERO, cfg.density).unwrap();
    let b1 = world.spawn_box_body(Vec3::new(1.0, 0.0, 0.0), Vec3::new(2.0, 1.0, 1.0), Vec3::new(1.0, 0.0, 0.0), Vec3::ZERO, cfg.density).unwrap();
    let b2 = world.spawn_box_body(Vec3::new(2.0, 0.0, 0.0), Vec3::new(3.0, 1.0, 1.0), Vec3::new(1.0, 0.0, 0.0), Vec3::ZERO, cfg.density).unwrap();
    let b3 = world.spawn_box_body(Vec3::new(3.0, 0.0, 0.0), Vec3::new(4.0, 1.0, 1.0), Vec3::new(1.0, 0.0, 0.0), Vec3::ZERO, cfg.density).unwrap();

    let j01 = add_weld_joint(&mut world, b0, b1, 100.0, 50.0, &cfg).unwrap();
    let j12 = add_weld_joint(&mut world, b1, b2, 100.0, 50.0, &cfg).unwrap();
    let j23 = add_weld_joint(&mut world, b2, b3, 100.0, 50.0, &cfg).unwrap();

    // Below threshold keeps single component
    assert!(evaluate_joint_failures(&mut world, &[(j01, 99.9, 10.0), (j12, 10.0, 49.9), (j23, 0.0, 0.0)]).unwrap().is_empty());
    assert_eq!(connected_components(&world).len(), 1);

    // Exact equality (`100.0` force on j12, `50.0` torque on j23) breaks cleanly into {b0,b1}, {b2}, {b3}
    let broken = evaluate_joint_failures(&mut world, &[(j12, 100.0, 0.0), (j23, 0.0, 50.0)]).unwrap();
    assert_eq!(broken, vec![j12, j23]);
    let comps = connected_components(&world);
    assert_eq!(comps.len(), 3);
    assert_eq!(comps[0].body_ids, vec![b0, b1]);
    assert_eq!(comps[1].body_ids, vec![b2]);
    assert_eq!(comps[2].body_ids, vec![b3]);
}

#[test]
fn destruction_wall_settles() {
    let cfg = DestructionConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let bmin = Vec3::new(-1.5, 0.02, -0.2);
    let bmax = Vec3::new(1.5, 2.02, 0.2);
    let seeds = vec![
        Vec3::new(-0.9, 0.5, -0.05),
        Vec3::new(0.0, 0.6, 0.06),
        Vec3::new(0.9, 0.55, -0.02),
        Vec3::new(-0.4, 1.5, 0.04),
        Vec3::new(0.6, 1.45, -0.04),
    ];
    let cells = fracture_box_voronoi(bmin, bmax, &seeds, cfg.density, &cfg).unwrap();

    let run = |seed_offset: f64| -> (RigidWorldState, destruction::settle::SettleTelemetry) {
        let mut world = RigidWorldState::new();
        let pid = world
            .spawn_box_body(bmin, bmax, Vec3::new(seed_offset, 0.0, 0.0), Vec3::ZERO, cfg.density)
            .unwrap();
        let cids = handoff_fracture_transactional(&mut world, pid, &cells, &cfg).unwrap();
        // Inject deterministic opposing scatter velocities simulating brittle crack release
        for (idx, &cid) in cids.iter().enumerate() {
            let s = if idx % 2 == 0 { 1.0 } else { -1.0 };
            world.bodies.get_mut(&cid).unwrap().vel.z += 0.65 * s;
            world.bodies.get_mut(&cid).unwrap().vel.x += 0.45 * ((idx as f64) - 2.0);
        }
        let tel = simulate_and_verify_settle(&mut world, &cfg).expect("wall settle failed");
        (world, tel)
    };

    let (w1, tel1) = run(0.35);
    let (w2, _tel2) = run(0.35);
    let retained_mass = w1.bodies.values().map(|b| b.mass).sum::<f64>();
    let expected_mass = 3.0 * 2.0 * 0.4 * cfg.density;
    assert!((retained_mass - expected_mass).abs() <= cfg.reference_error * expected_mass);
    println!(
        "wall fragments={} retained_mass={retained_mass:.9} expected_mass={expected_mass:.9} steps={} contact_steps={} max_pen={:.9} max_drift={:.9}",
        tel1.retain_count, tel1.total_steps, tel1.nonzero_contact_steps,
        tel1.max_obs_penetration, tel1.max_obs_drift
    );
    assert_eq!(tel1.retain_count, seeds.len());
    assert!(tel1.nonzero_contact_steps > 100);
    assert!(tel1.initial_separation_motion > 0.25);
    assert_eq!(w1.canonical_bytes(), w2.canonical_bytes(), "replay bytes diverged");

    // Touch step_world import directly
    let mut w_step = w1;
    let _ = step_world(&mut w_step, &cfg);
}
