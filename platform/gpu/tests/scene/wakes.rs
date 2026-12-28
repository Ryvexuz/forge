//! What moves through water leaves waves and foam behind.
use super::*;
use gpu::scene::{Stir, Water, WaterShape};

/// Pixels of the pictures, which show so many metres from above.
const SIZE: (u32, u32) = (480, 320);
const HIGH_M: f32 = 40.0;
/// Seconds at which the pictures are.
const NOW: f64 = 100.0;

fn lake(time: f64) -> Water {
    Water {
        shape: WaterShape::Lake {
            middle: [0.0; 3],
            right: [1.0, 0.0],
            half: [400.0; 2],
        },
        waves: Default::default(),
        time,
        flow: [0.0; 2],
        color: [0.0; 3],
        clear: 0.5,
        foam: 0.0,
        at_eye: None,
    }
}

fn boat(at: [f32; 2], ahead: [f32; 2]) -> Stir {
    Stir {
        id: 7,
        at,
        right: [ahead[1], -ahead[0]],
        half: [1.5, 4.0],
        tall: 2.0,
        deep: 0.6,
    }
}

/// Light that only shows how the water leans along x.
fn low_sun() -> Environment {
    sunny(unit([0.2, 1.0, 0.0]), 2.0)
}

/// A picture at [`NOW`], after so many seconds in which things have moved. They are where `stirs` says for a time
/// before the picture.
fn after(
    seconds: f64,
    rate: f64,
    (camera, env): (Camera, Environment),
    water: impl Fn(f64) -> Water,
    stirs: impl Fn(f64) -> Vec<Stir>,
) -> CapturedImage {
    let bottom = World {
        meshes: vec![plane(900.0)],
        materials: vec![grey(0.0, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0, -12.0, 0.0])],
        ..World::default()
    };
    let mut scene = capture(&bottom);
    let steps = (seconds * rate).round() as u32;
    for step in (0..=steps).rev() {
        let ago = f64::from(step) / rate;
        let (waters, stirs) = ([water(NOW - ago)], stirs(ago));
        let frame = Frame {
            waters: &waters,
            stirs: &stirs,
            time: (NOW - ago) as f32,
            ..Frame::new(camera, env)
        };
        if step == 0 {
            return scene.capture(&frame, SIZE.0, SIZE.1).expect("capture");
        }
        scene.draw(&frame, 48, 32).expect("draw");
    }
    unreachable!("the last step is zero")
}

fn above() -> (Camera, Environment) {
    (overhead(0.0, 0.0, HIGH_M), low_sun())
}

/// How much brighter one picture is than another at a place, in metres from the middle.
fn gap(one: &CapturedImage, two: &CapturedImage, x: f32, z: f32) -> f32 {
    let pixels = SIZE.1 as f32 / HIGH_M;
    let at = [x, z].map(|v| v * pixels);
    let (column, row) = (at[0] + SIZE.0 as f32 * 0.5, at[1] + SIZE.1 as f32 * 0.5);
    let (column, row) = (column as u32, row as u32);
    let of = |image| mean(image, column..column + 2, row..row + 2)[1];
    of(one) - of(two)
}

/// The mean of the size of those gaps between two places.
fn stirred(one: &CapturedImage, two: &CapturedImage, x: [f32; 2], z: [f32; 2]) -> f32 {
    let across = |ends: [f32; 2], i: u32| ends[0] + (ends[1] - ends[0]) * (i as f32 + 0.5) / 24.0;
    let all = (0..24 * 24).map(|i| gap(one, two, across(x, i % 24), across(z, i / 24)).abs());
    all.sum::<f32>() / (24.0 * 24.0)
}

#[test]
fn a_boat_has_waves_behind_it_as_long_as_its_speed_makes_them() {
    let _gpu = serial();
    let calm = after(0.1, 30.0, above(), lake, |_| Vec::new());
    for (speed, seconds) in [(2.6_f64, 22.0), (3.2, 20.0)] {
        // It ends 18 m to the right of the middle.
        let sails = |ago: f64| vec![boat([(18.0 - speed * ago) as f32, 0.0], [1.0, 0.0])];
        let image = after(seconds, 30.0, above(), lake, sails);
        // The part of the light that comes and goes with each length.
        let part = |long: f32| {
            let mut sums = [0.0_f32; 2];
            for i in 0..220 {
                let x = 11.0 - i as f32 * 0.15;
                let light: f32 = [-1.5, -0.5, 0.5, 1.5]
                    .map(|z| gap(&image, &calm, x, z))
                    .iter()
                    .sum();
                let turn = std::f32::consts::TAU * x / long;
                sums[0] += light * turn.cos();
                sums[1] += light * turn.sin();
            }
            sums[0].hypot(sums[1])
        };
        let lengths = (0..70).map(|i| 2.5 + i as f32 * 0.1);
        let found = lengths
            .max_by(|a, b| part(*a).total_cmp(&part(*b)))
            .unwrap();
        // In deep water waves of this length keep up with it.
        let truth = (std::f64::consts::TAU * speed * speed / 9.81) as f32;
        println!("{speed} m/s: waves of {found:.2} m instead of {truth:.2} m");
        assert!((found / truth - 1.0).abs() < 0.12, "{found} {truth}");

        // They fill a wedge of 19.5 degrees to each side.
        let behind = stirred(&image, &calm, [-14.0, 2.0], [-4.0, 4.0]);
        let ahead = stirred(&image, &calm, [24.0, 29.0], [-10.0, 10.0]);
        let beside = stirred(&image, &calm, [2.0, 12.0], [11.0, 18.0]);
        println!("behind {behind:.2}, ahead {ahead:.2}, beside {beside:.2}");
        assert!(behind > 8.0 && ahead < behind * 0.15 && beside < behind * 0.15);
    }
}

#[test]
fn a_wake_is_the_same_at_any_frame_rate_and_ends() {
    let _gpu = serial();
    let calm = after(0.1, 30.0, above(), lake, |_| Vec::new());
    let sails = |ago: f64| vec![boat([(10.0 - 3.0 * ago) as f32, 0.0], [1.0, 0.0])];
    let [fast, slow] = [60.0, 20.0].map(|rate| after(8.0, rate, above(), lake, sails));
    let area = ([-14.0, 5.0], [-8.0, 8.0]);
    let there = stirred(&fast, &calm, area.0, area.1);
    let apart = stirred(&fast, &slow, area.0, area.1);
    println!("{there:.2} from still water, {apart:.2} between 60 and 20 pictures a second");
    assert!(there > 8.0 && apart < there * 0.25);

    // It stops, and a minute later the water is as if nothing had been there.
    let stops = |ago: f64| {
        vec![boat(
            [(10.0 - 3.0 * (ago - 65.0).max(0.0)) as f32, 0.0],
            [1.0, 0.0],
        )]
    };
    let later = after(70.0, 20.0, above(), lake, stops);
    let left = stirred(&later, &calm, [-28.0, 28.0], [-18.0, 18.0]);
    println!("{left:.3} after a minute");
    assert!(left < 0.01);
}

#[test]
fn what_drifts_with_the_water_leaves_nothing_and_what_stands_in_it_does() {
    let _gpu = serial();
    let flows = |time: f64| Water {
        flow: [2.6, 0.0],
        ..lake(time)
    };
    let calm = after(0.1, 30.0, above(), flows, |_| Vec::new());
    let drifts = |ago: f64| vec![boat([(10.0 - 2.6 * ago) as f32, 0.0], [1.0, 0.0])];
    let stands = |_: f64| vec![boat([-10.0, 0.0], [1.0, 0.0])];
    let drifted = after(12.0, 30.0, above(), flows, drifts);
    let stood = after(12.0, 30.0, above(), flows, stands);
    let area = |x: [f32; 2]| (x, [-5.0, 5.0]);
    let (x, z) = area([-14.0, 3.0]);
    let drifted = stirred(&drifted, &calm, x, z);
    // The waves are where the water flows to.
    let (x, z) = area([-4.0, 12.0]);
    let after_it = stirred(&stood, &calm, x, z);
    let (x, z) = area([-26.0, -18.0]);
    let before_it = stirred(&stood, &calm, x, z);
    println!("drifting {drifted:.2}, standing {after_it:.2}, before that {before_it:.2}");
    assert!(after_it > 8.0 && drifted < 0.5 && before_it < after_it * 0.2);
}

#[test]
fn a_crate_that_falls_in_makes_rings_and_what_jumps_far_does_not() {
    let _gpu = serial();
    let calm = after(0.1, 30.0, above(), lake, |_| Vec::new());
    let crate_ = |at: [f32; 2], deep: f32| Stir {
        half: [0.6; 2],
        tall: 1.2,
        deep,
        ..boat(at, [1.0, 0.0])
    };
    let falls = |ago: f64| {
        vec![crate_(
            [0.0, 0.0],
            ((2.0 - ago) * 4.0).clamp(-1.0, 0.9) as f32,
        )]
    };
    let ring = after(3.0, 30.0, above(), lake, falls);
    let sides = [([-6.0, -1.5], [-1.5, 1.5]), ([1.5, 6.0], [-1.5, 1.5])];
    let sides = sides.map(|(x, z)| stirred(&ring, &calm, x, z));
    let far = stirred(&ring, &calm, [14.0, 26.0], [-6.0, 6.0]);
    println!("rings {sides:.2?}, further away {far:.2}");
    assert!(sides.iter().all(|side| *side > 3.0) && far < 0.5);

    // Carried off to somewhere else, as by a script.
    let jumps = |ago: f64| vec![crate_([if ago > 1.0 { -14.0 } else { 14.0 }, 0.0], 0.9)];
    let jumped = after(3.0, 30.0, above(), lake, jumps);
    let left = stirred(&jumped, &calm, [-28.0, 28.0], [-18.0, 18.0]);
    println!("{left:.3} after a jump");
    assert!(left < 0.01);
}

#[test]
fn foam_stays_behind_a_boat_and_falls_apart() {
    let _gpu = serial();
    // Only foam sends light from an even sky up to the eye.
    let sky = (overhead(0.0, 0.0, HIGH_M), uniform(0.4));
    let calm = after(0.1, 30.0, sky, lake, |_| Vec::new());
    let sails = |ago: f64| vec![boat([(14.0 - 3.2 * ago) as f32, 0.0], [1.0, 0.0])];
    let image = after(12.0, 30.0, sky, lake, sails);
    let [near, far, beside] = [
        ([4.0, 9.0], [-2.0, 2.0]),
        ([-26.0, -18.0], [-2.0, 2.0]),
        ([-20.0, 9.0], [12.0, 18.0]),
    ]
    .map(|(x, z)| stirred(&image, &calm, x, z));
    println!("near {near:.2}, far {far:.2}, beside {beside:.2}");
    assert!(near > 12.0 && far < near * 0.6 && beside < near * 0.05);
}

#[test]
fn waves_break_up_what_the_water_mirrors() {
    let _gpu = serial();
    let glows = Surface {
        base_color: [0.0; 3],
        emissive: [0.6; 3],
        ..Surface::default()
    };
    let world = World {
        meshes: vec![plane(900.0), Mesh::cuboid([1.0; 3])],
        materials: vec![grey(0.0, 1.0), glows.into()],
        // A bright post at the other side.
        instances: vec![
            Instance::at(0, 0, [0.0, -12.0, 0.0]),
            Instance::at(1, 1, [0.0, 6.0, -40.0]).scaled([0.6, 6.0, 0.6]),
        ],
        ..World::default()
    };
    let camera = Camera::look_at([0.0, 2.2, 8.0], [0.0, 0.6, -20.0], 0.6);
    let env = Environment {
        mirrors: 1.0,
        ..uniform(0.0)
    };
    // The mean distance of its mirror from the middle, in pixels.
    let wide = |moves: bool| {
        let mut scene = capture(&world);
        for step in (0..=240).rev() {
            let ago = f64::from(step) / 30.0;
            let (waters, x) = ([lake(NOW - ago)], (12.0 - 3.0 * ago) as f32);
            let stirs = [boat([x, -14.0], [1.0, 0.0])];
            let frame = Frame {
                waters: &waters,
                stirs: if moves { &stirs } else { &[] },
                ..Frame::new(camera, env)
            };
            if step > 3 {
                scene.draw(&frame, 48, 32).expect("draw");
                continue;
            }
            let image = scene.capture(&frame, SIZE.0, SIZE.1).expect("capture");
            if step > 0 {
                continue;
            }
            let (mut light, mut away) = (0.0, 0.0);
            for y in SIZE.1 / 2 + 20..SIZE.1 - 30 {
                for x in 0..SIZE.0 {
                    let here = f32::from(image.pixel(x, y)[1]);
                    light += here;
                    away += here * (x as f32 - SIZE.0 as f32 * 0.5).abs();
                }
            }
            return away / light;
        }
        unreachable!("the last step is zero")
    };
    let [calm, stirred] = [false, true].map(wide);
    println!("{calm:.2} pixels to each side in still water, {stirred:.2} behind a boat");
    assert!(stirred > calm * 1.25);
}
