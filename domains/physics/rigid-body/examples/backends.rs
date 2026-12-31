//! The yardstick for what steps a rigid-body world: our two solvers and Rapier get the same scenes
//! through the same door.
//!
//! `backends answers` says how far each is from what mechanics says, less is better. The scenes have
//! answers that can be written down: a fall, a bounce, a slide, a pendulum, a spinning body.
//! `backends time [SCENE] [ROUNDS]` says how long a step takes: best and middle of several rounds, in
//! which the engines take turns. SCENE is a part of a name, or `all`.
//!
//! Steps are a sixtieth of a second long, and all touching surfaces have the same friction and bounce,
//! because the engines differ in how they mix two. What one refuses to do is said as such.

use std::path::Path;
use std::time::Instant;

use rigid_body::body::{BodyArena, BodyDesc, BodyId, BodyKind};
use rigid_body::joints::JointKind;
use rigid_body::settings::Rigid31Settings;
use rigid_body::{PhysicsError, Quat, RigidBackend, Vec3};

#[path = "../tests/rapier/mod.rs"]
mod rapier;

const ENGINES: [(&str, Engine); 3] = [
    ("exact", Engine::Ours(RigidBackend::BuiltinPgs)),
    ("Rapier", Engine::Rapier),
    ("ours", Engine::Ours(RigidBackend::Bodies)),
];

#[derive(Clone, Copy)]
enum Engine {
    Ours(RigidBackend),
    Rapier,
}

/// One world, whoever steps it.
enum World {
    Ours(Box<rigid_body::step::World>),
    Rapier(Box<rapier::RapierWorld>),
}

impl World {
    fn arena(&self) -> &BodyArena {
        match self {
            Self::Ours(world) => &world.arena,
            Self::Rapier(world) => &world.arena,
        }
    }

    fn add_body(&mut self, body: &BodyDesc) -> Any<BodyId> {
        match self {
            Self::Ours(world) => world.add_body(body),
            Self::Rapier(world) => world.add_body(body),
        }
    }

    /// All of them in one go, where the engine can.
    fn add_bodies(&mut self, all: &[BodyDesc]) -> Any<()> {
        match self {
            Self::Ours(world) => world.add_bodies(all).map(|_| ()),
            Self::Rapier(world) => all.iter().try_for_each(|b| world.add_body(b).map(|_| ())),
        }
    }

    fn add_joint(&mut self, joint: JointKind) -> Any<()> {
        match self {
            Self::Ours(world) => world.add_joint(joint).map(|_| ()),
            Self::Rapier(world) => world.add_joint(joint),
        }
    }

    fn stop_when_fast(&mut self, body: BodyId) -> Any<()> {
        match self {
            Self::Ours(world) => world.set_body_ccd(body, true),
            Self::Rapier(world) => world.set_body_ccd(body, true),
        }
    }

    fn is_body_sleeping(&self, body: BodyId) -> Any<bool> {
        match self {
            Self::Ours(world) => world.is_body_sleeping(body),
            Self::Rapier(world) => world.is_body_sleeping(body),
        }
    }

    fn step(&mut self, dt: f64) -> Any<()> {
        match self {
            Self::Ours(world) => world.step(dt),
            Self::Rapier(world) => world.step(dt),
        }
    }
}

const DT: f64 = 1.0 / 60.0;
const G: f64 = 9.81;
const DOWN: Vec3 = Vec3::new(0.0, -G, 0.0);

type Any<T> = Result<T, PhysicsError>;
/// What was measured, how far off it is, and in what.
type Answers = Any<Vec<(&'static str, f64, &'static str)>>;

fn world(engine: Engine, gravity: Vec3) -> Any<World> {
    let settings = Rigid31Settings::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR")))?;
    Ok(match engine {
        Engine::Ours(backend) => World::Ours(Box::new(rigid_body::step::World::with_backend(
            settings, gravity, backend,
        )?)),
        Engine::Rapier => World::Rapier(Box::new(rapier::RapierWorld::new(settings, gravity)?)),
    })
}

fn with(mut body: BodyDesc, friction: f64, bounce: f64) -> BodyDesc {
    (body.friction, body.restitution) = (friction, bounce);
    body
}

fn run(world: &mut World, seconds: f64, mut look: impl FnMut(&World)) -> Any<()> {
    for _ in 0..(seconds / DT).round() as usize {
        world.step(DT)?;
        look(world);
    }
    Ok(())
}

fn at(world: &World, id: BodyId) -> Vec3 {
    world.arena().get(id).expect("it is there").position
}

fn speed(world: &World, id: BodyId) -> Vec3 {
    world.arena().get(id).expect("it is there").linear_velocity
}

fn point(world: &World, id: BodyId, local: Vec3) -> Vec3 {
    let body = world.arena().get(id).expect("it is there");
    body.transform().transform_point(local)
}

/// Turned about z.
fn about_z(radians: f64) -> Quat {
    Quat::new((0.5 * radians).cos(), 0.0, 0.0, (0.5 * radians).sin())
}

/// Moving and turning energy, and the momentum of turning.
fn moving(world: &World, id: BodyId) -> (f64, Vec3) {
    let body = world.arena().get(id).expect("it is there");
    let BodyKind::Dynamic {
        mass,
        inertia_local: i,
        ..
    } = body.kind
    else {
        return (0.0, Vec3::ZERO);
    };
    let w = body.orientation.inv_rotate_vec3(body.angular_velocity);
    let l = Vec3::new(i.x * w.x, i.y * w.y, i.z * w.z);
    let energy = 0.5 * mass * body.linear_velocity.norm_sq() + 0.5 * w.dot(l);
    (energy, body.orientation.rotate_vec3(l))
}

fn fall(engine: Engine) -> Answers {
    let mut world = world(engine, DOWN)?;
    let ball = world.add_body(&BodyDesc::dynamic_sphere(1.0, 0.5, Vec3::ZERO))?;
    run(&mut world, 2.0, |_| ())?;
    let off = at(&world, ball).y + 0.5 * G * 4.0;
    Ok(vec![("falls for 2 s", off.abs(), "m")])
}

fn bounce(engine: Engine) -> Answers {
    let mut world = world(engine, DOWN)?;
    world.add_body(&with(BodyDesc::static_plane(Vec3::Y, 0.0), 0.5, 0.7))?;
    let ball = BodyDesc::dynamic_sphere(1.0, 0.5, Vec3::new(0.0, 5.5, 0.0));
    let ball = world.add_body(&with(ball, 0.5, 0.7))?;
    let (mut up, mut top) = (false, 0.0_f64);
    run(&mut world, 1.8, |world| {
        up |= speed(world, ball).y > 0.0;
        if up {
            top = top.max(at(world, ball).y - 0.5);
        }
    })?;
    Ok(vec![("bounces to 0.49 of 5 m", (top - 2.45).abs(), "m")])
}

fn slide(engine: Engine) -> Answers {
    let mut world = world(engine, DOWN)?;
    world.add_body(&with(BodyDesc::static_plane(Vec3::Y, 0.0), 0.4, 0.0))?;
    let mut block = BodyDesc::dynamic_box(2.0, Vec3::new(0.5, 0.2, 0.5), Vec3::new(0.0, 0.2, 0.0));
    block.linear_velocity = Vec3::new(4.0, 0.0, 3.0);
    let block = world.add_body(&with(block, 0.4, 0.0))?;
    run(&mut world, 3.0, |_| ())?;
    let way = 25.0 / (2.0 * 0.4 * G);
    let end = at(&world, block);
    let off = (end - Vec3::new(0.8 * way, end.y, 0.6 * way)).norm();
    Ok(vec![("slides to a stop", off, "m")])
}

fn slope(engine: Engine) -> Answers {
    let tilt = 20.0_f64.to_radians();
    let along = Vec3::new(-tilt.cos(), -tilt.sin(), 0.0);
    let up = Vec3::new(-tilt.sin(), tilt.cos(), 0.0);
    let mut answers = Vec::new();
    for (name, part) in [
        ("holds on a slope", 1.1),
        ("slides down a slope", 0.5),
        ("rolls down a slope", 1.0),
    ] {
        let mut world = world(engine, DOWN)?;
        let friction = part * tilt.tan();
        world.add_body(&with(BodyDesc::static_plane(up, 0.0), friction, 0.0))?;
        let rolls = name.starts_with("rolls");
        let mut thing = if rolls {
            BodyDesc::dynamic_sphere(1.0, 0.5, up * 0.5)
        } else {
            BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), up * 0.5)
        };
        thing.orientation = about_z(tilt);
        let id = world.add_body(&with(thing, friction, 0.0))?;
        run(&mut world, 2.0, |_| ())?;
        let pull = G * tilt.sin();
        let gain = match name {
            "holds on a slope" => 0.0,
            "slides down a slope" => pull - friction * G * tilt.cos(),
            _ => pull * 5.0 / 7.0,
        };
        let way = (at(&world, id) - up * 0.5).dot(along);
        answers.push((name, (way - 0.5 * gain * 4.0).abs(), "m"));
    }
    Ok(answers)
}

fn swing(engine: Engine) -> Answers {
    let mut world = world(engine, DOWN)?;
    let small = Vec3::splat(0.1);
    let post = world.add_body(&BodyDesc::static_box(small, Vec3::ZERO))?;
    let arm = Vec3::new(-1.0, 0.0, 0.0);
    let hang = |world: &mut World, z: f64| -> Any<(BodyId, Vec3)> {
        let bob = BodyDesc::dynamic_box(1.0, small, Vec3::new(1.0, 0.0, z));
        Ok((world.add_body(&bob)?, Vec3::new(0.0, 0.0, z)))
    };
    let (ball, ball_at) = hang(&mut world, 1.0)?;
    let (hinge, hinge_at) = hang(&mut world, 2.0)?;
    let (rope, rope_at) = hang(&mut world, 3.0)?;
    let distance = |body_b, anchor, arm, long| JointKind::Distance {
        body_a: post,
        body_b,
        local_anchor_a: anchor,
        local_anchor_b: arm,
        target_distance: long,
    };
    world.add_joint(distance(ball, ball_at, arm, 0.0))?;
    world.add_joint(distance(rope, rope_at, Vec3::ZERO, 1.0))?;
    world.add_joint(JointKind::Hinge {
        body_a: post,
        body_b: hinge,
        local_anchor_a: hinge_at,
        local_anchor_b: arm,
        local_axis_a: Vec3::Z,
        local_axis_b: Vec3::Z,
    })?;
    let mut off = [0.0_f64; 4];
    let mut low = [f64::MAX; 2];
    run(&mut world, 10.0, |world| {
        off[0] = off[0].max((point(world, ball, arm) - ball_at).norm());
        off[1] = off[1].max((point(world, hinge, arm) - hinge_at).norm());
        off[2] = off[2].max((at(world, rope) - rope_at).norm() - 1.0);
        off[3] = off[3].max((at(world, hinge) - hinge_at).z.abs());
        low = [ball, hinge].map(|id| moving(world, id).0 + G * at(world, id).y);
    })?;
    Ok(vec![
        ("ball joint gives", off[0], "m"),
        ("hinge gives", off[1], "m"),
        ("hinge leaves its plane", off[3], "m"),
        ("rope gives", off[2].max(0.0), "m"),
        ("pendulum loses in 10 s", low[0].abs() / G, "of its height"),
        ("hinge loses in 10 s", low[1].abs() / G, "of its height"),
    ])
}

fn tumble(engine: Engine) -> Answers {
    let mut world = world(engine, Vec3::ZERO)?;
    let mut plank = BodyDesc::dynamic_box(1.0, Vec3::new(1.0, 0.3, 0.1), Vec3::ZERO);
    // About the middle axis, which is where it turns over again and again.
    plank.angular_velocity = Vec3::new(0.01, 5.0, 0.01);
    let plank = world.add_body(&plank)?;
    let (energy, momentum) = moving(&world, plank);
    run(&mut world, 10.0, |_| ())?;
    let (after, turned) = moving(&world, plank);
    Ok(vec![
        (
            "tumbling gains or loses",
            (after / energy - 1.0).abs(),
            "of its energy",
        ),
        (
            "tumbling turns its momentum",
            (turned - momentum).norm() / momentum.norm(),
            "of it",
        ),
    ])
}

/// How deep things that lie on each other are in each other, and how far they went from where they lay.
fn stack(engine: Engine, from: Vec3, masses: &[f64], half: f64) -> Any<(f64, f64, bool)> {
    let mut world = world(engine, DOWN)?;
    world.add_body(&with(BodyDesc::static_plane(Vec3::Y, from.y), 0.6, 0.0))?;
    let place = |i: usize| from + Vec3::Y * (half * (2 * i + 1) as f64);
    let mut ids = Vec::new();
    for (i, &mass) in masses.iter().enumerate() {
        let block = BodyDesc::dynamic_box(mass, Vec3::splat(half), place(i));
        ids.push(world.add_body(&with(block, 0.6, 0.0))?);
    }
    run(&mut world, 6.0, |_| ())?;
    let (mut deep, mut off, mut below) = (0.0_f64, 0.0_f64, from.y);
    for (i, &id) in ids.iter().enumerate() {
        let p = at(&world, id);
        deep = deep.max(below - (p.y - half));
        off = off.max((p - place(i)).norm());
        below = p.y + half;
    }
    let sleeps = |id: &BodyId| world.is_body_sleeping(*id).unwrap_or(false);
    Ok((deep, off, ids.iter().all(sleeps)))
}

fn stacks(engine: Engine) -> Answers {
    let mut answers = Vec::new();
    let ten = [1.0; 10];
    let mut say = |names: [&'static str; 2], (deep, off, _): (f64, f64, bool), size: f64| {
        answers.push((names[0], deep / size, "of a box"));
        answers.push((names[1], off / size, "of a box"));
    };
    let near = stack(engine, Vec3::ZERO, &ten, 0.5)?;
    let asleep = near.2;
    say(["ten boxes sink", "ten boxes move"], near, 1.0);
    let names = ["100 kg on 1 kg sinks", "100 kg on 1 kg moves"];
    say(names, stack(engine, Vec3::ZERO, &[1.0, 100.0], 0.5)?, 1.0);
    let names = ["ten boxes of 2 cm sink", "ten boxes of 2 cm move"];
    say(names, stack(engine, Vec3::ZERO, &[0.01; 10], 0.01)?, 0.02);
    let names = ["at 1 km ten sink", "at 1 km ten move"];
    say(
        names,
        stack(engine, Vec3::new(1e3, 0.0, 1e3), &ten, 0.5)?,
        1.0,
    );
    let names = ["at 20 km ten sink", "at 20 km ten move"];
    say(
        names,
        stack(engine, Vec3::new(2e4, 0.0, 2e4), &ten, 0.5)?,
        1.0,
    );
    answers.push(("ten boxes stay awake", f64::from(!asleep), "(1: they do)"));
    Ok(answers)
}

fn flies(engine: Engine, name: &'static str, speed: f64) -> Answers {
    let mut world = world(engine, Vec3::ZERO)?;
    let mut ball = BodyDesc::dynamic_sphere(1.0, 0.05, Vec3::ZERO);
    ball.linear_velocity = Vec3::new(speed, 0.0, 0.0);
    let ball = world.add_body(&ball)?;
    run(&mut world, 1.0, |_| ())?;
    let off = (at(&world, ball).x / speed - 1.0).abs();
    Ok(vec![(name, off, "of the way")])
}

fn fast(engine: Engine) -> Answers {
    flies(engine, "flies at 300 m/s", 300.0)
}

fn very_fast(engine: Engine) -> Answers {
    flies(engine, "flies at 3000 m/s", 3000.0)
}

/// Nothing may go faster than ten kilometres per second here; this ball would after half a second.
fn too_fast(engine: Engine) -> Answers {
    let mut world = world(engine, DOWN)?;
    let mut ball = BodyDesc::dynamic_sphere(1.0, 0.05, Vec3::ZERO);
    ball.linear_velocity = Vec3::new(0.0, -9995.0, 0.0);
    let ball = world.add_body(&ball)?;
    run(&mut world, 1.0, |_| ())?;
    let off = (speed(&world, ball).norm() / 1e4 - 1.0).abs();
    Ok(vec![("falls on at 10 km/s", off, "of the speed")])
}

fn wall(engine: Engine) -> Answers {
    let mut through = 0.0;
    for i in 0..50 {
        let mut world = world(engine, Vec3::ZERO)?;
        let wall = BodyDesc::static_box(Vec3::new(0.01, 2.0, 2.0), Vec3::new(4.0, 0.0, 0.0));
        world.add_body(&wall)?;
        let mut ball = BodyDesc::dynamic_sphere(1.0, 0.05, Vec3::ZERO);
        ball.linear_velocity = Vec3::new(20.0 + 7.0 * f64::from(i), 0.0, 0.0);
        let ball = world.add_body(&ball)?;
        world.stop_when_fast(ball)?;
        run(&mut world, 0.5, |_| ())?;
        through += f64::from(at(&world, ball).x > 4.0);
    }
    Ok(vec![("goes through a thin wall", through, "of 50")])
}

fn collide(engine: Engine) -> Answers {
    let mut world = world(engine, Vec3::ZERO)?;
    let ball = |x: f64, speed: f64| {
        let mut ball = BodyDesc::dynamic_sphere(1.0, 0.5, Vec3::new(x, 0.0, 0.0));
        ball.linear_velocity = Vec3::new(speed, 0.0, 0.0);
        with(ball, 0.0, 1.0)
    };
    let a = world.add_body(&ball(-2.0, 5.0))?;
    let b = world.add_body(&ball(2.0, 0.0))?;
    run(&mut world, 1.0, |_| ())?;
    let off = speed(&world, a).norm() + (speed(&world, b) - Vec3::new(5.0, 0.0, 0.0)).norm();
    Ok(vec![(
        "one ball stops, one goes",
        off / 5.0,
        "of the speed",
    )])
}

/// A level floor of small triangles.
fn floor(cells: usize, size: f64) -> BodyDesc {
    let place = |i: usize| (i as f64 / cells as f64 - 0.5) * size;
    let side = cells + 1;
    let corners = (0..side * side).map(|i| Vec3::new(place(i % side), 0.0, place(i / side)));
    let mut triangles = Vec::new();
    for i in 0..cells * cells {
        let first = (i / cells * side + i % cells) as u32;
        let next = first + side as u32;
        triangles.push([first, next, next + 1]);
        triangles.push([first, next + 1, first + 1]);
    }
    BodyDesc::static_trimesh(corners.collect(), triangles, Vec3::ZERO)
}

fn mesh(engine: Engine) -> Answers {
    let mut world = world(engine, DOWN)?;
    world.add_body(&with(floor(64, 40.0), 0.3, 0.0))?;
    let mut ids = Vec::new();
    for (z, box_too) in [(-3.0, false), (3.0, true)] {
        let start = Vec3::new(-15.0, 0.3, z);
        let mut thing = if box_too {
            BodyDesc::dynamic_box(1.0, Vec3::splat(0.3), start)
        } else {
            BodyDesc::dynamic_sphere(1.0, 0.3, start)
        };
        thing.linear_velocity = Vec3::new(6.0, 0.0, 0.0);
        ids.push(world.add_body(&with(thing, 0.3, 0.0))?);
    }
    let mut jump = [0.0_f64; 2];
    run(&mut world, 3.0, |world| {
        for (jump, &id) in jump.iter_mut().zip(&ids) {
            *jump = jump.max((at(world, id).y - 0.3).abs());
        }
    })?;
    // What rolls keeps 5/7 of its speed once it no longer slides.
    let slides = 2.0 / 7.0 * 6.0 / (0.3 * G);
    let rolled = 0.5 * (1.0 + 5.0 / 7.0) * 6.0 * slides + 30.0 / 7.0 * (3.0 - slides);
    let slid = 36.0 / (2.0 * 0.3 * G);
    let off = [rolled, slid].map(|way| Vec3::new(way - 15.0, 0.0, 0.0));
    let flat = |i: usize| {
        let p = at(&world, ids[i]);
        (Vec3::new(p.x, 0.0, p.z + [3.0, -3.0][i]) - off[i]).norm()
    };
    Ok(vec![
        ("a ball jumps on triangles", jump[0], "m"),
        ("a box jumps on triangles", jump[1], "m"),
        ("a ball rolls on triangles", flat(0), "m"),
        ("a box slides on triangles", flat(1), "m"),
    ])
}

/// Points all over a ball, in no order.
fn round(points: usize, radius: f64) -> Vec<Vec3> {
    let turn = std::f64::consts::PI * (3.0 - 5.0_f64.sqrt());
    (0..points)
        .map(|i| {
            let y = 1.0 - (2 * i + 1) as f64 / points as f64;
            let (side, a) = ((1.0 - y * y).sqrt(), turn * i as f64);
            Vec3::new(a.cos() * side, y, a.sin() * side) * radius
        })
        .collect()
}

fn hulls(engine: Engine) -> Answers {
    let mut answers = Vec::new();
    for (name, points) in [
        ("a hull of 60 corners rests", 60),
        ("of 1000 corners rests", 1000),
    ] {
        let mut world = world(engine, DOWN)?;
        world.add_body(&with(BodyDesc::static_plane(Vec3::Y, 0.0), 0.6, 0.0))?;
        let stone = BodyDesc::dynamic_convex_hull(1.0, round(points, 0.5), Vec3::Y * 0.6);
        let stone = world.add_body(&with(stone, 0.6, 0.0))?;
        run(&mut world, 5.0, |_| ())?;
        let lowest = round(points, 0.5)
            .into_iter()
            .map(|p| point(&world, stone, p).y);
        answers.push((
            name,
            lowest.fold(f64::MAX, f64::min).abs(),
            "m off the floor",
        ));
    }
    Ok(answers)
}

fn answers() {
    let mut table: Vec<(String, Vec<String>)> = Vec::new();
    type Part = (&'static str, fn(Engine) -> Answers);
    let parts: [Part; 13] = [
        ("fall", fall),
        ("bounce", bounce),
        ("slide", slide),
        ("slope", slope),
        ("swing", swing),
        ("tumble", tumble),
        ("stacks", stacks),
        ("fast", fast),
        ("very fast", very_fast),
        ("too fast", too_fast),
        ("wall", wall),
        ("collide", collide),
        ("hulls", hulls),
    ];
    let mesh: [Part; 1] = [("mesh", mesh)];
    for (part, ask) in parts.into_iter().chain(mesh) {
        for (i, (_, engine)) in ENGINES.into_iter().enumerate() {
            let said = match ask(engine) {
                Ok(said) => said
                    .into_iter()
                    .map(|(what, off, unit)| (format!("{what:28} {unit:15}"), format!("{off:.1e}")))
                    .collect(),
                Err(error) => vec![(format!("{part}: {error}"), "refuses".into())],
            };
            for (what, off) in said {
                let row = match table.iter().position(|(name, _)| *name == what) {
                    Some(row) => row,
                    None => {
                        table.push((what, vec!["-".to_string(); ENGINES.len()]));
                        table.len() - 1
                    }
                };
                table[row].1[i] = off;
            }
        }
    }
    println!(
        "{:44} {}",
        "how far off",
        ENGINES.map(|e| format!("{:>10}", e.0)).join(" ")
    );
    for (what, said) in table {
        let said: Vec<String> = said.iter().map(|s| format!("{s:>10}")).collect();
        println!("{what:44} {}", said.join(" "));
    }
}

/// So many boxes in stacks of ten, a little apart, that fall on each other and then lie still.
fn boxes(world: &mut World, many: usize) -> Any<()> {
    world.add_body(&with(BodyDesc::static_plane(Vec3::Y, 0.0), 0.6, 0.0))?;
    stacked(many).try_for_each(|block| world.add_body(&block).map(|_| ()))
}

/// The same, all added in one go.
fn boxes_at_once(world: &mut World, many: usize) -> Any<()> {
    world.add_body(&with(BodyDesc::static_plane(Vec3::Y, 0.0), 0.6, 0.0))?;
    world.add_bodies(&stacked(many).collect::<Vec<_>>())
}

fn stacked(many: usize) -> impl Iterator<Item = BodyDesc> {
    let side = (many as f64 / 10.0).sqrt().ceil() as usize;
    (0..many).map(move |i| {
        let (stack, layer) = (i / 10, i % 10);
        let place = |i: usize| 2.0 * (i as f64 - 0.5 * side as f64);
        let y = 0.52 + 1.02 * layer as f64;
        let middle = Vec3::new(place(stack % side), y, place(stack / side));
        with(
            BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), middle),
            0.6,
            0.0,
        )
    })
}

/// Boxes, balls, capsules and stones that fall into a heap on a floor of triangles.
fn heap(world: &mut World, many: usize) -> Any<()> {
    world.add_body(&with(floor(32, 60.0), 0.6, 0.0))?;
    for i in 0..many {
        let (x, y, z) = (i % 8, i / 64, i / 8 % 8);
        let shift = 0.13 * ((i * 7) % 5) as f64;
        let middle = Vec3::new(
            1.1 * x as f64 + shift,
            1.0 + 1.2 * y as f64,
            1.1 * z as f64 - shift,
        );
        let body = match i % 4 {
            0 => BodyDesc::dynamic_box(1.0, Vec3::new(0.5, 0.3, 0.4), middle),
            1 => BodyDesc::dynamic_sphere(1.0, 0.4, middle),
            2 => BodyDesc::dynamic_capsule(1.0, 0.3, 0.25, middle),
            _ => BodyDesc::dynamic_convex_hull(1.0, round(20, 0.45), middle),
        };
        world.add_body(&with(body, 0.6, 0.0))?;
    }
    Ok(())
}

/// Stones of a thousand corners each.
fn stones(world: &mut World, many: usize) -> Any<()> {
    heap_of_stones(world, many, 1000)
}

/// The same with four times as many.
fn fine_stones(world: &mut World, many: usize) -> Any<()> {
    heap_of_stones(world, many, 4096)
}

fn heap_of_stones(world: &mut World, many: usize, corners: usize) -> Any<()> {
    world.add_body(&with(BodyDesc::static_plane(Vec3::Y, 0.0), 0.6, 0.0))?;
    let shape = round(corners, 0.45);
    for i in 0..many {
        let (x, y, z) = (i % 5, i / 25, i / 5 % 5);
        let middle = Vec3::new(1.1 * x as f64, 1.0 + 1.1 * y as f64, 1.1 * z as f64);
        let stone = BodyDesc::dynamic_convex_hull(1.0, shape.clone(), middle);
        world.add_body(&with(stone, 0.6, 0.0))?;
    }
    Ok(())
}

/// Chains of twenty links that hang from nothing that moves.
fn chains(world: &mut World, many: usize) -> Any<()> {
    for chain in 0..many / 20 {
        let z = chain as f64;
        let mut last = world.add_body(&BodyDesc::static_box(
            Vec3::splat(0.05),
            Vec3::new(0.0, 0.0, z),
        ))?;
        for link in 0..20 {
            let half = Vec3::new(0.2, 0.05, 0.05);
            let middle = Vec3::new(0.25 + 0.5 * f64::from(link), 0.0, z);
            let next = world.add_body(&BodyDesc::dynamic_box(1.0, half, middle))?;
            let arm = Vec3::new(0.25, 0.0, 0.0);
            world.add_joint(JointKind::Distance {
                body_a: last,
                body_b: next,
                local_anchor_a: if link == 0 { Vec3::ZERO } else { arm },
                local_anchor_b: -arm,
                target_distance: 0.0,
            })?;
            last = next;
        }
    }
    Ok(())
}

fn time(only: &str, rounds: usize) {
    type Scene = (&'static str, usize, usize, fn(&mut World, usize) -> Any<()>);
    let scenes: [Scene; 10] = [
        ("one box", 1, 600, boxes),
        ("boxes", 100, 300, boxes),
        ("boxes", 1000, 180, boxes),
        ("boxes", 4000, 60, boxes),
        ("boxes, at once", 1000, 180, boxes_at_once),
        ("boxes, at once", 4000, 60, boxes_at_once),
        ("heap", 1000, 240, heap),
        ("chains", 1000, 240, chains),
        ("stones", 100, 240, stones),
        ("fine stones", 100, 240, fine_stones),
    ];
    println!(
        "scene          bodies  steps  engine      build ms   and first step    a step, us: best   middle"
    );
    for (name, many, steps, fill) in scenes {
        if only != "all" && !format!("{name} {many}").contains(only) {
            continue;
        }
        let mut took = vec![Vec::new(); ENGINES.len()];
        let mut refused = vec![None; ENGINES.len()];
        for round in 0..rounds {
            for turn in 0..ENGINES.len() {
                let i = (turn + round) % ENGINES.len();
                // The exact one is the judge of answers and not of time; it takes seconds for a heap.
                if refused[i].is_some() || i == 0 && many > 100 {
                    continue;
                }
                let once = || -> Any<[f64; 3]> {
                    let mut world = world(ENGINES[i].1, DOWN)?;
                    let begun = Instant::now();
                    fill(&mut world, many)?;
                    let built = begun.elapsed().as_secs_f64() * 1e3;
                    let begun = Instant::now();
                    world.step(DT)?;
                    let first = built + begun.elapsed().as_secs_f64() * 1e3;
                    for _ in 1..steps {
                        world.step(DT)?;
                    }
                    let each = begun.elapsed().as_secs_f64() * 1e6 / steps as f64;
                    Ok([built, each, first])
                };
                match once() {
                    Ok(one) => took[i].push(one),
                    Err(error) => refused[i] = Some(error.to_string()),
                }
            }
        }
        for (i, (engine, _)) in ENGINES.into_iter().enumerate() {
            if let Some(why) = &refused[i] {
                println!("{name:14} {many:6} {steps:6}  {engine:10} refuses: {why}");
            }
            let mut steps_took: Vec<f64> = took[i].iter().map(|t| t[1]).collect();
            let mut built: Vec<f64> = took[i].iter().map(|t| t[0]).collect();
            if steps_took.is_empty() {
                continue;
            }
            let mut first: Vec<f64> = took[i].iter().map(|t| t[2]).collect();
            for all in [&mut steps_took, &mut built, &mut first] {
                all.sort_by(f64::total_cmp);
            }
            let half = steps_took.len() / 2;
            println!(
                "{name:14} {many:6} {steps:6}  {engine:10} {:8.2} {:16.2} {:19.1} {:8.1}",
                built[0], first[0], steps_took[0], steps_took[half]
            );
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str);
    match arg(0) {
        Some("answers") => answers(),
        Some("time") => time(
            arg(1).unwrap_or("all"),
            arg(2).and_then(|n| n.parse().ok()).unwrap_or(5),
        ),
        _ => eprintln!("backends answers | time [SCENE] [ROUNDS]"),
    }
}
