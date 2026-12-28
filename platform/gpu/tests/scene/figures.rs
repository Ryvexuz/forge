//! What figures keep bounced light from.
use super::bounce::light_of;
use super::models::{File, HERE, factors};
use super::*;
use gpu::scene::{Model, Placed};
use std::f32::consts::{PI, TAU};

const RADIUS: f32 = 0.25;
const HEIGHT: f32 = 1.8;
const SPOTS: [f32; 5] = [0.4, 0.6, 0.9, 1.3, 2.0];

/// A black post on the ground, whose upper half has a joint of its own.
fn post() -> Model {
    let around = 24;
    let mut mesh = Mesh::default();
    for row in 0..=12 {
        for i in 0..around {
            let (s, c) = (TAU * i as f32 / around as f32).sin_cos();
            let position = [RADIUS * c, HEIGHT * row as f32 / 12.0, RADIUS * s];
            mesh.vertices.push(Vertex::new(position, [c, 0.0, s]));
        }
    }
    for (row, i) in (0..12).flat_map(|row| (0..around).map(move |i| (row, i))) {
        let next = (i + 1) % around;
        let [a, b] = [row * around + i, row * around + next];
        let [c, d] = [a + around, b + around];
        mesh.indices.extend([a, c, b, b, c, d]);
    }
    let mut file = File::new(&mesh, &factors([0.0; 3], 0.0, 1.0));
    let upper = |v: &Vertex| f32::from(u8::from(v.position[1] > 0.5 * HEIGHT + 0.01));
    file.skin(mesh.vertices.iter().map(upper));
    file.read()
}

/// How far a level ray from `from` goes until it meets the post.
fn reach(from: [f32; 2], way: [f32; 2]) -> Option<f32> {
    let along = -(from[0] * way[0] + from[1] * way[1]);
    let off = from[0] * from[0] + from[1] * from[1] - along * along;
    let half = RADIUS * RADIUS - off;
    (half > 0.0 && along > 0.0).then(|| along - half.sqrt())
}

/// The share of the light on the ground that the post takes, at places along x.
fn taken(world: &World, environment: Environment, spots: &[f32]) -> Vec<f32> {
    let mut scene = capture(world);
    let post = scene.renderer_mut().add_model(&post()).unwrap();
    let mut light = |models: &[Placed]| -> Vec<f32> {
        let at = |x: &f32| {
            // From the side, so that the post is not in the way.
            let camera = Camera::look_at([*x, 3.0, 0.01], [*x, 0.0, 0.0], 0.05);
            let mut frame = Frame::new(camera, environment);
            frame.models = models;
            // Until probes have settled.
            for _ in 0..200 {
                scene.capture(&frame, 64, 64).expect("capture");
            }
            let image = scene.capture(&frame, 64, 64).expect("capture");
            light_of(mean(&image, 24..40, 24..40)[1])
        };
        spots.iter().map(at).collect()
    };
    let open = light(&[]);
    let beside = light(&[Placed::new(post, HERE)]);
    open.iter().zip(&beside).map(|(o, b)| 1.0 - b / o).collect()
}

#[test]
fn ground_beside_a_figure_gets_less_of_an_even_sky() {
    let _gpu = serial();
    let world = World {
        meshes: vec![plane(20.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    };
    let environment = Environment {
        bounce: 1.0,
        ..uniform(0.6)
    };
    let found = taken(&world, environment, &SPOTS);
    for (x, found) in SPOTS.iter().zip(&found) {
        // In each direction the post hides the sky up to its top.
        let steps = 2000;
        let hidden = |i: i32| {
            let (s, c) = (PI * (i as f32 + 0.5) / steps as f32 - 0.5 * PI).sin_cos();
            let away = reach([*x, 0.0], [-c, s])?;
            Some(HEIGHT * HEIGHT / (HEIGHT * HEIGHT + away * away))
        };
        let sum: f32 = (0..steps).filter_map(hidden).sum();
        let should = sum * 0.5 / steps as f32;
        println!("{x} m: {found} of {should}");
        assert!(*found > 0.6 * should && *found < 1.1 * should + 0.01);
    }
}

#[test]
fn ground_behind_a_figure_gets_less_of_light_from_one_side() {
    let _gpu = serial();
    // A wall that glows at one end of a black hall.
    let black = grey(0.0, 1.0);
    let bright = Surface {
        base_color: [0.0; 3],
        roughness: 1.0,
        emissive: [2.0; 3],
        ..Surface::default()
    };
    let slab = |material, at: Vec3, half: Vec3| Instance::at(1, material, at).scaled(half);
    let world = World {
        meshes: vec![plane(20.0), Mesh::cuboid([1.0; 3])],
        materials: vec![grey(0.5, 1.0), black, bright.into()],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            slab(2, [6.2, 2.0, 0.0], [0.2, 2.0, 4.0]),
            slab(1, [-6.2, 2.0, 0.0], [0.2, 2.0, 4.0]),
            slab(1, [0.0, 2.0, 4.2], [6.4, 2.0, 0.2]),
            slab(1, [0.0, 2.0, -4.2], [6.4, 2.0, 0.2]),
        ],
        ..World::default()
    };
    let environment = Environment {
        bounce: 1.0,
        ..dark()
    };
    let spots = [-1.3, -0.8, 0.8];
    let found = taken(&world, environment, &spots);
    let should = spots.map(|x| {
        let (mut all, mut hidden) = (0.0, 0.0);
        for (y, z) in (0..100).flat_map(|y| (0..200).map(move |z| (y, z))) {
            let [y, z] = [(y as f32 + 0.5) * 0.04, (z as f32 + 0.5) * 0.04 - 4.0];
            let across = 6.0 - x;
            let level = (across * across + z * z).sqrt();
            let far = level * level + y * y;
            let light = y * across / (far * far);
            all += light;
            let met = reach([x, 0.0], [across / level, z / level]);
            if met.is_some_and(|away| away < level && away * y / level < HEIGHT) {
                hidden += light;
            }
        }
        hidden / all
    });
    println!("{found:?} of {should:?}");
    assert!(found[0] > 0.4 * should[0] && found[0] < 1.1 * should[0]);
    assert!(found[1] > 0.4 * should[1] && found[1] < 1.1 * should[1]);
    // On the side of the light it hardly matters.
    assert!(should[2] < 0.01 && found[2] < 0.3 * found[1]);
}

#[test]
fn a_figure_stands_in_the_light_of_lamps_without_shadow_maps() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(20.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let post = scene.renderer_mut().add_model(&post()).unwrap();
    let mut environment = dark();
    environment.post.occlusion = 1.0;
    let lights = |shadow| {
        [PointLight {
            position: [2.5, 3.0, 0.0],
            color: [6.0; 3],
            range: 12.0,
            radius: 0.15,
            shadow,
            ..PointLight::default()
        }]
    };
    let (plain, mapped) = (lights(false), lights(true));
    let mut light = |models: &[Placed], lights: &[PointLight], [x, z]: [f32; 2]| {
        let camera = Camera::look_at([x, 3.5, z + 0.01], [x, 0.0, z], 0.03);
        let mut frame = Frame::new(camera, environment);
        (frame.models, frame.lights) = (models, lights);
        // Maps of lamps take turns.
        scene.capture(&frame, 64, 64).expect("capture");
        let image = scene.capture(&frame, 64, 64).expect("capture");
        light_of(mean(&image, 24..40, 24..40)[1])
    };
    let there = [Placed::new(post, HERE)];
    // Behind it, half in its shadow, beside that, past its end and on the side of the lamp.
    let spots = [
        ([-0.8, 0.0], 0.0),
        ([-1.6, 0.1], 0.0),
        ([-1.2, 0.39], 0.5),
        ([-1.2, 0.9], 1.0),
        ([-5.5, 0.0], 1.0),
        ([0.8, 0.0], 1.0),
    ];
    for (spot, should) in spots {
        let open = light(&[], &plain, spot);
        let ours = light(&there, &plain, spot) / open;
        let map = light(&there, &mapped, spot) / open;
        println!("{spot:?}: {ours} is left, and {map} with a map");
        let far = if should == 0.5 { 0.3 } else { 0.1 };
        assert!((ours - should).abs() < far);
        assert!((ours - map).abs() < 2.0 * far);
    }
}
