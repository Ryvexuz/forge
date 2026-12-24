use crate::support::*;
use animation_core::blend_space::BlendGeometry;
use animation_core::clip::SampledClip;
use animation_core::graph_def::GraphDef;

fn weights(space: &BlendGeometry, x: f64, y: f64, count: usize) -> Vec<f64> {
    let mut out = vec![0.0; count];
    for &(i, w) in space.weights(x, y).as_slice() {
        out[usize::from(i)] += w;
    }
    out
}

fn expect(actual: &[f64], wanted: &[f64]) {
    for (a, b) in actual.iter().zip(wanted) {
        close(*a, *b, 1e-12);
    }
}

#[test]
fn line_weights_interpolate_between_neighbours_and_clamp() {
    // Given out of order on purpose.
    let space = BlendGeometry::line(&[6.0, 0.0, 2.0]).unwrap();
    expect(&weights(&space, -3.0, 0.0, 3), &[0.0, 1.0, 0.0]);
    expect(&weights(&space, 1.0, 0.0, 3), &[0.0, 0.5, 0.5]);
    expect(&weights(&space, 2.0, 0.0, 3), &[0.0, 0.0, 1.0]);
    expect(&weights(&space, 5.0, 0.0, 3), &[0.75, 0.0, 0.25]);
    expect(&weights(&space, 9.0, 0.0, 3), &[1.0, 0.0, 0.0]);
}

#[test]
fn plane_weights_are_barycentric_and_clamp_to_the_hull() {
    // Speed 0..4 and direction -90..90, corners and centre.
    let points = [
        [0.0, -90.0],
        [4.0, -90.0],
        [0.0, 90.0],
        [4.0, 90.0],
        [2.0, 0.0],
    ];
    let space = BlendGeometry::plane(&points).unwrap();
    // Halfway from the lower edge to the centre.
    expect(
        &weights(&space, 2.0, -45.0, 5),
        &[0.25, 0.25, 0.0, 0.0, 0.5],
    );
    expect(&weights(&space, 2.0, 0.0, 5), &[0.0, 0.0, 0.0, 0.0, 1.0]);
    expect(&weights(&space, 9.0, 0.0, 5), &[0.0, 0.5, 0.0, 0.5, 0.0]);
    expect(
        &weights(&space, -1.0, -500.0, 5),
        &[1.0, 0.0, 0.0, 0.0, 0.0],
    );
}

#[test]
fn plane_weights_reproduce_the_query_and_move_smoothly() {
    let mut random = Random(11);
    let scattered: Vec<[f64; 2]> = (0..24).map(|_| [random.next(), random.next()]).collect();
    // A grid has four points on every circle and three or more on every side.
    let grid: Vec<[f64; 2]> = (0..16)
        .map(|i| [f64::from(i % 4) / 3.0, f64::from(i / 4) / 3.0])
        .collect();
    for points in [scattered, grid] {
        let space = BlendGeometry::plane(&points).unwrap();
        // Distance with each axis measured against the range of the samples.
        let span = [0, 1].map(|a| {
            let of = points.iter().map(|p| p[a]);
            of.clone().fold(f64::MIN, f64::max) - of.fold(f64::MAX, f64::min)
        });
        let distance =
            |p: [f64; 2], q: [f64; 2]| ((p[0] - q[0]) / span[0]).hypot((p[1] - q[1]) / span[1]);
        let mut previous: Option<Vec<f64>> = None;
        for step in 0..=4000 {
            // A slow path that leaves the samples and comes back.
            let t = f64::from(step) / 4000.0;
            let q = [
                0.5 + 0.8 * (t * 19.0).cos() * t,
                0.5 + 0.8 * (t * 19.0).sin() * t,
            ];
            let w = weights(&space, q[0], q[1], points.len());
            close(w.iter().sum(), 1.0, 1e-9);
            assert!(w.iter().all(|&v| v >= -1e-12));
            let at = [0, 1].map(|a| w.iter().zip(&points).map(|(w, p)| w * p[a]).sum::<f64>());
            // Inside the samples the weights give the query back. Outside, the
            // clamped point is at least as near as any sample.
            let got = distance(q, at);
            if got >= 1e-9 {
                for &p in &points {
                    assert!(got <= distance(q, p) + 1e-9, "step {step}");
                }
            }
            if let Some(previous) = previous {
                for (a, b) in w.iter().zip(&previous) {
                    assert!(
                        (a - b).abs() < 0.15,
                        "weight jumped at step {step}: {a} {b}"
                    );
                }
            }
            previous = Some(w);
        }
    }
}

#[test]
fn degenerate_blend_spaces_are_refused() {
    assert!(BlendGeometry::line(&[1.0, 1.0]).is_err());
    assert!(BlendGeometry::plane(&[[0.0, 0.0], [1.0, 1.0], [2.0, 2.0]]).is_err());
    assert!(BlendGeometry::plane(&[[0.0, 0.0], [1.0, 0.0], [0.0, 0.0]]).is_err());
}

/// Fastest horizontal speed of the left foot over the steps that start and
/// end with it planted in every clip: the first `stance` of the blended cycle.
fn slide(def: &GraphDef, clips: &[SampledClip], speed: f64, stance: f64) -> f64 {
    let mut c = Character::new(def, clips);
    c.set("speed", speed);
    let run = (speed - WALK_AT) / (RUN_AT - WALK_AT);
    let cycle = WALK_TIME + run * (RUN_TIME - WALK_TIME);
    let dt = 1.0 / 120.0;
    let (mut worst, mut measured) = (0.0f64, 0);
    let mut before = None;
    for step in 1..=600 {
        c.step(dt);
        let phase = f64::from(step) * dt / cycle;
        let foot = c.joint(FOOT_L);
        let planted = phase.fract() <= stance;
        if let (true, Some((previous, start))) = (planted, before) {
            let start: f64 = start;
            if start.floor() == phase.floor() && start.fract() <= stance {
                let previous: animation_core::math::Vec3 = previous;
                worst = worst.max((foot - previous).length() / dt);
                measured += 1;
            }
        }
        before = Some((foot, phase));
    }
    assert!(measured > 100, "only {measured} stance steps measured");
    // The character really is moving at the blended speed.
    let stride = WALK_STRIDE + run * (RUN_STRIDE - WALK_STRIDE);
    close(c.world.translation.z, stride * 600.0 * dt / cycle, 1e-9);
    worst
}

#[test]
fn feet_stay_planted_while_walk_and_run_are_blended() {
    let (def, clips) = locomotion((0.5, 0.0), (0.5, 0.0), false);
    for speed in [WALK_AT, 2.0, 2.75, 3.5, RUN_AT] {
        let worst = slide(&def, &clips, speed, 0.5);
        assert!(worst < 1e-9, "speed {speed}: foot moves {worst} m/s");
    }
}

#[test]
fn sync_markers_keep_differently_timed_clips_in_step() {
    // The walk is planted for 60% of its cycle from the start, the run for 35%
    // starting a fifth of the way in. Both are planted from a contact marker
    // for the first 35% of the blended cycle.
    let (def, clips) = locomotion((0.6, 0.0), (0.35, 0.2), true);
    let marked = slide(&def, &clips, 2.75, 0.35);
    assert!(marked < 1e-9, "foot moves {marked} m/s with markers");
    // The same clips matched by normalised time alone slide badly.
    let (def, clips) = locomotion((0.6, 0.0), (0.35, 0.2), false);
    let unmarked = slide(&def, &clips, 2.75, 0.35);
    assert!(
        unmarked > 0.5,
        "expected sliding without markers, got {unmarked}"
    );
}

#[test]
fn feet_stay_planted_while_the_blend_changes() {
    let (def, clips) = locomotion((0.5, 0.0), (0.5, 0.0), false);
    let mut c = Character::new(&def, &clips);
    let dt = 1.0 / 60.0;
    let steps = 180;
    // A foot planted for fraction f of its stance sits at
    // travelled + S/2 - S*f, with S the blended stance length. Changing S by dS
    // over a step moves it by dS * (1/2 - f), at most dS / 2.
    let stance_change = (RUN_STRIDE - WALK_STRIDE) / 2.0 / f64::from(steps);
    let mut phase = 0.0f64;
    let mut before = c.joint(FOOT_L);
    let mut worst = 0.0f64;
    for step in 1..=steps {
        let run = f64::from(step) / f64::from(steps);
        c.set("speed", WALK_AT + run * (RUN_AT - WALK_AT));
        let start = phase;
        phase += dt / (WALK_TIME + run * (RUN_TIME - WALK_TIME));
        c.step(dt);
        let foot = c.joint(FOOT_L);
        if step > 1 && start.floor() == phase.floor() && phase.fract() <= 0.5 {
            worst = worst.max((foot - before).length());
        }
        before = foot;
    }
    assert!(
        worst > 0.0 && worst <= stance_change / 2.0 + 1e-9,
        "{worst}"
    );
}
