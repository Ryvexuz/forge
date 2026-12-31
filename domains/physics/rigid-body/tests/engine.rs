mod support;

use std::time::Instant;

use rigid_body::body::{BodyDesc, BodyId, BodyKind, BodyKindSpec};
use rigid_body::joints::JointKind;
use rigid_body::replay::serialize_world_snapshot;
use rigid_body::step::World;
use rigid_body::{PhysicsError, RigidBackend, Vec3};

use support::stability::obb_obb_penetration;
use support::{load_crate_settings, sha256_hex};

fn run_1000_box_grid(backend: RigidBackend, steps: usize) -> (f64, f64, f64, f64, String) {
    let (_, settings) = load_crate_settings();
    let dt = 1.0 / 60.0;
    let mut world = World::with_backend(settings, Vec3::new(0.0, -9.81, 0.0), backend)
        .expect("construct world");

    let mut plane = BodyDesc::static_plane(Vec3::Y, 0.0);
    plane.restitution = 0.0;
    plane.friction = 0.6;
    world.add_body(&plane).expect("add ground plane");

    // 10 x 10 x 10 falling/stacking grid of 1,000 unit boxes (spacing 2.0m in X/Z so stacks stay independent)
    let mut ids: Vec<BodyId> = Vec::with_capacity(1000);
    for layer in 0..10 {
        for ix in 0..10 {
            for iz in 0..10 {
                let x = (ix as f64 - 4.5) * 2.0;
                let z = (iz as f64 - 4.5) * 2.0;
                let y = 0.52 + (layer as f64) * 1.02;
                let mut desc = BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(x, y, z));
                desc.restitution = 0.0;
                desc.friction = 0.6;
                ids.push(world.add_body(&desc).expect("add dynamic box"));
            }
        }
    }

    let t0 = Instant::now();
    let mut ke_prev_window = 0.0_f64;
    for step in 0..steps {
        world.step(dt).expect("step 1000-box grid");
        if step + 30 == steps {
            ke_prev_window = total_kinetic_energy(&world, &ids);
        }
    }
    let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let ke_final = total_kinetic_energy(&world, &ids);
    let ke_drift = (ke_final - ke_prev_window).abs();

    // Measure max penetration depth (against y=0 plane and within each 10-box vertical column)
    let mut max_pen = 0.0_f64;
    for &id in &ids {
        let b = world.arena.get(id).unwrap();
        let pen_plane = 0.5 - b.position.y;
        if pen_plane > max_pen {
            max_pen = pen_plane;
        }
    }
    for ix in 0..10 {
        for iz in 0..10 {
            for layer in 0..9 {
                let i_a = layer * 100 + ix * 10 + iz;
                let i_b = (layer + 1) * 100 + ix * 10 + iz;
                let ba = world.arena.get(ids[i_a]).unwrap();
                let bb = world.arena.get(ids[i_b]).unwrap();
                let pen = obb_obb_penetration(
                    ba.position,
                    ba.orientation,
                    Vec3::splat(0.5),
                    bb.position,
                    bb.orientation,
                    Vec3::splat(0.5),
                );
                if pen > max_pen {
                    max_pen = pen;
                }
            }
        }
    }

    let snap = serialize_world_snapshot(&world).expect("serialize snapshot");
    let hash = sha256_hex(&snap);
    (wall_ms, max_pen, ke_final, ke_drift, hash)
}

fn total_kinetic_energy(world: &World, ids: &[BodyId]) -> f64 {
    let mut ke = 0.0;
    for &id in ids {
        let b = world.arena.get(id).unwrap();
        if let BodyKind::Dynamic {
            mass,
            inertia_local,
            ..
        } = b.kind
        {
            let w_local = b.orientation.inv_rotate_vec3(b.angular_velocity);
            let rot_e = 0.5
                * (inertia_local.x * w_local.x * w_local.x
                    + inertia_local.y * w_local.y * w_local.y
                    + inertia_local.z * w_local.z * w_local.z);
            ke += 0.5 * mass * b.linear_velocity.norm_sq() + rot_e;
        }
    }
    ke
}

#[test]
fn gravity_fall_and_plane_rest() {
    let (_, settings) = load_crate_settings();
    let dt = settings.rigid31_step_seconds;
    let mut world = World::new(settings.clone(), Vec3::new(0.0, -9.81, 0.0)).unwrap();

    world
        .add_body(&BodyDesc::static_plane(Vec3::Y, 0.0))
        .unwrap();
    let box_id = world
        .add_body(&BodyDesc::dynamic_box(
            1.0,
            Vec3::splat(0.5),
            Vec3::new(0.0, 1.5, 0.0),
        ))
        .unwrap();

    for _ in 0..240 {
        world.step(dt).unwrap();
    }

    let b = world.arena.get(box_id).unwrap();
    assert!(b.position.is_finite());
    assert!(
        (b.position.y - 0.5).abs() <= 0.01,
        "box did not rest on y=0 plane: y={}",
        b.position.y
    );
    assert!(
        b.linear_velocity.norm() <= 0.02,
        "box still moving: v={:?}",
        b.linear_velocity
    );
}

#[test]
fn sphere_capsule_convexhull_trimesh_collisions() {
    let (_, settings) = load_crate_settings();
    let dt = 1.0 / 60.0;

    // 1. Static TriMesh floor (2 triangles covering [-10, 10] in X/Z at y = 0)
    let mut world = World::with_backend(
        settings.clone(),
        Vec3::new(0.0, -9.81, 0.0),
        RigidBackend::Bodies,
    )
    .unwrap();
    let floor_verts = vec![
        Vec3::new(-10.0, 0.0, -10.0),
        Vec3::new(10.0, 0.0, -10.0),
        Vec3::new(10.0, 0.0, 10.0),
        Vec3::new(-10.0, 0.0, 10.0),
    ];
    let floor_indices = vec![[0, 2, 1], [0, 3, 2]];
    let trimesh_desc = BodyDesc::static_trimesh(floor_verts, floor_indices, Vec3::ZERO);
    world.add_body(&trimesh_desc).unwrap();

    // Dynamic sphere
    let sphere_id = world
        .add_body(&BodyDesc::dynamic_sphere(
            2.0,
            0.5,
            Vec3::new(-3.0, 1.5, 0.0),
        ))
        .unwrap();

    // Dynamic capsule
    let capsule_id = world
        .add_body(&BodyDesc::dynamic_capsule(
            2.0,
            0.5,
            0.25,
            Vec3::new(0.0, 1.75, 0.0),
        ))
        .unwrap();

    // Dynamic convex hull (octahedron of radius 0.5)
    let hull_verts = vec![
        Vec3::new(0.5, 0.0, 0.0),
        Vec3::new(-0.5, 0.0, 0.0),
        Vec3::new(0.0, 0.5, 0.0),
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(0.0, 0.0, 0.5),
        Vec3::new(0.0, 0.0, -0.5),
    ];
    let hull_id = world
        .add_body(&BodyDesc::dynamic_convex_hull(
            1.5,
            hull_verts,
            Vec3::new(3.0, 1.5, 0.0),
        ))
        .unwrap();

    for _ in 0..180 {
        world.step(dt).unwrap();
    }

    let s = world.arena.get(sphere_id).unwrap();
    let c = world.arena.get(capsule_id).unwrap();
    let h = world.arena.get(hull_id).unwrap();

    assert!(
        (s.position.y - 0.5).abs() < 0.02,
        "sphere on trimesh y={} != 0.5",
        s.position.y
    );
    assert!(
        (c.position.y - 0.75).abs() < 0.02,
        "capsule on trimesh y={} != 0.75",
        c.position.y
    );
    assert!(
        h.position.y > 0.2 && h.position.y < 0.6,
        "convex hull fell through or bounced abnormally: y={}",
        h.position.y
    );

    // Confirm canonical World::new defaults to our engine
    assert_eq!(
        World::new(settings.clone(), Vec3::new(0.0, -9.81, 0.0))
            .unwrap()
            .backend(),
        RigidBackend::Bodies
    );

    // Confirm BuiltinPgs oracle rejects TriMesh cleanly with InvalidBody
    let mut builtin = World::new_determinism_oracle(settings, Vec3::new(0.0, -9.81, 0.0)).unwrap();
    let err = builtin.add_body(&trimesh_desc).unwrap_err();
    assert!(
        matches!(err, PhysicsError::InvalidBody { .. }),
        "expected InvalidBody for TriMesh in BuiltinPgs, got {err:?}"
    );
    assert_eq!(builtin.arena.len(), 0);
}

#[test]
fn joints_distance_and_hinge() {
    let (_, settings) = load_crate_settings();
    let dt = 1.0 / 60.0;
    let mut world = World::with_backend(
        settings,
        Vec3::new(0.0, -9.81, 0.0),
        RigidBackend::Bodies,
    )
    .unwrap();

    let anc = world
        .add_body(&BodyDesc::static_box(Vec3::splat(0.1), Vec3::new(0.0, 5.0, 0.0)))
        .unwrap();
    let bob = world
        .add_body(&BodyDesc::dynamic_box(1.0, Vec3::splat(0.2), Vec3::new(1.0, 5.0, 0.0)))
        .unwrap();
    world
        .add_joint(JointKind::Distance {
            body_a: anc,
            body_b: bob,
            local_anchor_a: Vec3::ZERO,
            local_anchor_b: Vec3::new(-1.0, 0.0, 0.0),
            target_distance: 0.0,
        })
        .unwrap();

    // Hinge pendulum
    let h_anc = world
        .add_body(&BodyDesc::static_box(Vec3::splat(0.1), Vec3::new(5.0, 5.0, 0.0)))
        .unwrap();
    let h_arm = world
        .add_body(&BodyDesc::dynamic_box(1.0, Vec3::splat(0.2), Vec3::new(6.0, 5.0, 0.0)))
        .unwrap();
    world
        .add_joint(JointKind::Hinge {
            body_a: h_anc,
            body_b: h_arm,
            local_anchor_a: Vec3::ZERO,
            local_anchor_b: Vec3::new(-1.0, 0.0, 0.0),
            local_axis_a: Vec3::Z,
            local_axis_b: Vec3::Z,
        })
        .unwrap();
    world
        .apply_impulse(h_arm, Vec3::new(0.0, 2.0, 0.0), Vec3::ZERO)
        .unwrap();

    for _ in 0..60 {
        world.step(dt).unwrap();
    }

    let b = world.arena.get(bob).unwrap();
    let anchor_world_b = b.transform().transform_point(Vec3::new(-1.0, 0.0, 0.0));
    let dist_err = (anchor_world_b - Vec3::new(0.0, 5.0, 0.0)).norm();
    assert!(dist_err < 0.02, "spherical/distance joint error {dist_err}");

    let arm = world.arena.get(h_arm).unwrap();
    let hinge_anchor_world = arm.transform().transform_point(Vec3::new(-1.0, 0.0, 0.0));
    let hinge_err = (hinge_anchor_world - Vec3::new(5.0, 5.0, 0.0)).norm();
    assert!(hinge_err < 0.02, "hinge anchor error {hinge_err}");
    assert!(
        (arm.position.z).abs() < 1e-3,
        "hinge should stay in Z=0 plane: z={}",
        arm.position.z
    );
}

#[test]
fn deterministic_replay_and_head_to_head_1000_boxes() {
    let steps = 180;
    let (ms_r1, pen_r1, ke_r1, drift_r1, hash_r1) = run_1000_box_grid(RigidBackend::Bodies, steps);
    let (_ms_r2, _pen_r2, _ke_r2, _drift_r2, hash_r2) = run_1000_box_grid(RigidBackend::Bodies, steps);
    assert_eq!(hash_r1, hash_r2, "Bodies 1,000-box replay must be deterministic!");

    let (ms_b, pen_b, ke_b, drift_b, hash_b) = run_1000_box_grid(RigidBackend::BuiltinPgs, steps);
    let (_, _, _, _, hash_b2) = run_1000_box_grid(RigidBackend::BuiltinPgs, steps);
    assert_eq!(hash_b, hash_b2, "BuiltinPgs 1,000-box replay must be deterministic!");

    assert!(pen_r1 <= 0.02, "Bodies max penetration too large: {pen_r1}");
    assert!(pen_b <= 0.02, "BuiltinPgs max penetration too large: {pen_b}");
    assert!(ke_r1 < 1.0, "Bodies boxes should settle near rest, KE={ke_r1}");
    assert!(ke_b < 1.0, "BuiltinPgs boxes should settle near rest, KE={ke_b}");

    println!(
        "A3/A5 1000-box ({steps} steps): BuiltinPgs wall={ms_b:.1}ms pen={pen_b:.6} ke={ke_b:.6} drift={drift_b:.6} sha={}\n\
         Bodies     wall={ms_r1:.1}ms pen={pen_r1:.6} ke={ke_r1:.6} drift={drift_r1:.6} sha={}",
        &hash_b[..12],
        &hash_r1[..12],
    );
}

#[test]
fn adversarial_zero_mass_nan_inf_rejection() {
    let (_, settings) = load_crate_settings();
    for backend in [RigidBackend::BuiltinPgs, RigidBackend::Bodies] {
        let mut world = World::with_backend(settings.clone(), Vec3::new(0.0, -9.81, 0.0), backend).unwrap();
        world
            .add_body(&BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(0.0, 2.0, 0.0)))
            .unwrap();
        let before = serialize_world_snapshot(&world).unwrap();

        // Zero mass
        assert!(world
            .add_body(&BodyDesc::dynamic_box(0.0, Vec3::splat(0.5), Vec3::ZERO))
            .is_err());
        // Negative mass
        assert!(world
            .add_body(&BodyDesc::dynamic_box(-2.0, Vec3::splat(0.5), Vec3::ZERO))
            .is_err());
        // NaN mass
        assert!(world
            .add_body(&BodyDesc::dynamic_box(f64::NAN, Vec3::splat(0.5), Vec3::ZERO))
            .is_err());
        // NaN position
        assert!(world
            .add_body(&BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(f64::NAN, 0.0, 0.0)))
            .is_err());
        // Inf velocity
        let mut inf_vel = BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::ZERO);
        inf_vel.linear_velocity = Vec3::new(f64::INFINITY, 0.0, 0.0);
        assert!(world.add_body(&inf_vel).is_err());
        // NaN sphere radius
        assert!(world
            .add_body(&BodyDesc::dynamic_sphere(1.0, f64::NAN, Vec3::ZERO))
            .is_err());
        // Invalid TriMesh index
        assert!(world
            .add_body(&BodyDesc::static_trimesh(
                vec![Vec3::ZERO, Vec3::X, Vec3::Y],
                vec![[0, 1, 99]],
                Vec3::ZERO
            ))
            .is_err());
        // NaN inertia
        let bad_inertia = BodyDesc {
            kind: BodyKindSpec::Dynamic {
                mass: 1.0,
                inertia_local: Some(Vec3::new(f64::NAN, 1.0, 1.0)),
            },
            ..BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::ZERO)
        };
        assert!(world.add_body(&bad_inertia).is_err());
        // Invalid gravity in constructor
        assert!(World::with_backend(settings.clone(), Vec3::new(0.0, f64::NAN, 0.0), backend).is_err());

        let after = serialize_world_snapshot(&world).unwrap();
        assert_eq!(before, after, "failed operations mutated world state for {backend:?}");
    }
}

#[test]
fn adversarial_ccd_tunneling_enabled_vs_disabled() {
    let (_, settings) = load_crate_settings();
    let dt = 1.0 / 60.0;

    let run_bullet = |ccd_on: bool| -> f64 {
        let mut world = World::with_backend(
            settings.clone(),
            Vec3::ZERO,
            RigidBackend::Bodies,
        )
        .unwrap();
        if !ccd_on {
            world.set_sweep(false);
        } else {
            world.set_sweep(true);
        }

        // Thin wall at x = 2.0 (thickness = 0.02 m)
        world
            .add_body(&BodyDesc::static_box(
                Vec3::new(0.01, 2.0, 2.0),
                Vec3::new(2.0, 0.0, 0.0),
            ))
            .unwrap();

        // Fast dynamic sphere at x = 0.0 moving at 300 m/s (+5.0 m per step)
        let mut bullet = BodyDesc::dynamic_sphere(1.0, 0.05, Vec3::ZERO);
        bullet.linear_velocity = Vec3::new(300.0, 0.0, 0.0);
        let bid = world.add_body(&bullet).unwrap();
        world.set_body_ccd(bid, ccd_on).unwrap();

        for _ in 0..3 {
            world.step(dt).unwrap();
        }
        world.arena.get(bid).unwrap().position.x
    };

    let x_no_ccd = run_bullet(false);
    let x_with_ccd = run_bullet(true);
    println!("Adversarial CCD tunneling: x_no_ccd={x_no_ccd:.3}m (tunneled past x=2.0), x_with_ccd={x_with_ccd:.3}m (stopped by wall)");

    assert!(
        x_no_ccd > 3.0,
        "expected projectile without CCD to tunnel past x=2.0 wall, got x={x_no_ccd}"
    );
    assert!(
        x_with_ccd <= 2.01,
        "expected projectile WITH CCD not to tunnel past x=2.0 wall, got x={x_with_ccd}"
    );
}

#[test]
fn adversarial_resting_sleep_stability() {
    let (_, settings) = load_crate_settings();
    let dt = 1.0 / 60.0;
    let mut world = World::with_backend(
        settings,
        Vec3::new(0.0, -9.81, 0.0),
        RigidBackend::Bodies,
    )
    .unwrap();

    world
        .add_body(&BodyDesc::static_plane(Vec3::Y, 0.0))
        .unwrap();
    let mut ids = Vec::new();
    for i in 0..10 {
        let mut b = BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(0.0, 0.5 + i as f64, 0.0));
        b.friction = 0.6;
        b.restitution = 0.0;
        ids.push(world.add_body(&b).unwrap());
    }

    for _ in 0..360 {
        world.step(dt).unwrap();
    }

    let sleeping_count = ids
        .iter()
        .filter(|&&id| world.is_body_sleeping(id).unwrap())
        .count();
    let ke = total_kinetic_energy(&world, &ids);
    println!("Adversarial resting sleep: {sleeping_count}/10 sleeping, residual KE={ke:.6e} J");

    assert_eq!(sleeping_count, 10, "all 10 resting boxes should enter sleep");
    assert!(ke < 1e-6, "sleeping stack should have near-zero KE, got {ke}");
}

#[test]
fn adversarial_overflow_nan_joint_and_vel_rejected() {
    use rigid_body::body::{Body, BodyArena};
    use rigid_body::joints::JointArena;
    use rigid_body::own_backend::OwnBackend;
    use rigid_body::Quat;

    let (_, settings) = load_crate_settings();
    let mut state = OwnBackend::new(&settings, Vec3::new(0.0, -9.81, 0.0)).unwrap();
    let mut arena = BodyArena::new(16);

    let b1 = arena
        .insert(
            &BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(0.0, 2.0, 0.0)),
            &settings,
        )
        .unwrap();
    let b2 = arena
        .insert(
            &BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(2.0, 2.0, 0.0)),
            &settings,
        )
        .unwrap();
    state.insert_body(arena.get(b1).unwrap()).unwrap();
    state.insert_body(arena.get(b2).unwrap()).unwrap();

    // 1. Direct OwnBackend::set_velocity rejects NaN / Inf / f32-overflow
    assert!(matches!(
        state.set_velocity(b1, Vec3::new(f64::NAN, 0.0, 0.0), Vec3::ZERO),
        Err(PhysicsError::NonFinite { .. })
    ));
    assert!(matches!(
        state.set_velocity(b1, Vec3::new(1e50, 0.0, 0.0), Vec3::ZERO),
        Err(PhysicsError::NonFinite { .. })
    ));

    // 2. World(Bodies) & direct OwnBackend::add_joint reject NaN & f32-overflow joints
    let mut rw = World::new(settings.clone(), Vec3::new(0.0, -9.81, 0.0)).unwrap();
    let rb1 = rw
        .add_body(&BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(0.0, 2.0, 0.0)))
        .unwrap();
    let rb2 = rw
        .add_body(&BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(2.0, 2.0, 0.0)))
        .unwrap();
    assert!(rw
        .add_joint(JointKind::Distance {
            body_a: rb1,
            body_b: rb2,
            local_anchor_a: Vec3::ZERO,
            local_anchor_b: Vec3::ZERO,
            target_distance: f64::NAN,
        })
        .is_err());

    let mut wide_settings = settings.clone();
    wide_settings.rigid31_coord_abs_max = 1e60;
    let mut wide_joints = JointArena::new(8);
    let jid = wide_joints
        .add_joint(
            JointKind::Distance {
                body_a: b1,
                body_b: b2,
                local_anchor_a: Vec3::new(1e50, 0.0, 0.0),
                local_anchor_b: Vec3::ZERO,
                target_distance: 1.0,
            },
            &arena,
            &wide_settings,
        )
        .unwrap();
    let j_overflow = wide_joints.iter().find(|j| j.id == jid).unwrap();
    assert!(matches!(
        state.add_joint(j_overflow),
        Err(PhysicsError::NonFinite { .. })
    ));

    // 3. Direct OwnBackend::insert_body rejects f32-overflowing mass/position
    let bad_body = Body {
        id: BodyId::new(9, 0),
        kind: BodyKind::Dynamic {
            mass: 1e50,
            inv_mass: 1e-50,
            inertia_local: Vec3::ONE,
            inv_inertia_local: Vec3::ONE,
        },
        shape: rigid_body::body::Shape::Box {
            half_extents: Vec3::splat(0.5),
        },
        position: Vec3::ZERO,
        orientation: Quat::IDENTITY,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
        pseudo_linear_velocity: Vec3::ZERO,
        pseudo_angular_velocity: Vec3::ZERO,
        restitution: 0.0,
        friction: 0.5,
        active: true,
    };
    assert!(matches!(
        state.insert_body(&bad_body),
        Err(PhysicsError::NonFinite { .. })
    ));

    // 4. Direct OwnBackend::step rejects zero / non-finite dt
    assert!(state.step(0.0, &mut arena, &settings).is_err());
    assert!(state.step(f64::NAN, &mut arena, &settings).is_err());
}

/// The engine takes 128 corners in one hull. A stone of 1,000 is not made simpler for that.
#[test]
fn a_stone_of_a_thousand_corners_rests_on_its_real_shape() {
    let (_, settings) = load_crate_settings();
    let mut world = World::new(settings, Vec3::new(0.0, -9.81, 0.0)).unwrap();
    world
        .add_body(&BodyDesc::static_plane(Vec3::Y, 0.0))
        .unwrap();
    // Even over a ball, in a spiral.
    let corners: Vec<Vec3> = (0..1000)
        .map(|i| {
            let y = 1.0 - (2.0 * f64::from(i) + 1.0) / 1000.0;
            let (sin, cos) = (2.399_963 * f64::from(i)).sin_cos();
            let across = (1.0 - y * y).sqrt();
            Vec3::new(0.5 * across * cos, 0.35 * y, 0.45 * across * sin)
        })
        .collect();
    let mut stone = BodyDesc::dynamic_convex_hull(10.0, corners.clone(), Vec3::new(0.0, 0.6, 0.0));
    stone.friction = 0.6;
    let stone = world.add_body(&stone).unwrap();
    for _ in 0..600 {
        world.step(1.0 / 60.0).unwrap();
    }
    let body = world.arena.get(stone).unwrap();
    let low = corners
        .iter()
        .map(|&p| body.position.y + body.orientation.rotate_vec3(p).y)
        .fold(f64::MAX, f64::min);
    assert!(low.abs() < 1e-3, "its lowest corner is at {low} m");
    assert!(world.is_body_sleeping(stone).unwrap());
}

/// What falls for longer than it takes to reach the limit of the settings goes on at that speed.
#[test]
fn a_fall_stays_at_the_limit_of_the_settings() {
    let (_, settings) = load_crate_settings();
    let limit = settings.rigid31_vel_abs_max;
    let mut world = World::new(settings, Vec3::new(0.0, -9.81, 0.0)).unwrap();
    let mut ball = BodyDesc::dynamic_sphere(1.0, 0.1, Vec3::ZERO);
    ball.linear_velocity = Vec3::new(0.0, 1.0 - limit, 0.0);
    let ball = world.add_body(&ball).unwrap();
    for _ in 0..60 {
        world.step(1.0 / 60.0).unwrap();
    }
    let speed = -world.arena.get(ball).unwrap().linear_velocity.y;
    assert!((speed / limit - 1.0).abs() < 1e-6, "{speed} m/s");
}

/// Many at once are what they are one by one, with either solver, and none is there if one cannot be used.
#[test]
fn many_at_once_are_the_same_as_one_by_one() {
    let (_, settings) = load_crate_settings();
    for backend in [RigidBackend::Bodies, RigidBackend::BuiltinPgs] {
        let world = || {
            let mut world =
                World::with_backend(settings.clone(), Vec3::new(0.0, -9.81, 0.0), backend).unwrap();
            world.add_body(&BodyDesc::static_plane(Vec3::Y, 0.0)).unwrap();
            world
        };
        let mut pieces: Vec<BodyDesc> = (0..60)
            .map(|i| {
                let middle = Vec3::new(1.1 * f64::from(i % 5), 0.6 + 1.1 * f64::from(i / 5), 0.0);
                match i % 3 {
                    0 => BodyDesc::dynamic_sphere(1.0, 0.5, middle),
                    // Of two sizes, so that what was made last is not always the right one.
                    n => BodyDesc::dynamic_box(1.0, Vec3::splat(0.2 + 0.1 * f64::from(n)), middle),
                }
            })
            .collect();
        let (mut one_by_one, mut at_once, mut refused) = (world(), world(), world());

        pieces.push(BodyDesc::dynamic_box(-1.0, Vec3::splat(0.5), Vec3::ZERO));
        assert!(refused.add_bodies(&pieces).is_err());
        assert_eq!(refused.arena.len(), 1);
        pieces.pop();

        let ids = at_once.add_bodies(&pieces).unwrap();
        let singly: Vec<BodyId> = (pieces.iter())
            .map(|piece| one_by_one.add_body(piece).unwrap())
            .collect();
        assert_eq!(ids, singly);
        for _ in 0..30 {
            one_by_one.step(1.0 / 60.0).unwrap();
            at_once.step(1.0 / 60.0).unwrap();
        }
        for id in ids {
            let [a, b] = [&one_by_one, &at_once].map(|world| world.arena.get(id).unwrap());
            assert_eq!((a.position, a.orientation), (b.position, b.orientation));
        }
    }
}
