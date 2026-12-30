//! How long two shapes take to collide, in nanoseconds for each pair, anew and with what is
//! remembered from the step before.
//!
//! `collide_bench` measures; `collide_bench write FILE` writes the same shapes and poses as text, for
//! another engine to measure itself with (`tools/collide_bench.c` does that for Box3D).
//! `collide_bench hulls FILE…` builds the hulls of benchmark scenes and says how good they are.

use std::fmt::Write as _;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use bodies::collide::convex;
use bodies::hull::Hull;
use bodies::manifold::{Cache, LocalManifold};
use bodies::math::{Pose, Quat, Vec3, quat_from_axis_angle, turned, unit};
use bodies::round::Round;
use bodies::shape::{Capsule, Shape, Sphere};

struct Dice(u64);

impl Dice {
    fn one(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1 << 23) as f32 - 1.0
    }
    fn vec(&mut self) -> Vec3 {
        Vec3::new(self.one(), self.one(), self.one())
    }
    fn way(&mut self) -> Vec3 {
        loop {
            let v = self.vec();
            if v.length_sq() < 1.0 && v.length_sq() > 0.01 {
                return v.normalize();
            }
        }
    }
    fn turn(&mut self) -> Quat {
        let v = self.vec();
        unit(Quat::new(self.one() + 1.5, v.x, v.y, v.z))
    }
}

struct Kind {
    name: &'static str,
    a: Shape,
    b: Shape,
    /// Two poses for each pair, a little apart, as in two steps after each other.
    poses: Vec<[Pose; 2]>,
}

const PAIRS: usize = 256;

fn kinds() -> Vec<Kind> {
    let mut dice = Dice(0x1234_5678_9abc_def1);
    let cube = |x, y, z| Shape::Hull(Arc::new(Hull::cube(Vec3::new(x, y, z)).unwrap()));
    let mut hull = |count: usize| {
        let points: Vec<Vec3> = (0..count).map(|_| dice.way() * 0.6).collect();
        let hull = Hull::of(&points).unwrap();
        assert_eq!(hull.corners.len(), count);
        Shape::Hull(Arc::new(hull))
    };
    let (h8, h16, h32) = (hull(8), hull(16), hull(32));
    let h64 = Shape::Hull(Arc::new(Hull::cylinder(0.5, 0.5, 32).unwrap()));
    let ball = Shape::Sphere(Sphere {
        centre: Vec3::ZERO,
        radius: 0.5,
    });
    let capsule = Shape::Capsule(Capsule {
        a: Vec3::X * -0.4,
        b: Vec3::X * 0.4,
        radius: 0.3,
    });
    let one = cube(0.5, 0.5, 0.5);
    let ground = cube(50.0, 0.5, 50.0);
    let about = |axis: Vec3, degrees: f32| quat_from_axis_angle(axis, degrees.to_radians());
    let any = |d: &mut Dice| (d.way(), d.turn());
    // On top of each other, turned about the upright only, or by up to 20° about all axes, or both
    // on an edge.
    let flat = |d: &mut Dice| {
        let to = Vec3::new(0.3 * d.one(), 1.0, 0.3 * d.one());
        (to, about(Vec3::Y, 180.0 * d.one()))
    };
    let tilted = |d: &mut Dice| {
        let to = Vec3::new(0.4 * d.one(), 1.0, 0.4 * d.one());
        (to, about(d.way(), 20.0 * d.one()))
    };
    let on_edge = |d: &mut Dice| {
        let to = Vec3::new(1.0 + 0.05 * d.one(), 1.0 + 0.05 * d.one(), 0.2 * d.one());
        let first = about(Vec3::Z, 45.0 + 3.0 * d.one());
        let turn = about(Vec3::new(1.0, 1.0, 0.0).normalize(), 90.0 + 20.0 * d.one());
        (to, unit(turn * first))
    };
    let mut out = Vec::new();
    type Way<'a> = &'a dyn Fn(&mut Dice) -> (Vec3, Quat);
    let mut dice = Dice(0x0fed_cba9_8765_4321);
    let mut add = |name, a: &Shape, b: &Shape, gap: f32, how: Way| {
        let poses = (0..PAIRS)
            .map(|_| {
                let (to, turn) = how(&mut dice);
                let first = place(a, b, to, turn, gap);
                let second = Pose::new(
                    first.at + dice.vec() * 0.0004,
                    turned(first.turn, dice.vec() * 0.0006),
                );
                [first, second]
            })
            .collect();
        out.push(Kind {
            name,
            a: a.clone(),
            b: b.clone(),
            poses,
        });
    };
    add("box on box, flat", &one, &one, -0.003, &flat);
    add("box on ground, flat", &ground, &one, -0.003, &flat);
    add("box on box, tilted", &one, &one, -0.003, &tilted);
    add("box on box, edge on edge", &one, &one, -0.003, &on_edge);
    add("box by box, any way", &one, &one, -0.003, &any);
    add("box by box, apart", &one, &one, 0.05, &any);
    add("hull 8 by hull 8", &h8, &h8, -0.003, &any);
    add("hull 16 by hull 16", &h16, &h16, -0.003, &any);
    add("hull 32 by hull 32", &h32, &h32, -0.003, &any);
    add("prism 64 by prism 64", &h64, &h64, -0.003, &any);
    add("hull 16 by hull 16, apart", &h16, &h16, 0.05, &any);
    add("hull 16 on ground", &ground, &h16, -0.003, &|d| {
        (Vec3::Y, d.turn())
    });
    add("capsule on ground", &ground, &capsule, -0.003, &flat);
    add("capsule by box", &one, &capsule, -0.003, &any);
    add("capsule by hull 16", &h16, &capsule, -0.003, &any);
    add("ball by box", &one, &ball, -0.003, &any);
    add("ball by hull 16", &h16, &ball, -0.003, &any);
    add("capsule by capsule", &capsule, &capsule, -0.003, &any);
    add("ball by capsule", &capsule, &ball, -0.003, &any);
    add("ball by ball", &ball, &ball, -0.003, &any);
    // Box3D has none of these.
    let round = |r: Result<Round, _>| Shape::Round(Arc::new(r.unwrap()));
    let drum = round(Round::cylinder(0.5, 0.5, Pose::IDENTITY));
    let cone = round(Round::cone(0.5, 0.5, Pose::IDENTITY));
    let lying = |d: &mut Dice| {
        (
            Vec3::Y,
            about(Vec3::X, 90.0) * about(Vec3::Y, 180.0 * d.one()),
        )
    };
    add("cylinder on ground, lying", &ground, &drum, -0.003, &lying);
    add("cylinder on ground, up", &ground, &drum, -0.003, &flat);
    add("cylinder on cylinder, lying", &drum, &drum, -0.003, &|d| {
        (
            Vec3::new(1.0, 0.1 * d.one(), 0.3 * d.one()),
            about(Vec3::Y, 180.0 * d.one()),
        )
    });
    add("cylinder by box", &one, &drum, -0.003, &any);
    add("cylinder by cylinder", &drum, &drum, -0.003, &any);
    add("cone by box", &one, &cone, -0.003, &any);
    add("ball by cylinder", &drum, &ball, -0.003, &any);
    out
}

/// Moves `b` along `to` until it is `gap` from `a`, to within a hair.
fn place(a: &Shape, b: &Shape, to: Vec3, turn: Quat, gap: f32) -> Pose {
    let apart = |far: f32| {
        let mut out = LocalManifold::default();
        let pose = Pose::new(to * far, turn);
        convex(a, b, &pose, &mut Cache::Nothing, &mut out);
        out.points().iter().all(|p| p.gap > gap.min(0.0))
    };
    let (mut near, mut far) = (0.0, 100.0);
    for _ in 0..40 {
        let middle = 0.5 * (near + far);
        if apart(middle) {
            far = middle;
        } else {
            near = middle;
        }
    }
    Pose::new(to * (far + gap.max(0.0)), turn)
}

/// Nanoseconds for each pair, best and middle of several runs.
fn measure(mut round: impl FnMut(usize)) -> (f64, f64) {
    let mut times: Vec<f64> = (0..9)
        .map(|_| {
            let (start, mut rounds) = (Instant::now(), 0);
            while start.elapsed().as_micros() < 4000 {
                round(rounds);
                rounds += 1;
            }
            start.elapsed().as_nanos() as f64 / (rounds * PAIRS) as f64
        })
        .collect();
    times.sort_by(f64::total_cmp);
    (times[0], times[times.len() / 2])
}

fn run(only: Option<&str>) {
    println!(
        "{:28}{:>9}{:>8}{:>10}{:>8}   points",
        "", "anew", "", "again", ""
    );
    println!(
        "{:28}{:>9}{:>8}{:>10}{:>8}",
        "ns for each pair", "best", "middle", "best", "middle"
    );
    for kind in kinds() {
        if only.is_some_and(|only| !kind.name.contains(only)) {
            continue;
        }
        let mut caches = vec![Cache::Nothing; PAIRS];
        let mut points = 0;
        let mut round = |i: usize, again: bool| {
            points = 0;
            for (pose, cache) in kind.poses.iter().zip(&mut caches) {
                if !again {
                    *cache = Cache::Nothing;
                }
                let mut out = LocalManifold::default();
                convex(&kind.a, &kind.b, &pose[i & 1], cache, &mut out);
                points += black_box(&out).count;
            }
        };
        let anew = measure(|i| round(i, false));
        let again = measure(|i| round(i, true));
        println!(
            "{:28}{:9.1}{:8.1}{:10.1}{:8.1}{:9.2}",
            kind.name,
            anew.0,
            anew.1,
            again.0,
            again.1,
            points as f64 / PAIRS as f64
        );
    }
}

fn text() -> String {
    let mut out = String::new();
    let three = |v: Vec3| format!("{} {} {}", v.x, v.y, v.z);
    let shape = |s: &Shape| match s {
        Shape::Sphere(s) => format!("ball {} {}", three(s.centre), s.radius),
        Shape::Capsule(c) => format!("capsule {} {} {}", three(c.a), three(c.b), c.radius),
        Shape::Hull(h) => match h.cube {
            Some(half) => format!("box {}", three(half)),
            None => {
                let points: Vec<String> = h.corners.iter().map(|&p| three(p)).collect();
                format!("hull {} {}", points.len(), points.join(" "))
            }
        },
        _ => unreachable!("not in the list"),
    };
    let known = |s: &Shape| !matches!(s, Shape::Round(_));
    for kind in kinds().iter().filter(|k| known(&k.a) && known(&k.b)) {
        let _ = writeln!(out, "kind {}", kind.name.replace(' ', "_"));
        let _ = writeln!(out, "{}\n{}", shape(&kind.a), shape(&kind.b));
        for pose in kind.poses.iter().flatten() {
            let [x, y, z, w] = pose.turn.to_xyzw();
            let _ = writeln!(out, "{} {x} {y} {z} {w}", three(pose.at));
        }
    }
    out
}

/// Every hull in a scene file: how it came out, and how far its points are outside at most.
fn check_hulls(path: &str) {
    let text = std::fs::read_to_string(path).unwrap();
    let (mut hulls, mut worst, mut corners) = (0, 0f32, 0);
    for line in text.lines().filter_map(|l| l.strip_prefix("hull ")) {
        let numbers: Vec<f32> = line.split(' ').map(|n| n.parse().unwrap()).collect();
        let points: Vec<Vec3> = numbers[1..]
            .as_chunks()
            .0
            .iter()
            .map(|&p| Vec3::from_array(p))
            .collect();
        let hull = Hull::of(&points).unwrap_or_else(|e| panic!("{path}: {e}"));
        for plane in &hull.planes {
            worst = points.iter().fold(worst, |m, &p| m.max(plane.distance(p)));
        }
        hulls += 1;
        corners = corners.max(hull.corners.len());
    }
    println!(
        "{path}: {hulls} hulls, at most {corners} corners, points at most {worst:e} m outside"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("write") => std::fs::write(&args[1], text()).unwrap(),
        Some("hulls") => args[1..].iter().for_each(|path| check_hulls(path)),
        only => run(only),
    }
}
