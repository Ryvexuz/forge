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

/// For wavelengths from 360 nanometres on, each 10 more than the one before, what a molecule of ozone takes, in
/// 1e-25 square metres (Serdyuchenko et al. 2014), and what the sun sends, in watts for a square metre and a nanometre
/// (ASTM G-173).
const WAVES: [(f64, f64); 48] = [
    (0.0118, 1.118),
    (0.0022, 1.143),
    (0.0028, 1.012),
    (0.0066, 1.147),
    (0.0153, 1.728),
    (0.0276, 1.731),
    (0.0552, 1.689),
    (0.0845, 1.613),
    (0.1582, 1.912),
    (0.2316, 2.035),
    (0.3669, 2.020),
    (0.4924, 2.022),
    (0.7752, 1.934),
    (0.9016, 1.958),
    (1.480, 1.917),
    (1.602, 1.830),
    (2.139, 1.869),
    (2.755, 1.893),
    (3.091, 1.851),
    (3.500, 1.850),
    (4.266, 1.834),
    (4.672, 1.835),
    (4.398, 1.815),
    (4.701, 1.782),
    (5.019, 1.753),
    (4.305, 1.697),
    (3.740, 1.682),
    (3.215, 1.647),
    (2.662, 1.605),
    (2.238, 1.521),
    (1.852, 1.556),
    (1.473, 1.511),
    (1.209, 1.474),
    (0.9423, 1.448),
    (0.7455, 1.410),
    (0.6566, 1.368),
    (0.5105, 1.342),
    (0.4150, 1.314),
    (0.4228, 1.283),
    (0.3237, 1.268),
    (0.2451, 1.237),
    (0.2801, 1.208),
    (0.2534, 1.187),
    (0.1624, 1.147),
    (0.1465, 1.124),
    (0.2078, 1.106),
    (0.1383, 1.071),
    (0.0711, 1.050),
];

/// How much light of a wavelength is in the red, green and blue of a screen (Wyman et al. 2013, "Simple Analytic
/// Approximations to the CIE XYZ Color Matching Functions").
fn on_screen(wave: f64) -> Wide {
    let bump = |middle: f64, below: f64, above: f64| {
        let off = (wave - middle) * if wave < middle { below } else { above };
        (-0.5 * off * off).exp()
    };
    let x = 0.362 * bump(442.0, 0.0624, 0.0374) + 1.056 * bump(599.8, 0.0264, 0.0323)
        - 0.065 * bump(501.1, 0.0490, 0.0382);
    let y = 0.821 * bump(568.8, 0.0213, 0.0247) + 0.286 * bump(530.9, 0.0613, 0.0322);
    let z = 1.217 * bump(437.0, 0.0845, 0.0278) + 0.681 * bump(459.0, 0.0385, 0.0725);
    [
        3.2406 * x - 1.5372 * y - 0.4986 * z,
        -0.9689 * x + 1.8758 * y + 0.0415 * z,
        0.0557 * x - 0.2040 * y + 1.0570 * z,
    ]
}

/// What sunlight goes through on its way to each height, by how high the sun is over the horizon there: air and dust as
/// kilometres at the sea, ozone as kilometres where most of it is, and the share of the sun over the horizon.
struct Ways(Vec<[f64; 4]>);

const HIGH: usize = 80;
const UP: usize = 300;

impl Ways {
    fn new() -> Self {
        let mut all = Vec::with_capacity(HIGH * UP);
        for i in 0..HIGH {
            let h = 99.0 * (i as f64 / (HIGH - 1) as f64).powi(2);
            for j in 0..UP {
                all.push(Self::one(h, Self::angle(j as f64)));
            }
        }
        Self(all)
    }

    fn one(h: f64, over: f64) -> [f64; 4] {
        const STEPS: u32 = 64;
        let r = LAND + h;
        // Half as wide as the sun is.
        let part = (over / (2.0 * 0.0047) + 0.5).clamp(0.0, 1.0);
        let part = part * part * (3.0 - 2.0 * part);
        let up = (over.max(0.0) - Self::dip(h)).sin();
        let way = -r * up + (r * r * (up * up - 1.0) + 6460.0 * 6460.0).sqrt();
        let (mut sum, mut from) = ([0.0; 4], 0.0);
        for i in 1..=STEPS {
            let to = way * (f64::from(i) / f64::from(STEPS)).powi(2);
            let t = 0.5 * (from + to);
            let there = shares((r * r + t * t + 2.0 * r * t * up).sqrt() - LAND);
            for k in 0..3 {
                sum[k] += (to - from) * there[k];
            }
            from = to;
        }
        sum[3] = part;
        sum
    }

    fn dip(h: f64) -> f64 {
        (LAND / (LAND + h)).acos()
    }

    /// Finest around the horizon.
    fn angle(j: f64) -> f64 {
        let t = 2.0 * j / (UP - 1) as f64 - 1.0;
        1.8 * t * t * t.signum()
    }

    fn at(&self, at: Wide, sun: Wide) -> [f64; 4] {
        let r = times(at, at).sqrt();
        let h = (r - LAND).clamp(0.0, 99.0);
        let angle = (times(at, sun) / r).clamp(-1.0, 1.0).asin() + Self::dip(h);
        let t = (angle.abs() / 1.8).sqrt() * angle.signum();
        let x = ((t + 1.0) * 0.5 * (UP - 1) as f64).clamp(0.0, UP as f64 - 1.001);
        let y = ((h / 99.0).sqrt() * (HIGH - 1) as f64).min(HIGH as f64 - 1.001);
        let (i, j) = (y as usize, x as usize);
        let get = |i: usize, j: usize, k: usize| self.0[i * UP + j][k];
        let (u, v) = (x.fract(), y.fract());
        std::array::from_fn(|k| {
            (get(i, j, k) * (1.0 - u) + get(i, j + 1, k) * u) * (1.0 - v)
                + (get(i + 1, j, k) * (1.0 - u) + get(i + 1, j + 1, k) * u) * v
        })
    }
}

/// How much air, dust and ozone there is at a height, as shares of the most.
fn shares(h: f64) -> Wide {
    let h = h.max(0.0);
    [
        (-h / 8.0).exp(),
        (-h / 1.2).exp(),
        (1.0 - (h - 25.0).abs() / 15.0).max(0.0),
    ]
}

/// Light of one wavelength in the air.
struct Paths<'a> {
    ways: &'a Ways,
    air: f64,
    ozone: f64,
    sun: Wide,
    land: f64,
}

impl Paths<'_> {
    fn sunlight(&self, at: Wide) -> f64 {
        let [air, dust, ozone, part] = self.ways.at(at, self.sun);
        part * (-(air * self.air + dust * 8.396e-3 + ozone * self.ozone)).exp()
    }

    /// What air and dust scatter, and all that they take, in one kilometre.
    fn medium(&self, h: f64) -> [f64; 3] {
        let [air, dust, ozone] = shares(h);
        let air = self.air * air;
        [
            air,
            3.996e-3 * dust,
            air + 8.396e-3 * dust + self.ozone * ozone,
        ]
    }

    fn one(&self, mut at: Wide, mut dir: Wide, dice: &mut Dice) -> f64 {
        let pi = std::f64::consts::PI;
        let most = self.air + 8.396e-3 + self.ozone;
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
}

/// What a sun that sends one of each colour leaves on a screen, of all wavelengths together. `each` is given the paths of
/// one of them, and dice that fall the same for all, so that the colour has little noise.
fn of_all_waves(sun: Wide, land: Wide, each: impl Fn(&Paths<'_>, &mut Dice) -> f64 + Sync) -> Vec3 {
    let ways = Ways::new();
    let found = std::sync::Mutex::new(([0.0; 3], [0.0; 3]));
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                loop {
                    // Every second one will do.
                    let i = 2 * next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    let Some((ozone, sent)) = WAVES.get(i) else {
                        return;
                    };
                    let wave = 360.0 + 10.0 * i as f64;
                    let seen = on_screen(wave).map(|v| v * sent);
                    // The land has one colour for each third of them.
                    let part = usize::from(wave < 580.0) + usize::from(wave < 490.0);
                    let paths = Paths {
                        ways: &ways,
                        air: 1.24062e-3 * (wave * 1e-3).powi(-4),
                        // 300 Dobson units of it.
                        ozone: ozone * 1e-25 * 300.0 * 2.687e20 / 15_000.0 * 1e3,
                        sun,
                        land: land[part],
                    };
                    let light = each(&paths, &mut Dice(0x9e37_79b9_7f4a_7c15));
                    let mut found = found.lock().unwrap();
                    for k in 0..3 {
                        found.0[k] += light * seen[k];
                        found.1[k] += seen[k];
                    }
                }
            });
        }
    });
    let (sum, all) = found.into_inner().unwrap();
    std::array::from_fn(|k| (sum[k] / all[k]) as f32)
}

/// What comes from a direction.
fn seen(air: &Air, sun: Wide, dir: Wide, count: u32) -> Vec3 {
    let eye = [0.0, LAND + 0.1, 0.0];
    of_all_waves(sun, air.land.map(f64::from), |paths, dice| {
        let all = (0..count).map(|_| paths.one(eye, dir, dice));
        all.sum::<f64>() / f64::from(count)
    })
}

/// What a white ground sends up of the light of the sky alone.
fn on_ground(air: &Air, sun: Wide, count: u32) -> Vec3 {
    let eye = [0.0, LAND + 0.1, 0.0];
    of_all_waves(sun, air.land.map(f64::from), |paths, dice| {
        let all = (0..count).map(|_| {
            let cosine = dice.roll().sqrt();
            let dir = dice.turn([0.0, 1.0, 0.0], cosine);
            paths.one(eye, dir, dice)
        });
        all.sum::<f64>() / f64::from(count)
    })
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
    for up in [50.0_f32, 10.0, 2.0, -2.0] {
        let env = clear(up);
        let sun = env.sun.direction.map(f64::from);
        for (height, around) in [(85.0_f32, 0.0_f32), (30.0, 50.0), (5.0, 90.0), (3.0, 180.0)] {
            let (h, a) = (height.to_radians(), around.to_radians());
            let dir = [h.cos() * a.cos(), h.sin(), h.cos() * a.sin()];
            let want = seen(&air, sun, dir.map(f64::from), 40_000);
            let mut got = [0.0; 3];
            for k in 0..3 {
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
    let sun = clear(60.0).sun.direction.map(f64::from);
    let direct = of_all_waves(sun, [0.0; 3], |paths, _| {
        paths.sunlight([0.0, LAND + 0.1, 0.0])
    });
    let around = on_ground(&air, sun, 8_000);
    for k in 0..3 {
        let want = 0.5 * 3.0 * (direct[k] * up / PI + around[k]);
        println!(
            "{k}: {} want {want}, {} of it from the sky",
            light[k], around[k]
        );
        assert!((light[k] / want - 1.0).abs() < 0.02, "{} {want}", light[k]);
    }
    let blue = light[2];
    // The sun is red in the evening, but gives the ground hardly more than the blue sky does. Later only that is left,
    // which is a hundredth as bright.
    let red = air.sunlight(0.1, 2.0_f32.to_radians().sin(), 0.0047);
    assert!(red[0] > 5.0 * red[2], "{red:?}");
    let mut as_paths_say = |height: f32, power: f32| {
        let light = ground(height, power);
        let sun = clear(height).sun.direction.map(f64::from);
        let up = height.to_radians().sin().max(0.0);
        let direct = of_all_waves(sun, [0.0; 3], |paths, _| {
            paths.sunlight([0.0, LAND + 0.1, 0.0])
        });
        let around = on_ground(&air, sun, 60_000);
        for k in 0..3 {
            let want = 0.5 * power * (direct[k] * up / PI + around[k]);
            println!("sun {height}, {k}: {} want {want}", light[k]);
            // Without the sun it is light that was scattered often, as if it came from everywhere alike.
            let most = if height > 0.0 { 0.1 } else { 0.2 };
            assert!((light[k] / want - 1.0).abs() < most, "{} {want}", light[k]);
        }
        light
    };
    as_paths_say(2.0, 30.0);
    let dusk = as_paths_say(-3.0, 300.0);
    assert!(
        dusk[2] > 1.5 * dusk[0] && dusk[2] / 300.0 < 0.01 * blue / 3.0,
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
