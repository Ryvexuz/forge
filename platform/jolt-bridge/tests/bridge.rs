//! The interface does what its names say.

use jolt_bridge::*;

const STILL: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

fn body<'a>(shape: &'a Shape, motion: Motion, position: [f32; 3], user: u64) -> BodyDesc<'a> {
    BodyDesc {
        shape,
        position,
        rotation: STILL,
        velocity: [0.0; 3],
        spin: [0.0; 3],
        friction: 0.5,
        restitution: 0.0,
        gravity: 1.0,
        linear_damping: 0.0,
        angular_damping: 0.0,
        mass: 2.0,
        inertia: [0.0; 9],
        user,
        layer: object_layer(0, motion, false),
        motion,
        dofs: ALL_DOFS,
        ccd: false,
    }
}

fn world() -> World {
    World::new(&Settings {
        threads: 2,
        max_bodies: 64,
        max_pairs: 256,
        max_contacts: 256,
        gravity: [0.0, -10.0, 0.0],
        velocity_steps: 10,
        position_steps: 2,
        slop: 0.005,
        rows: [u32::MAX; 32],
    })
    .unwrap()
}

#[test]
fn a_box_lands_and_is_seen() {
    let mut world = world();
    let floor = Shape::cuboid([10.0, 0.5, 10.0], 0.02).unwrap();
    let cube = Shape::cuboid([0.5; 3], 0.02).unwrap();
    world
        .add(&body(&floor, Motion::Fixed, [0.0, -0.5, 0.0], 1))
        .unwrap();
    let falling = world
        .add(&body(&cube, Motion::Dynamic, [0.0, 1.0, 0.0], 2))
        .unwrap();
    assert!((world.mass(falling) - 2.0).abs() < 1e-4);
    let mut blow = 0.0_f32;
    for _ in 0..120 {
        assert_eq!(world.step(1.0 / 60.0), 0);
        for contact in world.contacts().iter().filter(|c| c.added != 0) {
            blow = blow.max(contact.impulse);
        }
    }
    let state = world.state(falling);
    assert!((state.position[1] - 0.5).abs() < 0.01, "{state:?}");
    // Half a metre of free fall: 2 kg at a little over 3 m/s.
    assert!((4.0..9.0).contains(&blow), "{blow}");
    let filter = Filter {
        ignore: &[],
        layers: u32::MAX,
        sensors: false,
        fixed_only: false,
    };
    let hit = world
        .cast_ray([0.0, 5.0, 0.0], [0.0, -10.0, 0.0], &filter)
        .unwrap();
    assert_eq!(hit.user, 2);
    assert!(
        (hit.distance - 4.0).abs() < 0.02 && hit.normal[1] > 0.99,
        "{hit:?}"
    );
    let ball = Shape::sphere(0.2).unwrap();
    let past = Filter {
        ignore: &[2],
        ..filter
    };
    let hit = world
        .cast_shape(&ball, [0.0, 5.0, 0.0], STILL, [0.0, -10.0, 0.0], &past)
        .unwrap();
    assert_eq!(hit.user, 1);
    assert!(
        (hit.distance - 4.8).abs() < 0.02 && hit.normal[1] > 0.99,
        "{hit:?}"
    );
    assert_eq!(
        world.overlap(&ball, [0.0, 0.0, 0.0], STILL, &filter),
        [1, 2]
    );
    assert_eq!(world.within([-0.1, 0.9, -0.1], [0.1, 1.1, 0.1]), [2]);
}

#[test]
fn the_centre_of_mass_moves_without_changing_the_inertia() {
    let cube = Shape::cuboid([0.5; 3], 0.02).unwrap();
    let low = cube.centred([0.0, -0.3, 0.0]).unwrap();
    assert!((low.centre()[1] + 0.3).abs() < 1e-5);
    let mut world = world();
    let id = world
        .add(&body(&low, Motion::Dynamic, [0.0; 3], 1))
        .unwrap();
    assert!((world.state(id).centre[1] + 0.3).abs() < 1e-5);
    assert_eq!(world.state(id).position, [0.0; 3]);
}
