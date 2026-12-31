//! Standalone tests for all joint kinds using a minimal substep loop (gravity, warm, push, move,
//! relax) matching DESIGN.md step 3.

use core::f32::consts::{FRAC_PI_2, PI, TAU};

use bodies::NONE;
use bodies::body::{Body, Kind, State, flag};
use bodies::joint::{
    AxisMotion, Ball, Distance, Drive, Fixed, Free, Gear, Hinge, Joint, JointError, JointKind,
    Muscle, Pulley, RackAndPinion, Slider, SwingTwist, world_body,
};
use bodies::math::{
    Mat3, Pose, Quat, Vec3, acos, atan2, outside, quat_between, quat_from_axis_angle, sin, turned,
    unit,
};
use bodies::step::Step;
use bodies::tuning::{MOST_SPEED, MOST_TURN};

const G: f32 = 9.81;
const DT: f32 = 1.0 / 60.0;

/// Creates a dynamic sphere body.
fn sphere(mass: f32, radius: f32, pos: Vec3) -> Body {
    let i = 0.4 * mass * radius * radius;
    dynamic_body(mass, Vec3::splat(i), pos, Quat::IDENTITY)
}

/// Creates a dynamic box body with full side lengths `size`.
fn box_body(mass: f32, size: Vec3, pos: Vec3) -> Body {
    let ix = mass * (size.y * size.y + size.z * size.z) / 12.0;
    let iy = mass * (size.x * size.x + size.z * size.z) / 12.0;
    let iz = mass * (size.x * size.x + size.y * size.y) / 12.0;
    dynamic_body(mass, Vec3::new(ix, iy, iz), pos, Quat::IDENTITY)
}

/// Creates a dynamic upright capsule (along local Y) with total height `height` and `radius`.
fn capsule(mass: f32, radius: f32, height: f32, pos: Vec3) -> Body {
    let cyl = (height - 2.0 * radius).max(0.0);
    // Approximate capsule as cylinder + hemispheres inertia.
    let i_xz = mass * (3.0 * radius * radius + height * height) / 12.0;
    let i_y = mass * (0.4 * radius * radius + 0.1 * radius * cyl).max(0.4 * radius * radius);
    dynamic_body(mass, Vec3::new(i_xz, i_y, i_xz), pos, Quat::IDENTITY)
}

fn dynamic_body(mass: f32, diag_inertia: Vec3, pos: Vec3, turn: Quat) -> Body {
    let local_inertia = Mat3::from_diagonal(diag_inertia);
    let local_inverse_inertia = Mat3::from_diagonal(Vec3::new(
        1.0 / diag_inertia.x,
        1.0 / diag_inertia.y,
        1.0 / diag_inertia.z,
    ));
    let inverse_inertia = outside(turn, &local_inverse_inertia);
    Body {
        kind: Kind::Dynamic,
        flags: flag::DYNAMIC,
        generation: 0,
        awake: 0,
        island: 0,
        pose: Pose::new(pos, turn),
        centre: pos,
        local_centre: Vec3::ZERO,
        velocity: Vec3::ZERO,
        spin: Vec3::ZERO,
        force: Vec3::ZERO,
        torque: Vec3::ZERO,
        inverse_mass: 1.0 / mass,
        local_inertia,
        local_inverse_inertia,
        inverse_inertia,
        gravity_scale: 1.0,
        linear_damping: 0.0,
        angular_damping: 0.0,
        last_centre: pos,
        last_turn: turn,
        inner: 0.1,
        roam: 0.0,
        outer: 1.0,
        sleep_speed: 0.0,
        sleep_after: 0.0,
        still: 0.0,
        colliders: Vec::new(),
        contacts: Vec::new(),
        joints: Vec::new(),
        user: 0,
        axle: Default::default(),
        whole_turns: 0,
    }
}

fn kinematic_body(pos: Vec3) -> Body {
    let mut b = world_body();
    b.kind = Kind::Kinematic;
    b.pose.at = pos;
    b.centre = pos;
    b.last_centre = pos;
    b
}

fn static_body(pos: Vec3) -> Body {
    let mut b = world_body();
    b.pose.at = pos;
    b.centre = pos;
    b.last_centre = pos;
    b
}

/// Minimal standalone step loop following DESIGN.md step 3:
/// gravity & damping -> warm -> push -> move -> relax, one joint after another.
fn step_joints(bodies: &mut [Body], joints: &mut [Joint], step: &Step) {
    let world = world_body();

    // 1. Prepare all joints against current body poses and inertias.
    for joint in joints.iter_mut() {
        let a = if joint.bodies[0] == NONE {
            &world
        } else {
            &bodies[joint.bodies[0] as usize]
        };
        let b = if joint.bodies[1] == NONE {
            &world
        } else {
            &bodies[joint.bodies[1] as usize]
        };
        joint.prepare(a, b, step);
    }

    // 2. Build dense solver states.
    let mut states: Vec<State> = bodies
        .iter()
        .map(|b| State {
            velocity: b.velocity,
            inverse_mass: if b.flags & flag::DYNAMIC != 0 {
                b.inverse_mass
            } else {
                0.0
            },
            spin: b.spin,
            flags: b.flags,
            moved: Vec3::ZERO,
            spare: 0.0,
            turned: [0.0, 0.0, 0.0, 1.0],
        })
        .collect();

    let max_spin = if step.h > 0.0 {
        MOST_TURN / step.h
    } else {
        MOST_SPEED
    };

    // 3. Substeps.
    for _ in 0..step.substeps {
        // Gravity, forces, and damping.
        for (body, state) in bodies.iter().zip(states.iter_mut()) {
            if state.flags & flag::DYNAMIC == 0 {
                continue;
            }
            let lin_damp = 1.0 / (1.0 + step.h * body.linear_damping);
            let ang_damp = 1.0 / (1.0 + step.h * body.angular_damping);
            let dv = body.force * (step.h * body.inverse_mass)
                + step.gravity * (step.h * body.gravity_scale);
            let mut v = state.velocity * lin_damp + dv;
            let dw = body.inverse_inertia * (body.torque * step.h);
            let mut w = state.spin * ang_damp + dw;

            if state.flags & 1 != 0 {
                v.x = 0.0;
            }
            if state.flags & 2 != 0 {
                v.y = 0.0;
            }
            if state.flags & 4 != 0 {
                v.z = 0.0;
            }
            if state.flags & 8 != 0 {
                w.x = 0.0;
            }
            if state.flags & 16 != 0 {
                w.y = 0.0;
            }
            if state.flags & 32 != 0 {
                w.z = 0.0;
            }
            state.velocity = v;
            state.spin = w;
        }

        // Warm start.
        for joint in joints.iter_mut() {
            with_pair(&mut states, joint.bodies, |a, b| joint.warm(a, b));
        }

        // Push (velocity + position bias).
        for joint in joints.iter_mut() {
            with_pair(&mut states, joint.bodies, |a, b| {
                joint.solve(a, b, step, true)
            });
        }

        // Move (integrate delta position and delta rotation).
        for (body, state) in bodies.iter().zip(states.iter_mut()) {
            if body.kind == Kind::Static {
                continue;
            }
            let mut v = state.velocity;
            let mut w = state.spin;
            if v.length_sq() > MOST_SPEED * MOST_SPEED {
                v *= MOST_SPEED / v.length();
            }
            if w.length_sq() > max_spin * max_spin {
                w *= max_spin / w.length();
            }
            state.velocity = v;
            state.spin = w;
            state.moved += v * step.h;
            let q = turned(state.turn(), w * step.h);
            state.turned = q.to_xyzw();
        }

        // Relax (velocity only, removes bias energy).
        for joint in joints.iter_mut() {
            with_pair(&mut states, joint.bodies, |a, b| {
                joint.solve(a, b, step, false)
            });
        }
    }

    // 4. Write back poses and velocities.
    for (body, state) in bodies.iter_mut().zip(states.iter()) {
        body.last_centre = body.centre;
        body.last_turn = body.pose.turn;
        body.force = Vec3::ZERO;
        body.torque = Vec3::ZERO;
        if body.kind == Kind::Static {
            continue;
        }
        body.centre += state.moved;
        body.pose.turn = unit(state.turn() * body.pose.turn);
        body.pose.at = body.centre - body.pose.turn.rotate_vec(body.local_centre);
        body.velocity = state.velocity;
        body.spin = state.spin;
        if body.flags & flag::DYNAMIC != 0 {
            body.inverse_inertia = outside(body.pose.turn, &body.local_inverse_inertia);
        }
    }
}

/// Borrows the two states named by `pair` (using a fresh `State::STILL` for `NONE`).
fn with_pair(states: &mut [State], pair: [u32; 2], f: impl FnOnce(&mut State, &mut State)) {
    let mut still_a = State::STILL;
    let mut still_b = State::STILL;
    match (pair[0], pair[1]) {
        (NONE, NONE) => f(&mut still_a, &mut still_b),
        (NONE, b) => f(&mut still_a, &mut states[b as usize]),
        (a, NONE) => f(&mut states[a as usize], &mut still_b),
        (a, b) if a < b => {
            let (left, right) = states.split_at_mut(b as usize);
            f(&mut left[a as usize], &mut right[0]);
        }
        (a, b) => {
            let (left, right) = states.split_at_mut(a as usize);
            f(&mut right[0], &mut left[b as usize]);
        }
    }
}

/// Builds local frames for a world anchor and world primary `+X` axis.
fn world_frames(bodies: &[Body], pair: [u32; 2], anchor: Vec3, axis: Vec3) -> [Pose; 2] {
    let q = quat_between(Vec3::X, axis.normalize());
    let world_pose = Pose::new(anchor, q);
    let to_local = |idx: u32| {
        if idx == NONE {
            world_pose
        } else {
            bodies[idx as usize].pose.seen(&world_pose)
        }
    };
    [to_local(pair[0]), to_local(pair[1])]
}

fn anchor_error(bodies: &[Body], joint: &Joint) -> f32 {
    let world = world_body();
    let a = if joint.bodies[0] == NONE {
        &world
    } else {
        &bodies[joint.bodies[0] as usize]
    };
    let b = if joint.bodies[1] == NONE {
        &world
    } else {
        &bodies[joint.bodies[1] as usize]
    };
    let pa = a.pose.then(&joint.frames[0]).at;
    let pb = b.pose.then(&joint.frames[1]).at;
    (pb - pa).length()
}

// ============================================================================
// 1. Pendulum: length and energy conservation
// ============================================================================

#[test]
fn pendulum_keeps_length_and_energy() {
    let length = 2.0_f32;
    let mass = 2.0_f32;
    let radius = 0.05_f32;
    let pivot = Vec3::new(0.0, 5.0, 0.0);
    // Start 45 degrees out from vertical.
    let theta0 = 0.25 * PI;
    let bob_pos = pivot
        + Vec3::new(
            length * sin(theta0),
            -length * bodies::math::cos(theta0),
            0.0,
        );

    let mut bodies = vec![sphere(mass, radius, bob_pos)];
    let frames = world_frames(&bodies, [NONE, 0], pivot, Vec3::Z);
    let mut joints = vec![Joint::new([NONE, 0], frames, JointKind::Ball(Ball::new())).unwrap()];

    let step = Step::new(DT, 4, Vec3::new(0.0, -G, 0.0));
    let energy = |b: &Body| {
        let ke_lin = 0.5 * mass * b.velocity.length_sq();
        let i_w = outside(b.pose.turn, &b.local_inertia);
        let ke_rot = 0.5 * b.spin.dot(i_w * b.spin);
        let pe = mass * G * (b.centre.y - (pivot.y - length));
        ke_lin + ke_rot + pe
    };
    let e0 = energy(&bodies[0]);

    let mut max_len_err = 0.0_f32;
    let mut max_energy_rel = 0.0_f32;
    for _ in 0..300 {
        step_joints(&mut bodies, &mut joints, &step);
        let cur_len = (bodies[0].centre - pivot).length();
        max_len_err = max_len_err.max((cur_len - length).abs());
        let rel = (energy(&bodies[0]) - e0).abs() / e0;
        max_energy_rel = max_energy_rel.max(rel);
    }

    assert!(
        max_len_err < 0.005,
        "pendulum length drift {max_len_err:.6} m exceeds 5 mm"
    );
    assert!(
        max_energy_rel < 0.05,
        "pendulum energy drift {:.3}% exceeds 5%",
        max_energy_rel * 100.0
    );
}

// ============================================================================
// 2. Chain of 50 links holding a heavy ball
// ============================================================================

#[test]
fn chain_of_50_links_holds_a_heavy_ball() {
    let links = 50usize;
    let link_len = 0.2_f32;
    let link_mass = 0.5_f32;
    let ball_mass = 20.0_f32;
    let anchor_top = Vec3::new(0.0, 20.0, 0.0);

    let mut bodies = Vec::with_capacity(links + 1);
    for i in 0..links {
        let y = anchor_top.y - (i as f32 + 0.5) * link_len;
        bodies.push(box_body(
            link_mass,
            Vec3::new(0.08, link_len, 0.08),
            Vec3::new(0.0, y, 0.0),
        ));
    }
    let ball_y = anchor_top.y - links as f32 * link_len - 0.3;
    bodies.push(sphere(ball_mass, 0.3, Vec3::new(0.0, ball_y, 0.0)));

    let mut joints = Vec::with_capacity(links + 1);
    for i in 0..links {
        let a = if i == 0 { NONE } else { (i - 1) as u32 };
        let b = i as u32;
        let pivot = Vec3::new(0.0, anchor_top.y - i as f32 * link_len, 0.0);
        let frames = world_frames(&bodies, [a, b], pivot, Vec3::Z);
        joints.push(Joint::new([a, b], frames, JointKind::Ball(Ball::new())).unwrap());
    }
    let ball_pivot = Vec3::new(0.0, anchor_top.y - links as f32 * link_len, 0.0);
    let frames = world_frames(
        &bodies,
        [(links - 1) as u32, links as u32],
        ball_pivot,
        Vec3::Z,
    );
    joints.push(
        Joint::new(
            [(links - 1) as u32, links as u32],
            frames,
            JointKind::Ball(Ball::new()),
        )
        .unwrap(),
    );

    let step = Step::new(DT, 8, Vec3::new(0.0, -G, 0.0));
    for _ in 0..180 {
        step_joints(&mut bodies, &mut joints, &step);
    }

    let total_expected_len = links as f32 * link_len + 0.3;
    let actual_drop = anchor_top.y - bodies[links].centre.y;
    let stretch = (actual_drop - total_expected_len).abs();
    assert!(
        stretch < 0.25,
        "50-link chain stretched by {stretch:.4} m (actual drop {actual_drop:.3} vs {total_expected_len:.3})"
    );
    let top_load = joints[0].load(&step).0.length();
    let expected_weight = (links as f32 * link_mass + ball_mass) * G;
    assert!(
        (top_load - expected_weight).abs() / expected_weight < 0.08,
        "top link load {top_load:.1} N vs weight {expected_weight:.1} N"
    );
}

// ============================================================================
// 3. Hinge limits and motor speed
// ============================================================================

#[test]
fn hinge_stops_at_limits_and_holds_motor_speed() {
    // Part A: motor holds target angular speed.
    {
        let mut bodies = vec![box_body(
            20.0,
            Vec3::new(1.0, 2.0, 0.1),
            Vec3::new(0.5, 1.0, 0.0),
        )];
        let frames = world_frames(&bodies, [NONE, 0], Vec3::ZERO, Vec3::Y);
        let mut h = Hinge::new();
        h.drive = Some(Drive::Motor {
            speed: 0.5,
            max_force: 1.0e4,
        });
        let mut joints = vec![Joint::new([NONE, 0], frames, JointKind::Hinge(h)).unwrap()];
        let step = Step::new(DT, 4, Vec3::new(0.0, -G, 0.0));
        for _ in 0..120 {
            step_joints(&mut bodies, &mut joints, &step);
        }
        assert!(
            (joints[0].position() - 1.0).abs() < 0.03,
            "angle {}",
            joints[0].position()
        );
        assert!(
            (bodies[0].spin.y - 0.5).abs() < 0.01,
            "spin {}",
            bodies[0].spin.y
        );
    }

    // Part B: hinge stops cleanly at lower and upper limits (under torque and ballistic swing).
    for (dir, expected) in [(1.0_f32, 0.8_f32), (-1.0_f32, -0.4_f32)] {
        let mut bodies = vec![box_body(
            5.0,
            Vec3::new(1.0, 0.2, 0.2),
            Vec3::new(0.5, 0.0, 0.0),
        )];
        bodies[0].spin = Vec3::new(0.0, dir * 4.0, 0.0);
        let frames = world_frames(&bodies, [NONE, 0], Vec3::ZERO, Vec3::Y);
        let mut h = Hinge::new();
        h.limits = Some([-0.4, 0.8]);
        let mut joints = vec![Joint::new([NONE, 0], frames, JointKind::Hinge(h)).unwrap()];
        let step = Step::new(DT, 4, Vec3::ZERO);
        for _ in 0..120 {
            bodies[0].torque = Vec3::new(0.0, dir * 10.0, 0.0);
            step_joints(&mut bodies, &mut joints, &step);
            let angle = joints[0].position();
            assert!(
                (-0.43..=0.83).contains(&angle),
                "hinge escaped limits: {angle}"
            );
        }
        assert!(
            (joints[0].position() - expected).abs() < 0.02,
            "expected limit {expected}, got {}",
            joints[0].position()
        );
    }
}

// ============================================================================
// 4. Slider spring swings at the hertz it was given
// ============================================================================

#[test]
fn slider_spring_swings_at_given_hertz() {
    for (mass, freq) in [(1.0_f32, 1.0_f32), (50.0_f32, 2.0_f32)] {
        let mut bodies = vec![box_body(mass, Vec3::ONE, Vec3::new(0.0, 5.0, 0.0))];
        let frames = world_frames(&bodies, [NONE, 0], Vec3::new(0.0, 5.0, 0.0), Vec3::Y);
        let mut s = Slider::new();
        s.drive = Some(Drive::Spring {
            target: 0.0,
            hertz: freq,
            damping: 0.0,
            max_force: None,
        });
        let mut joints = vec![Joint::new([NONE, 0], frames, JointKind::Slider(s)).unwrap()];
        let step = Step::new(DT, 4, Vec3::new(0.0, -G, 0.0));

        // Equilibrium sag = g / (2*pi*f)^2; released from 0, maximum dip at T/2 is 2*sag.
        // Measure both the oscillation frequency (time of first minimum) and amplitude.
        let sag = G / (TAU * freq).powi(2);
        let period = 1.0 / freq;
        let steps_for_period = (period / DT).round() as usize;
        let mut deepest = 0.0_f32;
        let mut deepest_step = 0usize;
        let mut return_peak = f32::MAX;
        let mut return_step = 0usize;

        for s in 1..=(steps_for_period + steps_for_period / 4) {
            step_joints(&mut bodies, &mut joints, &step);
            let dip = -joints[0].position();
            if s <= steps_for_period * 3 / 4 && dip > deepest {
                deepest = dip;
                deepest_step = s;
            }
            if s >= steps_for_period * 3 / 4 && dip < return_peak {
                return_peak = dip;
                return_step = s;
            }
        }

        let measured_half_period = deepest_step as f32 * DT;
        let measured_period = return_step as f32 * DT;
        let measured_freq = 1.0 / measured_period;
        assert!(
            (measured_freq - freq).abs() / freq < 0.05,
            "mass {mass} freq {freq}: measured {measured_freq:.3} Hz (T/2={measured_half_period:.3}s, T={measured_period:.3}s)"
        );
        assert!(
            (deepest - 2.0 * sag).abs() < 2.0 * sag * 0.10,
            "mass {mass} freq {freq}: deepest {deepest:.4} vs {:.4}",
            2.0 * sag
        );
        // Implicit Euler amplitude decay over one period is 1 - (1 + (omega*h)^2)^(-N/2).
        let omega_h = TAU * freq * step.h;
        let expected_decay = 1.0
            - (1.0 + omega_h * omega_h)
                .powf(-0.5 * (steps_for_period as f32 * step.substeps as f32));
        let expected_return = sag * expected_decay;
        assert!(
            (return_peak - expected_return).abs() < sag * 0.05,
            "mass {mass} freq {freq}: return {return_peak:.4} vs implicit-Euler {expected_return:.4} (sag {sag:.4})"
        );
    }
}

/// A spring has to move the mass that really swings: a door turns about its edge, and what slides
/// beside its rail cannot turn out of the way.
#[test]
fn a_spring_swings_at_its_hertz_wherever_the_joint_is() {
    let size = Vec3::new(0.3, 0.2, 1.0);
    for alone in [true, false] {
        for slides in [true, false] {
            let run = |damping: f32| {
                let mut bodies = vec![
                    box_body(20.0, size, Vec3::ZERO),
                    box_body(35.0, size, Vec3::new(0.0, 0.0, -1.2)),
                ];
                let drive = Some(Drive::Spring {
                    target: 0.3,
                    hertz: 1.0,
                    damping,
                    max_force: None,
                });
                // At the edge of the first and across it.
                let (kind, way) = if slides {
                    let mut slider = Slider::new();
                    slider.drive = drive;
                    (JointKind::Slider(slider), Vec3::Y)
                } else {
                    let mut hinge = Hinge::new();
                    hinge.drive = drive;
                    (JointKind::Hinge(hinge), Vec3::X)
                };
                let ends = [if alone { NONE } else { 1 }, 0];
                let frames = world_frames(&bodies, ends, Vec3::new(0.0, 0.0, -0.6), way);
                let mut joints = vec![Joint::new(ends, frames, kind).unwrap()];
                let step = Step::new(DT, 8, Vec3::ZERO);
                let (mut most, mut when) = (0.0_f32, 0);
                for i in 1..=60 {
                    step_joints(&mut bodies, &mut joints, &step);
                    if joints[0].position() > most {
                        (most, when) = (joints[0].position(), i);
                    }
                }
                (most, when)
            };
            // From rest it is farthest out after half a swing, at twice the way.
            let (most, when) = run(0.0);
            let what = format!("alone {alone}, slides {slides}: {most} after {when} steps");
            assert!(
                (29..=31).contains(&when) && (0.54..0.61).contains(&most),
                "{what}"
            );
            let (most, _) = run(1.0);
            assert!((0.28..0.302).contains(&most), "calm: {most}");
        }
    }
}

// ============================================================================
// 5. Ragdoll of 11 capsules hanging and falling (< 5 mm, < 2 deg)
// ============================================================================

#[test]
fn ragdoll_of_11_capsules_stays_within_5mm_and_2_degrees() {
    // 11 capsules: pelvis(0), torso(1), head(2),
    // upper_arm_l(3), forearm_l(4), upper_arm_r(5), forearm_r(6),
    // thigh_l(7), shin_l(8), thigh_r(9), shin_r(10).
    let mut bodies = vec![
        capsule(12.0, 0.12, 0.30, Vec3::new(0.0, 4.00, 0.0)), // 0 pelvis
        capsule(18.0, 0.14, 0.45, Vec3::new(0.0, 4.40, 0.0)), // 1 torso
        capsule(5.0, 0.10, 0.24, Vec3::new(0.0, 4.78, 0.0)),  // 2 head
        capsule(3.0, 0.05, 0.30, Vec3::new(-0.22, 4.42, 0.0)), // 3 upper arm L
        capsule(2.0, 0.04, 0.28, Vec3::new(-0.22, 4.12, 0.0)), // 4 forearm L
        capsule(3.0, 0.05, 0.30, Vec3::new(0.22, 4.42, 0.0)), // 5 upper arm R
        capsule(2.0, 0.04, 0.28, Vec3::new(0.22, 4.12, 0.0)), // 6 forearm R
        capsule(7.0, 0.07, 0.42, Vec3::new(-0.10, 3.64, 0.0)), // 7 thigh L
        capsule(4.5, 0.06, 0.40, Vec3::new(-0.10, 3.22, 0.0)), // 8 shin L
        capsule(7.0, 0.07, 0.42, Vec3::new(0.10, 3.64, 0.0)), // 9 thigh R
        capsule(4.5, 0.06, 0.40, Vec3::new(0.10, 3.22, 0.0)), // 10 shin R
    ];
    for b in &mut bodies {
        b.angular_damping = 0.5;
    }

    let mut joints = Vec::new();
    let add_st = |joints: &mut Vec<Joint>,
                  bodies: &[Body],
                  a: u32,
                  b: u32,
                  anchor: Vec3,
                  axis: Vec3,
                  sy: f32,
                  sz: f32,
                  twist: [f32; 2]| {
        let frames = world_frames(bodies, [a, b], anchor, axis);
        joints.push(
            Joint::new(
                [a, b],
                frames,
                JointKind::SwingTwist(SwingTwist::elliptical(sy, sz, twist)),
            )
            .unwrap(),
        );
    };
    let add_hinge = |joints: &mut Vec<Joint>,
                     bodies: &[Body],
                     a: u32,
                     b: u32,
                     anchor: Vec3,
                     axis: Vec3,
                     limits: [f32; 2]| {
        let frames = world_frames(bodies, [a, b], anchor, axis);
        let mut h = Hinge::new();
        h.limits = Some(limits);
        joints.push(Joint::new([a, b], frames, JointKind::Hinge(h)).unwrap());
    };

    // Hang from the head initially with a ball joint to the world.
    let hang_frames = world_frames(&bodies, [NONE, 2], Vec3::new(0.0, 4.92, 0.0), Vec3::Y);
    joints.push(Joint::new([NONE, 2], hang_frames, JointKind::Ball(Ball::new())).unwrap());

    // Spine, neck, shoulders, hips (swing-twist with elliptical cones).
    add_st(
        &mut joints,
        &bodies,
        0,
        1,
        Vec3::new(0.0, 4.16, 0.0),
        Vec3::Y,
        0.4,
        0.5,
        [-0.3, 0.3],
    );
    add_st(
        &mut joints,
        &bodies,
        1,
        2,
        Vec3::new(0.0, 4.64, 0.0),
        Vec3::Y,
        0.5,
        0.6,
        [-0.6, 0.6],
    );
    add_st(
        &mut joints,
        &bodies,
        1,
        3,
        Vec3::new(-0.22, 4.56, 0.0),
        -Vec3::Y,
        1.2,
        0.9,
        [-0.8, 0.8],
    );
    add_st(
        &mut joints,
        &bodies,
        1,
        5,
        Vec3::new(0.22, 4.56, 0.0),
        -Vec3::Y,
        1.2,
        0.9,
        [-0.8, 0.8],
    );
    add_st(
        &mut joints,
        &bodies,
        0,
        7,
        Vec3::new(-0.10, 3.85, 0.0),
        -Vec3::Y,
        0.9,
        0.6,
        [-0.4, 0.4],
    );
    add_st(
        &mut joints,
        &bodies,
        0,
        9,
        Vec3::new(0.10, 3.85, 0.0),
        -Vec3::Y,
        0.9,
        0.6,
        [-0.4, 0.4],
    );

    // Elbows and knees (hinges with anatomical limits).
    add_hinge(
        &mut joints,
        &bodies,
        3,
        4,
        Vec3::new(-0.22, 4.26, 0.0),
        Vec3::X,
        [-2.2, 0.0],
    );
    add_hinge(
        &mut joints,
        &bodies,
        5,
        6,
        Vec3::new(0.22, 4.26, 0.0),
        Vec3::X,
        [-2.2, 0.0],
    );
    add_hinge(
        &mut joints,
        &bodies,
        7,
        8,
        Vec3::new(-0.10, 3.43, 0.0),
        Vec3::X,
        [0.0, 2.2],
    );
    add_hinge(
        &mut joints,
        &bodies,
        9,
        10,
        Vec3::new(0.10, 3.43, 0.0),
        Vec3::X,
        [0.0, 2.2],
    );

    // Give a sideways kick so limbs swing hard against their limits while hanging.
    bodies[0].velocity = Vec3::new(1.5, 0.0, 1.2);
    bodies[8].velocity = Vec3::new(0.0, 0.0, 2.5);
    bodies[4].velocity = Vec3::new(0.0, 0.0, -2.5);

    let step = Step::new(DT, 6, Vec3::new(0.0, -G, 0.0));
    let mut max_pos_err = 0.0_f32;
    let mut max_limit_deg = 0.0_f32;

    let measure = |bodies: &[Body], joints: &[Joint], max_pos: &mut f32, max_deg: &mut f32| {
        for j in joints {
            *max_pos = max_pos.max(anchor_error(bodies, j));
            match &j.kind {
                JointKind::Hinge(h) => {
                    if let Some([low, high]) = h.limits {
                        let a = j.position();
                        let over = (low - a).max(a - high).max(0.0);
                        *max_deg = max_deg.max(over.to_degrees());
                    }
                }
                JointKind::SwingTwist(st) => {
                    let fa = bodies[j.bodies[0] as usize].pose.then(&j.frames[0]);
                    let fb = bodies[j.bodies[1] as usize].pose.then(&j.frames[1]);
                    let mut qb = fb.turn;
                    if fa.turn.dot(qb) < 0.0 {
                        qb = -qb;
                    }
                    let rel = fa.turn.conjugate() * qb;
                    // Twist violation.
                    let twist = 2.0 * atan2(rel.x, rel.w);
                    let t_over = (st.twist[0] - twist).max(twist - st.twist[1]).max(0.0);
                    *max_deg = max_deg.max(t_over.to_degrees());
                    // Swing ellipse violation.
                    let wx2 = rel.w * rel.w + rel.x * rel.x;
                    let inv = 1.0 / wx2.sqrt();
                    let qt = Quat::new(rel.w * inv, rel.x * inv, 0.0, 0.0);
                    let qs = rel * qt.conjugate();
                    let sy = qs.y;
                    let sz = qs.z;
                    let a = sin(0.5 * st.swing_y);
                    let b = sin(0.5 * st.swing_z);
                    let r = ((sy / a).powi(2) + (sz / b).powi(2)).sqrt();
                    if r > 1.0 {
                        let cur_ang = 2.0 * atan2((sy * sy + sz * sz).sqrt(), qs.w.abs());
                        let lim_ang = 2.0
                            * atan2(
                                ((sy / r).powi(2) + (sz / r).powi(2)).sqrt(),
                                (1.0 - (sy / r).powi(2) - (sz / r).powi(2)).max(0.0).sqrt(),
                            );
                        *max_deg = max_deg.max((cur_ang - lim_ang).max(0.0).to_degrees());
                    }
                }
                _ => {}
            }
        }
    };

    // Phase 1: hang for 1.5 s.
    for _ in 0..90 {
        step_joints(&mut bodies, &mut joints, &step);
        measure(&bodies, &joints, &mut max_pos_err, &mut max_limit_deg);
    }

    // Phase 2: release the world anchor and fall with spin for 1.5 s.
    joints.remove(0);
    bodies[1].spin = Vec3::new(2.0, 1.5, -1.5);
    for _ in 0..90 {
        step_joints(&mut bodies, &mut joints, &step);
        measure(&bodies, &joints, &mut max_pos_err, &mut max_limit_deg);
    }

    assert!(
        max_pos_err < 0.005,
        "ragdoll max joint separation {:.2} mm exceeds 5 mm",
        max_pos_err * 1000.0
    );
    assert!(
        max_limit_deg < 2.0,
        "ragdoll max limit violation {max_limit_deg:.2} deg exceeds 2 deg"
    );
}

// ============================================================================
// 6. Fixed tower does not sag visibly
// ============================================================================

#[test]
fn fixed_tower_does_not_sag_visibly() {
    let blocks = 10usize;
    let h = 0.5_f32;
    let mut bodies = Vec::with_capacity(blocks);
    let mut joints = Vec::with_capacity(blocks);
    // Cantilevered/tilted tower or vertical tower with a sideways beam on top.
    for i in 0..blocks {
        let pos = Vec3::new(0.0, (i as f32 + 0.5) * h, 0.0);
        bodies.push(box_body(2.0, Vec3::new(0.5, h, 0.5), pos));
    }
    // Add a 2-block horizontal cantilever arm at the top to test bending stiffness too!
    let top_y = (blocks as f32 - 0.5) * h;
    bodies.push(box_body(
        2.0,
        Vec3::new(0.5, h, 0.5),
        Vec3::new(0.5, top_y, 0.0),
    ));
    bodies.push(box_body(
        2.0,
        Vec3::new(0.5, h, 0.5),
        Vec3::new(1.0, top_y, 0.0),
    ));

    for i in 0..blocks {
        let a = if i == 0 { NONE } else { (i - 1) as u32 };
        let b = i as u32;
        let anchor = Vec3::new(0.0, i as f32 * h, 0.0);
        let frames = world_frames(&bodies, [a, b], anchor, Vec3::Y);
        joints.push(Joint::new([a, b], frames, JointKind::Fixed(Fixed::new())).unwrap());
    }
    let f1 = world_frames(
        &bodies,
        [(blocks - 1) as u32, blocks as u32],
        Vec3::new(0.25, top_y, 0.0),
        Vec3::X,
    );
    joints.push(
        Joint::new(
            [(blocks - 1) as u32, blocks as u32],
            f1,
            JointKind::Fixed(Fixed::new()),
        )
        .unwrap(),
    );
    let f2 = world_frames(
        &bodies,
        [blocks as u32, (blocks + 1) as u32],
        Vec3::new(0.75, top_y, 0.0),
        Vec3::X,
    );
    joints.push(
        Joint::new(
            [blocks as u32, (blocks + 1) as u32],
            f2,
            JointKind::Fixed(Fixed::new()),
        )
        .unwrap(),
    );

    let step = Step::new(DT, 8, Vec3::new(0.0, -G, 0.0));
    let tower_top_y0 = bodies[blocks - 1].centre.y;
    let tip_y0 = bodies[blocks + 1].centre.y;
    for _ in 0..180 {
        step_joints(&mut bodies, &mut joints, &step);
    }
    let tower_sag = (tower_top_y0 - bodies[blocks - 1].centre.y).abs();
    let tip_sag = (tip_y0 - bodies[blocks + 1].centre.y).abs();
    assert!(
        tower_sag < 0.005,
        "vertical tower sagged by {tower_sag:.4} m"
    );
    assert!(
        tip_sag < 0.025,
        "fixed tower cantilever sagged by {tip_sag:.4} m"
    );
}

// ============================================================================
// 7. Load reported for a hanging mass matches weight within 5% in ALL kinds
// ============================================================================

/// A rigid joint holds as well from ten metres away as from between the two, and still says how much it
/// twists at the place that it was given.
#[test]
fn it_does_not_matter_where_a_rigid_joint_is() {
    let size = Vec3::splat(0.4);
    let mut near = None;
    for pin in [
        Vec3::new(0.4, 5.0, 0.0),
        Vec3::ZERO,
        Vec3::new(-10.0, 3.0, 2.0),
    ] {
        let mut bodies = vec![
            box_body(10.0, size, Vec3::new(0.0, 5.0, 0.0)),
            box_body(10.0, size, Vec3::new(0.8, 5.0, 0.0)),
        ];
        let weld = |bodies: &[Body], ends| {
            let frames = world_frames(bodies, ends, pin, Vec3::X);
            Joint::new(ends, frames, JointKind::Fixed(Fixed::new())).unwrap()
        };
        let mut joints = vec![weld(&bodies, [NONE, 0]), weld(&bodies, [0, 1])];
        let step = Step::new(DT, 4, Vec3::new(0.0, -G, 0.0));
        for _ in 0..240 {
            step_joints(&mut bodies, &mut joints, &step);
        }
        for (body, x) in bodies.iter().zip([0.0, 0.8]) {
            let off = body.centre - Vec3::new(x, 5.0, 0.0);
            assert!(off.length() < 4e-3, "{pin:?}: {off:?}");
        }
        let near = *near.get_or_insert(bodies[1].centre);
        assert!((bodies[1].centre - near).length() < 1e-4, "{pin:?}");
        for (joint, wanted, arm) in [(&joints[0], 20.0, 0.4), (&joints[1], 10.0, 0.8)] {
            let (force, torque) = joint.load(&step);
            let weight = wanted * G;
            assert!((force.length() - weight).abs() < 0.01 * weight, "{force:?}");
            // As a lever that holds the weight in the middle of what hangs there.
            let twist = weight * Vec3::new(arm - pin.x, 0.0, -pin.z).length();
            assert!(
                (torque.length() - twist).abs() < 0.02 * weight,
                "{torque:?} {twist}"
            );
        }
    }
}

#[test]
fn hanging_mass_load_matches_weight_in_all_kinds() {
    let mass = 10.0_f32;
    let weight = mass * G;
    let step = Step::new(DT, 4, Vec3::new(0.0, -G, 0.0));

    let check_load = |name: &str, mut bodies: Vec<Body>, mut joints: Vec<Joint>| {
        for _ in 0..120 {
            step_joints(&mut bodies, &mut joints, &step);
        }
        let (force, _torque) = joints[0].load(&step);
        let err = (force.length() - weight).abs() / weight;
        assert!(
            err < 0.05,
            "{name}: reported load {:.2} N vs weight {:.2} N ({:.1}% off)",
            force.length(),
            weight,
            err * 100.0
        );
    };

    // Fixed (also verify cantilevered torque!).
    {
        let mut bodies = vec![box_body(
            mass,
            Vec3::new(1.0, 0.2, 1.0),
            Vec3::new(0.5, 3.0, 0.0),
        )];
        let frames = world_frames(&bodies, [NONE, 0], Vec3::new(0.0, 3.0, 0.0), Vec3::Y);
        let mut joints =
            vec![Joint::new([NONE, 0], frames, JointKind::Fixed(Fixed::new())).unwrap()];
        for _ in 0..120 {
            step_joints(&mut bodies, &mut joints, &step);
        }
        let (force, torque) = joints[0].load(&step);
        assert!(
            (force.length() - weight).abs() / weight < 0.05,
            "fixed force {force:?}"
        );
        let expected_torque = 0.5 * weight;
        assert!(
            (torque.length() - expected_torque).abs() / expected_torque < 0.05,
            "fixed torque {:.2} vs {:.2}",
            torque.length(),
            expected_torque
        );
    }

    // Ball.
    {
        let bodies = vec![sphere(mass, 0.2, Vec3::new(0.0, 3.0, 0.0))];
        let frames = world_frames(&bodies, [NONE, 0], Vec3::new(0.0, 3.5, 0.0), Vec3::Y);
        let joints = vec![Joint::new([NONE, 0], frames, JointKind::Ball(Ball::new())).unwrap()];
        check_load("Ball", bodies, joints);
    }

    // Hinge.
    {
        let bodies = vec![sphere(mass, 0.2, Vec3::new(0.0, 3.0, 0.0))];
        let frames = world_frames(&bodies, [NONE, 0], Vec3::new(0.0, 3.5, 0.0), Vec3::Z);
        let joints = vec![Joint::new([NONE, 0], frames, JointKind::Hinge(Hinge::new())).unwrap()];
        check_load("Hinge", bodies, joints);
    }

    // Slider (hanging at lower limit).
    {
        let bodies = vec![box_body(mass, Vec3::splat(0.4), Vec3::new(0.0, 3.0, 0.0))];
        let frames = world_frames(&bodies, [NONE, 0], Vec3::new(0.0, 3.0, 0.0), Vec3::Y);
        let mut s = Slider::new();
        s.limits = Some([0.0, 1.0]);
        let joints = vec![Joint::new([NONE, 0], frames, JointKind::Slider(s)).unwrap()];
        check_load("Slider", bodies, joints);
    }

    // Distance rod.
    {
        let bodies = vec![sphere(mass, 0.2, Vec3::new(0.0, 3.0, 0.0))];
        let frames = [
            Pose::new(Vec3::new(0.0, 5.0, 0.0), Quat::IDENTITY),
            Pose::IDENTITY,
        ];
        let joints =
            vec![Joint::new([NONE, 0], frames, JointKind::Distance(Distance::rod(2.0))).unwrap()];
        check_load("Distance(rod)", bodies, joints);
    }

    // Distance rope.
    {
        let bodies = vec![sphere(mass, 0.2, Vec3::new(0.0, 3.0, 0.0))];
        let frames = [
            Pose::new(Vec3::new(0.0, 5.0, 0.0), Quat::IDENTITY),
            Pose::IDENTITY,
        ];
        let joints =
            vec![Joint::new([NONE, 0], frames, JointKind::Distance(Distance::rope(2.0))).unwrap()];
        check_load("Distance(rope)", bodies, joints);
    }

    // Distance damped spring (settled at equilibrium).
    {
        let bodies = vec![sphere(mass, 0.2, Vec3::new(0.0, 3.0, 0.0))];
        let frames = [
            Pose::new(Vec3::new(0.0, 5.0, 0.0), Quat::IDENTITY),
            Pose::IDENTITY,
        ];
        let joints = vec![
            Joint::new(
                [NONE, 0],
                frames,
                JointKind::Distance(Distance::spring(2.0, 4.0, 1.0)),
            )
            .unwrap(),
        ];
        check_load("Distance(spring)", bodies, joints);
    }

    // SwingTwist.
    {
        let bodies = vec![sphere(mass, 0.2, Vec3::new(0.0, 3.0, 0.0))];
        let frames = world_frames(&bodies, [NONE, 0], Vec3::new(0.0, 3.5, 0.0), -Vec3::Y);
        let joints = vec![
            Joint::new(
                [NONE, 0],
                frames,
                JointKind::SwingTwist(SwingTwist::elliptical(0.8, 0.5, [-0.4, 0.4])),
            )
            .unwrap(),
        ];
        check_load("SwingTwist", bodies, joints);
    }

    // Free (6-DOF with Y locked).
    {
        let bodies = vec![box_body(mass, Vec3::splat(0.4), Vec3::new(0.0, 3.0, 0.0))];
        let frames = world_frames(&bodies, [NONE, 0], Vec3::new(0.0, 3.0, 0.0), Vec3::X);
        let mut f = Free::new();
        f.linear = [AxisMotion::Locked; 3];
        let joints = vec![Joint::new([NONE, 0], frames, JointKind::Free(Box::new(f))).unwrap()];
        check_load("Free", bodies, joints);
    }

    // Pulley (body A hanging from fixed_a, body B fixed at fixed_b).
    {
        let bodies = vec![
            sphere(mass, 0.2, Vec3::new(-1.0, 3.0, 0.0)),
            static_body(Vec3::new(1.0, 3.0, 0.0)),
        ];
        let frames = [Pose::IDENTITY, Pose::IDENTITY];
        let pulley = Pulley::new(
            Vec3::new(-1.0, 5.0, 0.0),
            Vec3::new(1.0, 5.0, 0.0),
            1.0,
            0.0,
            4.0,
        );
        let joints = vec![Joint::new([0, 1], frames, JointKind::Pulley(pulley)).unwrap()];
        check_load("Pulley", bodies, joints);
    }
}

// ============================================================================
// 8. Pose Muscle on SwingTwist, Ball, and Hinge
// ============================================================================

#[test]
fn muscle_holds_limb_in_pose_and_respects_limits_and_torque() {
    let run_arm = |kind: JointKind, wanted: Quat, torque: f32| -> Quat {
        let mut bodies = vec![
            static_body(Vec3::new(0.0, 2.0, 0.0)),
            capsule(4.0, 0.05, 0.6, Vec3::new(0.0, 1.7, 0.0)),
        ];
        bodies[1].angular_damping = 1.0;
        let axis = match &kind {
            JointKind::Hinge(_) => Vec3::X,
            _ => -Vec3::Y,
        };
        let frames = world_frames(&bodies, [0, 1], Vec3::new(0.0, 2.0, 0.0), axis);
        let mut joint = Joint::new([0, 1], frames, kind).unwrap();
        let muscle = Muscle::from_poses(
            Quat::IDENTITY,
            wanted,
            joint.frames[0].turn,
            joint.frames[1].turn,
            2000.0,
            60.0,
            torque,
        )
        .unwrap();
        joint.set_muscle(Some(muscle)).unwrap();
        let mut joints = vec![joint];
        let step = Step::new(DT, 4, Vec3::new(0.0, -G, 0.0));
        for _ in 0..240 {
            step_joints(&mut bodies, &mut joints, &step);
        }
        assert!(anchor_error(&bodies, &joints[0]) < 0.01);
        bodies[1].pose.turn
    };

    let wanted = quat_from_axis_angle(Vec3::X, 1.1)
        * quat_from_axis_angle(Vec3::Z, 0.6)
        * quat_from_axis_angle(Vec3::Y, 0.4);

    // Strong muscle reaches target on SwingTwist.
    let turn = run_arm(
        JointKind::SwingTwist(SwingTwist::circular(1.9, [-0.8, 0.8])),
        wanted,
        40.0,
    );
    let ang_err = 2.0 * acos(turn.dot(wanted).abs().min(1.0));
    assert!(ang_err < 0.02, "strong muscle off by {ang_err:.4} rad");

    // Weak muscle (3 N·m < 11 N·m gravity torque) cannot lift it.
    let weak = run_arm(
        JointKind::SwingTwist(SwingTwist::circular(1.9, [-0.8, 0.8])),
        wanted,
        3.0,
    );
    let weak_err = 2.0 * acos(weak.dot(wanted).abs().min(1.0));
    assert!(weak_err > 0.5, "weak muscle too close: {weak_err:.4} rad");

    // Strong muscle on Ball reaches target.
    let ball_turn = run_arm(JointKind::Ball(Ball::new()), wanted, 40.0);
    let ball_err = 2.0 * acos(ball_turn.dot(wanted).abs().min(1.0));
    assert!(ball_err < 0.02, "ball muscle off by {ball_err:.4} rad");

    // Hinge muscle respects upper limit 0.8 when asked for 1.5.
    let mut h = Hinge::new();
    h.limits = Some([0.0, 0.8]);
    let elbow = run_arm(
        JointKind::Hinge(h),
        quat_from_axis_angle(Vec3::X, 1.5),
        40.0,
    );
    let expected = quat_from_axis_angle(Vec3::X, 0.8);
    let elbow_err = 2.0 * acos(elbow.dot(expected).abs().min(1.0));
    assert!(elbow_err < 0.03, "elbow off limit by {elbow_err:.4} rad");

    // SwingTwist asymmetric twist limits [-0.2, 0.6].
    let axis = -Vec3::Y;
    for (ask, stop) in [(1.0_f32, 0.6_f32), (-1.0, -0.2), (0.4, 0.4)] {
        let turn = run_arm(
            JointKind::SwingTwist(SwingTwist::circular(1.0, [-0.2, 0.6])),
            quat_from_axis_angle(axis, ask),
            40.0,
        );
        let want = quat_from_axis_angle(axis, stop);
        let err = 2.0 * acos(turn.dot(want).abs().min(1.0));
        assert!(err < 0.03, "twist ask {ask} stop {stop}: err {err:.4}");
    }
}

// ============================================================================
// 9. Gear, RackAndPinion, Pulley, and 6-DOF Free joint
// ============================================================================

#[test]
fn gear_rack_and_pulley_couple_motion_accurately() {
    let step = Step::new(DT, 4, Vec3::ZERO);

    // Gear: ratio 2.0 -> body A turns -2x body B.
    {
        let mut bodies = vec![
            box_body(2.0, Vec3::splat(0.5), Vec3::new(-1.0, 0.0, 0.0)),
            box_body(2.0, Vec3::splat(0.5), Vec3::new(1.0, 0.0, 0.0)),
        ];
        let mut h1 = Hinge::new();
        h1.drive = Some(Drive::Motor {
            speed: 2.0,
            max_force: 100.0,
        });
        let f1 = world_frames(&bodies, [NONE, 0], Vec3::new(-1.0, 0.0, 0.0), Vec3::Z);
        let f2 = world_frames(&bodies, [NONE, 1], Vec3::new(1.0, 0.0, 0.0), Vec3::Z);
        let fg = [
            Pose::new(Vec3::ZERO, quat_between(Vec3::X, Vec3::Z)),
            Pose::new(Vec3::ZERO, quat_between(Vec3::X, Vec3::Z)),
        ];
        let mut joints = vec![
            Joint::new([NONE, 0], f1, JointKind::Hinge(h1)).unwrap(),
            Joint::new([NONE, 1], f2, JointKind::Hinge(Hinge::new())).unwrap(),
            Joint::new([0, 1], fg, JointKind::Gear(Gear::new(2.0))).unwrap(),
        ];
        for _ in 0..90 {
            step_joints(&mut bodies, &mut joints, &step);
        }
        assert!(
            (bodies[0].spin.z - 2.0).abs() < 0.05,
            "gear A spin {}",
            bodies[0].spin.z
        );
        assert!(
            (bodies[1].spin.z + 1.0).abs() < 0.05,
            "gear B spin {}",
            bodies[1].spin.z
        );
    }

    // Rack and pinion: ratio 2.0 rad/m -> pinion spin 4 rad/s drives rack at 2 m/s.
    {
        let mut bodies = vec![
            box_body(2.0, Vec3::splat(0.5), Vec3::new(0.0, 1.0, 0.0)),
            box_body(2.0, Vec3::new(2.0, 0.2, 0.2), Vec3::new(0.0, 0.0, 0.0)),
        ];
        let mut h = Hinge::new();
        h.drive = Some(Drive::Motor {
            speed: 4.0,
            max_force: 200.0,
        });
        let fh = world_frames(&bodies, [NONE, 0], Vec3::new(0.0, 1.0, 0.0), Vec3::Z);
        let fs = world_frames(&bodies, [NONE, 1], Vec3::ZERO, Vec3::X);
        let fr = [
            Pose::new(Vec3::ZERO, quat_between(Vec3::X, Vec3::Z)),
            Pose::IDENTITY,
        ];
        let mut joints = vec![
            Joint::new([NONE, 0], fh, JointKind::Hinge(h)).unwrap(),
            Joint::new([NONE, 1], fs, JointKind::Slider(Slider::new())).unwrap(),
            Joint::new(
                [0, 1],
                fr,
                JointKind::RackAndPinion(RackAndPinion::new(2.0)),
            )
            .unwrap(),
        ];
        for _ in 0..60 {
            step_joints(&mut bodies, &mut joints, &step);
        }
        assert!(
            (bodies[1].velocity.x - 2.0).abs() < 0.05,
            "rack speed {}",
            bodies[1].velocity.x
        );
        assert!(
            (bodies[1].centre.x - 2.0).abs() < 0.1,
            "rack travel {}",
            bodies[1].centre.x
        );
    }

    // Pulley Atwood machine: m1 = 1 kg, m2 = 3 kg, ratio = 1 -> a = (3-1)/(3+1) * g = 0.5*g.
    {
        let mut bodies = vec![
            sphere(1.0, 0.2, Vec3::new(-1.0, 3.0, 0.0)),
            sphere(3.0, 0.2, Vec3::new(1.0, 3.0, 0.0)),
        ];
        let pulley = Pulley::new(
            Vec3::new(-1.0, 6.0, 0.0),
            Vec3::new(1.0, 6.0, 0.0),
            1.0,
            6.0,
            6.0,
        );
        let mut joints =
            vec![Joint::new([0, 1], [Pose::IDENTITY; 2], JointKind::Pulley(pulley)).unwrap()];
        let g_step = Step::new(DT, 4, Vec3::new(0.0, -G, 0.0));
        for _ in 0..30 {
            step_joints(&mut bodies, &mut joints, &g_step);
        }
        // After t = 0.5 s: v = a * t = 0.5 * 9.81 * 0.5 = 2.4525 m/s.
        let expected_v = 0.5 * G * 0.5;
        assert!(
            (bodies[0].velocity.y - expected_v).abs() < 0.15,
            "light side v {} vs {expected_v}",
            bodies[0].velocity.y
        );
        assert!(
            (bodies[1].velocity.y + expected_v).abs() < 0.15,
            "heavy side v {} vs -{expected_v}",
            bodies[1].velocity.y
        );
    }

    // 6-DOF Free joint: lock X and Z linear, limit Y to [-0.5, 0.5], drive Y with motor, lock rot X/Z.
    {
        let mut bodies = vec![box_body(2.0, Vec3::splat(0.4), Vec3::ZERO)];
        bodies[0].velocity = Vec3::new(5.0, 0.0, -5.0);
        bodies[0].spin = Vec3::new(3.0, 2.0, -3.0);
        let mut f = Free::new();
        f.linear = [
            AxisMotion::Locked,
            AxisMotion::Limited {
                lower: -0.5,
                upper: 0.5,
            },
            AxisMotion::Locked,
        ];
        f.angular = [AxisMotion::Locked, AxisMotion::Free, AxisMotion::Locked];
        f.linear_drive[1] = Some(Drive::Motor {
            speed: 2.0,
            max_force: 100.0,
        });
        let mut joints =
            vec![Joint::new([NONE, 0], [Pose::IDENTITY; 2], JointKind::Free(Box::new(f))).unwrap()];
        for _ in 0..90 {
            step_joints(&mut bodies, &mut joints, &step);
        }
        assert!(bodies[0].centre.x.abs() < 0.01, "x {}", bodies[0].centre.x);
        assert!(bodies[0].centre.z.abs() < 0.01, "z {}", bodies[0].centre.z);
        assert!(
            (bodies[0].centre.y - 0.5).abs() < 0.02,
            "y {}",
            bodies[0].centre.y
        );
        assert!(bodies[0].spin.x.abs() < 0.02, "wx {}", bodies[0].spin.x);
        assert!(bodies[0].spin.z.abs() < 0.02, "wz {}", bodies[0].spin.z);
        assert!(
            bodies[0].spin.y > 1.5,
            "wy should stay free: {}",
            bodies[0].spin.y
        );
    }
}

// ============================================================================
// 10. Edge cases: kinematic, 1:100 mass ratio, locked body axes, out-of-place
// ============================================================================

#[test]
fn kinematic_body_carries_dynamic_body_and_is_never_modified() {
    let mut bodies = vec![
        kinematic_body(Vec3::new(0.0, 5.0, 0.0)),
        sphere(5.0, 0.2, Vec3::new(0.0, 4.0, 0.0)),
    ];
    bodies[0].velocity = Vec3::new(0.0, 1.0, 0.0);
    let frames = world_frames(&bodies, [0, 1], Vec3::new(0.0, 5.0, 0.0), Vec3::Y);
    let mut joints = vec![Joint::new([0, 1], frames, JointKind::Ball(Ball::new())).unwrap()];
    let step = Step::new(DT, 4, Vec3::new(0.0, -G, 0.0));
    for _ in 0..120 {
        step_joints(&mut bodies, &mut joints, &step);
        assert_eq!(bodies[0].velocity, Vec3::new(0.0, 1.0, 0.0));
        assert_eq!(bodies[0].spin, Vec3::ZERO);
    }
    assert!((bodies[0].centre.y - 7.0).abs() < 0.01);
    assert!((bodies[1].centre.y - 6.0).abs() < 0.05);
}

#[test]
fn mass_ratio_1_to_100_stays_stable() {
    // 1 kg link holding a 100 kg ball from the world!
    let mut bodies = vec![
        box_body(1.0, Vec3::new(0.2, 1.0, 0.2), Vec3::new(0.0, 9.5, 0.0)),
        sphere(100.0, 0.5, Vec3::new(0.0, 8.5, 0.0)),
    ];
    let f0 = world_frames(&bodies, [NONE, 0], Vec3::new(0.0, 10.0, 0.0), Vec3::Z);
    let f1 = world_frames(&bodies, [0, 1], Vec3::new(0.0, 9.0, 0.0), Vec3::Z);
    let mut joints = vec![
        Joint::new([NONE, 0], f0, JointKind::Ball(Ball::new())).unwrap(),
        Joint::new([0, 1], f1, JointKind::Ball(Ball::new())).unwrap(),
    ];
    let step = Step::new(DT, 6, Vec3::new(0.0, -G, 0.0));
    for _ in 0..180 {
        step_joints(&mut bodies, &mut joints, &step);
        assert!(bodies[0].centre.is_finite());
        assert!(bodies[1].centre.is_finite());
    }
    assert!(anchor_error(&bodies, &joints[0]) < 0.02);
    assert!(anchor_error(&bodies, &joints[1]) < 0.02);
    assert!((bodies[1].centre.y - 8.5).abs() < 0.05);
}

#[test]
fn bodies_with_locked_axes_never_move_on_locked_axes() {
    let mut bodies = vec![box_body(5.0, Vec3::splat(0.5), Vec3::new(0.0, 3.0, 0.0))];
    // Lock world X translation (bit 0) and world Y, Z rotation (bits 4, 5).
    bodies[0].flags |= 1 | 16 | 32;
    let frames = world_frames(&bodies, [NONE, 0], Vec3::new(1.0, 4.0, 0.0), Vec3::Z);
    let mut joints = vec![Joint::new([NONE, 0], frames, JointKind::Ball(Ball::new())).unwrap()];
    let step = Step::new(DT, 4, Vec3::new(0.0, -G, 0.0));
    for _ in 0..90 {
        step_joints(&mut bodies, &mut joints, &step);
        assert_eq!(bodies[0].velocity.x, 0.0);
        assert_eq!(bodies[0].centre.x, 0.0);
        assert_eq!(bodies[0].spin.y, 0.0);
        assert_eq!(bodies[0].spin.z, 0.0);
    }
}

#[test]
fn joints_starting_out_of_place_converge_softly_without_explosion() {
    // Two bodies starting 2 metres apart and 120 degrees rotated on a Fixed joint.
    let mut bodies = vec![
        box_body(2.0, Vec3::splat(0.5), Vec3::new(-1.0, 0.0, 0.0)),
        dynamic_body(
            2.0,
            Vec3::splat(2.0 * 0.5 / 12.0),
            Vec3::new(1.0, 0.5, 0.0),
            quat_from_axis_angle(Vec3::new(1.0, 1.0, 0.0).normalize(), 2.0 * FRAC_PI_2 * 0.66),
        ),
    ];
    let mut joints =
        vec![Joint::new([0, 1], [Pose::IDENTITY; 2], JointKind::Fixed(Fixed::new())).unwrap()];
    let step = Step::new(DT, 4, Vec3::ZERO);

    let mut peak_speed = 0.0_f32;
    for _ in 0..120 {
        step_joints(&mut bodies, &mut joints, &step);
        for b in &bodies {
            assert!(b.centre.is_finite() && b.velocity.is_finite());
            peak_speed = peak_speed.max(b.velocity.length());
        }
    }
    let sep = (bodies[1].centre - bodies[0].centre).length();
    let ang = 2.0 * acos(bodies[0].pose.turn.dot(bodies[1].pose.turn).abs().min(1.0));
    assert!(sep < 0.005, "residual separation {sep:.5} m");
    assert!(ang < 0.01, "residual angle {ang:.5} rad");
    assert!(
        bodies[0].velocity.length() < 0.1 && bodies[1].velocity.length() < 0.1,
        "residual speed too high: {:?}, {:?}",
        bodies[0].velocity,
        bodies[1].velocity
    );
    assert!(peak_speed < 40.0, "explosion detected: peak {peak_speed}");
}

#[test]
fn invalid_joint_specs_return_errors() {
    assert_eq!(
        Joint::new([1, 1], [Pose::IDENTITY; 2], JointKind::Ball(Ball::new())),
        Err(JointError::SameBody)
    );
    assert!(
        Joint::new(
            [NONE, 0],
            [
                Pose::new(Vec3::splat(f32::NAN), Quat::IDENTITY),
                Pose::IDENTITY
            ],
            JointKind::Ball(Ball::new()),
        )
        .is_err()
    );
    let mut h = Hinge::new();
    h.limits = Some([1.0, -1.0]);
    assert!(Joint::new([NONE, 0], [Pose::IDENTITY; 2], JointKind::Hinge(h)).is_err());
    let mut h_neg = Hinge::new();
    h_neg.friction = -0.1;
    assert!(Joint::new([NONE, 0], [Pose::IDENTITY; 2], JointKind::Hinge(h_neg)).is_err());
    let mut b_neg = Ball::new();
    b_neg.friction = f32::NAN;
    assert!(Joint::new([NONE, 0], [Pose::IDENTITY; 2], JointKind::Ball(b_neg)).is_err());
    let mut st_neg = SwingTwist::circular(0.5, [-0.3, 0.3]);
    st_neg.friction = -1.0;
    assert!(
        Joint::new(
            [NONE, 0],
            [Pose::IDENTITY; 2],
            JointKind::SwingTwist(st_neg)
        )
        .is_err()
    );
    assert!(
        Joint::new(
            [NONE, 0],
            [Pose::IDENTITY; 2],
            JointKind::Distance(Distance::spring(1.0, 0.0, 0.5)),
        )
        .is_err()
    );
    assert!(
        Joint::new(
            [NONE, 0],
            [Pose::IDENTITY; 2],
            JointKind::Gear(Gear::new(0.0)),
        )
        .is_err()
    );
}

#[test]
fn joint_simulation_is_bit_deterministic() {
    let run = || {
        let mut bodies = vec![
            capsule(5.0, 0.06, 0.5, Vec3::new(0.0, 3.0, 0.0)),
            capsule(3.0, 0.05, 0.4, Vec3::new(0.0, 2.5, 0.0)),
        ];
        bodies[0].velocity = Vec3::new(1.3, 0.2, -0.9);
        bodies[1].spin = Vec3::new(2.1, -1.7, 0.8);
        let f0 = world_frames(&bodies, [NONE, 0], Vec3::new(0.0, 3.25, 0.0), -Vec3::Y);
        let f1 = world_frames(&bodies, [0, 1], Vec3::new(0.0, 2.75, 0.0), Vec3::X);
        let mut h = Hinge::new();
        h.limits = Some([-1.5, 1.5]);
        let mut joints = vec![
            Joint::new(
                [NONE, 0],
                f0,
                JointKind::SwingTwist(SwingTwist::elliptical(1.1, 0.7, [-0.5, 0.5])),
            )
            .unwrap(),
            Joint::new([0, 1], f1, JointKind::Hinge(h)).unwrap(),
        ];
        let step = Step::new(DT, 4, Vec3::new(0.0, -G, 0.0));
        for _ in 0..120 {
            step_joints(&mut bodies, &mut joints, &step);
        }
        bodies
            .iter()
            .flat_map(|b| {
                [
                    b.centre.x.to_bits(),
                    b.centre.y.to_bits(),
                    b.centre.z.to_bits(),
                    b.pose.turn.w.to_bits(),
                    b.pose.turn.x.to_bits(),
                    b.pose.turn.y.to_bits(),
                    b.pose.turn.z.to_bits(),
                    b.velocity.x.to_bits(),
                    b.velocity.y.to_bits(),
                    b.velocity.z.to_bits(),
                ]
            })
            .collect::<Vec<u32>>()
    };
    assert_eq!(run(), run());
}

// ============================================================================
// 11. Whole-engine (World + Graph + multi-threaded Solver) joint tests
// ============================================================================

#[test]
fn whole_engine_runs_pendulum_chain_hinge_slider_ragdoll_tower_and_breaking() {
    use bodies::events::Event;
    use bodies::hull::Hull;
    use bodies::shape::{Capsule, Shape, Sphere};
    use bodies::world::{Config, NewBody, NewCollider, NewJoint, Weight, World};

    let add_sphere = |w: &mut World, mass: f32, r: f32, pos: Vec3| {
        let b = w
            .add_body(&NewBody {
                kind: Kind::Dynamic,
                pose: Pose::new(pos, Quat::IDENTITY),
                may_sleep: false,
                ..NewBody::default()
            })
            .unwrap();
        let mut c = NewCollider::new(Shape::Sphere(Sphere {
            centre: Vec3::ZERO,
            radius: r,
        }));
        c.weight = Weight::Mass(mass);
        w.add_collider(b, &c).unwrap();
        b
    };

    let add_box = |w: &mut World, mass: f32, size: Vec3, pos: Vec3| {
        let b = w
            .add_body(&NewBody {
                kind: Kind::Dynamic,
                pose: Pose::new(pos, Quat::IDENTITY),
                may_sleep: false,
                ..NewBody::default()
            })
            .unwrap();
        let mut c = NewCollider::new(Shape::Hull(Hull::cube(size * 0.5).unwrap().into()));
        c.weight = Weight::Mass(mass);
        w.add_collider(b, &c).unwrap();
        b
    };

    let add_capsule = |w: &mut World, mass: f32, r: f32, h: f32, pos: Vec3| {
        let b = w
            .add_body(&NewBody {
                kind: Kind::Dynamic,
                pose: Pose::new(pos, Quat::IDENTITY),
                may_sleep: false,
                angular_damping: 0.5,
                ..NewBody::default()
            })
            .unwrap();
        let half = (0.5 * h - r).max(0.01);
        let mut c = NewCollider::new(Shape::Capsule(Capsule {
            a: Vec3::new(0.0, -half, 0.0),
            b: Vec3::new(0.0, half, 0.0),
            radius: r,
        }));
        c.weight = Weight::Mass(mass);
        w.add_collider(b, &c).unwrap();
        b
    };

    let world_frame = |w: &World,
                       a: Option<bodies::body::BodyId>,
                       b: bodies::body::BodyId,
                       anchor: Vec3,
                       axis: Vec3| {
        let wp = Pose::new(anchor, quat_between(Vec3::X, axis.normalize()));
        let fa = a.map_or(wp, |id| w.body(id).unwrap().pose.seen(&wp));
        let fb = w.body(b).unwrap().pose.seen(&wp);
        [fa, fb]
    };

    // A. Pendulum + breaking joint load in World.
    {
        let mut w = World::new(Config {
            gravity: Vec3::new(0.0, -G, 0.0),
            substeps: 4,
            sleep: false,
            ..Config::default()
        })
        .unwrap();
        let pivot = Vec3::new(0.0, 5.0, 0.0);
        let len = 2.0;
        let theta0 = 0.25 * PI;
        let bob = add_sphere(
            &mut w,
            2.0,
            0.05,
            pivot + Vec3::new(len * sin(theta0), -len * bodies::math::cos(theta0), 0.0),
        );
        let frames = world_frame(&w, None, bob, pivot, Vec3::Z);
        w.add_joint(&NewJoint::new(
            None,
            bob,
            frames,
            JointKind::Ball(Ball::new()),
        ))
        .unwrap();

        // Hanging 10 kg mass on a breakable joint (threshold 80 N < 98.1 N weight).
        let heavy = add_sphere(&mut w, 10.0, 0.2, Vec3::new(5.0, 3.0, 0.0));
        let hframes = world_frame(&w, None, heavy, Vec3::new(5.0, 3.5, 0.0), Vec3::Y);
        let mut nj = NewJoint::new(None, heavy, hframes, JointKind::Ball(Ball::new()));
        nj.break_force = 80.0;
        let brk_id = w.add_joint(&nj).unwrap();

        let mut broke = false;
        let mut max_len_err = 0.0_f32;
        for _ in 0..180 {
            w.step(DT).unwrap();
            let err = ((w.body(bob).unwrap().centre - pivot).length() - len).abs();
            max_len_err = max_len_err.max(err);
            for ev in w.events() {
                if let Event::Broke { joint, force, .. } = *ev {
                    assert_eq!(joint, brk_id);
                    assert!(force > 80.0);
                    broke = true;
                }
            }
        }
        assert!(
            max_len_err < 0.005,
            "World pendulum drift {max_len_err:.5} m"
        );
        assert!(broke, "breakable joint should have broken");
        assert!(w.joint(brk_id).is_none());
        w.check();
    }

    // B. 50-link chain holding a 20 kg ball in World.
    {
        let mut w = World::new(Config {
            gravity: Vec3::new(0.0, -G, 0.0),
            substeps: 8,
            sleep: false,
            ..Config::default()
        })
        .unwrap();
        let links = 50usize;
        let link_len = 0.2_f32;
        let top = Vec3::new(0.0, 20.0, 0.0);
        let mut ids = Vec::with_capacity(links + 1);
        for i in 0..links {
            let y = top.y - (i as f32 + 0.5) * link_len;
            ids.push(add_box(
                &mut w,
                0.5,
                Vec3::new(0.08, link_len, 0.08),
                Vec3::new(0.0, y, 0.0),
            ));
        }
        ids.push(add_sphere(
            &mut w,
            20.0,
            0.3,
            Vec3::new(0.0, top.y - links as f32 * link_len - 0.3, 0.0),
        ));
        let mut jids = Vec::with_capacity(links + 1);
        for i in 0..links {
            let a = (i > 0).then(|| ids[i - 1]);
            let b = ids[i];
            let p = Vec3::new(0.0, top.y - i as f32 * link_len, 0.0);
            let f = world_frame(&w, a, b, p, Vec3::Z);
            jids.push(
                w.add_joint(&NewJoint::new(a, b, f, JointKind::Ball(Ball::new())))
                    .unwrap(),
            );
        }
        let bp = Vec3::new(0.0, top.y - links as f32 * link_len, 0.0);
        let bf = world_frame(&w, Some(ids[links - 1]), ids[links], bp, Vec3::Z);
        w.add_joint(&NewJoint::new(
            Some(ids[links - 1]),
            ids[links],
            bf,
            JointKind::Ball(Ball::new()),
        ))
        .unwrap();

        for _ in 0..180 {
            w.step(DT).unwrap();
        }
        let drop = top.y - w.body(ids[links]).unwrap().centre.y;
        let expected_len = links as f32 * link_len + 0.3;
        assert!(
            (drop - expected_len).abs() < 0.25,
            "World 50-link stretch {:.4} m",
            (drop - expected_len).abs()
        );
        let step = Step::new(DT, 8, Vec3::new(0.0, -G, 0.0));
        let load = w.joint(jids[0]).unwrap().load(&step).0.length();
        let weight = (links as f32 * 0.5 + 20.0) * G;
        assert!(
            (load - weight).abs() / weight < 0.08,
            "World chain top load {load:.1} vs {weight:.1}"
        );
        w.check();
    }

    // C. 11-capsule ragdoll hanging then falling onto a static floor in World, plus fixed tower.
    {
        let mut w = World::new(Config {
            gravity: Vec3::new(0.0, -G, 0.0),
            substeps: 6,
            sleep: false,
            ..Config::default()
        })
        .unwrap();
        // Static floor at y = 0.
        let floor = w
            .add_body(&NewBody {
                kind: Kind::Static,
                pose: Pose::new(Vec3::new(0.0, -0.5, 0.0), Quat::IDENTITY),
                ..NewBody::default()
            })
            .unwrap();
        w.add_collider(
            floor,
            &NewCollider::new(Shape::Hull(
                Hull::cube(Vec3::new(20.0, 0.5, 20.0)).unwrap().into(),
            )),
        )
        .unwrap();

        // 11-capsule ragdoll.
        let bones = [
            add_capsule(&mut w, 12.0, 0.12, 0.30, Vec3::new(0.0, 2.00, 0.0)),
            add_capsule(&mut w, 18.0, 0.14, 0.45, Vec3::new(0.0, 2.40, 0.0)),
            add_capsule(&mut w, 5.0, 0.10, 0.24, Vec3::new(0.0, 2.78, 0.0)),
            add_capsule(&mut w, 3.0, 0.05, 0.30, Vec3::new(-0.22, 2.42, 0.0)),
            add_capsule(&mut w, 2.0, 0.04, 0.28, Vec3::new(-0.22, 2.12, 0.0)),
            add_capsule(&mut w, 3.0, 0.05, 0.30, Vec3::new(0.22, 2.42, 0.0)),
            add_capsule(&mut w, 2.0, 0.04, 0.28, Vec3::new(0.22, 2.12, 0.0)),
            add_capsule(&mut w, 7.0, 0.07, 0.42, Vec3::new(-0.10, 1.64, 0.0)),
            add_capsule(&mut w, 4.5, 0.06, 0.40, Vec3::new(-0.10, 1.22, 0.0)),
            add_capsule(&mut w, 7.0, 0.07, 0.42, Vec3::new(0.10, 1.64, 0.0)),
            add_capsule(&mut w, 4.5, 0.06, 0.40, Vec3::new(0.10, 1.22, 0.0)),
        ];
        let hang_f = world_frame(&w, None, bones[2], Vec3::new(0.0, 2.92, 0.0), Vec3::Y);
        let hang_j = w
            .add_joint(&NewJoint::new(
                None,
                bones[2],
                hang_f,
                JointKind::Ball(Ball::new()),
            ))
            .unwrap();

        let mut rag_joints = Vec::new();
        for (a, b, anc, ax, sy, sz, tw) in [
            (
                0,
                1,
                Vec3::new(0.0, 2.16, 0.0),
                Vec3::Y,
                0.4,
                0.5,
                [-0.3, 0.3],
            ),
            (
                1,
                2,
                Vec3::new(0.0, 2.64, 0.0),
                Vec3::Y,
                0.5,
                0.6,
                [-0.6, 0.6],
            ),
            (
                1,
                3,
                Vec3::new(-0.22, 2.56, 0.0),
                -Vec3::Y,
                1.2,
                0.9,
                [-0.8, 0.8],
            ),
            (
                1,
                5,
                Vec3::new(0.22, 2.56, 0.0),
                -Vec3::Y,
                1.2,
                0.9,
                [-0.8, 0.8],
            ),
            (
                0,
                7,
                Vec3::new(-0.10, 1.85, 0.0),
                -Vec3::Y,
                0.9,
                0.6,
                [-0.4, 0.4],
            ),
            (
                0,
                9,
                Vec3::new(0.10, 1.85, 0.0),
                -Vec3::Y,
                0.9,
                0.6,
                [-0.4, 0.4],
            ),
        ] {
            let f = world_frame(&w, Some(bones[a]), bones[b], anc, ax);
            rag_joints.push((
                bones[a],
                bones[b],
                w.add_joint(&NewJoint::new(
                    Some(bones[a]),
                    bones[b],
                    f,
                    JointKind::SwingTwist(SwingTwist::elliptical(sy, sz, tw)),
                ))
                .unwrap(),
            ));
        }
        for (a, b, anc, lim) in [
            (3, 4, Vec3::new(-0.22, 2.26, 0.0), [-2.2, 0.0]),
            (5, 6, Vec3::new(0.22, 2.26, 0.0), [-2.2, 0.0]),
            (7, 8, Vec3::new(-0.10, 1.43, 0.0), [0.0, 2.2]),
            (9, 10, Vec3::new(0.10, 1.43, 0.0), [0.0, 2.2]),
        ] {
            let f = world_frame(&w, Some(bones[a]), bones[b], anc, Vec3::X);
            let mut h = Hinge::new();
            h.limits = Some(lim);
            rag_joints.push((
                bones[a],
                bones[b],
                w.add_joint(&NewJoint::new(
                    Some(bones[a]),
                    bones[b],
                    f,
                    JointKind::Hinge(h),
                ))
                .unwrap(),
            ));
        }

        // Fixed tower of 8 blocks at x = 6.
        let mut tower = Vec::new();
        for i in 0..8 {
            tower.push(add_box(
                &mut w,
                2.0,
                Vec3::new(0.5, 0.5, 0.5),
                Vec3::new(6.0, (i as f32 + 0.5) * 0.5, 0.0),
            ));
        }
        for i in 0..8 {
            let a = (i > 0).then(|| tower[i - 1]);
            let b = tower[i];
            let f = world_frame(&w, a, b, Vec3::new(6.0, i as f32 * 0.5, 0.0), Vec3::Y);
            w.add_joint(&NewJoint::new(a, b, f, JointKind::Fixed(Fixed::new())))
                .unwrap();
        }
        let tower_top0 = w.body(tower[7]).unwrap().centre.y;

        w.set_velocity(bones[0], Vec3::new(1.0, 0.0, 0.8), Vec3::ZERO)
            .unwrap();
        let mut max_sep_hang = 0.0_f32;
        let mut max_sep_fall = 0.0_f32;
        let mut max_sep_floor = 0.0_f32;
        let mut worst = (0usize, 0usize, 0.0_f32);
        for step_idx in 0..150 {
            if step_idx == 60 {
                w.remove_joint(hang_j).unwrap();
            }
            w.step(DT).unwrap();
            for (ji, &(a, b, jid)) in rag_joints.iter().enumerate() {
                let j = w.joint(jid).unwrap();
                let pa = w.body(a).unwrap().pose.then(&j.frames[0]).at;
                let pb = w.body(b).unwrap().pose.then(&j.frames[1]).at;
                let sep = (pb - pa).length();
                if step_idx < 60 {
                    max_sep_hang = max_sep_hang.max(sep);
                } else if w.body(bones[8]).unwrap().centre.y > 0.35
                    && w.body(bones[10]).unwrap().centre.y > 0.35
                {
                    max_sep_fall = max_sep_fall.max(sep);
                } else {
                    max_sep_floor = max_sep_floor.max(sep);
                }
                if sep > worst.2 {
                    worst = (step_idx, ji, sep);
                }
            }
        }
        assert!(
            max_sep_hang < 0.005 && max_sep_fall < 0.005,
            "World ragdoll sep hang={:.2}mm fall={:.2}mm floor={:.2}mm worst={worst:?}",
            max_sep_hang * 1000.0,
            max_sep_fall * 1000.0,
            max_sep_floor * 1000.0
        );
        // Floor impact with capsules self-colliding stays compact too.
        assert!(
            max_sep_floor < 0.05,
            "World ragdoll floor impact sep {:.2} mm (worst={worst:?})",
            max_sep_floor * 1000.0
        );
        // Pelvis came to rest above the floor.
        assert!(w.body(bones[0]).unwrap().centre.y > 0.05);
        // Fixed tower did not sag visibly.
        let tower_sag = (tower_top0 - w.body(tower[7]).unwrap().centre.y).abs();
        assert!(
            tower_sag < 0.002,
            "World fixed tower sagged {tower_sag:.4} m"
        );
        w.check();
    }

    // D. Bit-for-bit identical joint simulation across 1 vs 4 solver threads.
    {
        let run = |threads: usize| {
            let mut w = World::new(Config {
                gravity: Vec3::new(0.0, -G, 0.0),
                pool: threads::Pool::new(threads),
                substeps: 4,
                sleep: false,
                ..Config::default()
            })
            .unwrap();
            let mut ids = Vec::new();
            for i in 0..8 {
                ids.push(add_capsule(
                    &mut w,
                    3.0,
                    0.06,
                    0.4,
                    Vec3::new(0.0, 5.0 - i as f32 * 0.4, 0.0),
                ));
            }
            for i in 0..8 {
                let a = (i > 0).then(|| ids[i - 1]);
                let b = ids[i];
                let anc = Vec3::new(0.0, 5.2 - i as f32 * 0.4, 0.0);
                let f = world_frame(&w, a, b, anc, -Vec3::Y);
                let kind = if i % 2 == 0 {
                    JointKind::SwingTwist(SwingTwist::elliptical(0.8, 0.5, [-0.4, 0.4]))
                } else {
                    let mut h = Hinge::new();
                    h.limits = Some([-1.2, 1.2]);
                    JointKind::Hinge(h)
                };
                w.add_joint(&NewJoint::new(a, b, f, kind)).unwrap();
            }
            w.set_velocity(ids[7], Vec3::new(2.0, 0.0, -1.5), Vec3::ZERO)
                .unwrap();
            for _ in 0..60 {
                w.step(DT).unwrap();
            }
            ids.iter()
                .flat_map(|&id| {
                    let b = w.body(id).unwrap();
                    [
                        b.centre.x.to_bits(),
                        b.centre.y.to_bits(),
                        b.centre.z.to_bits(),
                        b.pose.turn.w.to_bits(),
                        b.pose.turn.x.to_bits(),
                        b.pose.turn.y.to_bits(),
                        b.pose.turn.z.to_bits(),
                    ]
                })
                .collect::<Vec<u32>>()
        };
        assert_eq!(run(1), run(4));
    }
}

#[test]
fn ragdoll_floor_impact_does_not_stretch_joints() {
    use bodies::body::{BodyId, Kind};
    use bodies::collider::Material;
    use bodies::hull::Hull;
    use bodies::shape::{Capsule, Shape};
    use bodies::world::{Config, NewBody, NewCollider, NewJoint, Weight, World};
    use std::sync::Arc;

    let q_euler = |pitch_deg: f32, roll_deg: f32, yaw_deg: f32| -> Quat {
        let qp = quat_from_axis_angle(Vec3::X, pitch_deg.to_radians());
        let qr = quat_from_axis_angle(Vec3::Z, roll_deg.to_radians());
        let qy = quat_from_axis_angle(Vec3::Y, yaw_deg.to_radians());
        unit(qy * (qr * qp))
    };

    // 11-capsule ragdoll (torso 25 kg : upper arm 2.5 kg = 10:1, forearm 1.8 kg = 13.9:1).
    let bone_defs: [(f32, f32, f32, Vec3); 11] = [
        (12.0, 0.130, 0.36, Vec3::new(0.0, 0.0, 0.0)),
        (25.0, 0.130, 0.46, Vec3::new(0.0, 0.41, 0.0)),
        (5.0, 0.100, 0.28, Vec3::new(0.0, 0.78, 0.0)),
        (2.5, 0.055, 0.33, Vec3::new(-0.22, 0.43, 0.0)),
        (1.8, 0.050, 0.32, Vec3::new(-0.22, 0.10, 0.0)),
        (2.5, 0.055, 0.33, Vec3::new(0.22, 0.43, 0.0)),
        (1.8, 0.050, 0.32, Vec3::new(0.22, 0.10, 0.0)),
        (8.0, 0.080, 0.42, Vec3::new(-0.10, -0.36, 0.0)),
        (4.0, 0.065, 0.40, Vec3::new(-0.10, -0.77, 0.0)),
        (8.0, 0.080, 0.42, Vec3::new(0.10, -0.36, 0.0)),
        (4.0, 0.065, 0.40, Vec3::new(0.10, -0.77, 0.0)),
    ];
    let swing_defs: [(usize, usize, Vec3, Vec3, f32, [f32; 2]); 6] = [
        (0, 1, Vec3::new(0.0, 0.18, 0.0), Vec3::Y, 0.4, [-0.3, 0.3]),
        (1, 2, Vec3::new(0.0, 0.64, 0.0), Vec3::Y, 0.5, [-0.5, 0.5]),
        (
            1,
            3,
            Vec3::new(-0.22, 0.59, 0.0),
            -Vec3::Y,
            1.1,
            [-0.6, 0.6],
        ),
        (1, 5, Vec3::new(0.22, 0.59, 0.0), -Vec3::Y, 1.1, [-0.6, 0.6]),
        (
            0,
            7,
            Vec3::new(-0.10, -0.15, 0.0),
            -Vec3::Y,
            0.8,
            [-0.4, 0.4],
        ),
        (
            0,
            9,
            Vec3::new(0.10, -0.15, 0.0),
            -Vec3::Y,
            0.8,
            [-0.4, 0.4],
        ),
    ];
    let hinge_defs: [(usize, usize, Vec3, [f32; 2]); 4] = [
        (3, 4, Vec3::new(-0.22, 0.26, 0.0), [-2.2, 0.0]),
        (5, 6, Vec3::new(0.22, 0.26, 0.0), [-2.2, 0.0]),
        (7, 8, Vec3::new(-0.10, -0.57, 0.0), [0.0, 2.2]),
        (9, 10, Vec3::new(0.10, -0.57, 0.0), [0.0, 2.2]),
    ];

    // 24 falls: 4 drop heights x 6 orientations (feet, forward, backward, belly, side, head)
    // with varied horizontal velocities and spins.
    let heights = [1.6f32, 2.2, 3.0, 4.2];
    let orientations = [
        ("feet", 0.0f32, 0.0f32, 0.0f32),
        ("fwd35", 35.0, 0.0, 20.0),
        ("back35", -35.0, 0.0, -30.0),
        ("belly", 90.0, 0.0, 45.0),
        ("side", 0.0, 90.0, 15.0),
        ("head", 160.0, 15.0, -40.0),
    ];

    let run_all = |sweep: bool, start: f32| -> (Vec<f32>, f32) {
        let mut w = World::new(Config {
            gravity: Vec3::new(0.0, -G, 0.0),
            pool: threads::Pool::one(),
            substeps: 4,
            sleep: false,
            sweep,
            ..Config::default()
        })
        .unwrap();

        let floor = w
            .add_body(&NewBody {
                kind: Kind::Static,
                pose: Pose::new(Vec3::new(0.0, -0.5, 0.0), Quat::IDENTITY),
                ..NewBody::default()
            })
            .unwrap();
        let floor_shape = Shape::Hull(Arc::new(Hull::cube(Vec3::new(200.0, 0.5, 200.0)).unwrap()));
        w.add_collider(
            floor,
            &NewCollider {
                weight: Weight::Mass(0.0),
                material: Material {
                    friction: 0.5,
                    ..Material::default()
                },
                ..NewCollider::new(floor_shape)
            },
        )
        .unwrap();

        let shapes: Vec<Shape> = bone_defs
            .iter()
            .map(|&(_, r, len, _)| {
                let half = 0.5 * (len - 2.0 * r).max(0.01);
                Shape::Capsule(Capsule {
                    a: Vec3::new(0.0, -half, 0.0),
                    b: Vec3::new(0.0, half, 0.0),
                    radius: r,
                })
            })
            .collect();

        let mut all_bones: Vec<Vec<BodyId>> = Vec::new();
        let mut all_joints: Vec<Vec<(usize, usize, bodies::world::JointId)>> = Vec::new();

        for (hi, &h) in heights.iter().enumerate() {
            for (oi, &(_oname, pitch, roll, yaw)) in orientations.iter().enumerate() {
                let fi = hi * 6 + oi;
                let gx = (fi % 6) as f32 * 14.0 - 35.0;
                let gz = (fi / 6) as f32 * 14.0 - 21.0;
                let pelvis_pos = Vec3::new(gx, h + 0.013 * start, gz);
                let q = q_euler(pitch + 0.9 * start, roll, yaw + 0.7 * start);
                let v0 = Vec3::new(
                    [1.0, -1.5, 2.2, 0.0, 2.8, -2.0][oi] * (0.6 + 0.2 * hi as f32),
                    0.0,
                    [0.8, 1.2, -1.0, 2.0, -1.4, 0.5][oi] * (0.6 + 0.2 * hi as f32),
                );
                let w0 = Vec3::new(
                    [0.0, 2.5, -3.0, 1.5, 0.5, -4.0][oi] * (0.5 + 0.25 * hi as f32),
                    [0.0, 1.0, 2.0, -2.5, 3.0, 1.5][oi] * (0.5 + 0.25 * hi as f32),
                    [0.0, -1.5, 1.0, 3.0, -3.5, 2.0][oi] * (0.5 + 0.25 * hi as f32),
                );

                let mut bones = Vec::with_capacity(11);
                for (bi, &(mass, _, _, rel)) in bone_defs.iter().enumerate() {
                    let off = q.rotate_vec(rel);
                    let id = w
                        .add_body(&NewBody {
                            kind: Kind::Dynamic,
                            pose: Pose::new(pelvis_pos + off, q),
                            velocity: v0 + w0.cross(off),
                            spin: w0,
                            ..NewBody::default()
                        })
                        .unwrap();
                    w.add_collider(
                        id,
                        &NewCollider {
                            weight: Weight::Mass(mass),
                            material: Material {
                                friction: 0.5,
                                ..Material::default()
                            },
                            ..NewCollider::new(shapes[bi].clone())
                        },
                    )
                    .unwrap();
                    bones.push(id);
                }

                let mut rag_joints = Vec::new();
                for &(a, b, anc, ax, sw, tw) in &swing_defs {
                    let world_p = Pose::new(
                        pelvis_pos + q.rotate_vec(anc),
                        quat_between(Vec3::X, q.rotate_vec(ax).normalize()),
                    );
                    let fa = w.body(bones[a]).unwrap().pose.seen(&world_p);
                    let fb = w.body(bones[b]).unwrap().pose.seen(&world_p);
                    let jid = w
                        .add_joint(&NewJoint::new(
                            Some(bones[a]),
                            bones[b],
                            [fa, fb],
                            JointKind::SwingTwist(SwingTwist::circular(sw, tw)),
                        ))
                        .unwrap();
                    rag_joints.push((a, b, jid));
                }
                for &(a, b, anc, lim) in &hinge_defs {
                    let world_p = Pose::new(
                        pelvis_pos + q.rotate_vec(anc),
                        quat_between(Vec3::X, q.rotate_vec(Vec3::X).normalize()),
                    );
                    let fa = w.body(bones[a]).unwrap().pose.seen(&world_p);
                    let fb = w.body(bones[b]).unwrap().pose.seen(&world_p);
                    let mut h_j = Hinge::new();
                    h_j.limits = Some(lim);
                    h_j.friction = SwingTwist::DEFAULT_FRICTION;
                    let jid = w
                        .add_joint(&NewJoint::new(
                            Some(bones[a]),
                            bones[b],
                            [fa, fb],
                            JointKind::Hinge(h_j),
                        ))
                        .unwrap();
                    rag_joints.push((a, b, jid));
                }
                all_bones.push(bones);
                all_joints.push(rag_joints);
            }
        }

        let mut peaks = vec![0.0f32; 24];
        let mut min_y = f32::INFINITY;
        for _ in 0..120 {
            w.step(DT).unwrap();
            for (fi, (bones, rj)) in all_bones.iter().zip(&all_joints).enumerate() {
                for &id in bones {
                    min_y = min_y.min(w.body(id).unwrap().centre.y);
                }
                for &(ai, bi, jid) in rj {
                    let j = w.joint(jid).unwrap();
                    let ba = w.body(bones[ai]).unwrap();
                    let bb = w.body(bones[bi]).unwrap();
                    let pa = ba.pose.then(&j.frames[0]).at;
                    let pb = bb.pose.then(&j.frames[1]).at;
                    peaks[fi] = peaks[fi].max((pb - pa).length() * 1000.0);
                }
            }
        }
        // None of the bones fell through the floor.
        for bones in &all_bones {
            for &id in bones {
                assert!(
                    w.body(id).unwrap().centre.y > 0.02,
                    "bone fell through floor"
                );
            }
        }
        (peaks, min_y)
    };

    // Means over several starts: which of 24 falls is the worst is luck.
    const STARTS: usize = 8;
    let (mut med_sw, mut worst_sw, mut med_no, mut worst_no) = (0.0, 0.0, 0.0, 0.0);
    let mut min_y_sw = f32::INFINITY;
    for start in 0..STARTS {
        let mut one = |sweep: bool, med: &mut f32, worst: &mut f32| {
            let (mut peaks, min_y) = run_all(sweep, start as f32);
            peaks.sort_by(f32::total_cmp);
            *med += 0.5 * (peaks[11] + peaks[12]) / STARTS as f32;
            *worst += peaks[23] / STARTS as f32;
            if sweep {
                min_y_sw = min_y_sw.min(min_y);
            }
        };
        one(true, &mut med_sw, &mut worst_sw);
        one(false, &mut med_no, &mut worst_no);
    }

    // Exact same 24 falls (heights 1.6..4.2 m, 6 orientations, velocities + spins, 4 substeps):
    //   Box3D (`box3d_bench`, 120 steps): median = 72.94 mm, worst = 147.48 mm
    //   Ours before (a94169d5):           median = 38.39 mm, worst = 138.30 mm (nosweep 26.12 / 49.40 mm)
    //   Ours after (sweep group rewind + HIT-filtered extra joint pushes + damping 3):
    //                                     median = 15.74 mm, worst =  27.00 mm (nosweep 15.66 / 27.32 mm)
    // Means of 20 such sets, limbs held to 47 rad/s: 13.66 and 27.95 mm (nosweep 14.91 / 29.96 mm)
    // As fast as all else:                           13.55 and 27.12 mm (nosweep 14.52 / 28.45 mm)
    assert!(
        min_y_sw > 0.0,
        "a ragdoll bone dipped below floor surface: min_y={min_y_sw:.4}"
    );
    assert!(
        med_sw < 20.0,
        "24-fall median joint stretch too large: {med_sw:.2} mm (limit 20 mm)"
    );
    assert!(
        worst_sw < 35.0,
        "24-fall worst joint stretch too large: {worst_sw:.2} mm (limit 35 mm)"
    );
    assert!(
        (med_sw - med_no).abs() < 3.0 && worst_sw - worst_no < 5.0,
        "sweep added joint stretch: sweep={med_sw:.2}/{worst_sw:.2} mm vs nosweep={med_no:.2}/{worst_no:.2} mm"
    );
}

#[test]
fn sixty_figures_with_ten_muscles_keep_walking_pose_and_stay_calm() {
    use bodies::body::{BodyId, Kind};
    use bodies::collider::Material;
    use bodies::hull::Hull;
    use bodies::joint::{AxisMotion, Free};
    use bodies::math::{sin_cos, unit};
    use bodies::shape::{Capsule, Shape};
    use bodies::world::{Config, NewBody, NewCollider, NewJoint, Weight, World};
    use core::f32::consts::TAU;
    use std::sync::Arc;

    const FIGURES: usize = 60;
    let mut w = World::new(Config {
        gravity: Vec3::new(0.0, -G, 0.0),
        pool: threads::Pool::new(4),
        substeps: 4,
        sleep: false,
        ..Config::default()
    })
    .unwrap();

    // Static floor with top at y = 0.
    let floor = w
        .add_body(&NewBody {
            kind: Kind::Static,
            pose: Pose::new(Vec3::new(0.0, -0.5, 0.0), Quat::IDENTITY),
            ..NewBody::default()
        })
        .unwrap();
    let floor_shape = Shape::Hull(Arc::new(Hull::cube(Vec3::new(60.0, 0.5, 60.0)).unwrap()));
    w.add_collider(
        floor,
        &NewCollider {
            weight: Weight::Mass(0.0),
            material: Material {
                friction: 0.6,
                ..Material::default()
            },
            ..NewCollider::new(floor_shape)
        },
    )
    .unwrap();

    let add_capsule = |w: &mut World, mass: f32, r: f32, len: f32, pos: Vec3| -> BodyId {
        let id = w
            .add_body(&NewBody {
                kind: Kind::Dynamic,
                pose: Pose::new(pos, Quat::IDENTITY),
                linear_damping: 0.05,
                angular_damping: 1.2,
                ..NewBody::default()
            })
            .unwrap();
        let half = 0.5 * (len - 2.0 * r).max(0.01);
        let shape = Shape::Capsule(Capsule {
            a: Vec3::new(0.0, -half, 0.0),
            b: Vec3::new(0.0, half, 0.0),
            radius: r,
        });
        w.add_collider(
            id,
            &NewCollider {
                weight: Weight::Mass(mass),
                material: Material {
                    friction: 0.5,
                    ..Material::default()
                },
                ..NewCollider::new(shape)
            },
        )
        .unwrap();
        id
    };

    let world_frame = |w: &World, a: Option<BodyId>, b: BodyId, anchor: Vec3, axis: Vec3| {
        let q = quat_between(Vec3::X, axis.normalize());
        let world_p = Pose::new(anchor, q);
        let fa = match a {
            Some(id) => w.body(id).unwrap().pose.seen(&world_p),
            None => world_p,
        };
        let fb = w.body(b).unwrap().pose.seen(&world_p);
        [fa, fb]
    };

    // Game-like muscle parameters (matching `limp.rs`: ~7 Hz, damping ratio 0.8, realistic torque
    // caps of 45..140 N·m).
    let make_muscle = |inertia: f32, hertz: f32, max_torque: f32, target: Quat| -> Muscle {
        let rate = TAU * hertz;
        Muscle {
            target,
            stiffness: inertia * rate * rate,
            damping: 2.0 * 0.8 * inertia * rate,
            max_torque,
        }
    };

    struct Figure {
        bones: [BodyId; 11],
        /// 10 muscled joints: `(body_a_idx, body_b_idx, joint_id, max_torque, inertia, is_hinge)`.
        muscles: [(usize, usize, bodies::world::JointId, f32, f32, bool); 10],
        phase_offset: f32,
    }

    let mut figures = Vec::with_capacity(FIGURES);
    for fig in 0..FIGURES {
        let gx = (fig % 10) as f32 * 2.2 - 10.0;
        let gz = (fig / 10) as f32 * 2.2 - 5.5;
        // Half the figures rest with feet touching the floor, half slightly suspended.
        let gy = if fig.is_multiple_of(2) { -0.07 } else { 0.0 };
        let base = Vec3::new(gx, gy, gz);

        let bones = [
            add_capsule(&mut w, 12.0, 0.13, 0.36, base + Vec3::new(0.0, 1.05, 0.0)), // 0 pelvis
            add_capsule(&mut w, 25.0, 0.13, 0.46, base + Vec3::new(0.0, 1.46, 0.0)), // 1 torso
            add_capsule(&mut w, 5.0, 0.10, 0.28, base + Vec3::new(0.0, 1.83, 0.0)),  // 2 head
            add_capsule(&mut w, 2.5, 0.055, 0.33, base + Vec3::new(-0.22, 1.48, 0.0)), // 3 l_uarm
            add_capsule(&mut w, 1.8, 0.050, 0.32, base + Vec3::new(-0.22, 1.15, 0.0)), // 4 l_farm
            add_capsule(&mut w, 2.5, 0.055, 0.33, base + Vec3::new(0.22, 1.48, 0.0)), // 5 r_uarm
            add_capsule(&mut w, 1.8, 0.050, 0.32, base + Vec3::new(0.22, 1.15, 0.0)), // 6 r_farm
            add_capsule(&mut w, 8.0, 0.080, 0.42, base + Vec3::new(-0.10, 0.69, 0.0)), // 7 l_thigh
            add_capsule(&mut w, 4.0, 0.065, 0.40, base + Vec3::new(-0.10, 0.28, 0.0)), // 8 l_shin
            add_capsule(&mut w, 8.0, 0.080, 0.42, base + Vec3::new(0.10, 0.69, 0.0)), // 9 r_thigh
            add_capsule(&mut w, 4.0, 0.065, 0.40, base + Vec3::new(0.10, 0.28, 0.0)), // 10 r_shin
        ];

        // Soft pelvis suspension (simulates the walker's upright balance controller while still
        // letting external pushes shove and tilt the figure).
        let mut hold = Free::new();
        hold.linear = [AxisMotion::Free; 3];
        hold.angular = [AxisMotion::Free; 3];
        hold.linear_drive = [
            Some(Drive::Spring {
                target: 0.0,
                hertz: 3.0,
                damping: 0.85,
                max_force: Some(1200.0),
            }),
            Some(Drive::Spring {
                target: 0.0,
                hertz: 6.0,
                damping: 0.9,
                max_force: Some(2500.0),
            }),
            Some(Drive::Spring {
                target: 0.0,
                hertz: 3.0,
                damping: 0.85,
                max_force: Some(1200.0),
            }),
        ];
        hold.muscle = Some(make_muscle(2.5, 5.0, 260.0, Quat::IDENTITY));
        let hold_frames = world_frame(
            &w,
            None,
            bones[0],
            base + Vec3::new(0.0, 1.05, 0.0),
            Vec3::Y,
        );
        w.add_joint(&NewJoint::new(
            None,
            bones[0],
            hold_frames,
            JointKind::Free(Box::new(hold)),
        ))
        .unwrap();

        let mut muscles = Vec::with_capacity(10);
        // 6 SwingTwist joints: waist, neck, L/R shoulders, L/R hips.
        for (a, b, anc, ax, sy, sz, tw, inertia, max_t) in [
            (
                0,
                1,
                Vec3::new(0.0, 1.23, 0.0),
                Vec3::Y,
                0.5,
                0.5,
                [-0.4, 0.4],
                1.2,
                140.0,
            ),
            (
                1,
                2,
                Vec3::new(0.0, 1.69, 0.0),
                Vec3::Y,
                0.5,
                0.5,
                [-0.5, 0.5],
                0.15,
                50.0,
            ),
            (
                1,
                3,
                Vec3::new(-0.22, 1.64, 0.0),
                -Vec3::Y,
                1.2,
                1.0,
                [-0.6, 0.6],
                0.18,
                65.0,
            ),
            (
                1,
                5,
                Vec3::new(0.22, 1.64, 0.0),
                -Vec3::Y,
                1.2,
                1.0,
                [-0.6, 0.6],
                0.18,
                65.0,
            ),
            (
                0,
                7,
                Vec3::new(-0.10, 0.90, 0.0),
                -Vec3::Y,
                1.0,
                0.7,
                [-0.4, 0.4],
                0.55,
                110.0,
            ),
            (
                0,
                9,
                Vec3::new(0.10, 0.90, 0.0),
                -Vec3::Y,
                1.0,
                0.7,
                [-0.4, 0.4],
                0.55,
                110.0,
            ),
        ] {
            let f = world_frame(&w, Some(bones[a]), bones[b], base + anc, ax);
            let mut st = SwingTwist::elliptical(sy, sz, tw);
            st.muscle = Some(make_muscle(inertia, 7.0, max_t, Quat::IDENTITY));
            let jid = w
                .add_joint(&NewJoint::new(
                    Some(bones[a]),
                    bones[b],
                    f,
                    JointKind::SwingTwist(st),
                ))
                .unwrap();
            muscles.push((a, b, jid, max_t, inertia, false));
        }

        // 4 Hinge joints: L/R elbows, L/R knees.
        for (a, b, anc, lim, inertia, max_t) in [
            (3, 4, Vec3::new(-0.22, 1.31, 0.0), [-2.2, 0.0], 0.08, 45.0),
            (5, 6, Vec3::new(0.22, 1.31, 0.0), [-2.2, 0.0], 0.08, 45.0),
            (7, 8, Vec3::new(-0.10, 0.48, 0.0), [0.0, 2.2], 0.22, 95.0),
            (9, 10, Vec3::new(0.10, 0.48, 0.0), [0.0, 2.2], 0.22, 95.0),
        ] {
            let f = world_frame(&w, Some(bones[a]), bones[b], base + anc, Vec3::X);
            let mut h = Hinge::new();
            h.limits = Some(lim);
            h.muscle = Some(make_muscle(inertia, 7.0, max_t, Quat::IDENTITY));
            let jid = w
                .add_joint(&NewJoint::new(
                    Some(bones[a]),
                    bones[b],
                    f,
                    JointKind::Hinge(h),
                ))
                .unwrap();
            muscles.push((a, b, jid, max_t, inertia, true));
        }

        figures.push(Figure {
            bones,
            muscles: muscles.try_into().unwrap(),
            phase_offset: (fig as f32) * 0.37,
        });
    }

    // Walking gait target orientation in each joint's constraint frame.
    let gait_targets = |phase: f32| -> [Quat; 10] {
        let (s, c) = sin_cos(phase);
        // Waist/neck: small counter-rotation; shoulders/hips: swing about local Z (sagittal);
        // elbows/knees: flex about local +X.
        let q_axis = |ax: Vec3, ang: f32| unit(quat_from_axis_angle(ax, ang));
        [
            q_axis(Vec3::X, 0.12 * s),                       // 0 waist twist
            q_axis(Vec3::X, -0.10 * s),                      // 1 neck counter-twist
            q_axis(Vec3::Z, -0.35 * s),                      // 2 L shoulder
            q_axis(Vec3::Z, 0.35 * s),                       // 3 R shoulder
            q_axis(Vec3::Z, 0.40 * s),                       // 4 L hip
            q_axis(Vec3::Z, -0.40 * s),                      // 5 R hip
            q_axis(Vec3::X, -0.35 - 0.20 * (0.5 - 0.5 * c)), // 6 L elbow
            q_axis(Vec3::X, -0.35 - 0.20 * (0.5 + 0.5 * c)), // 7 R elbow
            q_axis(Vec3::X, 0.15 + 0.45 * (0.5 - 0.5 * s)),  // 8 L knee
            q_axis(Vec3::X, 0.15 + 0.45 * (0.5 + 0.5 * s)),  // 9 R knee
        ]
    };

    let apply_targets = |w: &mut World, figures: &[Figure], t: f32, walking: bool| {
        for fig in figures {
            let phase = if walking {
                TAU * 1.4 * t + fig.phase_offset
            } else {
                0.4
            };
            let targets = gait_targets(phase);
            for (mi, &(_, _, jid, max_t, inertia, _)) in fig.muscles.iter().enumerate() {
                let mut kind = w.joint(jid).unwrap().kind.clone();
                let m = make_muscle(inertia, 7.0, max_t, targets[mi]);
                match &mut kind {
                    JointKind::SwingTwist(st) => st.muscle = Some(m),
                    JointKind::Hinge(h) => h.muscle = Some(m),
                    _ => unreachable!(),
                }
                w.set_joint(jid, kind).unwrap();
            }
        }
    };

    let step_info = Step::new(DT, 4, Vec3::new(0.0, -G, 0.0));
    let mut max_torque_ratio = 0.0f32;
    let mut max_sep_walk = 0.0f32;

    // Phase 1: Walking pose for 1.25 s (75 steps) while being pushed around.
    for s in 0..75 {
        let t = s as f32 * DT;
        apply_targets(&mut w, &figures, t, true);
        // Periodic sideways pushes to torsos and limbs.
        if s == 15 || s == 35 || s == 50 {
            for (fi, fig) in figures.iter().enumerate() {
                let dir = if (fi + s).is_multiple_of(2) {
                    1.0
                } else {
                    -1.0
                };
                w.push(fig.bones[1], Vec3::new(dir * 60.0, 0.0, dir * 35.0), None)
                    .unwrap();
                w.push(fig.bones[3], Vec3::new(-dir * 8.0, 0.0, 5.0), None)
                    .unwrap();
            }
        }
        w.step(DT).unwrap();

        for fig in &figures {
            for &(a, b, jid, max_t, _, _) in &fig.muscles {
                let j = w.joint(jid).unwrap();
                let torque = j.muscle_torque(&step_info);
                max_torque_ratio = max_torque_ratio.max(torque / max_t);
                assert!(
                    torque <= max_t * (1.0 + 1e-4),
                    "muscle torque {torque:.2} exceeded limit {max_t:.2}"
                );
                let pa = w.body(fig.bones[a]).unwrap().pose.then(&j.frames[0]).at;
                let pb = w.body(fig.bones[b]).unwrap().pose.then(&j.frames[1]).at;
                max_sep_walk = max_sep_walk.max((pb - pa).length());
            }
        }
    }

    // Measure tracking of walking pose at the end of Phase 1 (25 steps after the last push).
    let end_t = 74.0 * DT;
    let mut err_sum = 0.0f32;
    let mut err_count = 0usize;
    for fig in &figures {
        let targets = gait_targets(TAU * 1.4 * end_t + fig.phase_offset);
        for (mi, &(a, b, jid, _, _, _)) in fig.muscles.iter().enumerate() {
            let j = w.joint(jid).unwrap();
            let fa = w.body(fig.bones[a]).unwrap().pose.then(&j.frames[0]);
            let fb = w.body(fig.bones[b]).unwrap().pose.then(&j.frames[1]);
            let rel = fa.turn.conjugate() * fb.turn;
            let dot = rel.dot(targets[mi]).abs().min(1.0);
            let ang_err = 2.0 * bodies::math::acos(dot);
            err_sum += ang_err;
            err_count += 1;
        }
    }
    let mean_walk_err_deg = (err_sum / err_count as f32).to_degrees();
    assert!(
        mean_walk_err_deg < 12.0,
        "60 figures lost walking pose: mean joint error {mean_walk_err_deg:.2} deg"
    );
    assert!(
        max_sep_walk < 0.015,
        "60 muscled figures joint separation {:.2} mm",
        max_sep_walk * 1000.0
    );

    // Phase 2: Freeze targets in a static pose and verify no trembling at rest.
    apply_targets(&mut w, &figures, 0.0, false);
    for _ in 0..120 {
        w.step(DT).unwrap();
        for fig in &figures {
            for &(_, _, jid, max_t, _, _) in &fig.muscles {
                let torque = w.joint(jid).unwrap().muscle_torque(&step_info);
                assert!(
                    torque <= max_t * (1.0 + 1e-4),
                    "rest settle torque {torque:.2} > {max_t:.2}"
                );
            }
        }
    }

    // Snapshot resting poses, then run 45 more steps (0.75 s) checking for any trembling.
    let rest_poses: Vec<Vec<Quat>> = figures
        .iter()
        .map(|fig| {
            fig.bones
                .iter()
                .map(|&id| w.body(id).unwrap().pose.turn)
                .collect()
        })
        .collect();

    let mut max_rest_spin = 0.0f32;
    let mut max_rest_vel = 0.0f32;
    let mut max_rest_jitter_deg = 0.0f32;
    for _ in 0..45 {
        w.step(DT).unwrap();
        for (fi, fig) in figures.iter().enumerate() {
            for (bi, &id) in fig.bones.iter().enumerate() {
                let body = w.body(id).unwrap();
                max_rest_spin = max_rest_spin.max(body.spin.length());
                max_rest_vel = max_rest_vel.max(body.velocity.length());
                let dot = body.pose.turn.dot(rest_poses[fi][bi]).abs().min(1.0);
                let jitter = (2.0 * bodies::math::acos(dot)).to_degrees();
                max_rest_jitter_deg = max_rest_jitter_deg.max(jitter);
            }
            for &(_, _, jid, max_t, _, _) in &fig.muscles {
                let torque = w.joint(jid).unwrap().muscle_torque(&step_info);
                max_torque_ratio = max_torque_ratio.max(torque / max_t);
                assert!(
                    torque <= max_t * (1.0 + 1e-4),
                    "rest torque {torque:.2} > {max_t:.2}"
                );
            }
        }
    }

    assert!(
        max_rest_spin < 0.05 && max_rest_vel < 0.02 && max_rest_jitter_deg < 0.5,
        "muscled figures trembled at rest: spin={max_rest_spin:.4} rad/s vel={max_rest_vel:.4} m/s jitter={max_rest_jitter_deg:.3} deg (walk_err={mean_walk_err_deg:.2} deg max_torque_ratio={max_torque_ratio:.3})"
    );
    w.check();
}

/// Every linear and angular axis of a `Free` joint swings at the hertz it was given, even when the
/// anchor sits off the body's centre and the other axes are locked (like a door or rail), or only
/// the translational/rotational triple is locked.
#[test]
fn free_joint_springs_swing_at_given_hertz_on_every_axis() {
    for alone in [true, false] {
        for axis in 0..6 {
            let linear = axis < 3;
            let slot = axis % 3;
            // Orient the door's long dimension along the lever arm so all 3 axes test the same
            // door/rail geometry (anchor at the edge, perpendicular to the driven axis).
            let (size, anchor, pos_b) = if slot == 2 {
                (
                    Vec3::new(0.3, 1.0, 0.2),
                    Vec3::new(0.0, -0.6, 0.0),
                    Vec3::new(0.0, -1.2, 0.0),
                )
            } else {
                (
                    Vec3::new(0.3, 0.2, 1.0),
                    Vec3::new(0.0, 0.0, -0.6),
                    Vec3::new(0.0, 0.0, -1.2),
                )
            };

            let run = |damping: f32, partial_lock: bool| {
                let mut bodies = vec![
                    box_body(20.0, size, Vec3::ZERO),
                    box_body(35.0, size, pos_b),
                ];
                let mut free = Free::new();
                if partial_lock {
                    if linear {
                        // Linear spring with rotation locked and all 3 translations free.
                        free.angular = [AxisMotion::Locked; 3];
                    } else {
                        // Angular spring with translation locked (ball-like) and rotation free.
                        free.linear = [AxisMotion::Locked; 3];
                    }
                } else {
                    free.linear = [AxisMotion::Locked; 3];
                    free.angular = [AxisMotion::Locked; 3];
                }
                let drive = Some(Drive::Spring {
                    target: 0.3,
                    hertz: 1.0,
                    damping,
                    max_force: None,
                });
                if linear {
                    free.linear[slot] = AxisMotion::Free;
                    free.linear_drive[slot] = drive;
                } else {
                    free.angular[slot] = AxisMotion::Free;
                    free.angular_drive[slot] = drive;
                }
                let ends = [if alone { NONE } else { 1 }, 0];
                let frames = world_frames(&bodies, ends, anchor, Vec3::X);
                let mut joints =
                    vec![Joint::new(ends, frames, JointKind::Free(Box::new(free))).unwrap()];
                let step = Step::new(DT, 8, Vec3::ZERO);

                let measure = |bodies: &[Body], j: &Joint| -> f32 {
                    let world = world_body();
                    let ba = if j.bodies[0] == NONE {
                        &world
                    } else {
                        &bodies[j.bodies[0] as usize]
                    };
                    let bb = &bodies[j.bodies[1] as usize];
                    let fa = ba.pose.then(&j.frames[0]);
                    let fb = bb.pose.then(&j.frames[1]);
                    if linear {
                        let rot = fa.turn.to_mat3();
                        (fb.at - fa.at).dot(rot.cols[slot])
                    } else {
                        let mut qb = fb.turn;
                        if fa.turn.dot(qb) < 0.0 {
                            qb = -qb;
                        }
                        let rel = fa.turn.conjugate() * qb;
                        let comp = [rel.x, rel.y, rel.z][slot];
                        2.0 * atan2(comp, rel.w)
                    }
                };

                let (mut most, mut when) = (0.0_f32, 0usize);
                for i in 1..=60 {
                    step_joints(&mut bodies, &mut joints, &step);
                    let pos = measure(&bodies, &joints[0]);
                    if pos > most {
                        (most, when) = (pos, i);
                    }
                }
                (most, when)
            };

            for partial_lock in [false, true] {
                let (most, when) = run(0.0, partial_lock);
                let label = format!(
                    "alone={alone} partial={partial_lock} axis={axis} (linear={linear}[{slot}])"
                );
                assert!(
                    (29..=31).contains(&when) && (0.54..0.61).contains(&most),
                    "{label}: undamped peak {most:.4} at step {when}"
                );
                let (most_calm, _) = run(1.0, partial_lock);
                assert!(
                    (0.28..0.305).contains(&most_calm),
                    "{label}: critically damped peak {most_calm:.4}"
                );
            }
        }
    }
}

/// 100 ragdolls thrown onto a floor all come to rest and sleep within 5 seconds, while a ragdoll
/// falling through the air stays loose without noticeable damping.
#[test]
fn hundred_ragdolls_thrown_on_the_floor_all_sleep_within_five_seconds() {
    use bodies::body::BodyId;
    use bodies::collider::Material;
    use bodies::shape::{Capsule, Shape};
    use bodies::world::{Config, NewBody, NewCollider, NewJoint, Weight, World};

    // 1. All 100 ragdolls in the benchmark scene sleep within 5.0 s (default 0.05 m/s, 0.5 s).
    {
        let mut scene = crate::bench::scene::Scene::build("ragdolls").expect("ragdolls scene");
        // `bench::build` doubles `sleep_speed` to match Rapier, so pass 0.025 -> 0.05 m/s.
        scene.sleep = Some([0.025, 0.5]);
        let (mut world, ids) = crate::bench::build(
            &scene,
            Config {
                pool: threads::Pool::one(),
                ..Config::default()
            },
        )
        .expect("world");

        for _ in 0..300 {
            world.step(DT).unwrap();
        }
        let awake = world.awake().count();
        let fastest = ids[1..]
            .iter()
            .map(|&id| world.body(id).unwrap().velocity.length())
            .fold(0.0f32, f32::max);
        let lowest = ids[1..]
            .iter()
            .map(|&id| world.body(id).unwrap().centre.y)
            .fold(f32::INFINITY, f32::min);
        assert_eq!(
            awake, 0,
            "expected all 100 ragdolls asleep at 5.0 s, got {awake} awake bodies (fastest={fastest:.4} m/s)"
        );
        assert!(
            lowest > 0.0,
            "a ragdoll bone fell through the floor: y={lowest:.3}"
        );
        world.check();
    }

    // 2. While falling freely in air, limbs stay loose (zero damping while unloaded).
    {
        let mut w = World::new(Config {
            gravity: Vec3::new(0.0, -G, 0.0),
            pool: threads::Pool::one(),
            sleep: false,
            ..Config::default()
        })
        .unwrap();
        let add_cap = |w: &mut World, mass: f32, r: f32, half: f32, pos: Vec3| -> BodyId {
            let id = w
                .add_body(&NewBody {
                    kind: Kind::Dynamic,
                    pose: Pose::new(pos, Quat::IDENTITY),
                    ..NewBody::default()
                })
                .unwrap();
            w.add_collider(
                id,
                &NewCollider {
                    weight: Weight::Mass(mass),
                    material: Material::default(),
                    ..NewCollider::new(Shape::Capsule(Capsule {
                        a: Vec3::Y * -half,
                        b: Vec3::Y * half,
                        radius: r,
                    }))
                },
            )
            .unwrap();
            id
        };
        let torso = add_cap(&mut w, 25.0, 0.13, 0.10, Vec3::new(0.0, 30.0, 0.0));
        let uarm = add_cap(&mut w, 2.5, 0.055, 0.11, Vec3::new(0.24, 29.98, 0.0));
        let larm = add_cap(&mut w, 1.8, 0.05, 0.11, Vec3::new(0.24, 29.64, 0.0));
        let make_frame = |w: &World, a: BodyId, b: BodyId, anchor: Vec3, axis: Vec3| {
            let frame = Pose::new(anchor, quat_between(Vec3::X, axis.normalize()));
            [
                w.body(a).unwrap().pose.seen(&frame),
                w.body(b).unwrap().pose.seen(&frame),
            ]
        };
        let shoulder = w
            .add_joint(&NewJoint::new(
                Some(torso),
                uarm,
                make_frame(&w, torso, uarm, Vec3::new(0.21, 30.15, 0.0), -Vec3::Y),
                JointKind::SwingTwist(SwingTwist::circular(1.2, [-0.5, 0.5])),
            ))
            .unwrap();
        let mut elbow_h = Hinge::new();
        elbow_h.limits = Some([-2.4, 0.0]);
        let elbow = w
            .add_joint(&NewJoint::new(
                Some(uarm),
                larm,
                make_frame(&w, uarm, larm, Vec3::new(0.24, 29.81, 0.0), Vec3::X),
                JointKind::Hinge(elbow_h),
            ))
            .unwrap();

        // Give the forearm a relative spin while falling freely for 0.4 s.
        w.set_velocity(larm, Vec3::new(0.0, 0.0, 0.8), Vec3::new(-4.5, 0.0, 0.0))
            .unwrap();
        let internal_ke = |w: &World| -> f32 {
            let bs = [torso, uarm, larm].map(|id| w.body(id).unwrap());
            let mut m_tot = 0.0f32;
            let mut p_tot = Vec3::ZERO;
            for b in bs {
                let m = 1.0 / b.inverse_mass;
                m_tot += m;
                p_tot += b.velocity * m;
            }
            let v_cm = p_tot * (1.0 / m_tot);
            let mut ke = 0.0f32;
            for b in bs {
                let m = 1.0 / b.inverse_mass;
                let dv = b.velocity - v_cm;
                let w_loc = b.pose.turn.conjugate().rotate_vec(b.spin);
                ke += 0.5 * m * dv.length_sq() + 0.5 * w_loc.dot(b.local_inertia * w_loc);
            }
            ke
        };
        let mut ke_start = 0.0f32;
        let mut max_elbow_bend = 0.0f32;
        let mut max_shoulder_swing = 0.0f32;
        for s in 0..24 {
            w.step(DT).unwrap();
            if s == 0 {
                ke_start = internal_ke(&w);
            }
            max_elbow_bend = max_elbow_bend.max(w.joint(elbow).unwrap().position().abs());
            let bt = w.body(torso).unwrap();
            let bu = w.body(uarm).unwrap();
            let js = w.joint(shoulder).unwrap();
            let fa = bt.pose.then(&js.frames[0]);
            let fb = bu.pose.then(&js.frames[1]);
            let rel = fa.turn.conjugate() * fb.turn;
            let swing = 2.0 * atan2(rel.y.hypot(rel.z), rel.w.abs());
            max_shoulder_swing = max_shoulder_swing.max(swing);
        }
        let ke_end = internal_ke(&w);
        // In free fall, the forearm bends freely (> 1.0 rad) and keeps > 85% of internal KE.
        assert!(
            max_elbow_bend > 1.0 && max_shoulder_swing > 0.20 && ke_end > 0.85 * ke_start,
            "falling ragdoll arm was too stiff: elbow={max_elbow_bend:.3} rad shoulder={max_shoulder_swing:.3} rad ke={ke_end:.4}/{ke_start:.4}"
        );
    }
}

/// Plain hinges (doors with limits) and balls (pendulums) have zero friction by default and swing
/// freely; explicit `friction > 0` damps them under load; swing-twist defaults to `0.25`.
#[test]
fn joint_friction_setting_keeps_doors_and_pendulums_free_and_damps_hanging_arm() {
    use bodies::collider::Material;
    use bodies::shape::{Capsule, Shape};
    use bodies::world::{Config, NewBody, NewCollider, NewJoint, Weight, World};

    assert_eq!(Hinge::new().friction, 0.0);
    assert_eq!(Ball::new().friction, 0.0);
    assert_eq!(
        SwingTwist::circular(1.0, [-0.5, 0.5]).friction,
        SwingTwist::DEFAULT_FRICTION
    );

    // 1. Plain limited hinge (door / pendulum) with default friction = 0 swings freely;
    //    explicit friction = 0.25 damps it under gravity load.
    let run_hinge = |friction: f32| -> (f32, f32) {
        let mut w = World::new(Config {
            gravity: Vec3::new(0.0, -G, 0.0),
            pool: threads::Pool::one(),
            sleep: false,
            ..Config::default()
        })
        .unwrap();
        let l = 0.4f32;
        let theta0 = 0.8f32;
        let pivot = Vec3::new(0.0, 2.0, 0.0);
        let turn = quat_from_axis_angle(Vec3::Z, theta0);
        let pos = pivot + turn.rotate_vec(Vec3::new(0.0, -l, 0.0));
        let arm = w
            .add_body(&NewBody {
                kind: Kind::Dynamic,
                pose: Pose::new(pos, turn),
                ..NewBody::default()
            })
            .unwrap();
        w.add_collider(
            arm,
            &NewCollider {
                weight: Weight::Mass(2.5),
                material: Material::default(),
                ..NewCollider::new(Shape::Capsule(Capsule {
                    a: Vec3::Y * -0.15,
                    b: Vec3::Y * 0.15,
                    radius: 0.05,
                }))
            },
        )
        .unwrap();
        let frame_world = Pose::new(pivot, quat_between(Vec3::X, Vec3::Z));
        let frame_arm = Pose::new(Vec3::new(0.0, l, 0.0), quat_between(Vec3::X, Vec3::Z));
        let mut h = Hinge::new();
        h.limits = Some([-2.0, 2.0]);
        h.friction = friction;
        let jid = w
            .add_joint(&NewJoint::new(
                None,
                arm,
                [frame_world, frame_arm],
                JointKind::Hinge(h),
            ))
            .unwrap();
        let mut peak_early = 0.0f32;
        let mut peak_late = 0.0f32;
        for s in 0..300 {
            w.step(DT).unwrap();
            let ang = w.joint(jid).unwrap().position().abs();
            if s < 60 {
                peak_early = peak_early.max(ang);
            } else if s >= 240 {
                peak_late = peak_late.max(ang);
            }
        }
        (peak_early, peak_late)
    };
    let (h_free_0, h_free_5) = run_hinge(0.0);
    let (h_fric_0, h_fric_5) = run_hinge(0.25);
    println!(
        "hinge pendulum peaks (rad): free={h_free_0:.3}->{h_free_5:.3} fric(0.25)={h_fric_0:.3}->{h_fric_5:.3}"
    );
    assert!(
        h_free_5 > 0.92 * h_free_0,
        "plain limited hinge lost amplitude: {h_free_0:.3} -> {h_free_5:.3}"
    );
    assert!(
        h_fric_5 < 0.85 * h_fric_0,
        "hinge with friction=0.25 did not damp: {h_fric_0:.3} -> {h_fric_5:.3}"
    );

    // 2. Plain ball pendulum with default friction = 0 swings freely; friction = 0.25 damps it.
    let run_ball = |friction: f32| -> (f32, f32) {
        let mut w = World::new(Config {
            gravity: Vec3::new(0.0, -G, 0.0),
            pool: threads::Pool::one(),
            sleep: false,
            ..Config::default()
        })
        .unwrap();
        let l = 0.4f32;
        let theta0 = 0.8f32;
        let pivot = Vec3::new(0.0, 2.0, 0.0);
        let turn = quat_from_axis_angle(Vec3::Z, theta0);
        let pos = pivot + turn.rotate_vec(Vec3::new(0.0, -l, 0.0));
        let arm = w
            .add_body(&NewBody {
                kind: Kind::Dynamic,
                pose: Pose::new(pos, turn),
                ..NewBody::default()
            })
            .unwrap();
        w.add_collider(
            arm,
            &NewCollider {
                weight: Weight::Mass(2.5),
                material: Material::default(),
                ..NewCollider::new(Shape::Capsule(Capsule {
                    a: Vec3::Y * -0.15,
                    b: Vec3::Y * 0.15,
                    radius: 0.05,
                }))
            },
        )
        .unwrap();
        let frame = Pose::new(pivot, Quat::IDENTITY);
        let frames = [frame, w.body(arm).unwrap().pose.seen(&frame)];
        let mut b = Ball::new();
        b.friction = friction;
        w.add_joint(&NewJoint::new(None, arm, frames, JointKind::Ball(b)))
            .unwrap();
        let mut peak_early = 0.0f32;
        let mut peak_late = 0.0f32;
        for s in 0..300 {
            w.step(DT).unwrap();
            let dir = (w.body(arm).unwrap().centre - pivot).normalize();
            let ang = atan2(dir.x.hypot(dir.z), (-dir.y).clamp(-1.0, 1.0));
            if s < 60 {
                peak_early = peak_early.max(ang);
            } else if s >= 240 {
                peak_late = peak_late.max(ang);
            }
        }
        (peak_early, peak_late)
    };
    let (b_free_0, b_free_5) = run_ball(0.0);
    let (b_fric_0, b_fric_5) = run_ball(0.25);
    println!(
        "ball pendulum peaks (rad): free={b_free_0:.3}->{b_free_5:.3} fric(0.25)={b_fric_0:.3}->{b_fric_5:.3}"
    );
    assert!(
        b_free_5 > 0.92 * b_free_0,
        "plain ball pendulum lost amplitude: {b_free_0:.3} -> {b_free_5:.3}"
    );
    assert!(
        b_fric_5 < 0.85 * b_fric_0,
        "ball with friction=0.25 did not damp: {b_fric_0:.3} -> {b_fric_5:.3}"
    );

    // 3. Hanging ragdoll arm on a SwingTwist shoulder: default friction = 0.25 vs 0.0.
    let run_arm = |friction: f32| -> [f32; 5] {
        let mut w = World::new(Config {
            gravity: Vec3::new(0.0, -G, 0.0),
            pool: threads::Pool::one(),
            sleep: false,
            ..Config::default()
        })
        .unwrap();
        let pivot = Vec3::new(0.0, 2.0, 0.0);
        let l = 0.17f32; // ragdoll upper arm COM distance from shoulder
        let theta0 = 0.8f32;
        let turn = quat_from_axis_angle(Vec3::Z, theta0);
        let pos = pivot + turn.rotate_vec(Vec3::new(0.0, -l, 0.0));
        let arm = w
            .add_body(&NewBody {
                kind: Kind::Dynamic,
                pose: Pose::new(pos, turn),
                ..NewBody::default()
            })
            .unwrap();
        w.add_collider(
            arm,
            &NewCollider {
                weight: Weight::Mass(2.5),
                material: Material::default(),
                ..NewCollider::new(Shape::Capsule(Capsule {
                    a: Vec3::Y * -0.11,
                    b: Vec3::Y * 0.11,
                    radius: 0.055,
                }))
            },
        )
        .unwrap();
        let frame_world = Pose::new(pivot, quat_between(Vec3::X, -Vec3::Y));
        let frame_arm = Pose::new(Vec3::new(0.0, l, 0.0), quat_between(Vec3::X, -Vec3::Y));
        let mut st = SwingTwist::circular(1.2, [-0.5, 0.5]);
        st.friction = friction;
        w.add_joint(&NewJoint::new(
            None,
            arm,
            [frame_world, frame_arm],
            JointKind::SwingTwist(st),
        ))
        .unwrap();
        let mut peaks = [0.0f32; 5];
        for s in 0..300 {
            w.step(DT).unwrap();
            let dir = (w.body(arm).unwrap().centre - pivot).normalize();
            let ang = atan2(dir.x.hypot(dir.z), (-dir.y).clamp(-1.0, 1.0));
            let sec = s / 60;
            peaks[sec] = peaks[sec].max(ang);
        }
        peaks
    };
    let arm_free = run_arm(0.0);
    let arm_def = run_arm(SwingTwist::DEFAULT_FRICTION);
    println!("hanging arm swing peaks per sec (rad): free={arm_free:?} default(0.25)={arm_def:?}");
    assert!(
        arm_free[4] > 0.90 * arm_free[0],
        "swing-twist with friction=0 lost amplitude: {arm_free:?}"
    );
    assert!(
        arm_def[4] < 0.30 * arm_def[0],
        "swing-twist default friction did not settle hanging arm: {arm_def:?}"
    );
}
