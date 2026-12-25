//! A figure with a chain of joints that never stand still.

use clip_pack::{Joint, Moments, Packed};

const JOINTS: usize = 20;
const RATE: f32 = 30.0;
const PRECISION: f32 = 0.0001;

fn parents() -> Vec<Option<usize>> {
    // Four arms with five joints each.
    let parent = |joint: usize| (!joint.is_multiple_of(5)).then(|| joint - 1);
    (0..JOINTS).map(parent).collect()
}

fn joint(joint: usize, seconds: f64) -> Joint<f32> {
    let own = 1.0 + 0.17 * joint as f64;
    let half = 0.4 * (seconds * own + joint as f64).sin();
    let place = [0.0, 0.2, 0.02 * (seconds * 2.0 * own).cos()];
    let (sin, cos) = half.sin_cos();
    let turn = if joint.is_multiple_of(2) {
        [sin, 0.0, 0.0, cos]
    } else {
        [0.0, 0.0, sin, cos]
    };
    let mut out = [1.0; 10];
    out[..3].copy_from_slice(&place.map(|v| v as f32));
    out[3..7].copy_from_slice(&turn.map(|v| v as f32));
    out
}

fn moments(seconds: usize) -> Vec<Joint<f32>> {
    let count = seconds * RATE as usize + 1;
    let all = (0..count).flat_map(|moment| {
        let seconds = moment as f64 / f64::from(RATE);
        (0..JOINTS).map(move |at| joint(at, seconds))
    });
    all.collect()
}

fn pack(values: &[Joint<f32>]) -> Packed {
    let of = Moments {
        parents: &parents(),
        reach: &[0.1; JOINTS],
        rate: RATE,
        values,
    };
    Packed::new(of, PRECISION).unwrap()
}

fn turned(q: &[f64], v: [f64; 3]) -> [f64; 3] {
    let cross = |a: [f64; 3], b: [f64; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let axis = [q[0], q[1], q[2]];
    let twice = cross(axis, v).map(|t| 2.0 * t);
    let more = cross(axis, twice);
    std::array::from_fn(|i| v[i] + q[3] * twice[i] + more[i])
}

/// Where a point next to a joint is.
fn point(pose: &[Joint<f64>], joint: usize, mut at: [f64; 3]) -> [f64; 3] {
    let mut next = Some(joint);
    while let Some(joint) = next {
        let part = &pose[joint];
        let long = std::array::from_fn(|i| at[i] * part[7 + i]);
        let way = turned(&part[3..7], long);
        at = std::array::from_fn(|i| way[i] + part[i]);
        next = parents()[joint];
    }
    at
}

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    let far = std::array::from_fn::<_, 3, _>(|i| a[i] - b[i]);
    far.iter().map(|v| v * v).sum::<f64>().sqrt()
}

#[test]
fn everything_on_the_figure_stays_where_it_was() {
    let values = moments(20);
    let packed = pack(&values);
    let mut worst = 0.0_f64;
    let mut pose = [[0.0; 10]; JOINTS];
    for (moment, before) in values.chunks(JOINTS).enumerate() {
        packed.sample(moment as f32 / RATE, &mut pose);
        let before: Vec<_> = before.iter().map(|joint| joint.map(f64::from)).collect();
        for joint in 0..JOINTS {
            for near in [[0.1, 0.0, 0.0], [0.0, 0.1, 0.0], [0.0, 0.0, 0.1]] {
                let far = distance(point(&pose, joint, near), point(&before, joint, near));
                worst = worst.max(far);
            }
        }
    }
    // The library measures from three such points too. Reading back rounds a little.
    assert!(worst < f64::from(PRECISION) * 1.2, "{worst}");
    // Ten numbers are 40 bytes, and here every joint turns and moves all the time.
    let each = packed.size() as f64 / values.len() as f64;
    assert!(each < 10.0, "{each} bytes for a joint");
}

#[test]
fn between_two_moments_and_outside_of_them_it_is_smooth() {
    let values = moments(2);
    let packed = pack(&values);
    assert_eq!((packed.joints(), packed.seconds()), (JOINTS, 2.0));
    let at = |seconds: f32| {
        let mut pose = [[0.0; 10]; JOINTS];
        packed.sample(seconds, &mut pose);
        pose
    };
    let (a, middle, b) = (at(1.0), at(1.0 + 0.5 / RATE), at(1.0 + 1.0 / RATE));
    for joint in 0..JOINTS {
        for i in 0..10 {
            let mean = 0.5 * (a[joint][i] + b[joint][i]);
            // Between two turns it goes along an arc, which is 0.0004 above the straight way for the
            // fastest joint: half of its turn in a moment is 0.056 radians.
            assert!((middle[joint][i] - mean).abs() < 5e-4, "{joint} {i}");
        }
    }
    assert_eq!(at(-1.0), at(0.0));
    assert_eq!(at(f32::NAN), at(0.0));
    assert_eq!(at(9.0), at(2.0));
}

#[test]
fn what_does_not_move_takes_next_to_nothing() {
    let still: Vec<_> = moments(0).repeat(3000);
    let packed = pack(&still);
    // Instead of 2.4 MB: one pose, and a few bytes for every 16 moments.
    assert!(packed.size() < 6000, "{}", packed.size());
    // One moment is a clip as well.
    let one = pack(&moments(0));
    assert_eq!(one.seconds(), 0.0);
    let mut pose = [[0.0; 10]; JOINTS];
    one.sample(0.0, &mut pose);
    assert!((pose[3][1] - 0.2).abs() < 1e-6);
}

#[test]
fn nonsense_is_refused() {
    let values = moments(1);
    let error = |parents: &[Option<usize>], reach: f32, rate: f32, values: &[Joint<f32>]| {
        let reach = vec![reach; parents.len()];
        let of = Moments {
            parents,
            reach: &reach,
            rate,
            values,
        };
        Packed::new(of, PRECISION).unwrap_err()
    };
    let right = parents();
    assert!(error(&right, 0.1, RATE, &values[1..]).contains("all joints"));
    assert!(error(&right, 0.1, RATE, &[]).contains("all joints"));
    assert!(error(&[], 0.1, RATE, &values).contains("all joints"));
    assert!(error(&right, 0.0, RATE, &values).contains("more than zero"));
    assert!(error(&right, 0.1, f32::NAN, &values).contains("more than zero"));
    let mut wrong = right.clone();
    wrong[1] = Some(1);
    assert!(error(&wrong, 0.1, RATE, &values).contains("before its parent"));
    let mut bad = values.clone();
    bad[7][2] = f32::INFINITY;
    assert!(error(&right, 0.1, RATE, &bad).contains("numbers that are none"));
}
