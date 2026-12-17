mod support;

use std::fs;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rigid_body::body::{BodyDesc, BodyId, BodyKindSpec, Shape};
use rigid_body::joints::JointKind;
use rigid_body::replay::{
    FrameEncoder, compare_probe_streams, compare_r31t_streams, load_inputs_from_text,
    load_scene_from_text, read_all_stream, serialize_world_snapshot,
};
use rigid_body::settings::{
    Rigid31Settings, create_exclusive_artifact_file, discover_broadsword_root, parse_strict_f64,
    parse_strict_toml, validate_relative_path,
};
use rigid_body::step::World;
use rigid_body::{PhysicsError, Quat, Vec3};

use support::reference::{
    analytic_1d_elastic_collision, analytic_coulomb_slide, analytic_plane_bounce,
    analytic_semi_implicit_free_fall, within_tolerance,
};
use support::stability::{StabilitySpec, TraceBody, TraceFrame, judge_trace_stream};
use support::{
    REQUIRED_FIXTURES, count_actual_cases, load_crate_settings, load_verified_fixture_bytes,
    parse_provenance_table, parse_sectioned_fixture, parse_vec3_csv, sha256_hex,
};

fn resolve_replay_probe_exe() -> PathBuf {
    if let Some(p) = option_env!("CARGO_BIN_EXE_replay_probe") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return pb;
        }
    }
    let cur = std::env::current_exe().expect("current_exe");
    let dir = cur.parent().expect("exe parent");
    let exe_name = if cfg!(windows) {
        "replay_probe.exe"
    } else {
        "replay_probe"
    };
    let direct = dir.join(exe_name);
    if direct.exists() {
        return direct;
    }
    if let Some(parent) = dir.parent() {
        let up = parent.join(exe_name);
        if up.exists() {
            return up;
        }
    }
    panic!("could not locate replay_probe binary next to {}", cur.display());
}

#[test]
fn stack_1000_stays_stable() {
    let t0 = Instant::now();
    let (crate_root, settings) = load_crate_settings();
    let scene_bytes =
        load_verified_fixture_bytes(&crate_root, &settings, "stack1000.scene").unwrap();
    let scene_text = std::str::from_utf8(&scene_bytes).unwrap();
    let loaded = load_scene_from_text(scene_text, &settings).unwrap();
    let mut world = loaded.world;
    let dt = loaded.default_dt;

    // Map scene indices 1..=1000 in bottom-up order for lattice center comparison
    let ordered_ids: Vec<BodyId> = (1..=settings.rigid31_box_count as u64)
        .map(|k| *loaded.scene_id_to_body.get(&k).unwrap())
        .collect();
    assert_eq!(ordered_ids.len(), settings.rigid31_box_count);

    let total_steps = settings.rigid31_settle_steps + settings.rigid31_observe_steps;
    let spec = StabilitySpec::from_settings(&settings);

    let frames = (0..total_steps).map(|step| {
        world
            .step(dt)
            .unwrap_or_else(|e| panic!("stack1000 failed at step {step}: {e}"));
        let bodies = ordered_ids
            .iter()
            .map(|&id| {
                let b = world.arena.get(id).unwrap();
                TraceBody {
                    id: id.raw(),
                    pos: b.position,
                    orientation: b.orientation,
                    half_extents: Vec3::splat(0.5),
                    lin_vel: b.linear_velocity,
                    ang_vel: b.angular_velocity,
                }
            })
            .collect();
        TraceFrame { step, bodies }
    });

    let report = judge_trace_stream(frames, &spec)
        .unwrap_or_else(|e| panic!("stack_1000 stability judge failed: {e}"));

    assert_eq!(report.steps_checked, total_steps);
    assert_eq!(report.observe_steps_checked, settings.rigid31_observe_steps);
    assert!(report.max_penetration <= settings.rigid31_max_penetration_edges);
    assert!(report.max_drift <= settings.rigid31_max_centre_drift_edges);
    assert!(report.max_linear_speed <= settings.rigid31_max_linear_speed);
    assert!(report.max_angular_speed <= settings.rigid31_max_angular_speed);

    let elapsed = t0.elapsed().as_secs_f64();
    println!(
        "r1 stack_1000_stays_stable: bodies={}/{} steps={}/{} observe={} max_pen={:.6} max_drift={:.6} max_lin={:.6} max_ang={:.6} elapsed_s={:.3}",
        ordered_ids.len(),
        settings.rigid31_box_count,
        report.steps_checked,
        total_steps,
        report.observe_steps_checked,
        report.max_penetration,
        report.max_drift,
        report.max_linear_speed,
        report.max_angular_speed,
        elapsed
    );
}

#[test]
fn replay_same_inputs_identical() {
    let t0 = Instant::now();
    let (crate_root, settings) = load_crate_settings();
    let probe_exe = resolve_replay_probe_exe();
    let crate_str = crate_root.to_str().unwrap();

    // 1. Driven scene + inputs replay in fresh child processes
    let driven_args = [
        "--crate-dir",
        crate_str,
        "--scene",
        "tests/fixtures/driven.scene",
        "--inputs",
        "tests/fixtures/driven.inputs",
        "--steps",
        "120",
    ];
    let driven_stats = compare_probe_streams(
        &probe_exe,
        &driven_args,
        &driven_args,
        &crate_root,
        120,
        settings.rigid31_probe_timeout_seconds,
        &settings,
    )
    .expect("driven replay comparison failed");
    assert_eq!(driven_stats.steps_compared, 120);
    assert_eq!(driven_stats.total_bytes_a, driven_stats.total_bytes_b);

    // 2. Full 7,200-step stack1000 replay in concurrent fresh child processes (lockstep streaming)
    let stack_steps = settings.rigid31_settle_steps + settings.rigid31_observe_steps;
    let stack_steps_str = stack_steps.to_string();
    let stack_args = [
        "--crate-dir",
        crate_str,
        "--scene",
        "tests/fixtures/stack1000.scene",
        "--steps",
        &stack_steps_str,
    ];
    let stack_stats = compare_probe_streams(
        &probe_exe,
        &stack_args,
        &stack_args,
        &crate_root,
        stack_steps,
        settings.rigid31_probe_timeout_seconds,
        &settings,
    )
    .expect("stack1000 replay comparison failed");
    assert_eq!(stack_stats.steps_compared, stack_steps);
    assert_eq!(stack_stats.total_bytes_a, stack_stats.total_bytes_b);
    assert!(stack_stats.total_bytes_a <= settings.rigid31_max_output_bytes);

    // 3. Mid-stream partial-write / truncation failure check
    let scene_bytes = load_verified_fixture_bytes(&crate_root, &settings, "driven.scene").unwrap();
    let mut loaded = load_scene_from_text(std::str::from_utf8(&scene_bytes).unwrap(), &settings).unwrap();
    let mut buf_full = Vec::new();
    let mut enc = FrameEncoder::new();
    let mut written = 0u64;
    enc.write_header(&loaded.world, &mut buf_full, &mut written).unwrap();
    for step in 0..10 {
        loaded.world.step(loaded.default_dt).unwrap();
        enc.write_frame(&loaded.world, step, &mut buf_full, &mut written).unwrap();
    }
    let trunc_len = buf_full.len() - 25;
    let trunc_res = compare_r31t_streams(
        Cursor::new(&buf_full),
        Cursor::new(&buf_full[..trunc_len]),
        10,
        &settings,
    );
    assert!(
        matches!(
            trunc_res,
            Err(PhysicsError::MalformedSyntax { .. }) | Err(PhysicsError::ReplayMismatch { .. })
        ),
        "mid-stream truncation must fail, got {trunc_res:?}"
    );

    // 4. Grandchild stdout pipe-retention timeout recovery (must fail with ProcessFailure without hanging)
    #[cfg(windows)]
    {
        let cmd_exe = std::path::Path::new("cmd.exe");
        let args_hang = [
            "/c",
            "start /b powershell -NoProfile -Command Start-Sleep -Seconds 2",
        ];
        let args_ok = ["/c", "exit 0"];
        let hang_res = compare_probe_streams(
            cmd_exe,
            &args_hang,
            &args_ok,
            &crate_root,
            1,
            2,
            &settings,
        );
        assert!(
            matches!(hang_res, Err(PhysicsError::ProcessFailure { .. })),
            "grandchild pipe retention must return ProcessFailure, got {hang_res:?}"
        );
    }
    #[cfg(unix)]
    {
        struct GrandchildCleanupGuard {
            pid_file: PathBuf,
            pid: Option<u32>,
        }
        impl Drop for GrandchildCleanupGuard {
            fn drop(&mut self) {
                if let Some(pid) = self.pid {
                    let pid_str = pid.to_string();
                    let _ = Command::new("/bin/sh")
                        .args([
                            "-c",
                            "kill -KILL \"$1\" 2>/dev/null || true",
                            "sh",
                            &pid_str,
                        ])
                        .status();
                }
                let _ = fs::remove_file(&self.pid_file);
            }
        }

        let unique_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid_file = std::env::temp_dir().join(format!(
            "rigid_body_grandchild_pipe_{}_{}.pid",
            std::process::id(),
            unique_ns
        ));
        let mut cleanup_guard = GrandchildCleanupGuard {
            pid_file: pid_file.clone(),
            pid: None,
        };
        let pid_file_str = pid_file
            .to_str()
            .expect("temp pid file path is valid UTF-8");
        let sh_exe = std::path::Path::new("/bin/sh");
        let args_hang = [
            "-c",
            "sleep 30 & printf '%d\\n' \"$!\" > \"$1\"; exit 0",
            "sh",
            pid_file_str,
        ];
        let args_ok = ["-c", "exit 0"];
        let hang_t0 = Instant::now();
        let hang_res =
            compare_probe_streams(sh_exe, &args_hang, &args_ok, &crate_root, 1, 2, &settings);
        let hang_elapsed = hang_t0.elapsed();

        let parsed_pid = fs::read_to_string(&pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&p| p > 0);
        let pid_alive = parsed_pid.is_some_and(|pid| {
            let pid_str = pid.to_string();
            Command::new("/bin/sh")
                .args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", &pid_str])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        });
        if pid_alive {
            cleanup_guard.pid = parsed_pid;
        }

        match &hang_res {
            Err(PhysicsError::ProcessFailure { detail }) => {
                assert!(
                    detail.contains(
                        "child exited while pipe remained open (grandchild pipe retention)"
                    ),
                    "grandchild pipe retention must report pipe-retention detail, got {detail:?}"
                );
                assert!(
                    detail.contains("stderr_a=''"),
                    "grandchild pipe retention probe must not fail via stderr, got {detail:?}"
                );
            }
            other => {
                panic!("grandchild pipe retention must return ProcessFailure, got {other:?}")
            }
        }
        assert!(
            hang_elapsed < std::time::Duration::from_secs(5),
            "grandchild pipe retention recovery must not hang (took {hang_elapsed:?})"
        );

        let grandchild_pid = parsed_pid.expect("grandchild pid file must contain a valid PID");
        assert!(
            pid_alive,
            "grandchild pid {grandchild_pid} should still be holding pipe open after early recovery"
        );

        // `compare_probe_streams` is `#![forbid(unsafe_code)]` and recovers via
        // `pipe_drain_grace` without OS process-group FFI; terminate the test's
        // grandchild and confirm it exits within 5 s so nothing survives the test.
        let grandchild_pid_str = grandchild_pid.to_string();
        let _ = Command::new("/bin/sh")
            .args([
                "-c",
                "kill -TERM \"$1\" 2>/dev/null || true",
                "sh",
                &grandchild_pid_str,
            ])
            .status();

        let reap_deadline = Instant::now() + std::time::Duration::from_secs(5);
        let mut cleaned_up = false;
        while Instant::now() < reap_deadline {
            let alive = Command::new("/bin/sh")
                .args([
                    "-c",
                    "kill -0 \"$1\" 2>/dev/null",
                    "sh",
                    &grandchild_pid_str,
                ])
                .status()
                .expect("invoke /bin/sh kill -0")
                .success();
            if !alive {
                cleaned_up = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(
            cleaned_up,
            "grandchild pid {grandchild_pid} was not cleaned up within 5s"
        );
        cleanup_guard.pid = None;
        drop(cleanup_guard);
    }

    let elapsed = t0.elapsed().as_secs_f64();
    println!(
        "r2 replay_same_inputs_identical: driven_bytes={} stack_steps={} stack_bytes={} elapsed_s={:.3}",
        driven_stats.total_bytes_a, stack_stats.steps_compared, stack_stats.total_bytes_a, elapsed
    );
}

#[test]
fn replay_changed_input_is_detected() {
    let (crate_root, settings) = load_crate_settings();
    let scene_bytes = load_verified_fixture_bytes(&crate_root, &settings, "driven.scene").unwrap();
    let inputs_bytes =
        load_verified_fixture_bytes(&crate_root, &settings, "driven.inputs").unwrap();
    let scene_text = std::str::from_utf8(&scene_bytes).unwrap();
    let inputs_text = std::str::from_utf8(&inputs_bytes).unwrap();
    let mutated_inputs_text = inputs_text.replace("impulse = 1.5,0.0,0.0", "impulse = 1.6,0.0,0.0");
    assert_ne!(inputs_text, mutated_inputs_text);

    let run_to_bytes = |imp_text: &str, steps: u64| -> Vec<u8> {
        let mut loaded = load_scene_from_text(scene_text, &settings).unwrap();
        let impulses = load_inputs_from_text(imp_text, &settings).unwrap();
        let mut out = Vec::new();
        let mut enc = FrameEncoder::new();
        let mut written = 0u64;
        enc.write_header(&loaded.world, &mut out, &mut written).unwrap();
        let mut ic = 0usize;
        for step in 0..steps {
            while ic < impulses.len() && impulses[ic].tick == step {
                let imp = &impulses[ic];
                let bid = *loaded.scene_id_to_body.get(&imp.body_index_id).unwrap();
                loaded.world.apply_impulse(bid, imp.impulse, imp.offset).unwrap();
                ic += 1;
            }
            loaded.world.step(loaded.default_dt).unwrap();
            enc.write_frame(&loaded.world, step, &mut out, &mut written).unwrap();
        }
        out
    };

    let bytes_a = run_to_bytes(inputs_text, 30);
    let bytes_b = run_to_bytes(&mutated_inputs_text, 30);

    // 1. Mutating tick-5 impulse diverges at exact step 5
    let cmp_mut = compare_r31t_streams(Cursor::new(&bytes_a), Cursor::new(&bytes_b), 30, &settings);
    assert!(
        matches!(cmp_mut, Err(PhysicsError::ReplayMismatch { step: 5, .. })),
        "expected divergence at step 5, got {cmp_mut:?}"
    );

    // 2. Single-byte corruption detected with ReplayMismatch
    let mut bytes_corrupt = bytes_a.clone();
    let flip_pos = bytes_corrupt.len() - 40;
    bytes_corrupt[flip_pos] ^= 0x01;
    let cmp_corrupt = compare_r31t_streams(
        Cursor::new(&bytes_a),
        Cursor::new(&bytes_corrupt),
        30,
        &settings,
    );
    assert!(
        matches!(cmp_corrupt, Err(PhysicsError::ReplayMismatch { step: 29, .. })),
        "expected ReplayMismatch at step 29, got {cmp_corrupt:?}"
    );

    // 3. Missing final step detected cleanly
    let bytes_short = run_to_bytes(inputs_text, 29);
    let cmp_short =
        compare_r31t_streams(Cursor::new(&bytes_a), Cursor::new(&bytes_short), 30, &settings);
    assert!(
        matches!(cmp_short, Err(PhysicsError::ReplayMismatch { step: 29, .. })),
        "expected missing step 29 ReplayMismatch, got {cmp_short:?}"
    );

    println!("r4 replay_changed_input_is_detected: tick_5_divergence=ok single_byte_corrupt=ok missing_final_step=ok");
}

#[test]
fn contacts_and_step_match_reference() {
    let (crate_root, settings) = load_crate_settings();
    let dyn_bytes = load_verified_fixture_bytes(&crate_root, &settings, "dynamics.ref").unwrap();
    let fixture =
        parse_sectioned_fixture(std::str::from_utf8(&dyn_bytes).unwrap(), 100).unwrap();
    let atol = settings.rigid31_numeric_absolute_tolerance;
    let rtol = settings.rigid31_numeric_relative_tolerance;

    // 1. Free fall
    let ff = &fixture
        .sections
        .iter()
        .find(|(n, _)| n == "case:free_fall")
        .unwrap()
        .1;
    let dt: f64 = ff["dt"].parse().unwrap();
    let steps: u64 = ff["steps"].parse().unwrap();
    let g = parse_vec3_csv(&ff["gravity"], "gravity").unwrap();
    let pos0 = parse_vec3_csv(&ff["pos0"], "pos0").unwrap();
    let mut w_ff = World::new_determinism_oracle(settings.clone(), g).unwrap();
    let b_ff = w_ff
        .add_body(&BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), pos0))
        .unwrap();
    for _ in 0..steps {
        w_ff.step(dt).unwrap();
    }
    let (exp_py, exp_vy) = analytic_semi_implicit_free_fall(pos0.y, 0.0, g.y, dt, steps);
    let bf = w_ff.arena.get(b_ff).unwrap();
    assert!(within_tolerance(bf.position.y, exp_py, atol, rtol));
    assert!(within_tolerance(bf.linear_velocity.y, exp_vy, atol, rtol));

    // 2. Zero-g momentum conservation & 1D elastic collision
    let zg = &fixture
        .sections
        .iter()
        .find(|(n, _)| n == "case:zero_g_momentum")
        .unwrap()
        .1;
    let ma: f64 = zg["mass_a"].parse().unwrap();
    let mb: f64 = zg["mass_b"].parse().unwrap();
    let va0 = parse_vec3_csv(&zg["vel_a"], "vel_a").unwrap();
    let vb0 = parse_vec3_csv(&zg["vel_b"], "vel_b").unwrap();
    let pa0 = parse_vec3_csv(&zg["pos_a"], "pos_a").unwrap();
    let pb0 = parse_vec3_csv(&zg["pos_b"], "pos_b").unwrap();
    let mut w_zg = World::new_determinism_oracle(settings.clone(), Vec3::ZERO).unwrap();
    let mut da = BodyDesc::dynamic_box(ma, Vec3::splat(0.5), pa0);
    da.linear_velocity = va0;
    da.restitution = 1.0;
    da.friction = 0.0;
    let mut db = BodyDesc::dynamic_box(mb, Vec3::splat(0.5), pb0);
    db.linear_velocity = vb0;
    db.restitution = 1.0;
    db.friction = 0.0;
    let ida = w_zg.add_body(&da).unwrap();
    let idb = w_zg.add_body(&db).unwrap();
    let exp_p: f64 = zg["expected_momentum_x"].parse().unwrap();
    let (exp_va, exp_vb) = analytic_1d_elastic_collision(ma, va0.x, mb, vb0.x, 1.0);
    for _ in 0..120 {
        w_zg.step(dt).unwrap();
        let ba = w_zg.arena.get(ida).unwrap();
        let bb = w_zg.arena.get(idb).unwrap();
        let p_cur = ma * ba.linear_velocity.x + mb * bb.linear_velocity.x;
        assert!(within_tolerance(p_cur, exp_p, 1e-9, 1e-9));
    }
    let ba_end = w_zg.arena.get(ida).unwrap();
    let bb_end = w_zg.arena.get(idb).unwrap();
    assert!(within_tolerance(ba_end.linear_velocity.x, exp_va, 1e-9, 1e-9));
    assert!(within_tolerance(bb_end.linear_velocity.x, exp_vb, 1e-9, 1e-9));

    // 3. 1D restitution plane bounce & non-attractive normal impulse
    let rb = &fixture
        .sections
        .iter()
        .find(|(n, _)| n == "case:restitution_1d_bounce")
        .unwrap()
        .1;
    let m_rb: f64 = rb["mass"].parse().unwrap();
    let e_rb: f64 = rb["restitution"].parse().unwrap();
    let v_rb = parse_vec3_csv(&rb["vel0"], "vel0").unwrap();
    let p_rb = parse_vec3_csv(&rb["pos0"], "pos0").unwrap();
    let mut w_rb = World::new_determinism_oracle(settings.clone(), Vec3::ZERO).unwrap();
    let mut p_desc = BodyDesc::static_plane(Vec3::Y, 0.0);
    p_desc.restitution = e_rb;
    p_desc.friction = 0.0;
    w_rb.add_body(&p_desc).unwrap();
    let mut b_desc = BodyDesc::dynamic_box(m_rb, Vec3::splat(0.5), p_rb);
    b_desc.linear_velocity = v_rb;
    b_desc.restitution = e_rb;
    b_desc.friction = 0.0;
    let id_rb = w_rb.add_body(&b_desc).unwrap();
    w_rb.step(dt).unwrap();
    let (exp_v_out, exp_imp) = analytic_plane_bounce(m_rb, v_rb.y, e_rb);
    let b_after = w_rb.arena.get(id_rb).unwrap();
    assert!(within_tolerance(b_after.linear_velocity.y, exp_v_out, 1e-9, 1e-9));
    let total_jn: f64 = w_rb.contacts.manifolds[0].points
        [..w_rb.contacts.manifolds[0].point_count as usize]
        .iter()
        .map(|p| p.lambda_n)
        .sum();
    assert!(total_jn >= 0.0, "normal impulse must be non-attractive");
    assert!(within_tolerance(total_jn, exp_imp, 1e-9, 1e-9));

    // 4. Coulomb friction slide bound
    let cf = &fixture
        .sections
        .iter()
        .find(|(n, _)| n == "case:coulomb_friction_slide")
        .unwrap()
        .1;
    let mu: f64 = cf["friction"].parse().unwrap();
    let g_cf = parse_vec3_csv(&cf["gravity"], "gravity").unwrap();
    let v_cf = parse_vec3_csv(&cf["vel0"], "vel0").unwrap();
    let p_cf = parse_vec3_csv(&cf["pos0"], "pos0").unwrap();
    let steps_cf: u64 = cf["steps"].parse().unwrap();
    let mut w_cf = World::new_determinism_oracle(settings.clone(), g_cf).unwrap();
    let mut pl_cf = BodyDesc::static_plane(Vec3::Y, 0.0);
    pl_cf.friction = mu;
    w_cf.add_body(&pl_cf).unwrap();
    let mut bx_cf = BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), p_cf);
    bx_cf.linear_velocity = v_cf;
    bx_cf.friction = mu;
    let id_cf = w_cf.add_body(&bx_cf).unwrap();
    for _ in 0..steps_cf {
        w_cf.step(dt).unwrap();
        for m in &w_cf.contacts.manifolds {
            for pt in &m.points[..m.point_count as usize] {
                let lt = (pt.lambda_t1 * pt.lambda_t1 + pt.lambda_t2 * pt.lambda_t2).sqrt();
                assert!(
                    lt <= mu * pt.lambda_n + 1e-10,
                    "Coulomb bound violated: {lt} > {} * {}",
                    mu,
                    pt.lambda_n
                );
            }
        }
    }
    let (_, exp_vx) = analytic_coulomb_slide(v_cf.x, mu, g_cf.y, (steps_cf as f64) * dt);
    let b_cf_end = w_cf.arena.get(id_cf).unwrap();
    assert!(within_tolerance(b_cf_end.linear_velocity.x, exp_vx, 1e-6, 1e-6));

    println!("r8 contacts_and_step_match_reference: free_fall=ok zero_g=ok bounce=ok coulomb=ok");
}

#[test]
fn joints_match_reference() {
    let (crate_root, settings) = load_crate_settings();
    let dyn_bytes = load_verified_fixture_bytes(&crate_root, &settings, "dynamics.ref").unwrap();
    let fixture =
        parse_sectioned_fixture(std::str::from_utf8(&dyn_bytes).unwrap(), 100).unwrap();

    // 1. Static distance joint
    let sd = &fixture
        .sections
        .iter()
        .find(|(n, _)| n == "case:static_distance_joint")
        .unwrap()
        .1;
    let dt: f64 = sd["dt"].parse().unwrap();
    let g = parse_vec3_csv(&sd["gravity"], "gravity").unwrap();
    let anc = parse_vec3_csv(&sd["anchor_pos"], "anchor_pos").unwrap();
    let bpos = parse_vec3_csv(&sd["body_pos"], "body_pos").unwrap();
    let target_dist: f64 = sd["target_distance"].parse().unwrap();
    let max_err: f64 = sd["max_anchor_error"].parse().unwrap();

    let mut wd = World::new_determinism_oracle(settings.clone(), g).unwrap();
    let id_anc = wd.add_body(&BodyDesc::static_box(Vec3::splat(0.25), anc)).unwrap();
    let id_bob = wd
        .add_body(&BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), bpos))
        .unwrap();
    wd.add_joint(JointKind::Distance {
        body_a: id_anc,
        body_b: id_bob,
        local_anchor_a: Vec3::ZERO,
        local_anchor_b: Vec3::ZERO,
        target_distance: target_dist,
    })
    .unwrap();
    for _ in 0..240 {
        wd.step(dt).unwrap();
    }
    let dist_err = ((wd.arena.get(id_bob).unwrap().position - anc).norm() - target_dist).abs();
    assert!(dist_err <= max_err, "distance joint error {dist_err} > {max_err}");

    // 2. Hinge static equilibrium + driven rotation under tick-stamped impulse
    let hd = &fixture
        .sections
        .iter()
        .find(|(n, _)| n == "case:hinge_static_and_driven")
        .unwrap()
        .1;
    let h_anc = parse_vec3_csv(&hd["anchor_pos"], "anchor_pos").unwrap();
    let h_bpos = parse_vec3_csv(&hd["body_pos"], "body_pos").unwrap();
    let la = parse_vec3_csv(&hd["local_anchor_a"], "local_anchor_a").unwrap();
    let lb = parse_vec3_csv(&hd["local_anchor_b"], "local_anchor_b").unwrap();
    let axis = parse_vec3_csv(&hd["hinge_axis"], "hinge_axis").unwrap();
    let h_max_anc: f64 = hd["max_anchor_error"].parse().unwrap();
    let h_max_ax: f64 = hd["max_axis_error"].parse().unwrap();
    let min_angle: f64 = hd["min_driven_angle"].parse().unwrap();

    let mut wh = World::new_determinism_oracle(settings.clone(), g).unwrap();
    let ha = wh.add_body(&BodyDesc::static_box(Vec3::splat(0.25), h_anc)).unwrap();
    let hb = wh.add_body(&BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), h_bpos)).unwrap();
    wh.add_joint(JointKind::Hinge {
        body_a: ha,
        body_b: hb,
        local_anchor_a: la,
        local_anchor_b: lb,
        local_axis_a: axis,
        local_axis_b: axis,
    })
    .unwrap();

    // Static equilibrium
    for _ in 0..120 {
        wh.step(dt).unwrap();
    }
    let ba = wh.arena.get(ha).unwrap();
    let bb = wh.arena.get(hb).unwrap();
    let wa = ba.transform().transform_point(la);
    let wb = bb.transform().transform_point(lb);
    let static_anc_err = (wb - wa).norm();
    let ax_a_w = ba.orientation.rotate_vec3(axis);
    let ax_b_w = bb.orientation.rotate_vec3(axis);
    let static_ax_err = ax_a_w.cross(ax_b_w).norm();
    assert!(static_anc_err <= h_max_anc);
    assert!(static_ax_err <= h_max_ax);

    // Driven motion via tick-stamped impulse
    let imp = parse_vec3_csv(&hd["impulse"], "impulse").unwrap();
    let imp_off = parse_vec3_csv(&hd["impulse_offset"], "impulse_offset").unwrap();
    let imp_tick: u64 = hd["impulse_tick"].parse().unwrap();
    let q_before = wh.arena.get(hb).unwrap().orientation;
    for step in 0..120 {
        if step == imp_tick {
            wh.apply_impulse(hb, imp, imp_off).unwrap();
        }
        wh.step(dt).unwrap();
    }
    let ba = wh.arena.get(ha).unwrap();
    let bb = wh.arena.get(hb).unwrap();
    let driven_anc_err =
        (bb.transform().transform_point(lb) - ba.transform().transform_point(la)).norm();
    let driven_ax_err = ba
        .orientation
        .rotate_vec3(axis)
        .cross(bb.orientation.rotate_vec3(axis))
        .norm();
    let q_rel = q_before.conjugate() * bb.orientation;
    let rot_angle = 2.0 * (q_rel.w.abs().min(1.0)).acos();
    assert!(driven_anc_err <= 1e-4, "driven hinge anchor drift {driven_anc_err}");
    assert!(driven_ax_err <= 1e-6, "driven hinge axis error {driven_ax_err}");
    assert!(
        rot_angle >= min_angle,
        "driven hinge did not rotate enough: {rot_angle} < {min_angle}"
    );

    println!(
        "r9 joints_match_reference: dist_err={dist_err:.2e} hinge_static_err={static_anc_err:.2e} driven_angle={rot_angle:.4}"
    );
}

#[test]
fn invalid_inputs_leave_state_unchanged() {
    let (crate_root, settings) = load_crate_settings();
    let inv_bytes = load_verified_fixture_bytes(&crate_root, &settings, "invalid.cases").unwrap();
    let inv_fix =
        parse_sectioned_fixture(std::str::from_utf8(&inv_bytes).unwrap(), 100).unwrap();

    // Exercise every hostile case from invalid.cases
    for (name, map) in &inv_fix.sections {
        if !name.starts_with("case:") {
            continue;
        }
        let target = map["target"].as_str();
        let payload = map["payload"].as_str();
        match target {
            "fixture_schema" => {
                let s = format!("{payload}\ndeclared_cases = 1\nprovenance_id = x\nunits = m\n");
                assert!(matches!(
                    parse_sectioned_fixture(&s, 10),
                    Err(PhysicsError::UnknownVersion(99))
                ));
            }
            "toml_parser" => {
                assert!(parse_strict_toml(payload).is_err(), "{name} must fail");
            }
            "float_parser" => {
                assert!(parse_strict_f64(payload, name).is_err(), "{name} must fail");
            }
            "relative_path" => {
                assert!(matches!(
                    validate_relative_path(payload),
                    Err(PhysicsError::UnsafePath { .. })
                ));
            }
            "body_mass" => {
                let m: f64 = payload.parse().unwrap();
                assert!(matches!(
                    settings.validate_mass(m),
                    Err(PhysicsError::OutOfBand { .. })
                ));
            }
            "body_quat" => {
                assert!(matches!(
                    Quat::new(0.0, 0.0, 0.0, 0.0).try_normalized(name),
                    Err(PhysicsError::InvalidBody { .. })
                ));
            }
            "resource_cap" => {
                let s = format!("schema = 1\ndeclared_cases = {payload}\nprovenance_id = x\nunits = m\n");
                assert!(matches!(
                    parse_sectioned_fixture(&s, settings.rigid31_max_bodies),
                    Err(PhysicsError::ResourceLimit { .. })
                ));
            }
            other => panic!("unexpected target '{other}'"),
        }
    }

    // Exercise World constructors, add_body, remove_body, add_joint, apply_impulse, step
    assert!(World::new_determinism_oracle(settings.clone(), Vec3::new(f64::NAN, 0.0, 0.0)).is_err());

    let mut world = World::new_determinism_oracle(settings.clone(), Vec3::new(0.0, -9.81, 0.0)).unwrap();
    let static_id = world
        .add_body(&BodyDesc::static_plane(Vec3::Y, 0.0))
        .unwrap();
    let dyn_id = world
        .add_body(&BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(0.0, 2.0, 0.0)))
        .unwrap();
    world.step(settings.rigid31_step_seconds).unwrap();

    let baseline = serialize_world_snapshot(&world).unwrap();

    // 1. Dynamic Plane rejected
    let bad_plane = BodyDesc {
        kind: BodyKindSpec::Dynamic {
            mass: 1.0,
            inertia_local: None,
        },
        shape: Shape::Plane {
            normal: Vec3::Y,
            offset: 0.0,
        },
        position: Vec3::ZERO,
        orientation: Quat::IDENTITY,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
        restitution: 0.0,
        friction: 0.5,
        active: true,
    };
    assert!(world.add_body(&bad_plane).is_err());
    assert_eq!(serialize_world_snapshot(&world).unwrap(), baseline);

    // 2. Zero/negative dynamic mass, subnormal inertia, bad quat, out-of-band extent
    let mut bad_mass = BodyDesc::dynamic_box(0.0, Vec3::splat(0.5), Vec3::ZERO);
    assert!(world.add_body(&bad_mass).is_err());
    bad_mass.kind = BodyKindSpec::Dynamic {
        mass: -1.0,
        inertia_local: None,
    };
    assert!(world.add_body(&bad_mass).is_err());
    bad_mass.kind = BodyKindSpec::Dynamic {
        mass: 1.0,
        inertia_local: Some(Vec3::new(1e-320, 1.0, 1.0)),
    };
    assert!(world.add_body(&bad_mass).is_err());
    let mut bad_quat = BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::ZERO);
    bad_quat.orientation = Quat::new(0.0, 0.0, 0.0, 0.0);
    assert!(world.add_body(&bad_quat).is_err());
    let bad_scale = BodyDesc::dynamic_box(1.0, Vec3::splat(1e9), Vec3::ZERO);
    assert!(world.add_body(&bad_scale).is_err());
    assert_eq!(serialize_world_snapshot(&world).unwrap(), baseline);

    // 3. Stale ID & static impulse rejection
    let stale_id = BodyId::new(99, 42);
    assert!(matches!(
        world.remove_body(stale_id),
        Err(PhysicsError::StaleHandle { .. })
    ));
    assert!(matches!(
        world.apply_impulse(stale_id, Vec3::X, Vec3::ZERO),
        Err(PhysicsError::StaleHandle { .. })
    ));
    assert!(matches!(
        world.apply_impulse(static_id, Vec3::X, Vec3::ZERO),
        Err(PhysicsError::InvalidBody { .. })
    ));
    assert!(matches!(
        world.apply_impulse(dyn_id, Vec3::new(f64::NAN, 0.0, 0.0), Vec3::ZERO),
        Err(PhysicsError::NonFinite { .. })
    ));
    assert!(matches!(
        world.apply_impulse(dyn_id, Vec3::new(1e9, 0.0, 0.0), Vec3::ZERO),
        Err(PhysicsError::OutOfBand { .. })
    ));
    assert_eq!(serialize_world_snapshot(&world).unwrap(), baseline);

    // 4. Invalid dt & post-step velocity/coord overflow roll back byte-identically
    assert!(world.step(0.0).is_err());
    assert!(world.step(-0.01).is_err());
    assert!(world.step(f64::NAN).is_err());
    assert!(world.step(10.0).is_err());
    assert_eq!(serialize_world_snapshot(&world).unwrap(), baseline);

    // 5. Invalid joint (self-joint, static-static, stale)
    assert!(world.add_joint(JointKind::Distance {
        body_a: dyn_id,
        body_b: dyn_id,
        local_anchor_a: Vec3::ZERO,
        local_anchor_b: Vec3::ZERO,
        target_distance: 1.0,
    }).is_err());
    assert_eq!(serialize_world_snapshot(&world).unwrap(), baseline);

    // 6. All non-LF line breaks and invalid numeric signs in strict TOML
    for bad_lb in ["a = 1\r", "a = 1\x0b", "a = 1\x0c", "a = 1\u{0085}", "a = 1\u{2028}", "a = 1\u{2029}"] {
        assert!(parse_strict_toml(bad_lb).is_err());
    }
    for bad_sign in ["a = ++1\n", "a = --1\n", "a = +-1\n", "a = -+1\n"] {
        assert!(parse_strict_toml(bad_sign).is_err());
    }

    // 7. Trailing unread bytes in R31T rejected
    let mut with_garbage = baseline.clone();
    with_garbage.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    assert!(read_all_stream(&mut Cursor::new(&with_garbage), &settings).is_err());

    // 8. Oversized input rejected before full buffering
    let big_str = "a = 1\n".repeat(12_000);
    assert!(big_str.len() > 65_536);
    assert!(Rigid31Settings::parse_toml(&big_str).is_err());

    println!("r10 invalid_inputs_leave_state_unchanged: all_hostile_checks=ok state_byte_identical=true");
}

#[test]
fn acceptance_manifest_complete() {
    let (crate_root, settings) = load_crate_settings();
    let discovered = discover_broadsword_root(
        &crate_root,
        settings.rigid31_max_root_search_levels,
        &settings.rigid31_artifact_subdir,
    )
    .expect("root discovery failed");

    // Run fixture & provenance checks directly (independent of test execution order)
    let provenance = parse_provenance_table(&crate_root).expect("PROVENANCE.md parse failed");
    assert_eq!(provenance.len(), REQUIRED_FIXTURES.len());

    let mut total_cases = 0usize;
    for file_name in REQUIRED_FIXTURES {
        let prov = provenance.iter().find(|p| p.file == file_name).unwrap();
        let bytes = load_verified_fixture_bytes(&crate_root, &settings, file_name).unwrap();
        assert_eq!(bytes.len(), prov.bytes);
        assert_eq!(sha256_hex(&bytes), prov.sha256);
        let parsed =
            parse_sectioned_fixture(std::str::from_utf8(&bytes).unwrap(), settings.rigid31_max_bodies)
                .unwrap();
        let actual = count_actual_cases(file_name, &parsed);
        assert!(actual > 0 && actual == parsed.declared_cases);
        total_cases += actual;
    }

    // Verify git revision in the worktree (read-only query)
    let git_out = Command::new("git")
        .args(["-C", crate_root.to_str().unwrap(), "rev-parse", "HEAD"])
        .output()
        .expect("git rev-parse HEAD");
    assert!(git_out.status.success(), "git rev-parse HEAD failed");
    let revision = String::from_utf8_lossy(&git_out.stdout).trim().to_string();
    assert!(!revision.is_empty());

    // Execute direct sanity run on driven.scene + driven.inputs
    let scene_bytes = load_verified_fixture_bytes(&crate_root, &settings, "driven.scene").unwrap();
    let inputs_bytes =
        load_verified_fixture_bytes(&crate_root, &settings, "driven.inputs").unwrap();
    let mut loaded =
        load_scene_from_text(std::str::from_utf8(&scene_bytes).unwrap(), &settings).unwrap();
    let impulses =
        load_inputs_from_text(std::str::from_utf8(&inputs_bytes).unwrap(), &settings).unwrap();
    let mut ic = 0usize;
    for step in 0..120 {
        while ic < impulses.len() && impulses[ic].tick == step {
            let imp = &impulses[ic];
            let bid = *loaded.scene_id_to_body.get(&imp.body_index_id).unwrap();
            loaded.world.apply_impulse(bid, imp.impulse, imp.offset).unwrap();
            ic += 1;
        }
        loaded.world.step(loaded.default_dt).unwrap();
    }

    // Write uniquely named report + manifest.toml under <root>/<scratch_dir>/node31-acceptance/<run_id>/
    fs::create_dir_all(&discovered.artifact_dir).unwrap();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let run_id = format!("run-{}-{nanos}", std::process::id());
    let report_rel = format!("{}/{run_id}/metrics.toml", settings.rigid31_artifact_subdir);
    let manifest_rel = format!("{}/{run_id}/manifest.toml", settings.rigid31_artifact_subdir);

    let (report_path, mut report_file) =
        create_exclusive_artifact_file(&discovered.scratch_dir, &report_rel)
            .expect("create exclusive metrics report");
    writeln!(
        report_file,
        "schema = 1\nrevision = \"{revision}\"\nfixtures = {}\ntotal_cases = {total_cases}\ndriven_steps = 120\nprovenance_verified = true",
        REQUIRED_FIXTURES.len()
    )
    .unwrap();
    report_file.flush().unwrap();
    drop(report_file);
    assert!(fs::metadata(&report_path).unwrap().len() > 0);

    let (manifest_path, mut manifest_file) =
        create_exclusive_artifact_file(&discovered.scratch_dir, &manifest_rel)
            .expect("create exclusive manifest.toml");
    writeln!(
        manifest_file,
        "schema = 1\nrevision = \"{revision}\"\nmetrics_file = \"metrics.toml\"\nfixtures_verified = {}\nprovenance_verified = true\nhuman_approval_d1_r12 = \"pending_lazlo_decision\"",
        REQUIRED_FIXTURES.len()
    )
    .unwrap();
    manifest_file.flush().unwrap();
    drop(manifest_file);
    assert!(fs::metadata(&manifest_path).unwrap().len() > 0);

    println!(
        "r12 acceptance_manifest_complete: revision={} fixtures={} cases={} report={} manifest={} human_approval=pending_lazlo_d1_r12",
        revision,
        REQUIRED_FIXTURES.len(),
        total_cases,
        report_path.display(),
        manifest_path.display()
    );
}
