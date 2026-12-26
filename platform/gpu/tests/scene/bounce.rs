//! Light that surfaces pass on to each other.
use super::*;

/// A room between -2 and 2 and from 0 to 3, whose walls are half a metre thick. The materials are
/// those of the floor, the ceiling, and the walls at -x, +x, -z and +z.
fn room(materials: [u32; 6]) -> Vec<Instance> {
    let slabs = [
        ([0.0, -0.25, 0.0], [2.5, 0.25, 2.5]),
        ([0.0, 3.25, 0.0], [2.5, 0.25, 2.5]),
        ([-2.25, 1.5, 0.0], [0.25, 1.5, 2.5]),
        ([2.25, 1.5, 0.0], [0.25, 1.5, 2.5]),
        ([0.0, 1.5, -2.25], [2.0, 1.5, 0.25]),
        ([0.0, 1.5, 2.25], [2.0, 1.5, 0.25]),
    ];
    let slabs = slabs.into_iter().zip(materials);
    slabs
        .map(|((at, half), material)| Instance::at(0, material, at).scaled(half))
        .collect()
}

fn bouncing(environment: Environment) -> Environment {
    Environment {
        bounce: 1.0,
        ..environment
    }
}

/// The picture after so many frames.
fn after(scene: &mut SceneCapture, frame: &Frame, frames: usize) -> CapturedImage {
    for _ in 1..frames {
        scene.capture(frame, 64, 64).expect("capture");
    }
    scene.capture(frame, 64, 64).expect("capture")
}

/// The linear light that a grey pixel stands for, up to where bright colours are rolled off.
fn light_of(value: f32) -> f32 {
    let (mut low, mut high) = (0.0, 0.8);
    for _ in 0..30 {
        let middle = 0.5 * (low + high);
        if shown([middle; 3])[1] < value {
            low = middle;
        } else {
            high = middle;
        }
    }
    0.5 * (low + high)
}

#[test]
fn light_adds_up_in_a_closed_room() {
    let _gpu = serial();
    // Every surface glows as brightly as the others and sends back half of what it gets, so all of
    // them are twice as bright as their glow, wherever one looks.
    let glow = 0.2;
    let surface = Surface {
        base_color: [0.5; 3],
        roughness: 1.0,
        emissive: [glow; 3],
        ..Surface::default()
    };
    let mut instances = room([0; 6]);
    instances.push(
        Instance::at(0, 0, [0.6, 0.5, -0.8])
            .turned(0.4)
            .scaled([0.5; 3]),
    );
    let mut scene = capture(&World {
        meshes: vec![Mesh::cuboid([1.0; 3])],
        materials: vec![surface.into()],
        instances,
        ..World::default()
    });
    let camera = Camera::look_at([-1.5, 1.6, 1.6], [0.6, 0.7, -0.8], 1.2);
    let image = after(&mut scene, &Frame::new(camera, bouncing(dark())), 60);
    let mut worst = 0.0_f32;
    let mut sum = 0.0;
    for (x, y) in (0..64).flat_map(|y| (0..64).map(move |x| (x, y))) {
        let light = light_of(f32::from(image.pixel(x, y)[1]));
        worst = worst.max((light - 2.0 * glow).abs());
        sum += light / 4096.0;
    }
    println!("{sum} on the whole, and up to {worst} off");
    assert!((sum - 2.0 * glow).abs() < 0.03 * glow, "{sum}");
    assert!(worst < 0.15 * glow, "{worst}");
}

#[test]
fn a_wall_gives_its_colour_to_the_floor_and_the_shadow() {
    let _gpu = serial();
    let red = Surface {
        base_color: [0.8, 0.05, 0.05],
        roughness: 1.0,
        ..Surface::default()
    };
    let mut scene = capture(&World {
        meshes: vec![plane(20.0), Mesh::cuboid([0.2, 2.0, 4.0])],
        materials: vec![grey(0.7, 1.0), red.into()],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 1, [-1.0, 2.0, 0.0]),
        ],
        ..World::default()
    });
    // The sun shines on the side of the wall that faces the place we look at.
    let sun = sunny(unit([1.0, 0.8, 0.0]), 2.0);
    let floor = |scene: &mut SceneCapture, environment| {
        let frame = Frame::new(overhead(0.3, 0.0, 2.0), environment);
        mean(&after(scene, &frame, 40), 30..34, 30..34)
    };
    let without = floor(&mut scene, sun);
    let with = floor(&mut scene, bouncing(sun));
    println!("{without:?} without, {with:?} with");
    assert!((without[0] - without[1]).abs() < 1.0);
    assert!(with[0] > with[1] + 8.0 && with[1] >= without[1] - 1.0);

    // With a sun from the other side the light there has been on the wall before.
    let sun = sunny(unit([-1.0, 0.8, 0.0]), 2.0);
    let dark = floor(&mut scene, sun);
    let lit = floor(&mut scene, bouncing(sun));
    println!("{dark:?} without, {lit:?} with");
    assert!(dark[0] < 1.0 && lit[0] > 4.0 && lit[0] > 4.0 * lit[1]);
}

fn lamp(at: Vec3) -> PointLight {
    PointLight {
        position: at,
        color: [3.0; 3],
        range: 12.0,
        shadow: true,
        ..PointLight::default()
    }
}

#[test]
fn a_wall_keeps_light_in_and_a_lamp_that_goes_out_leaves_the_dark() {
    let _gpu = serial();
    // Two rooms next to each other with a lamp in one of them.
    let mut instances = room([0; 6]);
    instances.extend(room([0; 6]).into_iter().map(|mut slab| {
        slab.transform[0][3] += 4.5;
        slab
    }));
    let mut scene = capture(&World {
        meshes: vec![Mesh::cuboid([1.0; 3])],
        materials: vec![grey(0.6, 1.0)],
        instances,
        ..World::default()
    });
    let look = |at: f32| Camera::look_at([at - 1.0, 1.5, 1.5], [at, 0.8, -1.5], 1.2);
    let lamps = [lamp([0.0, 2.2, 0.0])];
    let mut light = |x: f32, lights: &[PointLight], frames| {
        let frame = Frame {
            lights,
            ..Frame::new(look(x), bouncing(dark()))
        };
        light_of(mean(&after(&mut scene, &frame, frames), 0..64, 0..64)[1])
    };
    let here = light(0.0, &lamps, 40);
    let next_door = light(4.5, &lamps, 40);
    let soon = light(0.0, &[], 10);
    let later = light(0.0, &[], 80);
    println!("{here} here, {next_door} next door, {soon} soon after, {later} later");
    assert!(here > 0.1, "{here}");
    assert!(next_door < 0.01 * here, "{next_door} of {here}");
    // A sixth of a second, and a second and a half.
    assert!(soon < 0.33 * here, "{soon} of {here}");
    assert!(later < 0.01 * here, "{later} of {here}");
}

#[test]
fn light_without_probes_is_as_it_was() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(20.0), Mesh::sphere(1.0, 32)],
        materials: vec![grey(0.7, 0.4)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 0, [0.0, 1.0, 0.0]),
        ],
        ..World::default()
    });
    let camera = Camera::look_at([0.0, 2.0, 6.0], [0.0, 1.0, 0.0], 0.8);
    let mut sky = uniform(0.4);
    sky.sun.color = [1.0; 3];
    let before = after(&mut scene, &Frame::new(camera, sky), 1);
    let between = after(&mut scene, &Frame::new(camera, bouncing(sky)), 3);
    let again = after(&mut scene, &Frame::new(camera, sky), 1);
    assert!(before == again && before != between);
}
