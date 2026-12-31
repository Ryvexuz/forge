//! How long it takes to find what is near what.
//!
//!   search_bench <part…>       pairs, rays, ground, distance or sweep; all of them without a name
//!   search_bench write <file>  the same bodies, rays and pairs of shapes for other engines
//!   search_bench replay <scene> <poses>
//!                              pairs, while boxes move as they did in a scene of game-physics. The poses
//!                              come from parity_bodies; make it write every step, with a 1 at the end of
//!                              the first line of the scene
//!
//! Ten thousand bodies fall through a town of a hundred thousand that stand. They push nothing, so
//! that every engine is asked exactly the same.

use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use bodies::body::{Body, Kind};
use bodies::broad::Broad;
use bodies::collider::Collider;
use bodies::distance::{Cloud, distance};
use bodies::hull::Hull;
use bodies::manifold::Cache;
use bodies::math::{self, Aabb, Pose, Quat, Vec3};
use bodies::query::{Ray, Space};
use bodies::shape::{Capsule, Shape, Sphere};
use bodies::surface::Mesh;
use bodies::sweep::{Sweep, time_of_impact};
use bodies::team::{Marks, together};
use bodies::tuning::{BOX_MARGIN, BOX_MARGIN_PART};
use threads::Pool;

type Any<T> = Result<T, Box<dyn std::error::Error>>;

const STANDING: usize = 100_000;
const FALLING: usize = 10_000;
const RAYS: usize = 20_000;
const PAIRS: usize = 2_000;
/// So many moments of each pair of shapes, a sixtieth of a second apart.
const MOMENTS: usize = 8;
const SWEEPS: usize = 4_000;
const STEPS: usize = 120;
const STEP: f32 = 1.0 / 60.0;
/// The ground for rays has so many squares along each side.
const SQUARES: usize = 256;
const ROUNDS: usize = 7;

/// Xorshift, so that the numbers are the same everywhere.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 32) as u32
    }

    fn below(&mut self, end: usize) -> usize {
        self.next() as usize % end
    }

    fn range(&mut self, from: f32, to: f32) -> f32 {
        from + (to - from) * (self.next() >> 8) as f32 / 16_777_216.0
    }

    fn vec(&mut self, size: f32) -> Vec3 {
        Vec3::new(
            self.range(-size, size),
            self.range(-size, size),
            self.range(-size, size),
        )
    }

    fn way(&mut self) -> Vec3 {
        loop {
            let v = self.vec(1.0);
            let long = v.length();
            if (0.1..1.0).contains(&long) {
                return v / long;
            }
        }
    }

    fn turn(&mut self) -> Quat {
        let axis = self.way();
        spun(Quat::IDENTITY, axis * self.range(0.0, 3.0))
    }
}

/// `turn` after it went on by `by`, axis times angle, the angle below a half turn.
fn spun(turn: Quat, by: Vec3) -> Quat {
    let half = by * 0.5;
    let (x, y, z, w) = (half.x, half.y, half.z, 1.0);
    (Quat::from_xyzw([x, y, z, w]).normalize() * turn).normalize()
}

/// The points that a shape is made of, and how far it reaches beyond them. One is a sphere, two are a
/// capsule, and eight with no two alike in all signs are a box.
struct Points {
    at: Vec<Vec3>,
    radius: f32,
    cube: bool,
}

struct Placed {
    shape: usize,
    pose: Pose,
}

struct Falling {
    placed: Placed,
    velocity: Vec3,
}

struct Apart {
    shapes: [usize; 2],
    /// The second one as the first one sees it.
    poses: [Pose; MOMENTS],
}

struct Swept {
    shapes: [usize; 2],
    from: [Pose; 2],
    to: [Pose; 2],
}

struct Input {
    points: Vec<Points>,
    shapes: Vec<Shape>,
    standing: Vec<Placed>,
    falling: Vec<Falling>,
    rays: Vec<(Vec3, Vec3)>,
    apart: Vec<Apart>,
    swept: Vec<Swept>,
    ground: (Vec<Vec3>, Vec<[u32; 3]>),
    over_ground: Vec<(Vec3, Vec3)>,
}

fn shape(points: &Points) -> Any<Shape> {
    let at = &points.at;
    Ok(match at.len() {
        1 => Shape::Sphere(Sphere {
            centre: at[0],
            radius: points.radius,
        }),
        2 => Shape::Capsule(Capsule {
            a: at[0],
            b: at[1],
            radius: points.radius,
        }),
        _ if points.cube => Shape::Hull(Arc::new(Hull::cube(at[7])?)),
        _ => Shape::Hull(Arc::new(Hull::of(at)?)),
    })
}

fn input() -> Any<Input> {
    let dice = &mut Dice(0x2545_f491_4f6c_dd1d);
    let mut points = Vec::new();
    for i in 0..32 {
        let size = dice.range(0.2, 0.7);
        points.push(match i % 4 {
            0 => Points {
                at: vec![Vec3::ZERO],
                radius: size,
                cube: false,
            },
            1 => {
                let end = Vec3::Y * size;
                Points {
                    at: vec![-end, end],
                    radius: 0.6 * size,
                    cube: false,
                }
            }
            2 => {
                let half = Vec3::new(size, dice.range(0.2, 0.7), dice.range(0.2, 0.7));
                let at = (0..8).map(|i| {
                    let side = |bit: usize| if i >> bit & 1 == 1 { 1.0 } else { -1.0 };
                    half * Vec3::new(side(0), side(1), side(2))
                });
                Points {
                    at: at.collect(),
                    radius: 0.0,
                    cube: true,
                }
            }
            _ => Points {
                at: (0..8 + 2 * (i / 4)).map(|_| dice.way() * size).collect(),
                radius: 0.0,
                cube: false,
            },
        });
    }
    let shapes = points.iter().map(shape).collect::<Any<Vec<_>>>()?;
    let count = points.len();
    let place = |dice: &mut Dice, half: f32, low: f32, high: f32| Placed {
        shape: dice.below(count),
        pose: Pose::new(
            Vec3::new(
                dice.range(-half, half),
                dice.range(low, high),
                dice.range(-half, half),
            ),
            dice.turn(),
        ),
    };
    let standing = (0..STANDING)
        .map(|_| place(dice, 200.0, 0.0, 12.0))
        .collect();
    let falling = (0..FALLING)
        .map(|_| Falling {
            placed: place(dice, 50.0, 5.0, 35.0),
            velocity: dice.vec(5.0),
        })
        .collect();
    let rays = (0..RAYS)
        .map(|_| {
            let from = Vec3::new(
                dice.range(-150.0, 150.0),
                dice.range(0.0, 20.0),
                dice.range(-150.0, 150.0),
            );
            (from, dice.way() * 100.0)
        })
        .collect();
    let apart = (0..PAIRS)
        .map(|_| {
            // From just in each other to a few steps away from it.
            let mut pose = Pose::new(dice.way() * dice.range(0.8, 2.2), dice.turn());
            let (velocity, spin) = (dice.vec(3.0), dice.vec(3.0));
            Apart {
                shapes: [dice.below(count), dice.below(count)],
                poses: std::array::from_fn(|_| {
                    let now = pose;
                    pose = Pose::new(pose.at + velocity * STEP, spun(pose.turn, spin * STEP));
                    now
                }),
            }
        })
        .collect();
    let swept = (0..SWEEPS)
        .map(|_| {
            // Shot at each other, so that about half of them meet.
            let from = [
                Pose::new(dice.way() * dice.range(1.5, 4.0), dice.turn()),
                Pose::new(dice.vec(0.5), dice.turn()),
            ];
            let aim = dice.vec(0.8) - from[0].at;
            let to = [
                Pose::new(
                    from[0].at + aim * dice.range(0.5, 2.0),
                    spun(from[0].turn, dice.vec(1.0)),
                ),
                Pose::new(
                    from[1].at + dice.vec(0.3),
                    spun(from[1].turn, dice.vec(0.3)),
                ),
            ];
            Swept {
                shapes: [dice.below(count), dice.below(count)],
                from,
                to,
            }
        })
        .collect();
    let side = SQUARES + 1;
    let corners = (0..side * side)
        .map(|i| {
            let (x, z) = ((i % side) as f32, (i / side) as f32);
            Vec3::new(x, dice.range(0.0, 1.5), z)
        })
        .collect();
    let triangles = (0..SQUARES * SQUARES)
        .flat_map(|i| {
            let first = (i / SQUARES * side + i % SQUARES) as u32;
            let next = first + side as u32;
            [[first, next, first + 1], [first + 1, next, next + 1]]
        })
        .collect();
    let over_ground = (0..RAYS)
        .map(|_| {
            let inside = 10.0..SQUARES as f32 - 10.0;
            let from = Vec3::new(
                dice.range(inside.start, inside.end),
                dice.range(2.0, 20.0),
                dice.range(inside.start, inside.end),
            );
            let mut way = dice.way();
            way.y = -way.y.abs();
            (from, way * 100.0)
        })
        .collect();
    Ok(Input {
        points,
        shapes,
        standing,
        falling,
        rays,
        apart,
        swept,
        ground: (corners, triangles),
        over_ground,
    })
}

/// Little-endian words of four bytes, lists with their length before them.
fn write(input: &Input, file: &str) -> Any<()> {
    struct Out(Vec<u8>);
    impl Out {
        fn count(&mut self, n: usize) {
            self.0.extend((n as u32).to_le_bytes());
        }
        fn vec(&mut self, v: Vec3) {
            for x in v.to_array() {
                self.0.extend(x.to_le_bytes());
            }
        }
        fn pose(&mut self, pose: &Pose) {
            self.vec(pose.at);
            let q = pose.turn;
            for x in [q.x, q.y, q.z, q.w] {
                self.0.extend(x.to_le_bytes());
            }
        }
    }
    let mut out = Out(Vec::new());
    out.count(input.points.len());
    for points in &input.points {
        out.count(points.at.len());
        out.count(usize::from(points.cube));
        out.0.extend(points.radius.to_le_bytes());
        points.at.iter().for_each(|&p| out.vec(p));
    }
    out.count(input.standing.len());
    for placed in &input.standing {
        out.count(placed.shape);
        out.pose(&placed.pose);
    }
    out.count(input.falling.len());
    for falling in &input.falling {
        out.count(falling.placed.shape);
        out.pose(&falling.placed.pose);
        out.vec(falling.velocity);
    }
    for rays in [&input.rays, &input.over_ground] {
        out.count(rays.len());
        for &(from, way) in rays {
            out.vec(from);
            out.vec(way);
        }
    }
    out.count(input.apart.len());
    out.count(MOMENTS);
    for apart in &input.apart {
        apart.shapes.iter().for_each(|&shape| out.count(shape));
        apart.poses.iter().for_each(|pose| out.pose(pose));
    }
    out.count(input.swept.len());
    for swept in &input.swept {
        swept.shapes.iter().for_each(|&shape| out.count(shape));
        swept.from.iter().chain(&swept.to).for_each(|p| out.pose(p));
    }
    out.count(input.ground.0.len());
    input.ground.0.iter().for_each(|&p| out.vec(p));
    out.count(input.ground.1.len());
    for corners in &input.ground.1 {
        corners
            .iter()
            .for_each(|&corner| out.count(corner as usize));
    }
    std::fs::write(file, out.0)?;
    Ok(())
}

#[derive(Default)]
struct Town {
    bodies: Vec<Body>,
    colliders: Vec<Collider>,
    broad: Broad,
}

fn around(shape: &Shape, pose: &Pose) -> (Aabb, f32) {
    let own = shape.bounds();
    let half = (own.max - own.min) * 0.5;
    let margin = BOX_MARGIN.min(BOX_MARGIN_PART * half.x.max(half.y).max(half.z));
    let tight = match shape {
        Shape::Hull(hull) => {
            let mut points = hull.corners.iter().map(|&p| pose.point(p));
            let first = points.next().unwrap_or(pose.at);
            points.fold(
                Aabb {
                    min: first,
                    max: first,
                },
                |area, p| Aabb {
                    min: area.min.min(p),
                    max: area.max.max(p),
                },
            )
        }
        Shape::Capsule(c) => {
            let (a, b) = (pose.point(c.a), pose.point(c.b));
            Aabb {
                min: a.min(b) - Vec3::splat(c.radius),
                max: a.max(b) + Vec3::splat(c.radius),
            }
        }
        _ => math::boxed(own, pose),
    };
    (tight, margin)
}

fn fill(input: &Input) -> Town {
    let mut space = Town::default();
    let standing = input.standing.iter().map(|placed| (Kind::Static, placed));
    let falling = (input.falling.iter()).map(|falling| (Kind::Dynamic, &falling.placed));
    for (kind, placed) in standing.chain(falling) {
        space.add(kind, &input.shapes[placed.shape], placed.pose);
    }
    space
}

impl Town {
    fn add(&mut self, kind: Kind, shape: &Shape, pose: Pose) {
        let index = self.bodies.len() as u32;
        let (tight, margin) = around(shape, &pose);
        let fat = tight.expand(margin);
        self.bodies.push(Body {
            kind,
            flags: 0,
            generation: 0,
            awake: index,
            island: bodies::NONE,
            pose,
            centre: pose.at,
            local_centre: Vec3::ZERO,
            velocity: Vec3::ZERO,
            spin: Vec3::ZERO,
            force: Vec3::ZERO,
            torque: Vec3::ZERO,
            inverse_mass: 1.0,
            local_inertia: Default::default(),
            local_inverse_inertia: Default::default(),
            inverse_inertia: Default::default(),
            gravity_scale: 1.0,
            linear_damping: 0.0,
            angular_damping: 0.0,
            last_centre: pose.at,
            last_turn: pose.turn,
            inner: 0.1,
            roam: 0.0,
            outer: 1.0,
            sleep_speed: 0.05,
            sleep_after: 0.5,
            still: 0.0,
            colliders: vec![index],
            contacts: Vec::new(),
            joints: Vec::new(),
            user: 0,
            axle: Default::default(),
            whole_turns: 0,
        });
        self.colliders.push(Collider {
            mass: shape.mass(1000.0),
            shape: shape.clone(),
            material: Default::default(),
            materials: Vec::new(),
            filter: Default::default(),
            body: index,
            generation: 0,
            sensor: false,
            leaf: self.broad.insert(kind, fat, index),
            fat,
            margin,
            user: 0,
        });
    }

    fn space(&self) -> Space<'_> {
        Space {
            colliders: &self.colliders,
            bodies: &self.bodies,
            broad: &self.broad,
        }
    }
}

/// Best and middle of what several rounds took, each divided by `by`.
fn best_and_middle(mut times: Vec<f64>, by: f64) -> String {
    times.sort_by(f64::total_cmp);
    let (best, middle) = (times[0] / by, times[times.len() / 2] / by);
    format!("best {best:.3} middle {middle:.3}")
}

fn rounds(mut work: impl FnMut()) -> Vec<f64> {
    (0..ROUNDS)
        .map(|_| {
            let begun = Instant::now();
            work();
            begun.elapsed().as_secs_f64()
        })
        .collect()
}

fn pool(threads: usize) -> Pool {
    if threads > 1 {
        Pool::new(threads)
    } else {
        Pool::one()
    }
}

/// Finds the new pairs, wanted or not, and says how many they are and how many seconds that and the trees
/// took. In a step of the world the threads are together already, and one of them builds the trees while
/// the others look at contacts.
fn find(broad: &mut Broad, pool: &Pool, wanted: bool) -> (usize, [f64; 2]) {
    let (count, pairs) = together(pool, true, &mut Marks::default(), |team| {
        // Until all have come, or no longer than a thread takes to wake up.
        let (come, begun) = (AtomicUsize::new(0), Instant::now());
        team.each(team.size(), |_| {
            come.fetch_add(1, Relaxed);
            while come.load(Relaxed) < pool.size() && begun.elapsed().as_micros() < 200 {
                std::hint::spin_loop();
            }
        });
        let begun = Instant::now();
        let count = broad.pairs(team, |_, _| wanted).len();
        (count, begun.elapsed().as_secs_f64())
    });
    let begun = Instant::now();
    broad.renew(|_| ());
    (count, [pairs, begun.elapsed().as_secs_f64()])
}

/// As a world does with each pair it makes a contact of: they are not found again.
fn tie(broad: &mut Broad, tied: &mut Vec<(u32, u32)>) {
    for i in 0..broad.found().len() {
        let (a, b) = broad.found()[i];
        broad.tie([a, b]);
        tied.push((a, b));
    }
}

fn pairs(input: &Input) {
    for threads in [1, 6] {
        let pool = pool(threads);
        let mut space = fill(input);
        let begun = Instant::now();
        let (first, _) = find(&mut space.broad, &pool, true);
        let mut tied = Vec::new();
        tie(&mut space.broad, &mut tied);
        let first_ms = begun.elapsed().as_secs_f64() * 1e3;
        let mut speeds: Vec<Vec3> = input.falling.iter().map(|f| f.velocity).collect();
        let (mut found, mut left) = (0, 0);
        let mut boxes = Vec::new();
        let mut parts = [const { Vec::new() }; 4];
        for _ in 0..STEPS {
            boxes.clear();
            for (body, speed) in space.bodies[STANDING..].iter_mut().zip(&mut speeds) {
                speed.y -= 10.0 * STEP;
                body.pose.at += *speed * STEP;
                let collider = &mut space.colliders[body.colliders[0] as usize];
                boxes.extend(collider_left(collider, &body.pose));
            }
            left += boxes.len();
            let begun = Instant::now();
            (space.broad).set_all(&boxes);
            let set = begun.elapsed();
            let (new, [mut pairs, trees]) = find(&mut space.broad, &pool, true);
            let begun = Instant::now();
            tie(&mut space.broad, &mut tied);
            pairs += begun.elapsed().as_secs_f64();
            found += new;
            let set = set.as_secs_f64();
            parts[0].push(set);
            parts[1].push(pairs);
            parts[2].push(trees);
            parts[3].push(set + pairs + trees);
            // Those that part are none any more. In a world the contacts notice that.
            tied.retain(|&(a, b)| {
                let [one, two] = [a, b].map(|c| space.colliders[c as usize].fat);
                let near = one.overlaps(two);
                if !near {
                    space.broad.untie([a, b]);
                }
                near
            });
        }
        let [set, pairs, trees, all] = parts.map(|times| best_and_middle(times, 1e-3));
        println!(
            "pairs, {threads} threads: first {first_ms:.2} ms ({first} pairs); a step {all} ms \
             (boxes {set}, pairs {pairs}, trees {trees}); {} left their box and {} pairs in a step",
            left / STEPS,
            found / STEPS
        );
    }
}

fn rays(input: &Input) {
    let mut space = fill(input);
    find(&mut space.broad, &Pool::one(), false);
    // As in a game that asks for some in each step while a few of those that stand are moved.
    let mut took = Vec::new();
    while !space.broad.is_quick_for_rays() {
        for &(from, way) in &input.rays[..1000] {
            black_box(space.space().ray(from, way, 1.0, |_, _| true));
        }
        for i in 0..10 {
            let collider = &mut space.colliders[(took.len() * 10 + i) * 7 % STANDING];
            (space.broad).set(collider.leaf, collider.fat);
        }
        let start = Instant::now();
        find(&mut space.broad, &Pool::one(), false);
        took.push(start.elapsed().as_secs_f64() * 1e3);
    }
    let steps = took.len();
    took.sort_by(f64::total_cmp);
    println!(
        "getting ready for rays: {steps} steps, the longest {:.3} ms, then {:.3} and {:.3}",
        took[steps - 1],
        took[steps - 2],
        took[steps - 3]
    );
    let space = space.space();
    let mut hits = 0;
    let mut far = 0.0;
    let times = rounds(|| {
        (hits, far) = (0, 0.0);
        for &(from, way) in &input.rays {
            if let Some(found) = space.ray(from, way, 1.0, |_, _| true) {
                hits += 1;
                far += f64::from(found.hit.part);
            }
        }
    });
    let ns = best_and_middle(times, RAYS as f64 * 1e-9);
    println!("rays, nearest: {ns} ns; {hits} hit, sum of parts {far:.3}");
    let mut met = 0;
    let times = rounds(|| {
        met = (input.rays.iter())
            .filter(|&&(from, way)| space.ray_meets(from, way, 1.0, |_, _| true))
            .count();
    });
    let ns = best_and_middle(times, RAYS as f64 * 1e-9);
    println!("rays, any: {ns} ns; {met} hit");
    let mut many: Vec<Ray> = (input.rays.iter())
        .map(|&(from, way)| Ray::new(from, way, 1.0))
        .collect();
    for threads in [1, 6] {
        let pool = pool(threads);
        let times = rounds(|| space.rays(&pool, &mut many, |_, _| true));
        let ns = best_and_middle(times, RAYS as f64 * 1e-9);
        let hits = many.iter().flat_map(|ray| ray.found);
        let far: f64 = hits.map(|found| f64::from(found.hit.part)).sum();
        println!("many rays, {threads} threads: {ns} ns; sum of parts {far:.3}");
    }
}

fn ground(input: &Input) -> Any<()> {
    let (corners, triangles) = &input.ground;
    let mesh = Shape::Mesh {
        mesh: Arc::new(Mesh::new(corners, triangles)?),
        scale: Vec3::ONE,
    };
    let (mut hits, mut far) = (0, 0.0);
    let times = rounds(|| {
        (hits, far) = (0, 0.0);
        for &(from, way) in &input.over_ground {
            if let Some(hit) = mesh.ray(from, way, 1.0) {
                hits += 1;
                far += f64::from(hit.part);
            }
        }
    });
    let ns = best_and_middle(times, RAYS as f64 * 1e-9);
    println!("rays on a mesh: {ns} ns; {hits} hit, sum of parts {far:.3}");
    Ok(())
}

fn kind(points: &Points) -> &'static str {
    match points.at.len() {
        1 => "sphere",
        2 => "capsule",
        _ if points.cube => "box",
        _ => "hull",
    }
}

fn distances(input: &Input) {
    let clouds: Vec<Cloud> = input.shapes.iter().filter_map(Cloud::of).collect();
    for name in ["all", "box", "hull"] {
        let some: Vec<&Apart> = (input.apart.iter())
            .filter(|apart| {
                let own = |i: usize| kind(&input.points[apart.shapes[i]]) == name;
                name == "all" || own(0) && own(1)
            })
            .collect();
        let count = (some.len() * MOMENTS) as f64;
        for warm in [false, true] {
            let mut sum = 0.0;
            let times = rounds(|| {
                sum = 0.0;
                for apart in &some {
                    let [a, b] = apart.shapes.map(|shape| &clouds[shape]);
                    let mut cache = Cache::Nothing;
                    for pose in &apart.poses {
                        if !warm {
                            cache = Cache::Nothing;
                        }
                        let apart = distance(a, b, pose, &mut cache);
                        sum += f64::from(apart.gap.max(0.0));
                    }
                }
                black_box(sum);
            });
            println!(
                "distance, {name}, {}: {} ns; {} pairs, sum {sum:.4}",
                if warm { "with cache" } else { "without cache" },
                best_and_middle(times, count * 1e-9),
                some.len()
            );
        }
    }
}

fn sweeps(input: &Input) {
    let clouds: Vec<Cloud> = input.shapes.iter().filter_map(Cloud::of).collect();
    let all: Vec<_> = (input.swept.iter())
        .map(|swept| {
            let sweep = |i: usize| Sweep {
                local_centre: Vec3::ZERO,
                centres: [swept.from[i].at, swept.to[i].at],
                turns: [swept.from[i].turn, swept.to[i].turn],
            };
            (swept.shapes, sweep(0), sweep(1))
        })
        .collect();
    let (mut hits, mut far) = (0, 0.0);
    let times = rounds(|| {
        (hits, far) = (0, 0.0);
        for ([a, b], sweep_a, sweep_b) in &all {
            let impact = time_of_impact(&clouds[*a], sweep_a, &clouds[*b], sweep_b, 1.0);
            if let Some(impact) = impact {
                hits += 1;
                far += f64::from(impact.part);
            }
        }
    });
    let us = best_and_middle(times, SWEEPS as f64 * 1e-6);
    println!("sweeps: {us} us; {hits} of {SWEEPS} hit, sum of parts {far:.3}");
}

fn replay(scene: &str, poses: &str) -> Any<()> {
    let text = std::fs::read_to_string(scene)?;
    let (mut shapes, mut kinds) = (Vec::new(), Vec::new());
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let name = words.next();
        let numbers: Vec<f32> = words.map_while(|word| word.parse().ok()).collect();
        match (name, &numbers[..]) {
            (Some("box"), &[x, y, z]) => {
                shapes.push(Shape::Hull(Arc::new(Hull::cube(Vec3::new(x, y, z))?)));
            }
            (Some("body"), &[shape, mass, ..]) => kinds.push((shape as usize, mass > 0.0)),
            _ => {}
        }
    }
    let poses = std::fs::read(poses)?;
    let numbers: Vec<f32> = (poses.as_chunks().0.iter())
        .map(|&bytes| f32::from_le_bytes(bytes))
        .collect();
    let pose = |v: &[f32; 7]| {
        Pose::new(
            Vec3::new(v[0], v[1], v[2]),
            Quat::from_xyzw([v[3], v[4], v[5], v[6]]),
        )
    };
    let mut frames = numbers.as_chunks::<7>().0.chunks_exact(kinds.len());
    let first = frames.next().ok_or("no poses")?;
    for threads in [1, 6] {
        let pool = pool(threads);
        let mut space = Town::default();
        for (&(shape, moves), at) in kinds.iter().zip(first) {
            let kind = if moves { Kind::Dynamic } else { Kind::Static };
            space.add(kind, &shapes[shape], pose(at));
        }
        find(&mut space.broad, &pool, true);
        let mut times = Vec::new();
        let (mut left, mut found) = (0, 0);
        let mut boxes = Vec::new();
        for frame in frames.clone() {
            boxes.clear();
            for (collider, at) in space.colliders.iter_mut().zip(frame) {
                boxes.extend(collider_left(collider, &pose(at)));
            }
            left += boxes.len();
            let begun = Instant::now();
            (space.broad).set_all(&boxes);
            found += find(&mut space.broad, &pool, true).0;
            times.push(begun.elapsed().as_secs_f64());
        }
        let steps = times.len();
        println!(
            "replay, {threads} threads: a step mean {:.3} ms, {}; {} left their box and {} pairs in a step",
            times.iter().sum::<f64>() * 1e3 / steps as f64,
            best_and_middle(times, 1e-3),
            left / steps,
            found / steps
        );
    }
    Ok(())
}

/// A new box if it is no longer in its own.
fn collider_left(collider: &mut Collider, pose: &Pose) -> Option<(u32, Aabb)> {
    let (tight, margin) = around(&collider.shape, pose);
    let fat = &collider.fat;
    if tight.min.min(fat.min) == fat.min && tight.max.max(fat.max) == fat.max {
        return None;
    }
    collider.fat = tight.expand(margin);
    Some((collider.leaf, collider.fat))
}

fn main() -> Any<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [name, scene, poses] = &args[..]
        && name == "replay"
    {
        return replay(scene, poses);
    }
    let input = input()?;
    if let [write_it, file] = &args[..]
        && write_it == "write"
    {
        return write(&input, file);
    }
    let wanted = |part: &str| args.is_empty() || args.iter().any(|arg| arg == part);
    if wanted("pairs") {
        pairs(&input);
    }
    if wanted("rays") {
        rays(&input);
    }
    if wanted("ground") {
        ground(&input)?;
    }
    if wanted("distance") {
        distances(&input);
    }
    if wanted("sweep") {
        sweeps(&input);
    }
    Ok(())
}
