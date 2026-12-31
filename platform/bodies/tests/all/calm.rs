//! What a player would notice of the solver: whether stacks stand, slopes hold and tops spin. Nothing
//! may sleep in here, so that it is never sleep that keeps something in its place.

use std::sync::Arc;

use crate::common::*;
use bodies::body::BodyId;
use bodies::collider::Material;
use bodies::hull::Hull;
use bodies::math::{Pose, Quat, Vec3, outside, quat_from_axis_angle};
use bodies::shape::{Capsule, Shape};
use bodies::surface::Mesh;
use bodies::world::{Config, NewBody, NewCollider, Weight, World};

const G: f32 = 9.81;

fn restless() -> World {
    World::new(Config {
        sleep: false,
        ..Config::default()
    })
    .expect("a world")
}

fn of(friction: f32, bounce: f32) -> Material {
    Material {
        friction,
        bounce,
        ..Material::default()
    }
}

fn put(world: &mut World, body: &NewBody, shape: Shape, material: Material, mass: f32) -> BodyId {
    let id = world.add_body(body).expect("a body");
    let collider = NewCollider {
        material,
        weight: Weight::Mass(mass),
        ..NewCollider::new(shape)
    };
    world.add_collider(id, &collider).expect("a collider");
    id
}

fn ground(world: &mut World, material: Material) {
    let below = NewBody {
        pose: at(0.0, -0.5, 0.0),
        ..NewBody::default()
    };
    put(world, &below, cube(v(50.0, 0.5, 50.0)), material, 1.0);
}

fn place(world: &World, id: BodyId) -> Vec3 {
    world.body(id).expect("it is there").pose.at
}

#[test]
fn twenty_cubes_on_each_other_stand_for_a_minute() {
    let mut world = restless();
    ground(&mut world, of(0.5, 0.0));
    let cubes: Vec<BodyId> = (0..20)
        .map(|i| {
            let body = dynamic(at(0.0, 0.5 + i as f32, 0.0));
            put(
                &mut world,
                &body,
                cube(Vec3::splat(0.5)),
                of(0.5, 0.0),
                1000.0,
            )
        })
        .collect();
    let mut sway = 0.0f32;
    for _ in 0..60 {
        steps(&mut world, 60);
        let top = place(&world, cubes[19]);
        sway = sway.max(top.x.hypot(top.z));
    }
    let mut below = -0.5;
    let mut deepest = 0.0f32;
    for &cube in &cubes {
        let y = place(&world, cube).y;
        deepest = deepest.max(below + 1.0 - y);
        below = y;
    }
    assert!(
        sway < 0.02 && deepest < 0.011,
        "sway {sway}, {deepest} deep"
    );
}

#[test]
fn a_pyramid_does_not_creep() {
    let mut world = restless();
    ground(&mut world, of(0.5, 0.0));
    let mut cubes = Vec::new();
    for row in 0..20 {
        for i in 0..20 - row {
            let x = i as f32 * 1.05 - (20 - row) as f32 * 0.525;
            let body = dynamic(at(x, 0.5 + row as f32, 0.0));
            cubes.push(put(
                &mut world,
                &body,
                cube(Vec3::splat(0.5)),
                of(0.5, 0.0),
                1000.0,
            ));
        }
    }
    steps(&mut world, 120);
    let before: Vec<Vec3> = cubes.iter().map(|&c| place(&world, c)).collect();
    steps(&mut world, 20 * 60);
    let far = |(&c, &b): (&BodyId, &Vec3)| place(&world, c).distance(b);
    let most = cubes.iter().zip(&before).map(far).fold(0.0, f32::max);
    assert!(most < 0.005, "crept {most}");
}

/// Thirteen wedges in half a circle, which only their weight and friction hold.
#[test]
fn an_arch_holds_itself() {
    let mut world = restless();
    ground(&mut world, of(0.7, 0.0));
    let count = 13;
    let corner = |i: usize, r: f32, z: f32| {
        let angle = std::f32::consts::PI * i as f32 / count as f32;
        v(-r * angle.cos(), r * angle.sin(), z)
    };
    let wedges: Vec<BodyId> = (0..count)
        .map(|i| {
            let mut points = Vec::new();
            for j in [i, i + 1] {
                for r in [4.0, 5.0] {
                    points.extend([corner(j, r, -0.5), corner(j, r, 0.5)]);
                }
            }
            let hull = Shape::Hull(Arc::new(Hull::of(&points).expect("a wedge")));
            put(
                &mut world,
                &dynamic(Pose::IDENTITY),
                hull,
                of(0.7, 0.0),
                1000.0,
            )
        })
        .collect();
    steps(&mut world, 120);
    let before: Vec<Vec3> = wedges.iter().map(|&w| place(&world, w)).collect();
    let sunk = before[6].y;
    steps(&mut world, 30 * 60);
    let far = |(&c, &b): (&BodyId, &Vec3)| place(&world, c).distance(b);
    let most = wedges.iter().zip(&before).map(far).fold(0.0, f32::max);
    assert!(sunk > -0.05 && most < 0.005, "sank {sunk}, moved {most}");
}

#[test]
fn light_boxes_carry_one_a_hundred_times_as_heavy() {
    let mut world = restless();
    ground(&mut world, of(0.5, 0.0));
    let boxes: Vec<BodyId> = (0..4)
        .map(|i| {
            let mass = if i == 3 { 100.0 } else { 1.0 };
            let body = dynamic(at(0.0, 0.5 + i as f32, 0.0));
            put(
                &mut world,
                &body,
                cube(Vec3::splat(0.5)),
                of(0.5, 0.0),
                mass,
            )
        })
        .collect();
    steps(&mut world, 20 * 60);
    let top = place(&world, boxes[3]);
    let speed = world.body(boxes[3]).expect("it is there").velocity.length();
    assert!(top.x.hypot(top.z) < 0.01 && speed < 0.01, "{top:?} {speed}");
    // They are pressed together by springs. In Box3D it comes to rest at 3.3534.
    assert!((top.y - 3.3534).abs() < 0.002, "{top:?}");
}

fn slope(friction: f32) -> (World, BodyId, Vec3) {
    let mut world = restless();
    // It rises one for each two to the side.
    let half = 0.5f32.atan() * 0.5;
    let turn = Quat::new(half.cos(), 0.0, 0.0, half.sin());
    let below = NewBody {
        pose: Pose::new(turn.rotate_vec(v(0.0, -0.5, 0.0)), turn),
        ..NewBody::default()
    };
    put(
        &mut world,
        &below,
        cube(v(50.0, 0.5, 5.0)),
        of(friction, 0.0),
        1.0,
    );
    let body = dynamic(Pose::new(turn.rotate_vec(v(0.0, 0.5, 0.0)), turn));
    let cube = put(
        &mut world,
        &body,
        cube(Vec3::splat(0.5)),
        of(friction, 0.0),
        1.0,
    );
    (world, cube, turn.rotate_vec(Vec3::X))
}

#[test]
fn friction_gives_way_at_the_very_angle() {
    // Just too smooth: once it has settled, it gets faster as school says.
    let (mut world, cube, up) = slope(0.49);
    let speed = |world: &World| -world.body(cube).expect("it is there").velocity.dot(up);
    steps(&mut world, 60);
    let before = speed(&world);
    steps(&mut world, 120);
    let gained = speed(&world) - before;
    let should = 2.0 * G * (0.5 - 0.49) / 1.25f32.sqrt();
    assert!((gained - should).abs() < 0.02 * should, "{gained} {should}");
    // Just rough enough: it stays for a minute.
    let (mut world, cube, _) = slope(0.51);
    steps(&mut world, 60);
    let before = place(&world, cube);
    steps(&mut world, 3600);
    let crept = place(&world, cube).distance(before);
    assert!(crept < 0.001, "crept {crept}");
}

#[test]
fn a_ball_bounces_to_the_height_it_should() {
    for bounce in [0.3f32, 0.5, 0.8, 1.0] {
        let mut world = restless();
        ground(&mut world, of(0.5, bounce));
        let body = dynamic(at(0.0, 5.5, 0.0));
        let ball = put(&mut world, &body, ball(0.5), of(0.5, bounce), 1.0);
        // One second of falling, then up again until it turns round.
        steps(&mut world, 63);
        let mut highest = 0.0f32;
        for _ in 0..70 {
            steps(&mut world, 1);
            highest = highest.max(height(&world, ball) - 0.5);
        }
        let should = 5.0 * bounce * bounce;
        assert!((highest - should).abs() < 0.03 * 5.0, "{bounce}: {highest}");
        assert!(highest < should * 1.01 + 0.03, "{bounce}: {highest}");
    }
}

#[test]
fn slow_things_bounce_too() {
    // A billiard ball meets one at rest: with a bounce of 0.95 that one leaves with 0.975 of the speed.
    for (speed, start) in [0.02f32, 0.1, 0.5, 0.9, 2.0]
        .into_iter()
        .flat_map(|speed| (0..4).map(move |start| (speed, start as f32)))
    {
        let mut world = World::new(Config {
            gravity: Vec3::ZERO,
            sleep: false,
            ..Config::default()
        })
        .expect("a world");
        let smooth = of(0.05, 0.95);
        let far = 0.0572 + (3.3 + 0.27 * start) * speed / 60.0;
        let comes = NewBody {
            velocity: v(speed, 0.0, 0.0),
            ..dynamic(at(-far, 0.0, 0.0))
        };
        put(&mut world, &comes, ball(0.0286), smooth, 0.17);
        let rests = dynamic(at(0.0, 0.0, 0.0));
        let struck = put(&mut world, &rests, ball(0.0286), smooth, 0.17);
        steps(&mut world, 12);
        let leaves = world.body(struck).expect("it is there").velocity.x / speed;
        assert!((leaves - 0.975).abs() < 0.01, "{speed} {start}: {leaves}");
    }
    // Where in its step a ball lands decides how much of so small a height is lost.
    for (fall, start) in [0.02f32, 0.04, 0.06, 0.1]
        .into_iter()
        .flat_map(|fall| (0..8).map(move |start| (fall, start as f32)))
    {
        let mut world = restless();
        ground(&mut world, of(0.5, 1.0));
        let fall = fall * (1.0 + 0.04 * start);
        let body = dynamic(at(0.0, 0.1 + fall, 0.0));
        let ball = put(&mut world, &body, ball(0.1), of(0.5, 1.0), 1.0);
        let comes_back = (0..60).any(|_| {
            steps(&mut world, 1);
            world.body(ball).expect("it is there").velocity.y > 0.0
        });
        assert!(comes_back, "{fall}: it stays down");
        let mut highest = 0.0f32;
        for _ in 0..12 {
            highest = highest.max(height(&world, ball) - 0.1);
            steps(&mut world, 1);
        }
        let part = highest / fall;
        assert!((0.5..1.05).contains(&part), "{fall}: {part} of the height");
    }
}

#[test]
fn a_tower_of_bouncy_boxes_comes_to_rest() {
    for start in 0..4 {
        let mut world = world();
        ground(&mut world, of(0.5, 1.0));
        let boxes: Vec<BodyId> = (0..10)
            .map(|i| {
                let aside = 0.004 * ((i * 7 + start * 3) % 5) as f32 - 0.008;
                let body = dynamic(at(aside, 0.252 + 0.502 * i as f32, -aside));
                let shape = cube(Vec3::splat(0.25));
                put(&mut world, &body, shape, of(0.5, 1.0), 1.0)
            })
            .collect();
        steps(&mut world, 240);
        assert_eq!(world.awake().count(), 0, "{start}");
        let top = height(&world, boxes[9]);
        assert!((top - 4.75).abs() < 0.03, "{start}: {top}");
    }
}

/// Momentum and momentum of turning about the origin.
fn motion(world: &World) -> (Vec3, Vec3, f32) {
    let mut sum = (Vec3::ZERO, Vec3::ZERO, 0.0);
    for (_, body) in world.bodies() {
        let push = body.velocity * (1.0 / body.inverse_mass);
        let turn = outside(body.pose.turn, &body.local_inertia).mul_vec3(body.spin);
        sum.0 += push;
        sum.1 += turn + body.centre.cross(push);
        sum.2 += push.length() + turn.length();
    }
    sum
}

#[test]
fn what_collides_in_space_keeps_its_momentum() {
    let mut world = World::new(Config {
        gravity: Vec3::ZERO,
        sleep: false,
        ..Config::default()
    })
    .expect("a world");
    let mut dice = Dice(5);
    for i in 0..60 {
        let from = v((i % 4) as f32, (i / 4 % 4) as f32, (i / 16) as f32) * 2.0 - Vec3::splat(3.0);
        let body = NewBody {
            velocity: from * -1.0 + dice.way(),
            spin: dice.way() * 3.0,
            ..dynamic(Pose::new(from, dice.turn()))
        };
        let shape = if i % 3 == 0 {
            ball(0.5)
        } else {
            cube(v(0.5, 0.3, 0.6))
        };
        put(&mut world, &body, shape, of(0.5, 0.2), 1.0 + (i % 5) as f32);
    }
    let before = motion(&world);
    steps(&mut world, 300);
    let after = motion(&world);
    let (moved, turned) = (after.0.distance(before.0), after.1.distance(before.1));
    assert!(moved < 1e-4 * before.2, "{moved} of {}", before.2);
    assert!(turned < 0.02 * before.2, "{turned} of {}", before.2);
}

/// How a top on its tip moves by the equations of mechanics: how far it circled, and the least and the
/// most that it leaned. It begins leaning by `lean` and circling at `circle`; `across` and `about` are
/// its inertia at the tip, `pull` how hard gravity turns it over when it lies.
fn exact(
    lean: f64,
    circle: f64,
    spin: f64,
    [across, about, pull]: [f64; 3],
    time: f64,
) -> [f64; 3] {
    let own = about * spin;
    let whole = across * circle * lean.sin().powi(2) + own * lean.cos();
    let circles = |lean: f64| (whole - own * lean.cos()) / (across * lean.sin().powi(2));
    // How `lean`, how fast that changes, and the way round change.
    let change = |[lean, falls, _]: [f64; 3]| {
        let (sin, cos) = lean.sin_cos();
        let round = circles(lean);
        let more = across * round * round * sin * cos - own * round * sin + pull * sin;
        [falls, more / across, round]
    };
    let mut now = [lean, 0.0, 0.0];
    let (mut least, mut most) = (lean, lean);
    let count = 100_000;
    let h = time / f64::from(count);
    for _ in 0..count {
        let add = |by: [f64; 3], h: f64| [0, 1, 2].map(|i| now[i] + by[i] * h);
        let a = change(now);
        let b = change(add(a, 0.5 * h));
        let c = change(add(b, 0.5 * h));
        let d = change(add(c, h));
        now = add(
            [0, 1, 2].map(|i| (a[i] + 2.0 * (b[i] + c[i]) + d[i]) / 6.0),
            h,
        );
        (least, most) = (least.min(now[0]), most.max(now[0]));
    }
    [now[2], least, most]
}

/// Lets a top that leans by 0.3 circle on its tip for four seconds, from the beginning as fast as it can
/// do that steadily, or from standing. How far it circled and the least and the most that it leaned, as
/// it came and as it should be.
fn circle(fast: f32, rate: f32, steady: bool) -> [[f32; 3]; 2] {
    let mut world = restless();
    ground(&mut world, of(1.0, 0.0));
    let mut points = vec![Vec3::ZERO];
    for i in 0..16 {
        let angle = std::f32::consts::TAU * i as f32 / 16.0;
        points.push(v(0.4 * angle.cos(), 0.3, 0.4 * angle.sin()));
    }
    let hull = Shape::Hull(Arc::new(Hull::of(&points).expect("a top")));
    let (lean, time) = (0.3f32, 4.0);
    let turn = Quat::new((lean * 0.5).cos(), 0.0, 0.0, -(lean * 0.5).sin());
    let top = put(
        &mut world,
        &dynamic(Pose::new(Vec3::ZERO, turn)),
        hull,
        of(1.0, 0.0),
        1.0,
    );
    let body = world.body(top).expect("it is there");
    let (arm, axis) = (body.centre, turn.rotate_vec(Vec3::Y));
    let (far, mass) = (arm.length(), 1.0 / body.inverse_mass);
    let about = axis.dot(outside(turn, &body.local_inertia).mul_vec3(axis));
    let side = turn.rotate_vec(Vec3::Z);
    let across = side.dot(outside(turn, &body.local_inertia).mul_vec3(side)) + mass * far * far;
    let pull = mass * G * far;
    // The slow one of the two rates at which a top that spins this fast can circle steadily.
    let (a, b) = (across * lean.cos(), about * fast);
    let slow = (b - (b * b - 4.0 * a * pull).sqrt()) / (2.0 * a);
    let circle = if steady { slow } else { 0.0 };
    let spin = axis * (fast - circle * lean.cos()) + Vec3::Y * circle;
    world
        .set_velocity(top, spin.cross(arm), spin)
        .expect("it is there");
    let mut angle = 0.0f32;
    let mut last = axis;
    let (mut least, mut most) = (lean, lean);
    for _ in 0..(time * rate) as usize {
        world.step(1.0 / rate).expect("a step");
        let now = world.body(top).expect("it is there").pose.way(Vec3::Y);
        angle += (last.z * now.x - last.x * now.z).atan2(last.x * now.x + last.z * now.z);
        let leans = now.y.min(1.0).acos();
        (least, most) = (least.min(leans), most.max(leans));
        last = now;
    }
    let inertia = [across, about, pull].map(f64::from);
    let should = exact(
        lean.into(),
        circle.into(),
        fast.into(),
        inertia,
        time.into(),
    );
    [[angle, least, most], should.map(|v| v as f32)]
}

/// A top on its tip circles as slowly as its spin is fast, and does not sink. Without a push from the
/// side it nods while it circles.
///
/// The one that circles steadily should keep to 0.3. In Box3D it leans 0.561 after the four seconds at
/// 60 steps a second, and 0.342 at 240.
#[test]
fn a_top_circles_on_its_tip() {
    for (rate, steady, off) in [
        (60.0, true, 0.015),
        (240.0, true, 0.022),
        (60.0, false, 0.02),
        (240.0, false, 0.02),
    ] {
        let [came, should] = circle(40.0, rate, steady);
        println!("{rate}, steady {steady}: {came:?} of {should:?}");
        assert!((came[0] - should[0]).abs() < 0.02 * should[0], "{came:?}");
        for i in [1, 2] {
            assert!((came[i] - should[i]).abs() < off, "{came:?} {should:?}");
        }
    }
}

/// Lying is two points on each side; one alone would let it rock.
#[test]
fn capsules_lie_still_on_boxes() {
    let mut world = restless();
    ground(&mut world, of(0.5, 0.0));
    let along = Shape::Capsule(Capsule {
        a: Vec3::X * -0.5,
        b: Vec3::X * 0.5,
        radius: 0.2,
    });
    let mut lie = Vec::new();
    for i in 0..12 {
        let (x, turn) = (4.0 * (i % 4) as f32, 0.4 * i as f32);
        // In the middle of a box, with one end over its edge, and across a narrow one.
        let (z, half, aside) = match i / 4 {
            0 => (0.0, v(1.0, 0.4, 1.0), 0.0),
            1 => (4.0, v(0.6, 0.4, 0.6), 0.35),
            _ => (8.0, v(1.0, 0.4, 0.3), 0.02),
        };
        let below = dynamic(at(x, 0.4, z));
        let below = put(&mut world, &below, cube(half), of(0.5, 0.0), 200.0);
        let turn = quat_from_axis_angle(Vec3::Y, turn);
        let pose = Pose::new(v(x + aside, 1.0, z), turn);
        let own = put(
            &mut world,
            &dynamic(pose),
            along.clone(),
            of(0.5, 0.0),
            80.0,
        );
        lie.extend([below, own]);
    }
    steps(&mut world, 120);
    let at_first: Vec<Vec3> = lie.iter().map(|&id| place(&world, id)).collect();
    let (mut fastest, mut creep) = (0f32, 0f32);
    for _ in 0..28 * 60 {
        steps(&mut world, 1);
        for &id in &lie {
            let body = world.body(id).unwrap();
            fastest = fastest.max(body.velocity.length()).max(body.spin.length());
        }
    }
    for (&id, &from) in lie.iter().zip(&at_first) {
        creep = creep.max(place(&world, id).distance(from));
    }
    // In Box3D they creep by up to 0.001 mm; pushed ones roll equally far in both.
    assert!(fastest < 5e-4 && creep < 5e-5, "{fastest} m/s, {creep} m");
}

/// A flat landing at 20 to 150 m/s (box or slab, all corners at once, no spin or sideways speed
/// before) must stay symmetric instead of turning 2-3 % of its impact speed into skid and spin.
#[test]
fn flat_high_speed_landings_do_not_skid_or_spin() {
    let dt = 1.0 / 60.0;
    let run = |half: Vec3, speed: f32, bounce: f32, yaw_deg: f32, mesh_floor: bool, seam: bool| {
        let mut world = World::new(Config {
            sleep: false,
            sweep: true,
            ..Config::default()
        })
        .expect("a world");
        let mat = of(0.5, bounce);
        if mesh_floor {
            let mut verts = Vec::new();
            let mut tris = Vec::new();
            for iz in 0..=4 {
                for ix in 0..=4 {
                    verts.push(v(-10.0 + 5.0 * ix as f32, 0.0, -10.0 + 5.0 * iz as f32));
                }
            }
            for iz in 0..4u32 {
                for ix in 0..4u32 {
                    let i = iz * 5 + ix;
                    let j = i + 5;
                    tris.push([i, j, i + 1]);
                    tris.push([i + 1, j, j + 1]);
                }
            }
            let floor = world.add_body(&NewBody::default()).expect("floor");
            let shape = Shape::Mesh {
                mesh: Arc::new(Mesh::new(&verts, &tris).expect("flat mesh")),
                scale: Vec3::ONE,
            };
            world
                .add_collider(
                    floor,
                    &NewCollider {
                        material: mat,
                        ..NewCollider::new(shape)
                    },
                )
                .expect("mesh collider");
        } else if seam {
            for cx in [-10.0f32, 10.0] {
                let below = NewBody {
                    pose: at(cx, -0.5, 0.0),
                    ..NewBody::default()
                };
                put(&mut world, &below, cube(v(10.0, 0.5, 50.0)), mat, 1.0);
            }
        } else {
            ground(&mut world, mat);
        }

        let y0 = half.y + speed * dt * 0.5;
        let turn = quat_from_axis_angle(Vec3::Y, yaw_deg.to_radians());
        let body = NewBody {
            velocity: v(0.0, -speed, 0.0),
            ..dynamic(Pose::new(v(0.0, y0, 0.0), turn))
        };
        let id = put(&mut world, &body, cube(half), mat, 10.0);

        let (mut max_skid, mut max_spin, mut max_tilt, mut max_up) =
            (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for _ in 0..30 {
            world.step(dt).expect("step");
            let b = world.body(id).expect("body");
            max_skid = max_skid.max(b.velocity.x.hypot(b.velocity.z));
            max_spin = max_spin.max(b.spin.length());
            max_up = max_up.max(b.velocity.y);
            let up = b.pose.way(Vec3::Y);
            max_tilt = max_tilt.max(up.x.hypot(up.z).min(1.0).asin().to_degrees());
        }
        (max_skid, max_spin, max_tilt, max_up)
    };

    let shapes = [
        ("cube", Vec3::splat(0.5)),
        ("slab", v(0.5, 0.1, 0.5)),
        ("rect", v(1.0, 0.1, 0.4)),
    ];
    for (name, half) in shapes {
        for speed in [20.0f32, 50.0, 100.0, 150.0] {
            let (skid, spin, tilt, _) = run(half, speed, 0.0, 0.0, false, false);
            assert!(
                skid < 1e-4 * speed && spin < 1e-3 && tilt < 0.05,
                "{name} v={speed}: skid={skid} spin={spin} tilt={tilt}"
            );
        }
    }
    for (name, half) in [("cube", Vec3::splat(0.5)), ("slab", v(0.5, 0.1, 0.5))] {
        for speed in [20.0f32, 100.0, 150.0] {
            let (skid, spin, tilt, up) = run(half, speed, 0.5, 0.0, false, false);
            assert!(
                skid < 1e-4 * speed && spin < 1e-3 && tilt < 0.05 && up > 0.4 * speed,
                "{name} bounce=0.5 v={speed}: skid={skid} spin={spin} tilt={tilt} up={up}"
            );
        }
    }
    for speed in [20.0f32, 100.0, 150.0] {
        let (skid, spin, tilt, _) = run(v(0.5, 0.1, 0.5), speed, 0.0, 0.0, true, false);
        assert!(
            skid < 1e-4 * speed && spin < 1e-3 && tilt < 0.05,
            "slab/mesh v={speed}: skid={skid} spin={spin} tilt={tilt}"
        );
    }
    for yaw in [37.0f32, 45.0] {
        let (skid, spin, tilt, _) = run(v(0.5, 0.1, 0.5), 150.0, 0.0, yaw, false, false);
        assert!(
            skid < 1e-4 * 150.0 && spin < 1e-3 && tilt < 0.05,
            "slab yaw={yaw} v=150: skid={skid} spin={spin} tilt={tilt}"
        );
    }
    let (skid, _, tilt, _) = run(v(0.5, 0.1, 0.5), 150.0, 0.0, 0.0, false, true);
    assert!(
        skid < 0.005 * 150.0 && tilt < 1.5,
        "slab/2box-seam v=150: skid={skid} tilt={tilt}"
    );
}

/// Whoever touches more than there are colours is solved one contact at a time, see `solver/plain.rs`: a plate on
/// very many things, and the plates on that.
#[test]
fn a_plate_lies_on_a_hundred_things() {
    let supports = [
        ("cubes", cube(Vec3::splat(0.1))),
        ("balls", ball(0.1)),
        (
            "hulls",
            Shape::Hull(Arc::new(Hull::cylinder(0.1, 0.1, 12).unwrap())),
        ),
    ];
    for (name, shape) in supports {
        let mut world = restless();
        floor(&mut world);
        for i in 0..100 {
            let place = at(
                0.4 * (i % 10) as f32 - 1.8,
                0.1,
                0.4 * (i / 10) as f32 - 1.8,
            );
            add(&mut world, &dynamic(place), shape.clone());
        }
        let plates = [0, 1, 2].map(|i| {
            let place = dynamic(at(0.0, 0.3 + 0.2 * i as f32, 0.0));
            add(&mut world, &place, cube(v(2.0, 0.1, 2.0))).0
        });
        steps(&mut world, 300);
        for (i, plate) in plates.into_iter().enumerate() {
            let body = world.body(plate).unwrap();
            let off = body.pose.at - Vec3::Y * (0.3 + 0.2 * i as f32);
            let speed = body.velocity.length() + body.spin.length();
            assert!(
                off.length() < 0.02 && speed < 0.005,
                "{name} {i}: off by {off:?}, {speed} m/s"
            );
        }
    }
}
