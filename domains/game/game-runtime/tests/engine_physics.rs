//! `game_runtime::physics` facade: our own engine on solid ground and the bit-exact kinematic
//! fallback behind `PlayConfig`.

use game_runtime::physics::{
    BodyDrive, BodyId, BodyShape, BodyState, ContactBody, EnginePhysicsWorld, KinematicFallback,
    PhysicsBackend, PhysicsSettings, PhysicsWorld, TerrainField,
};
use game_runtime::play::{FIXED_DT, PlayConfig, PlayableGame};

const TICKS: usize = 300;
const PUSH_START_TICK: usize = 60;
const PUSH_SPEED: f32 = 5.0;
const PROP_MASS_KG: f32 = 20.0;
const PROP_HALF: f32 = 0.4;

/// 32x32 cells over 64 m: rolling hills on a gentle +x incline.
fn test_terrain() -> TerrainField {
    let n = 32;
    let size = 64.0_f32;
    let cell = size / n as f32;
    let mut heights = Vec::with_capacity((n + 1) * (n + 1));
    for row in 0..=n {
        for col in 0..=n {
            let x = col as f32 * cell - size * 0.5;
            let z = row as f32 * cell - size * 0.5;
            heights.push(2.5 * (0.13 * x).sin() * (0.09 * z).cos() + 0.04 * x);
        }
    }
    TerrainField::new(n, size, heights).expect("valid test terrain")
}

fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [x, y, z, w] = q;
    let t = [
        2.0 * (y * v[2] - z * v[1]),
        2.0 * (z * v[0] - x * v[2]),
        2.0 * (x * v[1] - y * v[0]),
    ];
    [
        v[0] + w * t[0] + (y * t[2] - z * t[1]),
        v[1] + w * t[1] + (z * t[0] - x * t[2]),
        v[2] + w * t[2] + (x * t[1] - y * t[0]),
    ]
}

/// Lowest surface points to test against the ground: box corners or the capsule bottom.
fn probe_points(s: &BodyState) -> Vec<[f32; 3]> {
    match s.shape {
        BodyShape::Box { half_extents: h } => {
            let mut pts = Vec::with_capacity(8);
            for sx in [-1.0, 1.0] {
                for sy in [-1.0, 1.0] {
                    for sz in [-1.0, 1.0] {
                        let r = rotate(s.rotation, [sx * h[0], sy * h[1], sz * h[2]]);
                        pts.push([s.center[0] + r[0], s.center[1] + r[1], s.center[2] + r[2]]);
                    }
                }
            }
            pts
        }
        BodyShape::Capsule { .. } => vec![s.base],
    }
}

struct SimReport {
    hashes: Vec<u64>,
    tunneling_events: usize,
    max_penetration_m: f32,
    target_rest_speed: f32,
    target_rest_x: f32,
    target_max_momentum_x: f32,
    target_final_x: f32,
    player_target_impulse: f32,
    player_grounded_after_settle: bool,
    player_ground_ray_error_m: f32,
}

/// Heightfield + 10 dropped boxes + a character capsule that walks into box 0 from tick 60.
fn simulate() -> SimReport {
    let terrain = test_terrain();
    let mut world = EnginePhysicsWorld::new(PhysicsSettings {
        edge_margin_m: 1.0,
        ..PhysicsSettings::default()
    })
    .unwrap();
    world.add_heightfield(&terrain);
    assert_eq!(world.backend(), PhysicsBackend::Engine);

    // Box 0 sits in the player's path; boxes 1..10 drop onto a ring of hills.
    let mut props = Vec::new();
    let target_xz = [-4.0_f32, 0.0_f32];
    props.push(world.spawn_dynamic_box(
        [
            target_xz[0],
            terrain.height_at(target_xz[0], target_xz[1]) + 0.3,
            target_xz[1],
        ],
        [PROP_HALF; 3],
        PROP_MASS_KG,
    ));
    for i in 1..10 {
        let a = i as f32 * std::f32::consts::TAU / 9.0;
        let (x, z) = (14.0 * a.cos(), 14.0 * a.sin());
        let drop = 1.0 + 0.5 * i as f32;
        props.push(world.spawn_dynamic_box(
            [x, terrain.height_at(x, z) + drop, z],
            [PROP_HALF; 3],
            PROP_MASS_KG,
        ));
    }
    let target = props[0];
    let player = world.spawn_dynamic_capsule(
        [-10.0, terrain.height_at(-10.0, 0.0) + 0.05, 0.0],
        0.35,
        0.55,
        75.0,
    );
    assert_eq!(world.body_count(), 11);

    let mut report = SimReport {
        hashes: Vec::with_capacity(TICKS),
        tunneling_events: 0,
        max_penetration_m: 0.0,
        target_rest_speed: f32::NAN,
        target_rest_x: f32::NAN,
        target_max_momentum_x: 0.0,
        target_final_x: f32::NAN,
        player_target_impulse: 0.0,
        player_grounded_after_settle: false,
        player_ground_ray_error_m: f32::NAN,
    };

    for tick in 0..TICKS {
        if tick >= PUSH_START_TICK {
            let s = world.body_state(player).expect("player body");
            assert!(world.drive_body(
                player,
                BodyDrive {
                    base: s.base,
                    linvel: [PUSH_SPEED, s.linvel[1], 0.0],
                    grounded: s.grounded,
                },
            ));
        }
        world.step(FIXED_DT);

        for i in 0..world.body_count() {
            let id = BodyId::from_index(i);
            let s = world.body_state(id).expect("body state");
            assert!(
                s.center.iter().all(|v| v.is_finite()),
                "body {i} went non-finite"
            );
            if s.center[1] < terrain.height_at(s.center[0], s.center[2]) {
                report.tunneling_events += 1;
            }
            for p in probe_points(&s) {
                let pen = terrain.height_at(p[0], p[2]) - p[1];
                report.max_penetration_m = report.max_penetration_m.max(pen);
            }
        }

        let t = world.body_state(target).expect("target");
        if tick == PUSH_START_TICK - 1 {
            report.target_rest_speed =
                (t.linvel[0].powi(2) + t.linvel[1].powi(2) + t.linvel[2].powi(2)).sqrt();
            report.target_rest_x = t.center[0];
            let p = world.body_state(player).expect("player");
            report.player_grounded_after_settle = p.grounded;
            let hit = world
                .raycast(p.center, [0.0, -1.0, 0.0], 10.0, Some(player))
                .expect("ground under the settled player");
            assert_eq!(hit.hit, ContactBody::Terrain);
            report.player_ground_ray_error_m =
                (hit.point[1] - terrain.height_at(hit.point[0], hit.point[2])).abs();
        }
        if tick >= PUSH_START_TICK {
            report.target_max_momentum_x =
                report.target_max_momentum_x.max(t.mass_kg * t.linvel[0]);
            for c in world.contacts() {
                let pair = (c.a, c.b);
                if pair == (ContactBody::Body(target), ContactBody::Body(player)) {
                    let mag =
                        (c.impulse[0].powi(2) + c.impulse[1].powi(2) + c.impulse[2].powi(2)).sqrt();
                    report.player_target_impulse += mag;
                }
            }
        }
        report.target_final_x = t.center[0];
        report.hashes.push(world.snapshot_hash());
    }
    report
}

#[test]
fn engine_heightfield_props_player_300_ticks_replay_deterministic_without_tunneling() {
    let a = simulate();
    let b = simulate();
    assert_eq!(a.hashes.len(), TICKS);
    assert_eq!(
        a.hashes, b.hashes,
        "replay hash diverged between identical runs"
    );
    let distinct: std::collections::BTreeSet<_> = a.hashes.iter().collect();
    assert!(
        distinct.len() > TICKS / 2,
        "simulation barely moved: {} distinct hashes",
        distinct.len()
    );

    eprintln!(
        "max penetration {} m, distinct hashes {}",
        a.max_penetration_m,
        distinct.len()
    );
    assert_eq!(
        a.tunneling_events, 0,
        "a body centre fell below the heightfield"
    );
    assert!(
        a.max_penetration_m < 0.05,
        "deepest heightfield penetration {} m",
        a.max_penetration_m
    );
}

#[test]
fn engine_player_push_transfers_real_impulse_to_prop() {
    let r = simulate();
    eprintln!(
        "rest speed {} m/s, player->prop impulse {} N*s, max momentum {} kg*m/s, travel {} m",
        r.target_rest_speed,
        r.player_target_impulse,
        r.target_max_momentum_x,
        r.target_final_x - r.target_rest_x
    );
    assert!(
        r.target_rest_speed < 0.05,
        "target prop not at rest before the push: {} m/s",
        r.target_rest_speed
    );
    assert!(
        r.player_target_impulse > 1.0,
        "no player/prop contact impulse: {} N*s",
        r.player_target_impulse
    );
    // A 20 kg prop pushed at 5 m/s must carry real +x momentum and travel with the player.
    assert!(
        r.target_max_momentum_x > 0.5 * PROP_MASS_KG,
        "prop momentum along the push only {} kg*m/s",
        r.target_max_momentum_x
    );
    assert!(
        r.target_final_x - r.target_rest_x > 1.0,
        "prop moved only {} m along the push",
        r.target_final_x - r.target_rest_x
    );
}

#[test]
fn engine_raycast_grounding_error_below_1mm() {
    let terrain = test_terrain();
    let mut engine = EnginePhysicsWorld::new(PhysicsSettings::default()).unwrap();
    engine.add_heightfield(&terrain);
    let mut fallback = KinematicFallback::new(PhysicsSettings::default());
    fallback.add_heightfield(&terrain);

    let mut max_err = [0.0_f32; 2];
    let mut casts = 0;
    for i in 0..41 {
        for j in 0..41 {
            // Irrational-ish offsets land on both triangles of many cells.
            let x = -30.0 + i as f32 * 1.4637;
            let z = -30.0 + j as f32 * 1.4417;
            let rays = [
                ([x, 40.0, z], [0.0, -1.0, 0.0]),
                ([x - 6.0, 30.0, z + 3.0], [0.25, -1.0, -0.125]),
            ];
            for (origin, dir) in rays {
                for (k, world) in [&engine as &dyn PhysicsWorld, &fallback]
                    .into_iter()
                    .enumerate()
                {
                    let hit = world
                        .raycast(origin, dir, 100.0, None)
                        .unwrap_or_else(|| panic!("ray {origin:?} {dir:?} missed (backend {k})"));
                    assert_eq!(hit.hit, ContactBody::Terrain);
                    assert!(
                        hit.normal[1] > 0.0,
                        "ground normal must face up: {:?}",
                        hit.normal
                    );
                    let err = (hit.point[1] - terrain.height_at(hit.point[0], hit.point[2])).abs();
                    max_err[k] = max_err[k].max(err);
                }
                casts += 1;
            }
        }
    }
    assert_eq!(casts, 41 * 41 * 2);
    eprintln!(
        "ray grounding error engine {} m, fallback {} m",
        max_err[0], max_err[1]
    );
    assert!(
        max_err[0] < 1e-3,
        "engine ray grounding error {} m",
        max_err[0]
    );
    assert!(
        max_err[1] < 1e-3,
        "fallback ray grounding error {} m",
        max_err[1]
    );

    let settled = simulate();
    assert!(
        settled.player_grounded_after_settle,
        "settled capsule must report grounded"
    );
    assert!(
        settled.player_ground_ray_error_m < 1e-3,
        "player ground probe error {} m",
        settled.player_ground_ray_error_m
    );
}

/// The runner's pre-facade grounding block, verbatim, as the parity oracle.
fn legacy_runner_integration(
    terrain: &TerrainField,
    pos: &mut [f32; 3],
    vel: &mut [f32; 3],
    grounded: &mut bool,
    was_grounded: bool,
    jumped: bool,
    dt: f32,
) {
    const PLAYER_GRAVITY: f32 = -22.0;
    const WORLD_HALF: f32 = 96.0 * 0.5;
    vel[1] += PLAYER_GRAVITY * dt;
    pos[0] = (pos[0] + vel[0] * dt).clamp(-WORLD_HALF + 2.0, WORLD_HALF - 2.0);
    pos[1] += vel[1] * dt;
    pos[2] = (pos[2] + vel[2] * dt).clamp(-WORLD_HALF + 2.0, WORLD_HALF - 2.0);

    let ground_y = terrain.height_at(pos[0], pos[2]);
    if pos[1] <= ground_y {
        pos[1] = ground_y;
        if vel[1] < 0.0 {
            vel[1] = 0.0;
        }
        *grounded = true;
    } else if was_grounded && !jumped && pos[1] - ground_y <= 0.45 {
        pos[1] = ground_y;
        vel[1] = 0.0;
        *grounded = true;
    } else if pos[1] - ground_y > 0.18 {
        *grounded = false;
    }
}

#[test]
fn kinematic_fallback_matches_legacy_runner_integration_bit_for_bit() {
    let game = PlayableGame::new();
    let terrain = game.terrain_field();
    assert_eq!(terrain.grid_n(), 64);
    assert_eq!(terrain.world_size(), 96.0);
    // The game's public height lookup and the field share one sampler.
    for k in 0..500 {
        let x = -50.0 + k as f32 * 0.2003;
        let z = 47.0 - k as f32 * 0.1897;
        assert_eq!(
            game.terrain_height_at(x, z).to_bits(),
            terrain.height_at(x, z).to_bits()
        );
    }

    let mut fallback = KinematicFallback::new(PlayableGame::physics_settings());
    fallback.add_heightfield(&terrain);
    let body = fallback.spawn_dynamic_capsule([0.0; 3], 0.35, 0.55, 75.0);

    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut rnd = move |lo: f32, hi: f32| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        lo + (hi - lo) * ((seed >> 40) as f32 / (1u64 << 24) as f32)
    };
    let mut checked = 0;
    for _ in 0..20_000 {
        let x = rnd(-52.0, 52.0);
        let z = rnd(-52.0, 52.0);
        let mut pos = [x, terrain.height_at(x, z) + rnd(-1.0, 1.2), z];
        let mut vel = [rnd(-20.0, 20.0), rnd(-15.0, 10.0), rnd(-20.0, 20.0)];
        let was_grounded = rnd(0.0, 1.0) < 0.6;
        let jumped = was_grounded && rnd(0.0, 1.0) < 0.2;
        let mut grounded = was_grounded && !jumped;
        let dt = if rnd(0.0, 1.0) < 0.8 {
            FIXED_DT
        } else {
            rnd(0.001, 0.05)
        };

        assert!(fallback.drive_body(
            body,
            BodyDrive {
                base: pos,
                linvel: vel,
                grounded
            }
        ));
        fallback.step(dt);
        let got = fallback.body_state(body).expect("fallback body");

        legacy_runner_integration(
            &terrain,
            &mut pos,
            &mut vel,
            &mut grounded,
            was_grounded,
            jumped,
            dt,
        );
        assert_eq!(
            got.base.map(f32::to_bits),
            pos.map(f32::to_bits),
            "position bits"
        );
        assert_eq!(
            got.linvel.map(f32::to_bits),
            vel.map(f32::to_bits),
            "velocity bits"
        );
        assert_eq!(got.grounded, grounded);
        checked += 1;
    }
    assert_eq!(checked, 20_000);
}

fn runner_trace(mut game: PlayableGame, ticks: usize) -> Vec<([u32; 3], [u32; 3], bool, u64)> {
    let mut out = Vec::with_capacity(ticks);
    for t in 0..ticks {
        let mut input = game.autoplay_input();
        if t % 97 == 50 {
            input.jump = true;
        }
        game.step(&input, FIXED_DT);
        out.push((
            game.player_pos.map(f32::to_bits),
            game.player_vel.map(f32::to_bits),
            game.grounded,
            game.physics().snapshot_hash(),
        ));
    }
    out
}

#[test]
fn default_play_config_replays_new_bit_for_bit() {
    assert!(!PlayConfig::default().use_engine_physics);
    let configured = PlayableGame::with_config(PlayConfig::default());
    assert_eq!(
        configured.physics().backend(),
        PhysicsBackend::KinematicFallback
    );
    assert_eq!(
        PlayableGame::new().physics().backend(),
        PhysicsBackend::KinematicFallback
    );
    let a = runner_trace(PlayableGame::new(), 600);
    let b = runner_trace(configured, 600);
    assert_eq!(a, b);
}

/// One autoplay run of `TICKS` ticks.
struct RunnerRun {
    /// Per tick: runner position bits and the physics snapshot hash.
    trace: Vec<([u32; 3], u64)>,
    /// Deepest runner base below the analytic ground.
    worst_below: f32,
    grounded_ticks: usize,
    moved_m: f32,
}

fn runner_run(config: PlayConfig) -> RunnerRun {
    let mut game = PlayableGame::with_config(config);
    let terrain = game.terrain_field();
    let start = game.player_pos;
    let mut run = RunnerRun {
        trace: Vec::with_capacity(TICKS),
        worst_below: 0.0,
        grounded_ticks: 0,
        moved_m: 0.0,
    };
    for t in 0..TICKS {
        let mut input = game.autoplay_input();
        if t % 97 == 50 {
            input.jump = true;
        }
        game.step(&input, FIXED_DT);
        let p = game.player_pos;
        run.worst_below = run.worst_below.max(terrain.height_at(p[0], p[2]) - p[1]);
        run.grounded_ticks += usize::from(game.grounded);
        run.trace
            .push((p.map(f32::to_bits), game.physics().snapshot_hash()));
    }
    let end = game.player_pos;
    run.moved_m = ((end[0] - start[0]).powi(2) + (end[2] - start[2]).powi(2)).sqrt();
    run
}

#[test]
fn engine_play_config_drives_runner_deterministically() {
    let config = PlayConfig {
        use_engine_physics: true,
    };
    let game = PlayableGame::with_config(config);
    assert_eq!(game.play_config(), config);
    assert_eq!(game.physics().backend(), PhysicsBackend::Engine);
    let capsule = game
        .physics()
        .body_state(game.player_body())
        .expect("runner capsule");
    let BodyShape::Capsule {
        half_height,
        radius,
    } = capsule.shape
    else {
        panic!("runner must be a capsule, got {:?}", capsule.shape);
    };
    // 1.8 m tall runner with 0.55 m caps.
    assert!((2.0 * (half_height + radius) - 1.8).abs() < 1e-6);
    assert_eq!(radius, 0.55);
    assert_eq!(capsule.mass_kg, 75.0);

    let engine = runner_run(config);
    let replay = runner_run(config);
    assert_eq!(engine.trace, replay.trace, "engine runner replay diverged");

    let kinematic = runner_run(PlayConfig::default());
    let positions = |r: &RunnerRun| r.trace.iter().map(|e| e.0).collect::<Vec<_>>();
    assert_ne!(
        positions(&engine),
        positions(&kinematic),
        "engine config must actually change the runner's integration"
    );
    eprintln!(
        "engine: sink {} m, grounded {}/{TICKS}, moved {} m; kinematic: sink {} m, grounded {}/{TICKS}, moved {} m",
        engine.worst_below,
        engine.grounded_ticks,
        engine.moved_m,
        kinematic.worst_below,
        kinematic.grounded_ticks,
        kinematic.moved_m
    );
    assert!(
        engine.worst_below < 0.05,
        "runner sank {} m into the heightfield",
        engine.worst_below
    );
    assert!(
        engine.grounded_ticks * 4 >= kinematic.grounded_ticks * 3,
        "engine runner grounded {} ticks vs kinematic {}",
        engine.grounded_ticks,
        kinematic.grounded_ticks
    );
    assert!(
        engine.moved_m > 3.0,
        "runner moved only {} m under engine",
        engine.moved_m
    );
}

#[test]
fn physics_backends_and_game_stay_thread_safe() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<KinematicFallback>();
    assert_send_sync::<EnginePhysicsWorld>();
    assert_send_sync::<PlayableGame>();
}
