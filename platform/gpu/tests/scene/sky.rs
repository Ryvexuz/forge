//! The computed sky, against paths of light through the same air.
use super::bounce::light_of;
use super::*;
use gpu::scene::{Air, Sun};

const LAND: f64 = 6360.0;
const SPACE: f64 = 6460.0;

type Wide = [f64; 3];

fn along(a: Wide, d: Wide, t: f64) -> Wide {
    std::array::from_fn(|k| a[k] + d[k] * t)
}

fn times(a: Wide, b: Wide) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }

    /// Off by an angle with this cosine.
    fn turn(&mut self, d: Wide, cosine: f64) -> Wide {
        let side = if d[1].abs() > 0.9 {
            [1.0, 0.0, 0.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let cross = |a: Wide, b: Wide| {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ]
        };
        let t = cross(side, d);
        let t = t.map(|v| v / times(t, t).sqrt());
        let b = cross(d, t);
        let sine = (1.0 - cosine * cosine).max(0.0).sqrt();
        let (sin, cos) = (self.roll() * 2.0 * std::f64::consts::PI).sin_cos();
        let out: Wide = std::array::from_fn(|k| d[k] * cosine + (t[k] * cos + b[k] * sin) * sine);
        out.map(|v| v / times(out, out).sqrt())
    }
}

/// Light of one colour in the air.
struct Paths {
    k: usize,
    sun: Wide,
    /// What gets through from the sun, by height and by how high the sun is over the horizon there.
    through: Vec<f64>,
    land: f64,
}

const HIGH: usize = 80;
const UP: usize = 300;

impl Paths {
    fn new(air: &Air, k: usize, sun: Wide) -> Self {
        let mut through = Vec::with_capacity(HIGH * UP);
        for i in 0..HIGH {
            let h = 99.0 * (i as f64 / (HIGH - 1) as f64).powi(2);
            for j in 0..UP {
                let angle = Self::angle(j as f64) - Self::dip(h);
                through.push(f64::from(
                    air.sunlight(h as f32, angle.sin() as f32, 0.0047)[k],
                ));
            }
        }
        Self {
            k,
            sun,
            through,
            land: f64::from(air.land[k]),
        }
    }

    fn dip(h: f64) -> f64 {
        (LAND / (LAND + h)).acos()
    }

    /// Finest around the horizon.
    fn angle(j: f64) -> f64 {
        let t = 2.0 * j / (UP - 1) as f64 - 1.0;
        1.8 * t * t * t.signum()
    }

    fn sunlight(&self, at: Wide) -> f64 {
        let r = times(at, at).sqrt();
        let h = (r - LAND).clamp(0.0, 99.0);
        let angle = (times(at, self.sun) / r).clamp(-1.0, 1.0).asin() + Self::dip(h);
        let t = (angle.abs() / 1.8).sqrt() * angle.signum();
        let x = ((t + 1.0) * 0.5 * (UP - 1) as f64).clamp(0.0, UP as f64 - 1.001);
        let y = ((h / 99.0).sqrt() * (HIGH - 1) as f64).min(HIGH as f64 - 1.001);
        let (i, j) = (y as usize, x as usize);
        let get = |i: usize, j: usize| self.through[i * UP + j];
        let (u, v) = (x.fract(), y.fract());
        (get(i, j) * (1.0 - u) + get(i, j + 1) * u) * (1.0 - v)
            + (get(i + 1, j) * (1.0 - u) + get(i + 1, j + 1) * u) * v
    }

    /// What air and dust scatter, and all that they take, in one kilometre.
    fn medium(&self, h: f64) -> [f64; 3] {
        let air = [5.802e-3, 13.558e-3, 33.1e-3][self.k] * (-h / 8.0).exp();
        let dust = (-h / 1.2).exp();
        let ozone = [0.650e-3, 1.881e-3, 0.085e-3][self.k];
        let ozone = ozone * (1.0 - (h - 25.0).abs() / 15.0).max(0.0);
        [air, 3.996e-3 * dust, air + 8.396e-3 * dust + ozone]
    }

    fn one(&self, mut at: Wide, mut dir: Wide, dice: &mut Dice) -> f64 {
        let pi = std::f64::consts::PI;
        let most = [5.802e-3, 13.558e-3, 33.1e-3][self.k] + 8.396e-3 + 1.9e-3;
        let (mut light, mut kept) = (0.0, 1.0);
        for _ in 0..2000 {
            let step = -(1.0 - dice.roll()).ln() / most;
            // The land, or space.
            let b = times(at, dir);
            let r2 = times(at, at);
            let inside = b * b - r2 + LAND * LAND;
            let land = if inside > 0.0 && b < 0.0 {
                -b - inside.sqrt()
            } else {
                f64::INFINITY
            };
            if land < step {
                at = along(at, dir, land.max(0.0));
                let up = at.map(|v| v / LAND);
                let high = times(up, self.sun).max(0.0);
                kept *= self.land;
                light += kept * high / pi * self.sunlight(at);
                let cosine = dice.roll().sqrt();
                dir = dice.turn(up, cosine);
                at = up.map(|v| v * (LAND + 1e-4));
                continue;
            }
            at = along(at, dir, step);
            let r = times(at, at).sqrt();
            if r > SPACE {
                break;
            }
            let [air, dust, all] = self.medium(r - LAND);
            if dice.roll() * most > all {
                continue;
            }
            kept *= (air + dust) / all;
            let c = times(dir, self.sun);
            let g = 0.8_f64;
            let of_air = |c: f64| 3.0 / (16.0 * pi) * (1.0 + c * c);
            let of_dust = |c: f64| {
                3.0 / (8.0 * pi) * (1.0 - g * g) * (1.0 + c * c)
                    / ((2.0 + g * g) * (1.0 + g * g - 2.0 * g * c).powf(1.5))
            };
            let both = (air * of_air(c) + dust * of_dust(c)) / (air + dust);
            light += kept * both * self.sunlight(at);
            if kept < 0.02 {
                break;
            }
            let hits_dust = dice.roll() * (air + dust) < dust;
            // Each phase by turning away what is too much of a simpler one.
            let c = loop {
                if hits_dust {
                    let s = (1.0 - g * g) / (1.0 - g + 2.0 * g * dice.roll());
                    let c = (1.0 + g * g - s * s) / (2.0 * g);
                    if dice.roll() * 2.0 < 1.0 + c * c {
                        break c;
                    }
                } else {
                    let c = 2.0 * dice.roll() - 1.0;
                    if dice.roll() * 2.0 < 1.0 + c * c {
                        break c;
                    }
                }
            };
            dir = dice.turn(dir, c);
        }
        light
    }

    /// What a white ground sends up of the light of the sky alone.
    fn on_ground(&self, count: u32) -> f64 {
        let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
        let eye = [0.0, LAND + 0.1, 0.0];
        let all = (0..count).map(|_| {
            let cosine = dice.roll().sqrt();
            let dir = dice.turn([0.0, 1.0, 0.0], cosine);
            self.one(eye, dir, &mut dice)
        });
        all.sum::<f64>() / f64::from(count)
    }

    /// For a sun that sends one.
    fn seen(&self, dir: Wide, count: u32) -> f64 {
        let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
        let eye = [0.0, LAND + 0.1, 0.0];
        let all = (0..count).map(|_| self.one(eye, dir, &mut dice));
        all.sum::<f64>() / f64::from(count)
    }
}

fn clear(up: f32) -> Environment {
    let mut env = dark();
    env.sun = Sun {
        direction: [up.to_radians().cos(), up.to_radians().sin(), 0.0],
        color: [1.0; 3],
        ..env.sun
    };
    env.sky.air = Some(Air::default());
    env
}

#[test]
fn the_computed_sky_is_as_paths_of_light_say() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let air = Air::default();
    for up in [50.0_f32, 10.0, 2.0] {
        let env = clear(up);
        let sun = env.sun.direction.map(f64::from);
        for (height, around) in [(85.0_f32, 0.0_f32), (30.0, 50.0), (5.0, 90.0), (3.0, 180.0)] {
            let (h, a) = (height.to_radians(), around.to_radians());
            let dir = [h.cos() * a.cos(), h.sin(), h.cos() * a.sin()];
            let (mut got, mut want) = ([0.0; 3], [0.0; 3]);
            for k in 0..3 {
                want[k] = Paths::new(&air, k, sun).seen(dir.map(f64::from), 20_000) as f32;
                // One colour at a time, so that the picture shows it as it is.
                let mut env = env;
                env.sun.color = [0.0; 3];
                env.sun.color[k] = 0.4 / want[k];
                let camera = Camera::look_at([0.0; 3], dir, 0.01);
                let image = scene
                    .capture(&Frame::new(camera, env), 16, 16)
                    .expect("capture");
                let value = mean(&image, 4..12, 4..12)[k] / 255.0;
                got[k] = ((value + 0.055) / 1.055).powf(2.4) * want[k] / 0.4;
            }
            let off: Vec3 = std::array::from_fn(|k| got[k] / want[k] - 1.0);
            println!("sun {up}, {height} up, {around} around: {got:.4?} want {want:.4?}");
            // Light that was scattered more than once counts as coming from everywhere alike. That
            // shows most in the long way along the horizon when the sun is low.
            let most = if up > 5.0 || height > 5.0 { 0.12 } else { 0.21 };
            assert!(off.iter().all(|v| v.abs() < most), "{off:?}");
        }
    }
}

#[test]
fn everything_follows_the_sun_of_a_computed_sky() {
    let _gpu = serial();
    // White ground in the open, and the sky in a mirror.
    let mut scene = capture(&World {
        meshes: vec![plane(50.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let mut ground = |up: f32, sun: f32| {
        let mut env = clear(up);
        env.sky.ambient = 1.0;
        env.sun.color = [sun; 3];
        let frame = Frame::new(overhead(0.0, 0.0, 5.0), env);
        let image = scene.capture(&frame, 16, 16).expect("capture");
        mean(&image, 4..12, 4..12).map(light_of)
    };
    // The sun and the sky together, as paths say.
    let light = ground(60.0, 3.0);
    let air = Air::default();
    let up = 60.0_f32.to_radians().sin();
    let direct = air.sunlight(0.1, up, 0.0047);
    for k in 0..3 {
        let sun = clear(60.0).sun.direction.map(f64::from);
        let around = Paths::new(&air, k, sun).on_ground(40_000) as f32;
        let want = 0.5 * 3.0 * (direct[k] * up / PI + around);
        println!("{k}: {} want {want}, {around} of it from the sky", light[k]);
        assert!((light[k] / want - 1.0).abs() < 0.02, "{} {want}", light[k]);
    }
    let blue = light[2];
    // Evening light is red, and later only the blue sky is left, which is a hundredth as bright.
    let evening = ground(2.0, 30.0);
    assert!(evening[0] > 1.15 * evening[2], "{evening:?}");
    let dusk = ground(-4.0, 300.0);
    assert!(
        dusk[2] > 1.2 * dusk[0] && dusk[2] / 300.0 < 0.01 * blue / 3.0,
        "{dusk:?}"
    );
    let night = ground(-20.0, 300.0);
    assert!(night.iter().all(|v| *v < 1e-3), "{night:?}");
}

#[test]
fn stars_shine_at_night_and_not_by_day() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let camera = Camera::look_at([0.0; 3], [0.2, 1.0, 0.1], 1.2);
    let mut sky = |up: f32, stars: f32, side: u32| {
        let mut env = clear(up);
        env.sky.air = Some(Air {
            stars,
            ..Air::default()
        });
        // As bright as in games.
        env.sun.color = [7.0; 3];
        // At night with eyes that are used to it. Most stars are faint.
        env.post.exposure = if up < 0.0 { 4.0 } else { 1.0 };
        scene
            .capture(&Frame::new(camera, env), side * 4 / 3, side)
            .expect("capture")
    };
    let light = |image: &CapturedImage| {
        let all = 0..image.width * image.height;
        let all = all.map(|i| image.pixel(i % image.width, i / image.width));
        all.map(|p| light_of(f32::from(p[1]))).sum::<f32>() / (image.width * image.height) as f32
    };
    // Brighter than everything next to them.
    let count = |image: &CapturedImage| {
        let at = |x: u32, y: u32| image.pixel(x, y)[1];
        let mut found = 0;
        for (x, y) in (1..image.height - 1).flat_map(|y| (1..image.width - 1).map(move |x| (x, y)))
        {
            let ring = [
                (0, 0),
                (1, 0),
                (2, 0),
                (0, 1),
                (2, 1),
                (0, 2),
                (1, 2),
                (2, 2),
            ];
            let ring = ring.map(|(i, j)| at(x + i - 1, y + j - 1));
            found += u32::from(at(x, y) > 12 && ring.iter().all(|v| *v < at(x, y)));
        }
        found
    };
    let night = sky(-20.0, 1.0, 1080);
    let some = count(&night);
    // The picture shows 1.8 of the 12.6 parts that there are all around.
    println!("{some} stars, {} on average", light(&night));
    assert!((200..1300).contains(&some), "{some}");
    // A picture of half the size has as much of their light.
    let small = light(&sky(-20.0, 1.0, 540)) / light(&night);
    assert!((0.7..1.4).contains(&small), "{small}");
    assert_eq!(
        sky(-20.0, 0.0, 540)
            .rgba
            .iter()
            .filter(|v| **v > 3 && **v < 255)
            .count(),
        0
    );
    let mut day = |stars| sky(40.0, stars, 540);
    assert_eq!(day(1.0).rgba, day(0.0).rgba, "stars by day");
}

#[test]
fn stars_lie_by_chance_and_few_are_bright() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let mut env = clear(-20.0);
    env.sky.air = Some(Air {
        stars: 1.0,
        ..Air::default()
    });
    env.sun.color = [0.0; 3];
    // Contrast below one brings up the faint, so that no star is cut off or lost.
    env.post.exposure = 4.0;
    env.post.contrast = 0.25;
    // Around the middle of a side of the cube that cells are on, so all of them look alike.
    let camera = Camera::look_at([0.0; 3], [0.05, 1.0, 0.03], 1.2);
    let side = 1400;
    let image = scene
        .capture(&Frame::new(camera, env), side, side)
        .expect("capture");
    let light = |x: u32, y: u32| 0.18 * (light_of(f32::from(image.pixel(x, y)[1])) / 0.18).powi(4);
    let mut stars: Vec<([f32; 2], f32)> = Vec::new();
    for (x, y) in (3..side - 3).flat_map(|y| (3..side - 3).map(move |x| (x, y))) {
        let own = (light(x, y), y, x);
        let near = (0..25).map(|i| (x + i % 5 - 2, y + i / 5 - 2));
        if own.0 > 0.008 && near.clone().all(|(i, j)| (light(i, j), j, i) <= own) {
            let all = near.map(|(i, j)| light(i, j)).sum();
            stars.push(([x as f32, y as f32], all));
        }
    }
    // The distance to the next is on average half of what it would be on a grid if chance alone
    // decides (Clark and Evans 1954).
    let inside = |p: &[f32; 2]| p.iter().all(|v| (60.0..side as f32 - 60.0).contains(v));
    let next = |p: [f32; 2]| {
        let far = |q: [f32; 2]| (p[0] - q[0]).hypot(p[1] - q[1]);
        let others = stars.iter().map(|(q, _)| far(*q)).filter(|far| *far > 0.0);
        others.fold(f32::MAX, f32::min)
    };
    let gaps: Vec<f32> = (stars.iter().map(|(p, _)| *p))
        .filter(inside)
        .map(next)
        .collect();
    let mean = gaps.iter().sum::<f32>() / gaps.len() as f32;
    let each = side as f32 / (stars.len() as f32).sqrt();
    let chance = mean / (0.5 * each);
    println!(
        "{} stars, the next is {chance:.3} times as far as by chance",
        stars.len()
    );
    assert!(stars.len() > 400);
    assert!((0.9..1.1).contains(&chance), "{chance}");
    // One magnitude is 2.512 times as much light, and in the real sky there are 3.2 times as few.
    let mut bright: Vec<f32> = stars.iter().map(|(_, light)| *light).collect();
    bright.sort_by(|a, b| b.total_cmp(a));
    let more = |light: f32| bright.iter().filter(|b| **b > light).count() as f32;
    let least = bright[bright.len() * 3 / 5];
    let step = (more(least) / more(least * 2.512_f32.powi(2))).sqrt();
    println!("{step:.2} times as many with each magnitude");
    assert!((2.75..3.8).contains(&step), "{step}");
}
