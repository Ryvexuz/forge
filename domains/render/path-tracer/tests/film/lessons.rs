//! Rooms and tables put together by chance, for a cleaner to learn from. They share no model, picture
//! or arrangement with the nine of `stages.rs`, by which it is judged.

use foundation::rng::Rng;
use gpu::compute_rt::{GpuRtMaterial, RtCamera, RtEnvironment, RtScene};

use crate::film::{Shot, V, add, any_direction, cross, sub, times, unit};
use crate::stages::{Stage, lamp, sheet, texture, turned};

const UP: V = [0.0, 1.0, 0.0];

struct Dice(Rng);

impl Dice {
    fn between(&mut self, a: f32, b: f32) -> f32 {
        self.0.range_f32(a, b)
    }
    fn up_to(&mut self, n: usize) -> usize {
        (self.between(0.0, n as f32) as usize).min(n - 1)
    }
    fn chance(&mut self, p: f32) -> bool {
        self.between(0.0, 1.0) < p
    }
    /// Over several sizes, each as often.
    fn over(&mut self, a: f32, b: f32) -> f32 {
        a * (b / a).powf(self.between(0.0, 1.0))
    }
    fn color(&mut self) -> V {
        let grey = self.between(0.05, 0.9);
        let strong = if self.chance(0.4) {
            self.between(0.2, 0.8)
        } else {
            self.between(0.0, 0.15)
        };
        [(); 3].map(|()| (grey + strong * self.between(-0.7, 0.7)).clamp(0.02, 0.95))
    }
}

/// A number for each point of a grid that is as wide as `side` and goes on at its other end.
fn speckle(x: i32, y: i32, side: i32, seed: u32) -> f32 {
    let (x, y) = (x.rem_euclid(side) as u32, y.rem_euclid(side) as u32);
    let mut h =
        x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77) ^ seed.wrapping_mul(0xC2B2_AE3D);
    h = (h ^ h >> 15).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ h >> 12).wrapping_mul(0x297A_2D39);
    (h ^ h >> 15) as f32 / u32::MAX as f32
}

/// Clouds: speckles of several sizes over each other.
fn clouds(x: f32, y: f32, seed: u32) -> f32 {
    let (mut sum, mut all, mut size, mut part) = (0.0, 0.0, 4, 1.0);
    for step in 0..5 {
        let (x, y) = (x * size as f32, y * size as f32);
        let (i, j) = (x.floor() as i32, y.floor() as i32);
        let soft = |v: f32| v * v * (3.0 - 2.0 * v);
        let (u, v) = (soft(x - x.floor()), soft(y - y.floor()));
        let at = |a, b| speckle(i + a, j + b, size, seed + step);
        let low = at(0, 0) * (1.0 - u) + at(1, 0) * u;
        let high = at(0, 1) * (1.0 - u) + at(1, 1) * u;
        sum += part * (low * (1.0 - v) + high * v);
        all += part;
        part *= 0.55;
        size *= 2;
    }
    sum / all
}

/// Tiles, stripes, boards, clouds, writing or dots.
fn pattern(s: &mut RtScene, d: &mut Dice) -> u32 {
    let side = [256, 512][d.up_to(2)];
    let (a, b) = (d.color(), d.color());
    let seed = d.up_to(1 << 20) as u32;
    let kind = d.up_to(6);
    let count = [2, 4, 8, 16, 32][d.up_to(5)];
    let step = side / count;
    texture(s, side, true, |x, y| {
        let (u, v) = (x as f32 / side as f32, y as f32 / side as f32);
        let grain = clouds(u, v, seed);
        let t = match kind {
            0 => ((x / step + y / step) % 2) as f32 * 0.9 + 0.1 * grain,
            1 => ((x / step) % 2) as f32,
            2 => {
                let row = y / step;
                let shift = row % 2 * step;
                let seam = y % step < 2 || (x + shift) % (2 * step) < 2;
                let board = speckle(((x + shift) / (2 * step)) as i32, row as i32, 64, seed);
                if seam {
                    0.0
                } else {
                    0.35 + 0.4 * board + 0.25 * grain
                }
            }
            3 => grain,
            4 => {
                // Something like letters: dots in words and lines.
                let (column, line) = (x / 12, y / 20);
                let letter = speckle(column as i32, line as i32, 1 << 12, seed);
                let dot = speckle((x / 2) as i32, (y / 2) as i32, 1 << 12, seed ^ 77);
                let there = letter > 0.18 && x % 12 < 10 && y % 20 < 14;
                f32::from(u8::from(!(there && dot > 0.5)))
            }
            _ => {
                let (dx, dy) = (
                    (x % step) as f32 / step as f32 - 0.5,
                    (y % step) as f32 / step as f32 - 0.5,
                );
                f32::from(u8::from(dx * dx + dy * dy < 0.09))
            }
        };
        std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t.clamp(0.0, 1.0))
    })
}

fn material(s: &mut RtScene, d: &mut Dice) -> u32 {
    let kind = d.between(0.0, 1.0);
    let made = if kind < 0.5 {
        GpuRtMaterial::metallic_roughness(d.color(), 0.0, d.between(0.15, 1.0))
    } else if kind < 0.68 {
        let color = [(); 3].map(|()| d.between(0.5, 0.98));
        GpuRtMaterial::metallic_roughness(
            color,
            1.0,
            if d.chance(0.3) {
                0.03
            } else {
                d.between(0.08, 0.6)
            },
        )
    } else if kind < 0.80 {
        let clear = GpuRtMaterial::dielectric([1.0; 3], d.between(1.3, 1.7)).with_roughness(0.0);
        if d.chance(0.5) {
            clear.with_absorption([(); 3].map(|()| d.between(0.0, 8.0)))
        } else {
            clear
        }
    } else {
        GpuRtMaterial::cloth(
            d.color(),
            d.between(0.5, 1.0),
            [d.between(0.0, 0.4); 3],
            0.4,
            0.0,
            0.0,
        )
    };
    let printed = !(0.68..0.80).contains(&kind) && d.chance(0.55);
    let made = if printed {
        let print = pattern(s, d);
        let bright = [d.between(0.7, 1.0); 3];
        GpuRtMaterial {
            base_color: bright,
            ..made
        }
        .with_albedo_tex(print)
    } else {
        made
    };
    s.add_material(made)
}

/// A bent tube with a smooth skin.
fn tube(s: &mut RtScene, line: &[V], thick: f32, around: usize, material: u32) {
    let ring = |k: usize| -> Vec<(V, V)> {
        let along = unit(sub(
            line[(k + 1).min(line.len() - 1)],
            line[k.saturating_sub(1)],
        ));
        let side = unit(cross(
            along,
            if along[1].abs() < 0.9 {
                UP
            } else {
                [1.0, 0.0, 0.0]
            },
        ));
        let other = cross(along, side);
        (0..=around)
            .map(|i| {
                let turn = i as f32 / around as f32 * std::f32::consts::TAU;
                let out = add(times(side, turn.cos()), times(other, turn.sin()));
                (add(line[k], times(out, thick)), out)
            })
            .collect()
    };
    let mut last = ring(0);
    for k in 1..line.len() {
        let next = ring(k);
        for i in 0..around {
            let [a, b, c, e] = [last[i], last[i + 1], next[i + 1], next[i]];
            s.add_triangle_with_normals(a.0, b.0, c.0, a.1, b.1, c.1, material);
            s.add_triangle_with_normals(a.0, c.0, e.0, a.1, c.1, e.1, material);
        }
        last = next;
    }
}

/// Puts one thing on the ground there.
fn thing(s: &mut RtScene, d: &mut Dice, at: V, size: f32) {
    let of = material(s, d);
    match d.up_to(8) {
        0 | 1 => {
            let turn = d.between(0.0, 3.2);
            let half = [(); 3].map(|()| size * d.between(0.15, 0.6));
            let (sin, cos) = turn.sin_cos();
            let corner = |x: f32, y: f32, z: f32| {
                let (x, z) = (x * half[0], z * half[2]);
                add(
                    at,
                    [x * cos + z * sin, (y + 1.0) * half[1], z * cos - x * sin],
                )
            };
            // Each side with its own print.
            for (a, b, c) in [
                ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
                ([-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]),
                ([0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]),
                ([0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]),
                ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]),
                ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]),
            ] {
                let p = |u: f32, v: f32| {
                    let q = add(c, add(times(a, u), times(b, v)));
                    corner(q[0], q[1], q[2])
                };
                s.add_quad_with_uvs(
                    p(-1.0, -1.0),
                    p(1.0, -1.0),
                    p(1.0, 1.0),
                    p(-1.0, 1.0),
                    [0.0, 1.0],
                    [1.0, 1.0],
                    [1.0, 0.0],
                    [0.0, 0.0],
                    of,
                );
            }
        }
        2 | 3 => {
            let r = size * d.between(0.15, 0.5);
            s.add_uv_sphere(add(at, [0.0, r, 0.0]), r, 48, 64, of);
        }
        4 | 5 => {
            // Turned on a lathe: vases, bowls, columns.
            let high = size * d.between(0.5, 1.4);
            let steps = 24;
            let waves = [(); 3].map(|()| (d.between(0.0, 6.3), d.between(0.0, 0.35)));
            let wide = size * d.between(0.12, 0.35);
            let outline: Vec<(f32, f32)> = (0..=steps)
                .map(|i| {
                    let t = i as f32 / steps as f32;
                    let bend: f32 = (1..)
                        .zip(&waves)
                        .map(|(k, (at, by))| by * (at + t * 3.0 * k as f32).sin())
                        .sum();
                    let end = if i == 0 || i == steps { 0.0 } else { 1.0 };
                    (wide * (1.0 + bend).max(0.15) * end, t * high)
                })
                .collect();
            turned(s, add(at, [0.0, 0.001, 0.0]), &outline, 64, of);
        }
        6 => {
            // A knot, or a bundle of wires.
            let (p, q) = [(2.0, 3.0), (3.0, 2.0), (5.0, 2.0), (1.0, 4.0)][d.up_to(4)];
            let (r, thick) = (size * 0.4, size * d.between(0.01, 0.09));
            let line: Vec<V> = (0..=240)
                .map(|i| {
                    let t = i as f32 / 240.0 * std::f32::consts::TAU;
                    let out = r * (0.65 + 0.3 * (q * t).cos());
                    add(
                        at,
                        [
                            out * (p * t).cos(),
                            r * 0.35 * (1.0 + (q * t).sin()) + thick,
                            out * (p * t).sin(),
                        ],
                    )
                })
                .collect();
            tube(s, &line, thick, 12, of);
        }
        _ => {
            // Grass, or a brush: many thin blades.
            let long = size * d.between(0.3, 0.9);
            let wide = size * d.over(0.003, 0.02);
            for _ in 0..700 {
                let from = add(
                    at,
                    [
                        size * d.between(-0.4, 0.4),
                        0.0,
                        size * d.between(-0.4, 0.4),
                    ],
                );
                let lean = times(any_direction(&mut d.0), long * 0.35);
                let tip = add(from, [lean[0], long * d.between(0.6, 1.0), lean[2]]);
                let side = times(unit(any_direction(&mut d.0)), wide);
                let middle = add(
                    times(add(from, tip), 0.5),
                    [-lean[0] * 0.25, 0.0, -lean[2] * 0.25],
                );
                s.add_triangle(sub(from, side), add(from, side), middle, of);
                s.add_triangle(
                    sub(middle, times(side, 0.7)),
                    add(middle, times(side, 0.7)),
                    tip,
                    of,
                );
            }
        }
    }
}

fn wall(s: &mut RtScene, corners: [V; 4], repeat: (f32, f32), of: u32) {
    let [a, b, c, e] = corners;
    let (u, v) = repeat;
    s.add_quad_with_uvs(a, b, c, e, [0.0, v], [u, v], [u, 0.0], [0.0, 0.0], of);
}

/// The scene with that number: the same each time.
pub fn lesson(number: u32) -> Stage {
    let mut d = Dice(Rng::from_seed(0x1E55_0000 + u64::from(number)));
    let d = &mut d;
    let mut s = RtScene::new();
    let inside = d.chance(0.6);
    let (w, h, l) = (
        d.between(1.6, 4.5),
        d.between(2.2, 3.5),
        d.between(2.0, 5.0),
    );
    let ground = material(&mut s, d);
    let far = if inside { 1.0 } else { 3.0 };
    let (gw, gl) = (w * far, l * far);
    let repeat = d.between(0.5, 2.0);
    wall(
        &mut s,
        [
            [-gw, 0.0, gl],
            [gw, 0.0, gl],
            [gw, 0.0, -gl],
            [-gw, 0.0, -gl],
        ],
        (gw * repeat, gl * repeat),
        ground,
    );
    let mut env = RtEnvironment::default();
    let strength = d.over(0.3, 4.0);
    if inside {
        let sides = [(); 2].map(|()| material(&mut s, d));
        let plain = d.color().map(|v| 0.4 + 0.5 * v);
        let top = s.add_material(GpuRtMaterial::metallic_roughness(plain, 0.0, 0.9));
        let open = d.chance(0.35);
        wall(
            &mut s,
            [[-w, 0.0, -l], [w, 0.0, -l], [w, h, -l], [-w, h, -l]],
            (2.0, 1.0),
            sides[0],
        );
        wall(
            &mut s,
            [[w, 0.0, l], [-w, 0.0, l], [-w, h, l], [w, h, l]],
            (2.0, 1.0),
            sides[0],
        );
        wall(
            &mut s,
            [[w, 0.0, -l], [w, 0.0, l], [w, h, l], [w, h, -l]],
            (2.0, 1.0),
            sides[1],
        );
        if open {
            // A window in the left wall, with the sky or the sun behind it.
            let (a, b) = (-l * d.between(0.1, 0.6), l * d.between(0.0, 0.5));
            let (low, high) = (h * 0.3, h * d.between(0.6, 0.9));
            for (z0, z1, y0, y1) in [
                (-l, a, 0.0, h),
                (b, l, 0.0, h),
                (a, b, 0.0, low),
                (a, b, high, h),
            ] {
                wall(
                    &mut s,
                    [[-w, y0, z1], [-w, y0, z0], [-w, y1, z0], [-w, y1, z1]],
                    (1.0, 1.0),
                    sides[1],
                );
            }
        } else {
            wall(
                &mut s,
                [[-w, 0.0, l], [-w, 0.0, -l], [-w, h, -l], [-w, h, l]],
                (2.0, 1.0),
                sides[1],
            );
        }
        s.add_quad([-w, h, -l], [w, h, -l], [w, h, l], [-w, h, l], top);
        if open {
            env.enabled = true;
            env.sun_enabled = d.chance(0.6);
            env.sun_dir = unit([
                -d.between(0.5, 1.5),
                d.between(0.4, 1.0),
                d.between(-0.5, 0.5),
            ]);
            env.zenith = env.zenith.map(|v| v * 6.0 * strength);
            env.horizon = env.horizon.map(|v| v * 6.0 * strength);
        }
        for _ in 0..if open { d.up_to(2) } else { 1 + d.up_to(3) } {
            let size = d.over(0.12, 0.8);
            let warm = [1.0, d.between(0.7, 1.0), d.between(0.45, 1.0)];
            let bright = lamp(
                &mut s,
                times(warm, strength * d.between(1.5, 6.0) / (size * size)),
            );
            let (x, z) = (w * d.between(-0.7, 0.7), l * d.between(-0.7, 0.7));
            if d.chance(0.6) {
                let y = h - 0.02;
                s.add_quad(
                    [x - size, y, z - size],
                    [x + size, y, z - size],
                    [x + size, y, z + size],
                    [x - size, y, z + size],
                    bright,
                );
            } else {
                s.add_uv_sphere([x, h * d.between(0.4, 0.8), z], 0.5 * size, 16, 24, bright);
            }
        }
    } else {
        env.enabled = true;
        let tint = [(); 3].map(|()| d.between(0.6, 1.1));
        env.zenith = std::array::from_fn(|i| env.zenith[i] * tint[i] * strength);
        env.horizon = std::array::from_fn(|i| env.horizon[i] * tint[2 - i] * strength);
        env.sun_enabled = d.chance(0.7);
        env.sun_dir = unit([
            d.between(-1.0, 1.0),
            d.between(0.15, 1.2),
            d.between(-1.0, 1.0),
        ]);
        env.sun_half_angle_rad = d.over(0.005, 0.12);
        let wide = 0.0436 / env.sun_half_angle_rad;
        env.sun_radiance = env.sun_radiance.map(|v| v * 14.0 * strength * wide * wide);
    }
    // A table in some, and things on it or on the ground.
    let table = d.chance(0.45).then(|| {
        let of = material(&mut s, d);
        let (tw, tl, y) = (
            d.between(0.5, 1.1),
            d.between(0.4, 0.8),
            d.between(0.5, 0.8),
        );
        s.add_box([-tw, y - 0.05, -tl], [tw, y, tl], of);
        for (x, z) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let (x, z) = (x * (tw - 0.06), z * (tl - 0.06));
            s.add_box(
                [x - 0.04, 0.0, z - 0.04],
                [x + 0.04, y - 0.05, z + 0.04],
                of,
            );
        }
        (tw, tl, y)
    });
    let look = match table {
        Some((_, _, y)) => [d.between(-0.3, 0.3), y + 0.08, d.between(-0.2, 0.2)],
        None => [
            w * d.between(-0.4, 0.4),
            d.between(0.2, 0.9),
            l * d.between(-0.4, 0.2),
        ],
    };
    let near = if table.is_some() {
        d.between(0.7, 2.2)
    } else {
        d.between(1.2, 4.0)
    };
    for _ in 0..8 + d.up_to(22) {
        match table {
            Some((tw, tl, y)) if d.chance(0.7) => {
                let at = [tw * d.between(-0.9, 0.9), y, tl * d.between(-0.9, 0.9)];
                let size = d.between(0.12, 0.5);
                thing(&mut s, d, at, size);
            }
            _ => {
                // Most stand where the camera looks.
                let around = near * if d.chance(0.75) { 0.8 } else { 2.0 };
                let [x, z] = [look[0], look[2]].map(|v| v + around * d.between(-1.0, 1.0));
                let at = [
                    x.clamp(-0.9 * gw, 0.9 * gw),
                    0.0,
                    z.clamp(-0.9 * gl, 0.9 * gl),
                ];
                let size = near * d.between(0.15, 0.6);
                thing(&mut s, d, at, size);
            }
        }
    }
    if d.chance(0.3) {
        // Something hung up with folds.
        let of = material(&mut s, d);
        let (waves, deep) = (d.between(8.0, 40.0), d.between(0.02, 0.09));
        let (x, z, wide) = (
            w * d.between(-0.6, 0.2),
            -l * d.between(0.3, 0.9),
            d.between(0.8, 2.0),
        );
        let repeat = d.between(1.0, 6.0);
        sheet(&mut s, 160, repeat, of, |u, v| {
            [
                x + wide * u,
                0.95 * h * (1.0 - v),
                z + deep * (u * waves + (3.0 * v).sin()).sin(),
            ]
        });
    }
    let turn = d.between(-1.2, 1.2);
    let mut eye = add(
        look,
        [
            near * turn.sin(),
            near * d.between(0.1, 0.7),
            near * turn.cos(),
        ],
    );
    if inside {
        eye = [
            eye[0].clamp(-w + 0.1, w - 0.1),
            eye[1].clamp(0.1, h - 0.1),
            eye[2].clamp(-l + 0.1, l - 0.1),
        ];
    }
    let away = sub(look, eye);
    let focus = crate::film::dot(away, away).sqrt() * d.between(0.8, 1.2);
    let lens = if d.chance(0.35) {
        d.over(0.002, 0.02)
    } else {
        0.0
    };
    let camera = RtCamera::look_at(eye, look, UP, d.between(0.45, 1.1), lens, focus);
    Stage {
        shot: Shot {
            name: "lesson",
            scene: s,
            camera,
            env,
            lamp: None,
        },
        sky: None,
        bounces: 3 + d.up_to(6) as u32,
    }
}
