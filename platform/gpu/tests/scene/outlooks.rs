//! What smooth surfaces show of what is not in the picture.
use super::bounce::{Block, after, bouncing, first_hit, light_of};
use super::*;

const WHITE: Vec3 = [0.35, 0.33, 0.3];

/// A room between -2 and 2 and from 0 to 3 with bright boards on its walls. All of it glows and sends nothing
/// back, so what a mirror shows is known.
fn boards() -> Vec<Block> {
    vec![
        ([[-2.3, 3.0, -2.3], [2.3, 3.3, 2.3]], [0.05; 3]),
        ([[-2.3, 0.0, -2.3], [-2.0, 3.0, 2.3]], [0.12, 0.02, 0.01]),
        ([[2.0, 0.0, -2.3], [2.3, 3.0, 2.3]], [0.01, 0.08, 0.02]),
        ([[-2.0, 0.0, -2.3], [2.0, 3.0, -2.0]], [0.02, 0.03, 0.12]),
        ([[-2.0, 0.0, 2.0], [2.0, 3.0, 2.3]], [0.06, 0.05, 0.04]),
        ([[-2.0, 1.0, -0.9], [-1.95, 2.2, 0.1]], WHITE),
        ([[1.95, 0.7, -1.2], [2.0, 2.4, -0.4]], WHITE),
        ([[-0.6, 1.2, -2.0], [0.9, 2.0, -1.95]], WHITE),
        ([[-1.2, 0.9, 1.95], [-0.4, 2.6, 2.0]], WHITE),
        ([[0.3, 2.95, -0.8], [1.1, 3.0, 0.9]], WHITE),
    ]
}

/// These blocks, on a floor of the first material.
fn on_a_floor(blocks: &[Block], floor: Surface) -> World {
    let glows = blocks.iter().map(|(_, light)| {
        let surface = Surface {
            base_color: [0.0; 3],
            roughness: 1.0,
            emissive: *light,
            ..Surface::default()
        };
        surface.into()
    });
    let solid = (1..).zip(blocks).map(|(i, ([low, high], _))| {
        let middle = std::array::from_fn(|k| (low[k] + high[k]) * 0.5);
        let half: Vec3 = std::array::from_fn(|k| (high[k] - low[k]) * 0.5);
        Instance::at(0, i, middle).scaled(half)
    });
    let ground = Instance::at(0, 0, [0.0, -0.25, 0.0]).scaled([12.0, 0.25, 12.0]);
    World {
        meshes: vec![Mesh::cuboid([1.0; 3])],
        materials: std::iter::once(floor.into()).chain(glows).collect(),
        instances: std::iter::once(ground).chain(solid).collect(),
        ..World::default()
    }
}

fn mirroring(environment: Environment) -> Environment {
    Environment {
        mirrors: 1.0,
        ..bouncing(environment)
    }
}

const EYE: Vec3 = [0.3, 2.6, 0.4];

/// Down at the floor, with no wall in the picture.
fn down() -> Camera {
    Camera {
        up: [0.0, 0.0, -1.0],
        ..Camera::look_at(EYE, [0.3, 0.0, 0.3], 0.9)
    }
}

/// How far the picture of a floor that sends back `share` of what comes from above is from what it should be, as
/// a share of that.
fn off(image: &CapturedImage, blocks: &[Block], share: impl Fn(f32) -> f32) -> f32 {
    let (mut off, mut all) = (0.0, 0.0);
    for (x, y) in (0..32).flat_map(|y| (0..32).map(move |x| (x * 2, y * 2))) {
        let wide = |at: u32| ((at as f32 + 1.0) / 32.0 - 1.0) * 0.45_f32.tan();
        let dir = unit([wide(x), -1.0, -0.1 / 2.6 + wide(y)]);
        let p: Vec3 = std::array::from_fn(|k| EYE[k] - dir[k] * EYE[1] / dir[1]);
        let hit = first_hit(blocks, p, [dir[0], -dir[1], dir[2]]);
        let light = hit.map_or([0.0; 3], |(.., light)| light);
        let want = shown(light.map(|l| l * share(-dir[1])));
        let got = mean(image, x..x + 2, y..y + 2);
        for (got, want) in got.into_iter().zip(want) {
            off += (got - want).abs();
            all += want;
        }
    }
    off / all
}

fn metal(roughness: f32) -> Surface {
    Surface {
        base_color: [0.9; 3],
        metallic: 1.0,
        roughness,
        ..Surface::default()
    }
}

#[test]
fn smooth_surfaces_show_what_is_not_in_the_picture() {
    let _gpu = serial();
    let blocks = boards();
    let mut scene = capture(&on_a_floor(&blocks, metal(0.05)));
    let probes = after(&mut scene, &Frame::new(down(), bouncing(dark())), 200);
    let outlooks = after(&mut scene, &Frame::new(down(), mirroring(dark())), 300);
    let [probes, outlooks] = [probes, outlooks].map(|image| off(&image, &blocks, |_| 0.9));
    println!("metal: {probes:.3} of the light is off with probes, {outlooks:.3} with outlooks");

    // Something polished that is no metal, such as a window or wet stone.
    let polished = Surface {
        base_color: [0.0; 3],
        roughness: 0.05,
        ..Surface::default()
    };
    let bright: Vec<Block> = (blocks.iter())
        .map(|(ends, light)| (*ends, light.map(|l| l * 4.0)))
        .collect();
    let mut scene = capture(&on_a_floor(&bright, polished));
    let image = after(&mut scene, &Frame::new(down(), mirroring(dark())), 300);
    let glossy = off(&image, &bright, |up| 0.04 + 0.96 * (1.0 - up).powi(5));
    println!("polished: {glossy:.3} is off");
    assert!(outlooks < 0.2 && outlooks < 0.4 * probes, "{outlooks}");
    assert!(glossy < 0.25, "{glossy}");
}

#[test]
fn a_mirror_forgets_a_lamp_that_goes_out_and_shows_no_other_room() {
    let _gpu = serial();
    // Two rooms with a wall between them, and a lamp in the one that is not looked at.
    let wall = |ends| (ends, [0.0; 3]);
    let blocks = [
        wall([[-2.3, 3.0, -2.3], [6.6, 3.3, 2.3]]),
        wall([[-2.3, 0.0, -2.3], [-2.0, 3.0, 2.3]]),
        wall([[2.0, 0.0, -2.3], [2.3, 3.0, 2.3]]),
        wall([[6.3, 0.0, -2.3], [6.6, 3.0, 2.3]]),
        wall([[-2.0, 0.0, -2.3], [6.6, 3.0, -2.0]]),
        wall([[-2.0, 0.0, 2.0], [6.6, 3.0, 2.3]]),
    ];
    let mut world = on_a_floor(&blocks, metal(0.1));
    for material in &mut world.materials[1..] {
        *material = Surface {
            base_color: [0.7; 3],
            roughness: 1.0,
            ..Surface::default()
        }
        .into();
    }
    let mut scene = capture(&world);
    let lamp = |x: f32| PointLight {
        position: [x, 2.0, 0.3],
        color: [4.0; 3],
        range: 8.0,
        shadow: true,
        ..PointLight::default()
    };
    let light = |scene: &mut SceneCapture, lights: &[PointLight], frames, mirrors| {
        let environment = Environment {
            mirrors,
            ..bouncing(dark())
        };
        let frame = Frame {
            lights,
            ..Frame::new(down(), environment)
        };
        mean(&after(scene, &frame, frames), 0..64, 0..64).map(light_of)[1]
    };
    // What the walls send to each other goes no sooner than probes forget it, and that is enough for both.
    let [probes, outlooks] = [0.0, 1.0].map(|mirrors| {
        let with = light(&mut scene, &[lamp(-0.5)], 300, mirrors);
        [
            with,
            light(&mut scene, &[], 40, mirrors),
            light(&mut scene, &[], 200, mirrors),
        ]
    });
    let there = light(&mut scene, &[lamp(4.2)], 300, 1.0);
    println!("{probes:?} and {outlooks:?} with a lamp and after it, {there} from the other room");
    assert!(probes[0] > 0.1 && (outlooks[0] / probes[0] - 1.0).abs() < 0.2);
    for (probes, outlooks) in probes.into_iter().zip(outlooks).skip(1) {
        assert!(outlooks < 1.1 * probes, "{outlooks} and {probes}");
    }
    assert!(there < 0.01 * outlooks[0], "{there}");
}
