//! Microbenchmarks for each joint kind (`prepare`, `warm`, `solve`) and 100 ragdolls (scalar vs
//! 8-wide SIMD).

use std::hint::black_box;
use std::time::Instant;

use bodies::body::{Body, Kind, State, flag};
use bodies::joint::wide::{
    BallWide8, HingeWide8, SwingTwistWide8, solve_balls_wide, solve_hinges_wide,
    solve_swing_twists_wide, warm_balls_wide, warm_hinges_wide, warm_swing_twists_wide,
};
use bodies::joint::{
    AxisMotion, Ball, Distance, Drive, Fixed, Free, Gear, Hinge, Joint, JointKind, Muscle, Pulley,
    RackAndPinion, Slider, SwingTwist, world_body,
};
use bodies::math::{
    Mat3, Pose, Quat, Vec3, outside, quat_between, quat_from_axis_angle, turned, unit,
};
use bodies::step::Step;

const N: usize = 1024;
const RUNS: usize = 5;
const ITERS: usize = 200;

fn dyn_body(mass: f32, pos: Vec3, turn: Quat) -> Body {
    let diag = Vec3::new(0.15 * mass, 0.04 * mass, 0.15 * mass);
    let li = Mat3::from_diagonal(diag);
    let linv = Mat3::from_diagonal(Vec3::new(1.0 / diag.x, 1.0 / diag.y, 1.0 / diag.z));
    let mut b = world_body();
    b.kind = Kind::Dynamic;
    b.flags = flag::DYNAMIC;
    b.pose = Pose::new(pos, turn);
    b.centre = pos;
    b.velocity = Vec3::new(0.4, -0.8, 0.2);
    b.spin = Vec3::new(0.6, -0.5, 0.7);
    b.inverse_mass = 1.0 / mass;
    b.local_inertia = li;
    b.local_inverse_inertia = linv;
    b.inverse_inertia = outside(turn, &linv);
    b
}

fn make_states(bodies: &[Body]) -> Vec<State> {
    bodies
        .iter()
        .map(|b| State {
            velocity: b.velocity,
            inverse_mass: b.inverse_mass,
            spin: b.spin,
            flags: b.flags,
            moved: Vec3::new(0.002, -0.003, 0.001),
            spare: 0.0,
            turned: unit(quat_from_axis_angle(
                Vec3::new(1.0, 1.0, -0.5).normalize(),
                0.02,
            ))
            .to_xyzw(),
        })
        .collect()
}

fn stats(mut samples: Vec<f64>) -> (f64, f64) {
    samples.sort_by(|a, b| a.total_cmp(b));
    (samples[0], samples[samples.len() / 2])
}

fn bench_kind(name: &str, make_kind: impl Fn() -> JointKind) {
    let step = Step::new(1.0 / 60.0, 4, Vec3::new(0.0, -9.81, 0.0));
    let mut bodies = Vec::with_capacity(2 * N);
    let mut joints = Vec::with_capacity(N);
    for i in 0..N {
        let q = unit(quat_from_axis_angle(
            Vec3::new(0.3, 1.0, -0.4).normalize(),
            0.25 + (i % 7) as f32 * 0.1,
        ));
        bodies.push(dyn_body(2.0, Vec3::new(i as f32, 0.0, 0.0), Quat::IDENTITY));
        bodies.push(dyn_body(2.0, Vec3::new(i as f32, 1.0, 0.0), q));
        let frames = [
            Pose::new(Vec3::new(0.0, 0.5, 0.0), Quat::IDENTITY),
            Pose::new(Vec3::new(0.0, -0.5, 0.0), Quat::IDENTITY),
        ];
        joints.push(Joint::new([(2 * i) as u32, (2 * i + 1) as u32], frames, make_kind()).unwrap());
    }

    let mut prep_runs = Vec::with_capacity(RUNS);
    let mut warm_runs = Vec::with_capacity(RUNS);
    let mut push_runs = Vec::with_capacity(RUNS);
    let mut relax_runs = Vec::with_capacity(RUNS);

    for _ in 0..RUNS {
        let t0 = Instant::now();
        for _ in 0..ITERS {
            for (i, j) in joints.iter_mut().enumerate() {
                j.prepare(&bodies[2 * i], &bodies[2 * i + 1], &step);
            }
        }
        black_box(&joints);
        prep_runs.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);

        let mut states = make_states(&bodies);
        let t0 = Instant::now();
        for _ in 0..ITERS {
            for (i, j) in joints.iter_mut().enumerate() {
                let (left, right) = states.split_at_mut(2 * i + 1);
                j.warm(&mut left[2 * i], &mut right[0]);
            }
        }
        black_box(&states);
        warm_runs.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);

        let mut states = make_states(&bodies);
        let t0 = Instant::now();
        for _ in 0..ITERS {
            for (i, j) in joints.iter_mut().enumerate() {
                let (left, right) = states.split_at_mut(2 * i + 1);
                j.solve(&mut left[2 * i], &mut right[0], &step, true);
            }
        }
        black_box(&states);
        push_runs.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);

        let mut states = make_states(&bodies);
        let t0 = Instant::now();
        for _ in 0..ITERS {
            for (i, j) in joints.iter_mut().enumerate() {
                let (left, right) = states.split_at_mut(2 * i + 1);
                j.solve(&mut left[2 * i], &mut right[0], &step, false);
            }
        }
        black_box(&states);
        relax_runs.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);
    }

    let (pb, pm) = stats(prep_runs);
    let (wb, wm) = stats(warm_runs);
    let (sb, sm) = stats(push_runs);
    let (rb, rm) = stats(relax_runs);
    println!(
        "{name:<22} prep {pb:5.1}/{pm:5.1}  warm {wb:5.1}/{wm:5.1}  push {sb:5.1}/{sm:5.1}  relax {rb:5.1}/{rm:5.1}  (best/med ns)"
    );
}

fn bench_wide_micro() {
    let step = Step::new(1.0 / 60.0, 4, Vec3::new(0.0, -9.81, 0.0));
    let mut bodies = Vec::with_capacity(2 * N);
    for i in 0..N {
        let q = unit(quat_from_axis_angle(
            Vec3::new(0.3, 1.0, -0.4).normalize(),
            0.6 + (i % 5) as f32 * 0.1,
        ));
        bodies.push(dyn_body(2.0, Vec3::new(i as f32, 0.0, 0.0), Quat::IDENTITY));
        bodies.push(dyn_body(2.0, Vec3::new(i as f32, 1.0, 0.0), q));
    }

    let make = |f: &dyn Fn() -> JointKind| -> Vec<Joint> {
        (0..N)
            .map(|i| {
                Joint::new(
                    [(2 * i) as u32, (2 * i + 1) as u32],
                    [
                        Pose::new(Vec3::new(0.0, 0.5, 0.0), Quat::IDENTITY),
                        Pose::new(Vec3::new(0.0, -0.5, 0.0), Quat::IDENTITY),
                    ],
                    f(),
                )
                .unwrap()
            })
            .collect()
    };

    // Ball wide
    {
        let joints = make(&|| JointKind::Ball(Ball::new()));
        let mut blocks: Vec<BallWide8> = joints
            .chunks(8)
            .map(|c| {
                let refs: Vec<&Joint> = c.iter().collect();
                BallWide8::prepare(&refs, &bodies, &step)
            })
            .collect();
        let (mut pr, mut wr, mut sr, mut rr) = (vec![], vec![], vec![], vec![]);
        for _ in 0..RUNS {
            let t0 = Instant::now();
            for _ in 0..ITERS {
                for (b, c) in blocks.iter_mut().zip(joints.chunks(8)) {
                    let refs: Vec<&Joint> = c.iter().collect();
                    *b = BallWide8::prepare(&refs, &bodies, &step);
                }
            }
            pr.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);

            let mut states = make_states(&bodies);
            let t0 = Instant::now();
            for _ in 0..ITERS {
                warm_balls_wide(&blocks, &mut states);
            }
            black_box(&states);
            wr.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);

            let mut states = make_states(&bodies);
            let t0 = Instant::now();
            for _ in 0..ITERS {
                solve_balls_wide(&mut blocks, &mut states, true);
            }
            black_box(&states);
            sr.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);

            let mut states = make_states(&bodies);
            let t0 = Instant::now();
            for _ in 0..ITERS {
                solve_balls_wide(&mut blocks, &mut states, false);
            }
            black_box(&states);
            rr.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);
        }
        let ((pb, pm), (wb, wm), (sb, sm), (rb, rm)) = (stats(pr), stats(wr), stats(sr), stats(rr));
        println!(
            "{:<22} prep {pb:5.1}/{pm:5.1}  warm {wb:5.1}/{wm:5.1}  push {sb:5.1}/{sm:5.1}  relax {rb:5.1}/{rm:5.1}  (best/med ns)",
            "Ball (wide 8x)"
        );
    }

    // Hinge wide
    {
        let joints = make(&|| {
            let mut h = Hinge::new();
            h.limits = Some([-0.5, 0.5]);
            JointKind::Hinge(h)
        });
        let mut blocks: Vec<HingeWide8> = joints
            .chunks(8)
            .map(|c| {
                let refs: Vec<&Joint> = c.iter().collect();
                HingeWide8::prepare(&refs, &bodies, &step)
            })
            .collect();
        let (mut pr, mut wr, mut sr, mut rr) = (vec![], vec![], vec![], vec![]);
        for _ in 0..RUNS {
            let t0 = Instant::now();
            for _ in 0..ITERS {
                for (b, c) in blocks.iter_mut().zip(joints.chunks(8)) {
                    let refs: Vec<&Joint> = c.iter().collect();
                    *b = HingeWide8::prepare(&refs, &bodies, &step);
                }
            }
            pr.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);

            let mut states = make_states(&bodies);
            let t0 = Instant::now();
            for _ in 0..ITERS {
                warm_hinges_wide(&blocks, &mut states);
            }
            black_box(&states);
            wr.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);

            let mut states = make_states(&bodies);
            let t0 = Instant::now();
            for _ in 0..ITERS {
                solve_hinges_wide(&mut blocks, &mut states, step.per_h, true);
            }
            black_box(&states);
            sr.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);

            let mut states = make_states(&bodies);
            let t0 = Instant::now();
            for _ in 0..ITERS {
                solve_hinges_wide(&mut blocks, &mut states, step.per_h, false);
            }
            black_box(&states);
            rr.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);
        }
        let ((pb, pm), (wb, wm), (sb, sm), (rb, rm)) = (stats(pr), stats(wr), stats(sr), stats(rr));
        println!(
            "{:<22} prep {pb:5.1}/{pm:5.1}  warm {wb:5.1}/{wm:5.1}  push {sb:5.1}/{sm:5.1}  relax {rb:5.1}/{rm:5.1}  (best/med ns)",
            "Hinge+lim (wide 8x)"
        );
    }

    // SwingTwist wide
    {
        let joints = make(&|| JointKind::SwingTwist(SwingTwist::elliptical(0.8, 0.5, [-0.4, 0.4])));
        let mut blocks: Vec<SwingTwistWide8> = joints
            .chunks(8)
            .map(|c| {
                let refs: Vec<&Joint> = c.iter().collect();
                SwingTwistWide8::prepare(&refs, &bodies, &step)
            })
            .collect();
        let (mut pr, mut wr, mut sr, mut rr) = (vec![], vec![], vec![], vec![]);
        for _ in 0..RUNS {
            let t0 = Instant::now();
            for _ in 0..ITERS {
                for (b, c) in blocks.iter_mut().zip(joints.chunks(8)) {
                    let refs: Vec<&Joint> = c.iter().collect();
                    *b = SwingTwistWide8::prepare(&refs, &bodies, &step);
                }
            }
            pr.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);

            let mut states = make_states(&bodies);
            let t0 = Instant::now();
            for _ in 0..ITERS {
                warm_swing_twists_wide(&blocks, &mut states);
            }
            black_box(&states);
            wr.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);

            let mut states = make_states(&bodies);
            let t0 = Instant::now();
            for _ in 0..ITERS {
                solve_swing_twists_wide(&mut blocks, &mut states, step.per_h, true);
            }
            black_box(&states);
            sr.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);

            let mut states = make_states(&bodies);
            let t0 = Instant::now();
            for _ in 0..ITERS {
                solve_swing_twists_wide(&mut blocks, &mut states, step.per_h, false);
            }
            black_box(&states);
            rr.push(t0.elapsed().as_nanos() as f64 / (N * ITERS) as f64);
        }
        let ((pb, pm), (wb, wm), (sb, sm), (rb, rm)) = (stats(pr), stats(wr), stats(sr), stats(rr));
        println!(
            "{:<22} prep {pb:5.1}/{pm:5.1}  warm {wb:5.1}/{wm:5.1}  push {sb:5.1}/{sm:5.1}  relax {rb:5.1}/{rm:5.1}  (best/med ns)",
            "SwingTwist (wide 8x)"
        );
    }
}

/// 100 ragdolls (1100 capsules, 600 swing-twist + 400 hinges), comparing scalar vs 8-wide SIMD.
fn bench_100_ragdolls() {
    let ragdolls = 100usize;
    let steps = 60usize;
    let step = Step::new(1.0 / 60.0, 4, Vec3::new(0.0, -9.81, 0.0));

    let build = || -> (Vec<Body>, Vec<Joint>, Vec<Vec<usize>>) {
        let mut bodies = Vec::with_capacity(ragdolls * 11);
        let mut joints = Vec::with_capacity(ragdolls * 10);
        // Group same joint slot across ragdolls (colour-compatible: ragdolls never share bodies!).
        let mut slots: Vec<Vec<usize>> = (0..10).map(|_| Vec::with_capacity(ragdolls)).collect();

        let st_specs: [(usize, usize, Vec3, Vec3, f32, f32); 6] = [
            (0, 1, Vec3::new(0.0, 4.16, 0.0), Vec3::Y, 0.4, 0.5),
            (1, 2, Vec3::new(0.0, 4.64, 0.0), Vec3::Y, 0.5, 0.6),
            (1, 3, Vec3::new(-0.22, 4.56, 0.0), -Vec3::Y, 1.2, 0.9),
            (1, 5, Vec3::new(0.22, 4.56, 0.0), -Vec3::Y, 1.2, 0.9),
            (0, 7, Vec3::new(-0.10, 3.85, 0.0), -Vec3::Y, 0.9, 0.6),
            (0, 9, Vec3::new(0.10, 3.85, 0.0), -Vec3::Y, 0.9, 0.6),
        ];
        let h_specs: [(usize, usize, Vec3, [f32; 2]); 4] = [
            (3, 4, Vec3::new(-0.22, 4.26, 0.0), [-2.2, 0.0]),
            (5, 6, Vec3::new(0.22, 4.26, 0.0), [-2.2, 0.0]),
            (7, 8, Vec3::new(-0.10, 3.43, 0.0), [0.0, 2.2]),
            (9, 10, Vec3::new(0.10, 3.43, 0.0), [0.0, 2.2]),
        ];
        let offsets = [
            Vec3::new(0.0, 4.00, 0.0),
            Vec3::new(0.0, 4.40, 0.0),
            Vec3::new(0.0, 4.78, 0.0),
            Vec3::new(-0.22, 4.42, 0.0),
            Vec3::new(-0.22, 4.12, 0.0),
            Vec3::new(0.22, 4.42, 0.0),
            Vec3::new(0.22, 4.12, 0.0),
            Vec3::new(-0.10, 3.64, 0.0),
            Vec3::new(-0.10, 3.22, 0.0),
            Vec3::new(0.10, 3.64, 0.0),
            Vec3::new(0.10, 3.22, 0.0),
        ];

        for r in 0..ragdolls {
            let base = bodies.len();
            let shift = Vec3::new((r % 10) as f32 * 2.0, 0.0, (r / 10) as f32 * 2.0);
            for (k, &off) in offsets.iter().enumerate() {
                let mut b = dyn_body(4.0, shift + off, Quat::IDENTITY);
                if k == 0 {
                    b.velocity = Vec3::new(1.5, 0.0, -1.0);
                }
                bodies.push(b);
            }
            for (slot, &(a, b, anc, ax, sy, sz)) in st_specs.iter().enumerate() {
                let wp = Pose::new(shift + anc, quat_between(Vec3::X, ax.normalize()));
                let fa = bodies[base + a].pose.seen(&wp);
                let fb = bodies[base + b].pose.seen(&wp);
                let idx = joints.len();
                joints.push(
                    Joint::new(
                        [(base + a) as u32, (base + b) as u32],
                        [fa, fb],
                        JointKind::SwingTwist(SwingTwist::elliptical(sy, sz, [-0.5, 0.5])),
                    )
                    .unwrap(),
                );
                slots[slot].push(idx);
            }
            for (i, &(a, b, anc, lim)) in h_specs.iter().enumerate() {
                let wp = Pose::new(shift + anc, Quat::IDENTITY);
                let fa = bodies[base + a].pose.seen(&wp);
                let fb = bodies[base + b].pose.seen(&wp);
                let mut h = Hinge::new();
                h.limits = Some(lim);
                let idx = joints.len();
                joints.push(
                    Joint::new(
                        [(base + a) as u32, (base + b) as u32],
                        [fa, fb],
                        JointKind::Hinge(h),
                    )
                    .unwrap(),
                );
                slots[6 + i].push(idx);
            }
        }
        (bodies, joints, slots)
    };

    // Scalar 100 ragdolls.
    let mut scalar_ms = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let (mut bodies, mut joints, _) = build();
        let t0 = Instant::now();
        for _ in 0..steps {
            for j in &mut joints {
                let (a, b) = (j.bodies[0] as usize, j.bodies[1] as usize);
                j.prepare(&bodies[a], &bodies[b], &step);
            }
            let mut states = make_states(&bodies);
            for _ in 0..step.substeps {
                for s in &mut states {
                    s.velocity += step.gravity * step.h;
                }
                for j in &mut joints {
                    let (a, b) = (j.bodies[0] as usize, j.bodies[1] as usize);
                    let (left, right) = states.split_at_mut(b);
                    j.warm(&mut left[a], &mut right[0]);
                }
                for j in &mut joints {
                    let (a, b) = (j.bodies[0] as usize, j.bodies[1] as usize);
                    let (left, right) = states.split_at_mut(b);
                    j.solve(&mut left[a], &mut right[0], &step, true);
                }
                for s in &mut states {
                    s.moved += s.velocity * step.h;
                    s.turned = turned(s.turn(), s.spin * step.h).to_xyzw();
                }
                for j in &mut joints {
                    let (a, b) = (j.bodies[0] as usize, j.bodies[1] as usize);
                    let (left, right) = states.split_at_mut(b);
                    j.solve(&mut left[a], &mut right[0], &step, false);
                }
            }
            for (b, s) in bodies.iter_mut().zip(&states) {
                b.centre += s.moved;
                b.pose.turn = unit(s.turn() * b.pose.turn);
                b.pose.at = b.centre;
                b.velocity = s.velocity;
                b.spin = s.spin;
                b.inverse_inertia = outside(b.pose.turn, &b.local_inverse_inertia);
            }
        }
        black_box(&bodies);
        scalar_ms.push(t0.elapsed().as_secs_f64() * 1000.0 / steps as f64);
    }

    // 8-wide SIMD 100 ragdolls (grouped by colour-safe slot across ragdolls).
    let mut wide_ms = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let (mut bodies, mut joints, slots) = build();
        let t0 = Instant::now();
        let mut st_blocks: Vec<SwingTwistWide8> = Vec::with_capacity(80);
        let mut h_blocks: Vec<HingeWide8> = Vec::with_capacity(56);
        for _ in 0..steps {
            st_blocks.clear();
            for slot in &slots[0..6] {
                for chunk in slot.chunks(8) {
                    st_blocks.push(SwingTwistWide8::prepare_indexed(
                        chunk, &joints, &bodies, &step,
                    ));
                }
            }
            h_blocks.clear();
            for slot in &slots[6..10] {
                for chunk in slot.chunks(8) {
                    h_blocks.push(HingeWide8::prepare_indexed(chunk, &joints, &bodies, &step));
                }
            }

            let mut states = make_states(&bodies);
            for _ in 0..step.substeps {
                for s in &mut states {
                    s.velocity += step.gravity * step.h;
                }
                warm_swing_twists_wide(&st_blocks, &mut states);
                warm_hinges_wide(&h_blocks, &mut states);
                solve_swing_twists_wide(&mut st_blocks, &mut states, step.per_h, true);
                solve_hinges_wide(&mut h_blocks, &mut states, step.per_h, true);
                for s in &mut states {
                    s.moved += s.velocity * step.h;
                    s.turned = turned(s.turn(), s.spin * step.h).to_xyzw();
                }
                solve_swing_twists_wide(&mut st_blocks, &mut states, step.per_h, false);
                solve_hinges_wide(&mut h_blocks, &mut states, step.per_h, false);
            }

            // Store impulses back.
            let mut bi = 0;
            for slot in &slots[0..6] {
                for chunk in slot.chunks(8) {
                    st_blocks[bi].store_indexed(chunk, &mut joints);
                    bi += 1;
                }
            }
            let mut bi = 0;
            for slot in &slots[6..10] {
                for chunk in slot.chunks(8) {
                    h_blocks[bi].store_indexed(chunk, &mut joints);
                    bi += 1;
                }
            }

            for (b, s) in bodies.iter_mut().zip(&states) {
                b.centre += s.moved;
                b.pose.turn = unit(s.turn() * b.pose.turn);
                b.pose.at = b.centre;
                b.velocity = s.velocity;
                b.spin = s.spin;
                b.inverse_inertia = outside(b.pose.turn, &b.local_inverse_inertia);
            }
        }
        black_box(&bodies);
        wide_ms.push(t0.elapsed().as_secs_f64() * 1000.0 / steps as f64);
    }

    let (sb, sm) = stats(scalar_ms);
    let (wb, wm) = stats(wide_ms);
    println!("\n100 ragdolls (1100 capsules, 1000 joints, 4 substeps):");
    println!("  scalar:     best {sb:.3} ms/step, median {sm:.3} ms/step");
    println!(
        "  wide (8x):  best {wb:.3} ms/step, median {wm:.3} ms/step ({:.2}x speedup)",
        sm / wm
    );
}

fn main() {
    println!(
        "=== Joint microbenchmarks (N={N}, {ITERS} iters, {RUNS} runs, AVX2={}) ===",
        bodies::simd::has_avx2()
    );
    bench_kind("Fixed", || JointKind::Fixed(Fixed::new()));
    bench_kind("Ball", || JointKind::Ball(Ball::new()));
    bench_kind("Ball+Muscle", || {
        let mut b = Ball::new();
        b.muscle = Some(Muscle {
            target: Quat::IDENTITY,
            stiffness: 1000.0,
            damping: 30.0,
            max_torque: 50.0,
        });
        JointKind::Ball(b)
    });
    bench_kind("Hinge", || JointKind::Hinge(Hinge::new()));
    bench_kind("Hinge+lim+motor", || {
        let mut h = Hinge::new();
        h.limits = Some([-0.5, 0.5]);
        h.drive = Some(Drive::Motor {
            speed: 1.0,
            max_force: 50.0,
        });
        JointKind::Hinge(h)
    });
    bench_kind("Slider", || JointKind::Slider(Slider::new()));
    bench_kind("Slider+lim+spring", || {
        let mut s = Slider::new();
        s.limits = Some([-1.0, 1.0]);
        s.drive = Some(Drive::Spring {
            target: 0.0,
            hertz: 2.0,
            damping: 0.5,
            max_force: None,
        });
        JointKind::Slider(s)
    });
    bench_kind("Distance(rod)", || JointKind::Distance(Distance::rod(1.0)));
    bench_kind("Distance(spring)", || {
        JointKind::Distance(Distance::spring(1.0, 2.0, 0.5))
    });
    bench_kind("SwingTwist", || {
        JointKind::SwingTwist(SwingTwist::elliptical(0.8, 0.5, [-0.4, 0.4]))
    });
    bench_kind("SwingTwist+Muscle", || {
        let mut st = SwingTwist::elliptical(0.8, 0.5, [-0.4, 0.4]);
        st.muscle = Some(Muscle {
            target: Quat::IDENTITY,
            stiffness: 1000.0,
            damping: 30.0,
            max_torque: 50.0,
        });
        JointKind::SwingTwist(st)
    });
    bench_kind("Free(6-DOF)", || {
        let mut f = Free::new();
        f.linear = [
            AxisMotion::Locked,
            AxisMotion::Limited {
                lower: -0.5,
                upper: 0.5,
            },
            AxisMotion::Locked,
        ];
        f.angular = [
            AxisMotion::Limited {
                lower: -0.5,
                upper: 0.5,
            },
            AxisMotion::Locked,
            AxisMotion::Locked,
        ];
        JointKind::Free(Box::new(f))
    });
    bench_kind("Gear", || JointKind::Gear(Gear::new(2.0)));
    bench_kind("RackAndPinion", || {
        JointKind::RackAndPinion(RackAndPinion::new(2.0))
    });
    bench_kind("Pulley", || {
        JointKind::Pulley(Pulley::new(
            Vec3::new(0.0, 5.0, 0.0),
            Vec3::new(1.0, 5.0, 0.0),
            1.0,
            0.0,
            10.0,
        ))
    });

    println!("\n=== 8-wide SIMD microbenchmarks ===");
    bench_wide_micro();
    bench_100_ragdolls();
}
