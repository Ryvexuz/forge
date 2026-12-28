//! Bodies and characters in water.

use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_physics::{
    BodySpec, BodyType, CharacterSpec, Config, Shape, Swim, WATER_DENSITY, WaterSurface, World,
};

const DT: f32 = 1.0 / 60.0;

fn level() -> WaterSurface {
    WaterSurface {
        at: Vec3::ZERO,
        normal: Vec3::Y,
        flow: Vec3::ZERO,
        density: WATER_DENSITY,
    }
}

fn world(shape: Shape, mass: f32, at: Vec3) -> World {
    let mut world = World::new(Config::default()).unwrap();
    let spec = BodySpec::new(shape, BodyType::Dynamic { mass }, at);
    world.add(1, &spec).unwrap();
    world
}

/// Lets a body be in the water for some seconds, and returns the part of it that is below.
fn wait(world: &mut World, surface: &WaterSurface, seconds: f32) -> f32 {
    let mut share = 0.0;
    for _ in 0..(seconds / DT) as usize {
        let wet = world.float(1, surface, DT).unwrap();
        share = wet.map_or(0.0, |wet| wet.share);
        world.step(DT).unwrap();
    }
    share
}

/// The part of many places in a body that is below the surface.
fn counted(inside: impl Fn(Vec3) -> bool, size: Vec3, at: (Vec3, Quat), top: &WaterSurface) -> f32 {
    let (mut all, mut below) = (0, 0);
    let n = 60;
    for i in 0..n * n * n {
        let part = [i % n, i / n % n, i / n / n].map(|k| (k as f32 + 0.5) / n as f32 - 0.5);
        let own = Vec3::new(part[0] * size.x, part[1] * size.y, part[2] * size.z);
        if inside(own) {
            all += 1;
            let there = at.0 + at.1.rotate_vec(own);
            below += u32::from((there - top.at).dot(top.normal) < 0.0);
        }
    }
    below as f32 / all as f32
}

#[test]
fn the_volume_below_the_surface_is_right_however_a_body_lies() {
    let size = Vec3::new(2.0, 1.0, 3.0);
    let corners = (0..8).map(|i| {
        let side = |bit: usize, size: f32| if i >> bit & 1 == 0 { -size } else { size };
        Vec3::new(side(0, 1.0), side(1, 0.5), side(2, 1.5))
    });
    let (radius, height) = (0.6, 2.4);
    let capsule = Shape::Capsule { radius, height };
    let cylinder = Shape::Cylinder { radius, height };
    let ball = Shape::Sphere { radius: 0.8 };
    let tall = Vec3::new(2.0 * radius, height, 2.0 * radius);
    type Inside = Box<dyn Fn(Vec3) -> bool>;
    let shapes: [(Shape, Vec3, Inside); 5] = [
        (Shape::Box(size), size, Box::new(|_| true)),
        (
            Shape::ConvexHull(corners.collect()),
            size,
            Box::new(|_| true),
        ),
        (
            capsule,
            tall,
            Box::new(move |p| {
                let y = (p.y.abs() - (height / 2.0 - radius)).max(0.0);
                p.x * p.x + p.z * p.z + y * y <= radius * radius
            }),
        ),
        (
            cylinder,
            tall,
            Box::new(move |p| p.x * p.x + p.z * p.z <= radius * radius),
        ),
        (ball, Vec3::ONE * 1.6, Box::new(|p| p.dot(p) <= 0.8 * 0.8)),
    ];
    let slope = Vec3::new(0.2, 1.0, -0.1).normalize();
    for (shape, size, inside) in shapes {
        let mut world = world(shape.clone(), 1.0, Vec3::ZERO);
        for step in 0..12 {
            let turn = Quat::from_axis_angle(Vec3::new(0.3, 0.5, 0.8).normalize(), step as f32);
            let at = Vec3::new(3.0, step as f32 * 0.2 - 1.1, -2.0);
            world.teleport(1, at, turn).unwrap();
            for normal in [Vec3::Y, slope] {
                let top = WaterSurface {
                    at: Vec3::new(3.1, 0.0, -2.2),
                    normal,
                    ..level()
                };
                let share = world.wet(1, &top).map_or(0.0, |wet| wet.share);
                let wanted = counted(&inside, size, (at, turn), &top);
                assert!(
                    (share - wanted).abs() < 0.012,
                    "{shape:?} {step} {normal:?}: {share} and {wanted}"
                );
            }
        }
    }
}

#[test]
fn half_as_heavy_as_water_is_half_below_it() {
    let cube = Shape::Box(Vec3::ONE);
    let ball = Shape::Sphere { radius: 0.5 };
    let of_ball = std::f32::consts::PI / 6.0;
    for (shape, volume) in [(cube, 1.0), (ball, of_ball)] {
        for (part, from) in [(0.5, 3.0), (0.2, 0.0), (0.9, -4.0)] {
            let mass = WATER_DENSITY * volume * part;
            let mut world = world(shape.clone(), mass, Vec3::new(0.0, from, 0.0));
            let share = wait(&mut world, &level(), 25.0);
            assert!((share - part).abs() < 0.02, "{shape:?} {part}: {share}");
            let speed = world.velocity(1).unwrap().length();
            assert!(speed < 0.02, "{shape:?} {part}: {speed}");
        }
    }
}

#[test]
fn a_beam_that_stands_in_the_water_falls_over_and_a_raft_does_not() {
    let mut beam = world(Shape::Box(Vec3::new(0.3, 4.0, 0.3)), 180.0, Vec3::ZERO);
    beam.teleport(1, Vec3::ZERO, Quat::from_axis_angle(Vec3::Z, 0.05))
        .unwrap();
    wait(&mut beam, &level(), 20.0);
    let up = beam.body(1).unwrap().transform.rotation.rotate_vec(Vec3::Y);
    assert!(up.y.abs() < 0.05, "{up:?}");

    let mut raft = world(Shape::Box(Vec3::new(3.0, 0.4, 4.0)), 1200.0, Vec3::ZERO);
    raft.teleport(1, Vec3::ZERO, Quat::from_axis_angle(Vec3::Z, 0.6))
        .unwrap();
    wait(&mut raft, &level(), 20.0);
    let up = raft.body(1).unwrap().transform.rotation.rotate_vec(Vec3::Y);
    assert!(up.y > 0.999, "{up:?}");
    // Somebody sits down on one side of it.
    for _ in 0..600 {
        let load = Vec3::new(0.0, -800.0, 0.0);
        raft.add_force(1, load, Some(Vec3::new(1.2, 0.2, 0.0)))
            .unwrap();
        raft.float(1, &level(), DT).unwrap();
        raft.step(DT).unwrap();
    }
    let up = raft.body(1).unwrap().transform.rotation.rotate_vec(Vec3::Y);
    // 800 N at 1.2 m against what the water lifts more on that side.
    let leans = 800.0 * 1.2 / (WATER_DENSITY * 9.81 * 4.0 * 3.0_f32.powi(3) / 12.0);
    assert!((up.x - leans).abs() < 0.1 * leans, "{leans}: {up:?}");
}

#[test]
fn what_is_light_comes_up_without_flying_away_and_what_is_heavy_sinks_slowly() {
    let mut ball = world(
        Shape::Sphere { radius: 0.4 },
        1.0,
        Vec3::new(0.0, -5.0, 0.0),
    );
    let mut most = f32::MIN;
    for _ in 0..600 {
        ball.float(1, &level(), DT).unwrap();
        ball.step(DT).unwrap();
        most = most.max(ball.body(1).unwrap().transform.translation.y);
    }
    let at = ball.body(1).unwrap();
    assert!(most < 1.5, "{most}");
    assert!((at.transform.translation.y - 0.38).abs() < 0.05, "{at:?}");

    let mut stone = world(Shape::Box(Vec3::ONE), 2500.0, Vec3::ZERO);
    wait(&mut stone, &level(), 5.0);
    let speed = stone.velocity(1).unwrap().y;
    assert!((-6.0..-3.0).contains(&speed), "{speed}");
    wait(&mut stone, &level(), 5.0);
    let later = stone.velocity(1).unwrap().y;
    assert!((later - speed).abs() < 0.2, "{speed} {later}");
}

#[test]
fn a_river_takes_along_what_floats() {
    let river = WaterSurface {
        flow: Vec3::new(2.0, 0.0, 0.0),
        ..level()
    };
    let mut trunk = world(Shape::Box(Vec3::new(3.0, 0.5, 0.5)), 450.0, Vec3::ZERO);
    wait(&mut trunk, &river, 10.0);
    let speed = trunk.velocity(1).unwrap();
    assert!((speed.x - 2.0).abs() < 0.05, "{speed:?}");
}

#[test]
fn what_floats_on_still_water_comes_to_rest_and_costs_nothing() {
    let mut world = world(Shape::Box(Vec3::ONE), 500.0, Vec3::new(0.0, 0.1, 0.0));
    wait(&mut world, &level(), 30.0);
    assert!(world.body(1).unwrap().sleeping);
    let at = world.body(1).unwrap().transform.translation;
    wait(&mut world, &level(), 5.0);
    assert_eq!(world.body(1).unwrap().transform.translation, at);
}

/// How much of a character of 1.8 m at this height is below the surface.
fn share(y: f32) -> f32 {
    ((0.9 - y) / 1.8).clamp(0.0, 1.0)
}

#[test]
fn a_character_floats_swims_and_drifts() {
    let mut world = World::new(Config::default()).unwrap();
    let ground = Shape::Box(Vec3::new(100.0, 1.0, 100.0));
    let low = BodySpec::new(ground, BodyType::Static, Vec3::new(0.0, -6.5, 0.0));
    world.add(2, &low).unwrap();
    let spec = CharacterSpec::default();
    world
        .add_character(1, &spec, Vec3::new(0.0, 1.5, 0.0))
        .unwrap();
    let mut step = |floats: f32, flow: Vec3, seconds: f32, says: Option<Vec3>| {
        for _ in 0..(seconds / DT) as usize {
            let y = world.character(1).unwrap().position.y;
            let swim = Swim {
                share: share(y),
                floats,
                flow,
            };
            world.swim(1, Some(swim)).unwrap();
            if let Some(says) = says {
                // As most scripts do: up and down goes on as it was.
                let up = world.velocity(1).unwrap().y;
                world
                    .set_velocity(1, says + Vec3::Y * (up + says.y))
                    .unwrap();
            }
            world.step(DT).unwrap();
        }
        (world.character(1).unwrap(), world.velocity(1).unwrap())
    };
    // It jumps in, comes up again and stays with its head out.
    let (state, _) = step(0.85, Vec3::ZERO, 12.0, None);
    assert!((share(state.position.y) - 0.85).abs() < 0.02, "{state:?}");
    assert!(!state.grounded);
    let (after, _) = step(0.85, Vec3::ZERO, 3.0, Some(Vec3::new(2.0, 0.0, 0.0)));
    let way = after.position - state.position;
    assert!((3.0..4.5).contains(&way.x), "it swims: {way:?}");
    assert!(way.y.abs() < 0.05, "{way:?}");
    // A river takes it along, but that is not a speed of its own.
    step(0.85, Vec3::ZERO, 0.1, Some(Vec3::ZERO));
    let (drifted, own) = step(0.85, Vec3::new(0.0, 0.0, 1.5), 2.0, None);
    let way = drifted.position - after.position;
    assert!((way.z - 3.0).abs() < 0.2, "{way:?}");
    assert!(own.z.abs() < 0.01, "{own:?}");
    // With a heavy armour it goes down and walks on the ground.
    let (down, _) = step(1.5, Vec3::ZERO, 12.0, None);
    assert!(down.grounded, "{down:?}");
    assert!((down.position.y + 5.1).abs() < 0.05, "{down:?}");
}

/// It floats, so it does not sink onto the beach, and has to get up there all the same.
#[test]
fn a_swimmer_gets_onto_a_beach_and_not_onto_a_wall() {
    let ends = |degrees: f32| {
        let mut world = World::new(Config::default()).unwrap();
        let mut beach = BodySpec::new(
            Shape::Box(Vec3::new(60.0, 1.0, 20.0)),
            BodyType::Static,
            Vec3::new(10.0, -2.0, 0.0),
        );
        beach.transform.rotation = Quat::from_axis_angle(Vec3::Z, degrees.to_radians());
        world.add(2, &beach).unwrap();
        let spec = CharacterSpec::default();
        let from = Vec3::new(-4.0, -0.4, 0.0);
        world.add_character(1, &spec, from).unwrap();
        for _ in 0..(16.0 / DT) as usize {
            let y = world.character(1).unwrap().position.y;
            if y > 1.5 {
                break;
            }
            let share = share(y);
            let swim = (share > 0.0).then_some(Swim {
                share,
                floats: 0.85,
                flow: Vec3::ZERO,
            });
            world.swim(1, swim).unwrap();
            let up = world.velocity(1).unwrap().y;
            world.set_velocity(1, Vec3::new(4.0, up, 0.0)).unwrap();
            world.step(DT).unwrap();
        }
        world.character(1).unwrap()
    };
    for degrees in [10.0, 20.0, 35.0] {
        let state = ends(degrees);
        assert!(state.position.y > 1.5, "{degrees}: {state:?}");
    }
    // Too steep to walk on.
    let state = ends(70.0);
    assert!(state.position.y < 0.0, "{state:?}");
}
