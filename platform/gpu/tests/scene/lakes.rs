//! What a wide lake shows from close above it, against waves that the tests trace.
use super::*;
use gpu::scene::{Water, WaterShape};
use live_link::level_document::Waves;
use live_link::water::Swell;

const SIZE: (u32, u32) = (640, 360);
const NOW: f64 = 12.0;
/// Metres above the water.
const EYE: f32 = 2.0;
const FOV: f32 = 0.5;
/// Metres to the end of the lake.
const FAR: f32 = 300.0;
/// Slopes along each axis of what is on a surface besides its waves, as water.rs and water.wgsl have it for these waves:
/// ripples, and what is too small for those.
const FINE: f64 = 0.0412;

fn swell() -> Swell {
    Swell::new(&Waves {
        height: 0.1,
        length: 4.0,
        to: 160.0,
    })
}

fn lake(time: f64) -> Water {
    Water {
        shape: WaterShape::Lake {
            middle: [0.0; 3],
            right: [1.0, 0.0],
            half: [FAR + 20.0; 2],
        },
        waves: swell().shown(time),
        time,
        flow: [0.0; 2],
        color: [0.0; 3],
        clear: 1.0,
        foam: 0.0,
        at_eye: None,
    }
}

/// Black ground far below, and a red wall at the far side that is so high above the water.
fn world(wall: f32) -> World {
    let red = Surface {
        base_color: [0.0; 3],
        roughness: 1.0,
        emissive: [0.5, 0.0, 0.0],
        ..Surface::default()
    };
    let mut instances = vec![Instance::at(0, 0, [0.0, -12.0, 0.0])];
    if wall > 0.0 {
        let half = 0.5 * (wall + 12.0);
        let middle = [0.0, wall - half, -FAR - 1.0];
        instances.push(Instance::at(1, 1, middle).scaled([900.0, half, 1.0]));
    }
    World {
        meshes: vec![plane(900.0), Mesh::cuboid([1.0; 3])],
        materials: vec![grey(0.0, 1.0), red.into()],
        instances,
        ..World::default()
    }
}

fn camera() -> Camera {
    Camera::look_at([0.0, EYE, 0.0], [0.0, EYE, -100.0], FOV)
}

/// Linear, as only red light is around.
fn red(image: &CapturedImage, x: std::ops::Range<u32>, y: u32) -> f64 {
    let count = x.len() as f64;
    let light = |x| {
        let v = f64::from(image.pixel(x, y)[0]) / 255.0;
        match v <= 0.040_45 {
            true => v / 12.92,
            false => ((v + 0.055) / 1.055).powf(2.4),
        }
    };
    x.map(light).sum::<f64>() / count
}

/// Even numbers from 0 to 1, the same each time.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as f64 / (1_u64 << 31) as f64
    }

    fn slope(&mut self) -> [f64; 2] {
        let (long, turn) = (self.next().max(1e-12), self.next() * std::f64::consts::TAU);
        let long = FINE * (-2.0 * long.ln()).sqrt();
        [long * turn.cos(), long * turn.sin()]
    }
}

type Real3 = [f64; 3];

fn times(a: Real3, b: Real3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn along(v: Real3) -> Real3 {
    v.map(|c| c / times(v, v).sqrt())
}

/// The way from the eye through a place in the picture.
fn ray(x: f64, y: f64) -> Real3 {
    let half = (f64::from(FOV) * 0.5).tan();
    let up = (1.0 - 2.0 * y / f64::from(SIZE.1)) * half;
    let right = (2.0 * x / f64::from(SIZE.0) - 1.0) * half * f64::from(SIZE.0) / f64::from(SIZE.1);
    along([right, up, -1.0])
}

/// Where a ray meets the waves, and their slope there.
fn meets(swell: &Swell, dir: Real3, time: f64) -> (Real3, [f64; 2]) {
    let at = |t: f64| [dir[0] * t, f64::from(EYE) + dir[1] * t, dir[2] * t];
    let mut t = (0.06 - f64::from(EYE)) / dir[1];
    let step = (0.12 / -dir[1] / 60.0).max(0.01);
    loop {
        let place = at(t);
        let (high, slope) = swell.at(place[0], place[2], time);
        if place[1] <= high {
            return (place, slope);
        }
        t += step;
    }
}

/// Water sends back so much of light from this side.
fn sent_back(cosine: f64) -> f64 {
    0.02 + 0.98 * (1.0 - cosine.clamp(0.0, 1.0)).powi(5)
}

fn facing(slope: [f64; 2]) -> Real3 {
    [-slope[0], 1.0, -slope[1]]
}

/// What a row of the picture shows of a wall that ends so high above the water, when each ray meets the waves
/// and a facet on them.
fn wall_in(row: u32, x: std::ops::Range<u32>, wall: f64) -> f64 {
    let swell = swell();
    let mut dice = Dice(u64::from(row) + 1);
    let (mut sum, mut all) = (0.0, 0.0);
    for _ in 0..2500 {
        let across = f64::from(x.start) + dice.next() * x.len() as f64;
        let dir = ray(across, f64::from(row) + dice.next());
        let (place, broad) = meets(&swell, dir, NOW);
        let view = dir.map(|c| -c);
        let fine = dice.slope();
        let facet = facing([broad[0] + fine[0], broad[1] + fine[1]]);
        // Facets are seen as large as they turn to the eye.
        let seen = times(facet, view).max(0.0) / times(facing(broad), view).max(0.02);
        let facet = along(facet);
        let cosine = times(facet, view);
        let sent: Real3 = std::array::from_fn(|k| 2.0 * cosine * facet[k] - view[k]);
        // What goes down meets more water, and comes up again from there.
        let high = place[1] + sent[1].abs() / -sent[2] * (f64::from(FAR) + place[2]);
        all += seen;
        if sent[2] < 0.0 && high < wall {
            sum += seen * sent_back(cosine) * 0.5;
        }
    }
    sum / all
}

fn shot(scene: &mut SceneCapture, frame: &Frame, pictures: u32) -> CapturedImage {
    for _ in 1..pictures {
        scene.capture(frame, SIZE.0, SIZE.1).expect("capture");
    }
    scene.capture(frame, SIZE.0, SIZE.1).expect("capture")
}

/// A frame in which only what glows can be seen.
fn night(waters: &[Water], bounce: f32) -> Frame<'_> {
    let env = Environment {
        mirrors: 1.0,
        bounce,
        ..uniform(0.0)
    };
    Frame {
        waters,
        ..Frame::new(camera(), env)
    }
}

/// Rows of the picture, from far water to near.
const ROWS: [u32; 6] = [186, 190, 198, 210, 230, 260];

#[test]
fn far_water_shows_what_its_waves_turn_to_the_eye() {
    let _gpu = serial();
    let waters = [lake(NOW)];
    let mut off = Vec::new();
    for wall in [12.0, 40.0, 90.0] {
        let mut scene = capture(&world(wall));
        let image = shot(&mut scene, &night(&waters, 0.0), 3);
        for row in ROWS {
            let truth = wall_in(row, 120..520, f64::from(wall));
            let found = red(&image, 120..520, row);
            println!("{wall} m, row {row}: {found:.4} instead of {truth:.4}");
            off.push((found - truth).abs());
        }
    }
    // The wall itself has 0.5.
    let most = off.iter().copied().fold(0.0, f64::max);
    let mean = off.iter().sum::<f64>() / off.len() as f64;
    println!("{mean:.4} off on the mean, {most:.4} at most");
    assert!(mean < 0.025 && most < 0.09, "{off:?}");
}

#[test]
fn a_mirrored_wall_goes_on_to_the_edge_of_the_picture_and_past_it() {
    let _gpu = serial();
    let waters = [lake(NOW)];
    let mut scene = capture(&world(40.0));
    // With rays that look all around, and without.
    for bounce in [0.0, 1.0] {
        let frame = night(&waters, bounce);
        let image = shot(&mut scene, &frame, 3 + 200 * bounce as u32);
        for row in [190, 200, 210, 240] {
            for (side, x) in [("left", 0..24), ("right", 616..640)] {
                let there = red(&image, x.clone(), row);
                let truth = wall_in(row, x, 40.0);
                println!("bounce {bounce}, row {row}, {side}: {there:.4} instead of {truth:.4}");
                assert!((there - truth).abs() < 0.06, "{side}");
            }
        }
    }
}

#[test]
fn a_far_shore_has_no_bright_line_below_it() {
    let _gpu = serial();
    // Dark hills behind the lake, and a bright sky above them.
    let mut world = world(0.0);
    let hill = Instance::at(1, 0, [0.0, 0.0, -FAR]).scaled([900.0, 40.0, 100.0]);
    world.instances.push(hill);
    let mut scene = capture(&world);
    let mut most = f32::MIN;
    for (eye, near) in [(1.7, 90.0), (2.0, 60.0), (2.9, 90.0), (4.1, 30.0)] {
        // The shore is that far away.
        let camera = Camera::look_at([0.0, eye, near - 200.0], [0.0, eye, -FAR], FOV);
        let waters = [lake(NOW)];
        let env = Environment {
            mirrors: 1.0,
            ..uniform(0.5)
        };
        let frame = Frame {
            waters: &waters,
            ..Frame::new(camera, env)
        };
        let image = shot(&mut scene, &frame, 3);
        let row = |y: u32| mean(&image, 40..600, y..y + 1)[1];
        let line = 180 + (eye / near / (FOV * 0.5).tan() * 180.0) as u32;
        let around = row(line - 6).max(row(line + 7));
        let there = (line - 4..line + 5).map(row).fold(f32::MIN, f32::max);
        println!("{eye} m high, {near} m away: {there:.1} at the line, {around:.1} around it");
        most = most.max(there - around);
    }
    assert!(most < 3.0, "{most}");
}

#[test]
fn something_near_does_not_change_what_the_water_behind_it_mirrors() {
    let _gpu = serial();
    let mut world = world(0.0);
    let hill = Instance::at(1, 0, [0.0, 0.0, -FAR]).scaled([900.0, 40.0, 100.0]);
    world.instances.push(hill);
    let mut scene = capture(&world);
    // A lantern right before the eye, where the hills are that the water below it mirrors.
    world
        .instances
        .push(Instance::at(1, 1, [0.0, 2.3, -5.0]).scaled([0.2; 3]));
    let mut hidden = capture(&world);
    let waters = [lake(NOW)];
    let env = Environment {
        mirrors: 1.0,
        ..uniform(0.5)
    };
    let frame = Frame {
        waters: &waters,
        ..Frame::new(camera(), env)
    };
    let [plain, there] = [&mut scene, &mut hidden].map(|scene| shot(scene, &frame, 3));
    let mut most = 0.0_f32;
    for y in (190..260).step_by(5) {
        for x in (240..400).step_by(16) {
            let [plain, there] = [&plain, &there].map(|image| mean(image, x..x + 16, y..y + 5));
            for (plain, there) in plain.into_iter().zip(there) {
                most = most.max((plain - there).abs());
            }
        }
    }
    println!("{most:.1} steps apart at most");
    assert!(most < 4.0, "{most}");
}

/// Share of facets with slopes below this, for slopes of one.
fn below(x: f64) -> f64 {
    // Abramowitz and Stegun 26.2.17.
    let t = 1.0 / (1.0 + 0.231_641_9 * x.abs());
    let sum = [
        1.330_274_429,
        -1.821_255_978,
        1.781_477_937,
        -0.356_563_782,
        0.319_381_530,
    ];
    let tail = bell(x) * sum.into_iter().fold(0.0, |all, part| (all + part) * t);
    if x > 0.0 { 1.0 - tail } else { tail }
}

fn bell(x: f64) -> f64 {
    (-0.5 * x * x).exp() / std::f64::consts::TAU.sqrt()
}

/// What a pixel shows of a small lamp, which gives one at a metre.
fn lamp_in(x: u32, y: u32, lamp: Real3, time: f64, dice: &mut Dice) -> f64 {
    const RAYS: u32 = 4;
    let swell = swell();
    let one = |dice: &mut Dice| {
        let dir = ray(f64::from(x) + dice.next(), f64::from(y) + dice.next());
        let (place, broad) = meets(&swell, dir, time);
        let view = dir.map(|c| -c);
        let gap: Real3 = std::array::from_fn(|k| lamp[k] - place[k]);
        let toward = along(gap);
        // Only facets that face the middle between the two show it.
        let half = along(std::array::from_fn(|k| toward[k] + view[k]));
        let fine = [-half[0] / half[1] - broad[0], -half[2] / half[1] - broad[1]];
        let many = bell(fine[0] / FINE) * bell(fine[1] / FINE) / (FINE * FINE);
        let turned = times(facing(broad), view);
        let spread = FINE * view[0].hypot(view[2]);
        let seen = turned * below(turned / spread) + spread * bell(turned / spread);
        sent_back(times(half, view)) * many / (4.0 * half[1].powi(4) * seen * times(gap, gap))
    };
    (0..RAYS).map(|_| one(dice)).sum::<f64>() / f64::from(RAYS)
}

/// Every so many pixels of a row are looked at.
const APART: usize = 4;

/// The mean light in a row of a column, and how wide it is to each side.
fn column(light: impl Fn(u32) -> f64) -> [f64; 2] {
    let mut sums = [0.0; 3];
    for x in (0..SIZE.0).step_by(APART) {
        let (at, light) = (f64::from(x) + 0.5, light(x));
        for (sum, power) in sums.iter_mut().zip([1.0, at, at * at]) {
            *sum += light * power;
        }
    }
    let middle = sums[1] / sums[0];
    [
        sums[0],
        (sums[2] / sums[0] - middle * middle).max(0.0).sqrt(),
    ]
}

/// Rows of the column, from far to near. Further down there is less than a picture with 8 bits shows.
const LAMP_ROWS: [u32; 6] = [226, 236, 252, 272, 286, 302];

#[test]
fn a_lamp_has_a_column_in_the_water_as_long_and_wide_as_waves_make_it() {
    let _gpu = serial();
    const AT: Vec3 = [0.0, 3.0, -40.0];
    let gives = 3.0;
    let light = PointLight {
        position: AT,
        color: [gives, 0.0, 0.0],
        range: 400.0,
        radius: 0.15,
        ..PointLight::default()
    };
    let times = [0.0, 0.9, 1.7, 2.6].map(|more| NOW + more);
    let rows = |row: u32| (row - 4..row + 4).flat_map(|y| (0..4).map(move |i| (i, y)));
    let truths = LAMP_ROWS.map(|row| {
        let mut dice = Dice(u64::from(row));
        let all: Vec<f64> = (0..SIZE.0)
            .step_by(APART)
            .map(|x| {
                let one = |(i, y): (usize, u32)| {
                    let light = lamp_in(x, y, AT.map(f64::from), times[i], &mut dice);
                    (light * f64::from(gives)).min(1.0)
                };
                rows(row).map(one).sum::<f64>() / 32.0
            })
            .collect();
        column(|x| all[x as usize / APART])
    });
    let mut scene = capture(&world(0.0));
    let images = times.map(|time| {
        let waters = [lake(time)];
        let frame = Frame {
            lights: std::slice::from_ref(&light),
            ..night(&waters, 0.0)
        };
        shot(&mut scene, &frame, 3)
    });
    for (row, truth) in LAMP_ROWS.into_iter().zip(truths) {
        let found = column(|x| {
            let all = rows(row).map(|(i, y)| red(&images[i], x..x + 1, y));
            all.sum::<f64>() / 32.0
        });
        println!("row {row}: {found:.3?} instead of {truth:.3?}");
        let [light, wide] = [0, 1].map(|i| found[i] / truth[i]);
        assert!((0.65..1.5).contains(&light), "{light} times the light");
        assert!((0.75..1.33).contains(&wide), "{wide} times as wide");
    }
}
