//! Light that surfaces pass on to each other.
use super::models::File;
use super::*;
use gpu::scene::Panorama;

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

pub(super) fn bouncing(environment: Environment) -> Environment {
    Environment {
        bounce: 1.0,
        ..environment
    }
}

/// The picture after so many frames.
pub(super) fn after(scene: &mut SceneCapture, frame: &Frame, frames: usize) -> CapturedImage {
    for _ in 1..frames {
        scene.capture(frame, 64, 64).expect("capture");
    }
    scene.capture(frame, 64, 64).expect("capture")
}

/// The linear light that a grey pixel stands for, up to where bright colours are rolled off.
pub(super) fn light_of(value: f32) -> f32 {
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

/// A box from one corner to the other and how much of each colour it sends back.
pub(super) type Block = ([Vec3; 2], Vec3);

/// What a ray meets first: how far away, the normal, and the colour.
pub(super) fn first_hit(blocks: &[Block], start: Vec3, dir: Vec3) -> Option<(f32, Vec3, Vec3)> {
    let mut found: Option<(f32, Vec3, Vec3)> = None;
    for ([low, high], color) in blocks {
        let (mut near, mut far, mut axis) = (f32::MIN, f32::MAX, 0);
        for k in 0..3 {
            let over = 1.0 / if dir[k].abs() < 1e-12 { 1e-12 } else { dir[k] };
            let (a, b) = ((low[k] - start[k]) * over, (high[k] - start[k]) * over);
            if a.min(b) > near {
                (near, axis) = (a.min(b), k);
            }
            far = far.min(a.max(b));
        }
        if near > 1e-4 && near < far && found.is_none_or(|(best, ..)| near < best) {
            let mut normal = [0.0; 3];
            normal[axis] = -dir[axis].signum();
            found = Some((near, normal, *color));
        }
    }
    found
}

/// Light that comes to the eye, found by paths that go from surface to surface at random, all of
/// them matt. The sun has no size, and the sky is the same everywhere.
fn traced(blocks: &[Block], ray: (Vec3, Vec3), sun: (Vec3, f32), sky: f32, dice: &mut u32) -> Vec3 {
    let mut chance = || {
        *dice = dice.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
        let word = ((*dice >> ((*dice >> 28) + 4)) ^ *dice).wrapping_mul(277_803_737);
        ((word >> 22) ^ word) as f32 / 4_294_967_296.0
    };
    let (mut start, mut dir) = ray;
    let (mut light, mut left) = ([0.0; 3], [1.0; 3]);
    for _ in 0..12 {
        let Some((away, normal, color)) = first_hit(blocks, start, dir) else {
            return std::array::from_fn(|k| light[k] + left[k] * sky);
        };
        start = std::array::from_fn(|k| start[k] + dir[k] * away + normal[k] * 1e-3);
        left = std::array::from_fn(|k| left[k] * color[k]);
        let facing = dot(normal, sun.0);
        if facing > 0.0 && first_hit(blocks, start, sun.0).is_none() {
            for k in 0..3 {
                light[k] += left[k] * sun.1 * facing / std::f32::consts::PI;
            }
        }
        // As often in a direction as light from there counts.
        let up = 2.0 * chance() - 1.0;
        let (turn, wide) = (6.283_185_5 * chance(), (1.0 - up * up).max(0.0).sqrt());
        let ball = [wide * turn.cos(), up, wide * turn.sin()];
        dir = unit(std::array::from_fn(|k| ball[k] + normal[k] * 1.0001));
    }
    light
}

/// Ten metres by three by eight, with two windows in the wall at +x.
fn windowed_room() -> (Vec<Block>, World) {
    let (white, red) = ([0.75; 3], [0.6, 0.08, 0.06]);
    let (wood, blue) = ([0.42, 0.27, 0.15], [0.25, 0.3, 0.6]);
    let blocks: Vec<Block> = vec![
        ([[-5.3, -0.3, -4.3], [5.3, 0.0, 4.3]], wood),
        ([[-5.3, 3.0, -4.3], [5.3, 3.3, 4.3]], white),
        ([[-5.3, 0.0, -4.3], [-5.0, 3.0, 4.3]], red),
        ([[-5.0, 0.0, -4.3], [5.3, 3.0, -4.0]], white),
        ([[-5.0, 0.0, 4.0], [5.3, 3.0, 4.3]], white),
        ([[5.0, 0.0, -4.0], [5.3, 0.8, 4.0]], white),
        ([[5.0, 2.4, -4.0], [5.3, 3.0, 4.0]], white),
        ([[5.0, 0.8, -4.0], [5.3, 2.4, -3.0]], white),
        ([[5.0, 0.8, -1.0], [5.3, 2.4, 1.0]], white),
        ([[5.0, 0.8, 3.0], [5.3, 2.4, 4.0]], white),
        ([[-2.2, 0.0, -2.4], [-0.8, 0.75, -1.0]], blue),
        ([[-4.6, 0.0, 1.0], [-3.8, 2.0, 2.6]], wood),
        ([[-30.0, -0.6, -30.0], [30.0, -0.4, 30.0]], [0.3; 3]),
    ];
    let world = world_of(&blocks);
    (blocks, world)
}

fn world_of(blocks: &[Block]) -> World {
    let half = |k: usize, [low, high]: [Vec3; 2]| (high[k] - low[k]) * 0.5;
    World {
        meshes: vec![Mesh::cuboid([1.0; 3])],
        materials: (blocks.iter())
            .map(|(_, color)| {
                let surface = Surface {
                    base_color: *color,
                    roughness: 1.0,
                    ..Surface::default()
                };
                surface.into()
            })
            .collect(),
        instances: (0..)
            .zip(blocks)
            .map(|(i, (ends, _))| {
                let middle = std::array::from_fn(|k| (ends[0][k] + ends[1][k]) * 0.5);
                Instance::at(0, i, middle).scaled([0, 1, 2].map(|k| half(k, *ends)))
            })
            .collect(),
        ..World::default()
    }
}

/// Where the eye is in there, and what it looks at.
const ROOM_VIEW: (Vec3, Vec3) = ([4.2, 1.6, 3.4], [-2.0, 1.2, -2.0]);
const SIDE: usize = 64;

/// What comes to the eye in there for each pixel, found by paths of light.
fn truth_of(
    blocks: &[Block],
    (eye, target): (Vec3, Vec3),
    sun: (Vec3, f32),
    sky: f32,
) -> Vec<Vec3> {
    let ahead = unit(std::array::from_fn(|k| target[k] - eye[k]));
    let right = unit([-ahead[2], 0.0, ahead[0]]);
    let up = [
        right[1] * ahead[2] - right[2] * ahead[1],
        right[2] * ahead[0] - right[0] * ahead[2],
        right[0] * ahead[1] - right[1] * ahead[0],
    ];
    let mut truth = vec![[0.0; 3]; SIDE * SIDE];
    std::thread::scope(|scope| {
        for (y, row) in truth.chunks_mut(SIDE).enumerate() {
            scope.spawn(move || {
                for (x, pixel) in row.iter_mut().enumerate() {
                    let mut dice = (y * SIDE + x) as u32 * 7919 + 1;
                    let wide = |at: usize| (at as f32 + 0.5) / 32.0 - 1.0;
                    let (across, down) = (wide(x) * 0.6_f32.tan(), wide(y) * 0.6_f32.tan());
                    let dir = |k: usize| ahead[k] + right[k] * across - up[k] * down;
                    let ray = (eye, unit(std::array::from_fn(dir)));
                    for _ in 0..200 {
                        let light = traced(blocks, ray, sun, sky, &mut dice);
                        for k in 0..3 {
                            pixel[k] += light[k] / 200.0;
                        }
                    }
                }
            });
        }
    });
    truth
}

/// How far off squares of eight by eight pixels are on the whole.
fn squares_off(image: &CapturedImage, truth: &[Vec3]) -> f32 {
    let mut all = 0.0;
    let mut grid = String::new();
    for square in 0..64 {
        let (left, top) = (square % 8 * 8, square / 8 * 8);
        let is = mean(image, left..left + 8, top..top + 8);
        let mut should = [0.0; 3];
        for (x, y) in (top..top + 8).flat_map(|y| (left..left + 8).map(move |x| (x, y))) {
            let pixel = shown(truth[y as usize * SIDE + x as usize]);
            for k in 0..3 {
                should[k] += pixel[k] / 64.0;
            }
        }
        let gap: Vec3 = std::array::from_fn(|k| is[k] - should[k]);
        all += gap.iter().map(|g| g.abs()).sum::<f32>() / 192.0;
        grid += &format!("{:4.0}{:4.0}{:4.0} ", gap[0], gap[1], gap[2]);
        if square % 8 == 7 {
            grid += "\n";
        }
    }
    println!("{all} off\n{grid}");
    all
}

#[test]
fn a_room_with_windows_looks_as_paths_of_light_say() {
    let _gpu = serial();
    let (blocks, world) = windowed_room();
    let (sun, sky) = ((unit([0.8, 0.6, 0.15]), 6.0), 0.8);
    let environment = Environment {
        sun: sunny(sun.0, sun.1).sun,
        ..uniform(sky)
    };
    let truth = truth_of(&blocks, ROOM_VIEW, sun, sky);
    let camera = Camera::look_at(ROOM_VIEW.0, ROOM_VIEW.1, 1.2);
    let mut scene = capture(&world);
    let without = after(&mut scene, &Frame::new(camera, environment), 1);
    let with = after(&mut scene, &Frame::new(camera, bouncing(environment)), 120);
    let (without, with) = (squares_off(&without, &truth), squares_off(&with, &truth));
    assert!(
        with < 8.0 && with < 0.35 * without,
        "{with} against {without}"
    );
}

/// How far the picture of the studio is turned against the world.
const TURN: f32 = 0.6;

/// A studio with one lamp seven degrees wide that gives so much light, and little from everywhere else.
fn studio(toward: Vec3, power: f32, sky: f32) -> Panorama {
    let (sin, cos) = TURN.sin_cos();
    // Where the lamp is in the picture.
    let there = [
        cos * toward[0] - sin * toward[2],
        toward[1],
        sin * toward[0] + cos * toward[2],
    ];
    let edge = 3.5_f32.to_radians().cos();
    let around = 2.0 * std::f32::consts::PI * (1.0 - edge);
    let (width, height) = (512, 256);
    let pixels = (0..width * height).map(|i| {
        let turn = ((i % width) as f32 + 0.5) / width as f32 * 2.0 - 1.0;
        let tilt = 0.5 - ((i / width) as f32 + 0.5) / height as f32;
        let (sin, cos) = (turn * std::f32::consts::PI).sin_cos();
        let (up, flat) = (tilt * std::f32::consts::PI).sin_cos();
        let is_lamp = dot([flat * cos, up, flat * sin], there) > edge;
        [if is_lamp { power / around } else { sky }; 3]
    });
    Panorama {
        width,
        height,
        pixels: pixels.collect(),
    }
}

#[test]
fn a_small_lamp_in_a_photographed_sky_lights_a_room() {
    let _gpu = serial();
    let (blocks, world) = windowed_room();
    // A dark studio with one lamp seven degrees wide, which is a sun to the paths. It lights everything only
    // by way of the probes, so its spots on the floor are soft. Rays that do not look for it seldom meet it, and
    // then this is 11 off.
    let (toward, power, sky) = (unit([0.8, 0.6, 0.15]), 6.0, 0.05);
    let picture = studio(toward, power, sky);
    let truth = truth_of(&blocks, ROOM_VIEW, (toward, power), sky);
    let camera = Camera::look_at(ROOM_VIEW.0, ROOM_VIEW.1, 1.2);
    let mut scene = capture(&world);
    scene.renderer_mut().set_panorama(Some(&picture)).unwrap();
    let frame = Frame::new(camera, bouncing(super::models::surrounded(TURN)));
    let with = after(&mut scene, &frame, 240);
    let off = squares_off(&with, &truth);
    let light =
        |at: &dyn Fn(usize) -> f32| (0..SIDE * SIDE).map(at).sum::<f32>() / (SIDE * SIDE) as f32;
    let is = light(&|i| light_of(f32::from(with.rgba[i * 4 + 1])));
    let should = light(&|i| truth[i][1].min(0.8));
    println!("{off} off, {is} where it should be {should}");
    assert!(off < 9.0, "{off}");
    assert!((is / should - 1.0).abs() < 0.08, "{is} for {should}");
}

/// Under a roof of one leaf that sends nothing back, all light is what comes through it.
#[test]
fn a_ball_with_nothing_around_it_is_as_the_sky_lights_it() {
    let _gpu = serial();
    // Few faces, so that each of them would show if the light changed from one to the next.
    let mut scene = capture(&World {
        meshes: vec![Mesh::sphere(1.0, 8)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let lamp = unit([0.4, 0.7, 0.5]);
    scene
        .renderer_mut()
        .set_panorama(Some(&studio(lamp, 1.0, 0.15)))
        .expect("panorama");
    let mut env = super::models::surrounded(TURN);
    env.post.occlusion = 0.0;
    for eye in [[2.0, 1.5, 2.5], [-2.0, 2.0, 2.0], [1.5, -2.0, 2.0]] {
        let camera = Camera::look_at(eye, [0.0; 3], 0.6);
        let size = (64, 64);
        let want = scene
            .capture(&Frame::new(camera, env), size.0, size.1)
            .expect("capture");
        let got = after(&mut scene, &Frame::new(camera, bouncing(env)), 40);
        let (mut sum, mut most, mut count) = (0.0, 0.0_f32, 0.0);
        for (a, b) in got.rgba.iter().zip(&want.rgba) {
            let off = f32::from(*a) - f32::from(*b);
            (sum, most, count) = (sum + off.abs(), most.max(off.abs()), count + 1.0);
        }
        println!("{} on average, {most} at most", sum / count);
        // The few texels of a probe alone would make it 1.3 to 2.6 off, and up to 13.
        assert!(sum / count < 0.2 && most < 5.0, "{} {most}", sum / count);
    }
}

#[test]
fn leaves_in_the_sun_light_what_is_below_them() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(40.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let through = [0.3, 0.5, 0.1];
    // Drawn from one side only, as many are. The floor is lit all the same where probes see the others.
    let of = format!(
        r#"{{"alphaMode":"MASK","doubleSided":false,
        "pbrMetallicRoughness":{{"baseColorFactor":[0.8,0.8,0.8,1],"metallicFactor":0,"roughnessFactor":1}},
        "extensions":{{"KHR_materials_diffuse_transmission":{{
        "diffuseTransmissionFactor":1.0,"diffuseTransmissionColorFactor":{through:?}}}}}}}"#
    );
    // So wide that it makes no difference that probes stand a little nearer to it than the floor.
    let (half, high) = (6.0, 2.0);
    let model = File::new(&plane(half), &of).read();
    let model = scene.renderer_mut().add_model(&model).unwrap();
    let place = |up: f32| {
        [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, up, 0.0, high],
            [0.0, 0.0, up, 0.0],
        ]
    };
    let sun = 6.0;
    let camera = Camera::look_at([0.0, 1.2, 1.6], [0.0; 3], 0.3);
    // How much of what a place on the floor sees is the roof above its middle.
    let x = half / high;
    let wide = (1.0 + x * x).sqrt();
    let part = 4.0 * x / wide * (x / wide).atan() / std::f32::consts::PI;
    // With either of its sides up.
    for up in [1.0, -1.0] {
        let models = [gpu::scene::Placed::new(model, place(up))];
        let frame = Frame {
            models: &models,
            ..Frame::new(camera, bouncing(sunny([0.0, 1.0, 0.0], sun)))
        };
        let image = after(&mut scene, &frame, 200);
        let is = mean(&image, 24..40, 24..40).map(light_of);
        println!("{is:?} of the sun, side {up}");
        for (is, through) in is.into_iter().zip(through) {
            let wanted = 0.5 * through * part * sun / std::f32::consts::PI;
            assert!(
                (is - wanted).abs() < 0.1 * wanted + 0.01,
                "{is} instead of {wanted}, side {up}"
            );
        }
    }
}

/// Rays meet fewer leaves than there are, but as much of them.
#[test]
fn leaves_that_are_there_by_a_part_let_the_rest_of_the_sky_through() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(40.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    // A roof two metres up, which reaches far to all sides.
    let (half, high, count) = (8.0, 2.0, 40);
    let mut roof = Mesh {
        vertices: Vec::new(),
        indices: Vec::new(),
    };
    for (i, k) in (0..count).flat_map(|i| (0..count).map(move |k| (i, k))) {
        let first = roof.vertices.len() as u32;
        let side = 2.0 * half / count as f32;
        for (a, b) in [(0, 0), (1, 0), (1, 1), (0, 1)] {
            let at = [i + a, k + b].map(|n| n as f32 * side - half);
            roof.vertices.push(Vertex {
                uv: [a as f32, b as f32],
                ..Vertex::new([at[0], high, at[1]], [0.0, 1.0, 0.0])
            });
        }
        roof.indices.extend([0, 2, 1, 0, 3, 2].map(|n| first + n));
    }
    let sky = 0.8;
    let camera = Camera::look_at([0.0, 1.2, 1.6], [0.0; 3], 0.3);
    let still = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
    ];
    // Once with what the card has for rays, if it has that, and once with shaders alone.
    for (there, ray_units) in [(0.25, true), (0.6, true), (0.25, false), (0.6, false)] {
        scene.renderer_mut().set_quality(Quality {
            ray_units,
            ..Quality::HIGH
        });
        // Black leaves, so that all light is that of the sky.
        let of = r#"{"alphaMode":"MASK","alphaCutoff":0.1,"doubleSided":true,
            "pbrMetallicRoughness":{"baseColorTexture":{"index":0},"metallicFactor":0},
            "extensions":{"KHR_materials_diffuse_transmission":{"diffuseTransmissionFactor":0.5,
            "diffuseTransmissionColorFactor":[0,0,0]}}}"#;
        let mut file = File::new(&roof, of);
        file.image(1, &[[0, 0, 0, (there * 255.0) as u8]], 9729);
        let model = scene.renderer_mut().add_model(&file.read()).unwrap();
        let models = [gpu::scene::Placed::new(model, still)];
        let frame = Frame {
            models: &models,
            ..Frame::new(camera, bouncing(uniform(sky)))
        };
        let is = light_of(mean(&after(&mut scene, &frame, 200), 24..40, 24..40)[1]);
        let wanted = 0.5 * sky * (1.0 - there);
        println!("{is} where {wanted} should be, {there} there");
        assert!((is - wanted).abs() < 0.08 * 0.5 * sky, "{is} and {wanted}");
    }
}

#[test]
fn metal_shows_the_walls_that_are_not_in_the_picture() {
    let _gpu = serial();
    // Walls of different colours that glow and send nothing back, so what the floor shows is known.
    let light = [
        [0.0; 3],
        [0.05; 3],
        [0.6, 0.06, 0.03],
        [0.05, 0.4, 0.1],
        [0.08, 0.15, 0.6],
        [0.3, 0.28, 0.25],
    ];
    let along = |p: Vec3, dir: Vec3| -> Vec3 {
        let ends = [[-2.0, 2.0], [0.0, 3.0], [-2.0, 2.0]];
        let way = |k: usize| (ends[k][usize::from(dir[k] > 0.0)] - p[k]) / dir[k];
        let k = (0..3)
            .min_by(|a, b| way(*a).total_cmp(&way(*b)))
            .unwrap_or(0);
        let side = usize::from(dir[k] > 0.0);
        light[[2, 0, 4][k] + side]
    };
    let base = [0.9; 3];
    for (roughness, most) in [(0.25, 0.28), (0.4, 0.26), (0.6, 0.19)] {
        let mut materials: Vec<Material> = (light.iter())
            .map(|emissive| {
                let surface = Surface {
                    base_color: [0.0; 3],
                    roughness: 1.0,
                    emissive: *emissive,
                    ..Surface::default()
                };
                surface.into()
            })
            .collect();
        materials[0] = Surface {
            base_color: base,
            metallic: 1.0,
            roughness,
            ..Surface::default()
        }
        .into();
        let mut scene = capture(&World {
            meshes: vec![Mesh::cuboid([1.0; 3])],
            materials,
            instances: room([0, 1, 2, 3, 4, 5]),
            ..World::default()
        });
        let eye = [0.3, 2.6, 0.4];
        // Down at the floor, with no wall in the picture.
        let camera = Camera {
            up: [0.0, 0.0, -1.0],
            ..Camera::look_at(eye, [0.3, 0.0, 0.3], 0.9)
        };
        let image = after(&mut scene, &Frame::new(camera, bouncing(dark())), 200);
        let up = [0.0, 1.0, 0.0];
        let (mut off, mut all) = (0.0, 0.0);
        for (x, y) in (0..5).flat_map(|y| (0..5).map(move |x| (x * 13 + 6, y * 13 + 6))) {
            let wide = |at: u32| ((at as f32 + 0.5) / 32.0 - 1.0) * 0.45_f32.tan();
            let slant = -0.1 / 2.6;
            let dir = unit([wide(x), -1.0, slant + wide(y)]);
            let p: Vec3 = std::array::from_fn(|k| eye[k] - dir[k] * eye[1] / dir[1]);
            let view = dir.map(|v| -v);
            let got = mean(&image, x..x + 1, y..y + 1).map(light_of);
            for (k, got) in got.into_iter().enumerate() {
                let sent = |l| reflect(up, view, l, base, 1.0, roughness)[k] * along(p, l)[k];
                let want = over_all(up, view, sent) / first_bounce(up, view, roughness).max(0.5);
                off += (got - want).abs();
                all += want;
            }
        }
        println!(
            "roughness {roughness}: {:.3} of the light is off",
            off / all
        );
        assert!(off / all < most, "{} at {roughness}", off / all);
    }
}

#[test]
fn a_court_passes_on_the_light_of_a_sun_and_of_a_lamp_in_the_sky() {
    let _gpu = serial();
    let stone = [0.5; 3];
    // Thirty metres long, eight wide and twelve high, without a roof.
    let blocks: Vec<Block> = vec![
        ([[-15.0, -0.5, -4.0], [15.0, 0.0, 4.0]], stone),
        ([[-15.5, 0.0, -4.0], [-15.0, 12.0, 4.0]], stone),
        ([[15.0, 0.0, -4.0], [15.5, 12.0, 4.0]], stone),
        ([[-15.5, 0.0, -4.5], [15.5, 12.0, -4.0]], stone),
        ([[-15.5, 0.0, 4.0], [15.5, 12.0, 4.5]], stone),
    ];
    let view = ([0.0, 1.0, 0.0], [-10.0, 5.0, 0.0]);
    let camera = Camera::look_at(view.0, view.1, 1.2);
    let sun = (unit([0.9, 0.42, 0.1]), 6.0);
    let truth = truth_of(&blocks, view, sun, 0.0);
    let mut scene = capture(&world_of(&blocks));
    let picture = studio(sun.0, sun.1, 0.0);
    scene.renderer_mut().set_panorama(Some(&picture)).unwrap();
    let sunny = Environment {
        sun: sunny(sun.0, sun.1).sun,
        ..uniform(0.0)
    };
    let mut off = |environment| {
        let frame = Frame::new(camera, bouncing(environment));
        squares_off(&after(&mut scene, &frame, 300), &truth)
    };
    let (sun, lamp) = (off(sunny), off(super::models::surrounded(TURN)));
    println!("{sun} off with a sun, {lamp} with a lamp in the sky");
    assert!(sun < 6.0 && lamp < 16.0, "{sun} {lamp}");
}

#[test]
fn a_sun_that_jumps_leaves_no_light_behind() {
    let _gpu = serial();
    let (_, world) = windowed_room();
    let mut scene = capture(&world);
    let camera = Camera::look_at(ROOM_VIEW.0, ROOM_VIEW.1, 1.2);
    let sky = |sun: Vec3, light| Environment {
        sun: sunny(sun, light).sun,
        ..uniform(0.05 * light)
    };
    let at = |sun, light, lights| Frame {
        lights,
        ..Frame::new(camera, bouncing(sky(sun, light)))
    };
    let lamps = [lamp([-1.0, 2.4, 1.0])];
    let day = at([0.8, 0.6, 0.15], 6.0, &[]);
    let night = at([0.8, 0.6, -0.4], 0.3, &[]);
    let (lit_day, lit_night) = (
        Frame {
            lights: &lamps,
            ..day
        },
        Frame {
            lights: &lamps,
            ..night
        },
    );
    // It was 18 off after two frames when night came and 8 after twenty, with light left from the day.
    for (name, from, to, most) in [
        ("night", day, night, 0.5),
        ("day", night, day, 4.0),
        ("night with a lamp", lit_day, lit_night, 3.0),
    ] {
        let truth = after(&mut scene, &to, 400);
        after(&mut scene, &from, 200);
        let mut last = 0;
        let off = [2, 10, 20, 40, 80].map(|frame| {
            let is = after(&mut scene, &to, frame - last);
            last = frame;
            let gaps = is.rgba.iter().zip(&truth.rgba);
            gaps.map(|(a, b)| f32::from(a.abs_diff(*b))).sum::<f32>() / is.rgba.len() as f32
        });
        println!("{name}: {off:.2?} off after so many frames");
        assert!(off[2] < most, "{name}: {off:?}");
    }
}

/// How far off the picture of blocks under an even sky is on average, how much of that is too dark, and the most any
/// place is too dark. Paths know of no highlights, so what they find counts `gain` times.
fn shade_off(blocks: &[Block], view: (Vec3, Vec3), gain: f32) -> [f32; 3] {
    let camera = Camera::look_at(view.0, view.1, 1.2);
    let truth = truth_of(blocks, view, ([0.0, 1.0, 0.0], 0.0), 0.8);
    let mut scene = capture(&world_of(blocks));
    let mut environment = bouncing(uniform(0.8));
    environment.post.occlusion = 1.0;
    let frame = Frame::new(camera, environment);
    after(&mut scene, &frame, 200);
    let is = scene.capture(&frame, 512, 512).expect("capture");
    let (mut all, mut dark, mut worst) = (0.0, 0.0, 0.0_f32);
    let share = 1.0 / truth.len() as f32;
    for (i, truth) in truth.iter().enumerate() {
        let (x, y) = ((i % SIDE) as u32 * 8, (i / SIDE) as u32 * 8);
        let truth = shown(truth.map(|light| light * gain))[1];
        let gap = mean(&is, x..x + 8, y..y + 8)[1] - truth;
        all += gap.abs() * share;
        dark += (-gap).max(0.0) * share;
        worst = worst.max(-gap);
    }
    [all, dark, worst]
}

#[test]
fn shade_around_things_is_as_paths_say() {
    let _gpu = serial();
    let ground: Block = ([[-40.0, -0.5, -40.0], [40.0, 0.0, 40.0]], [0.4; 3]);
    let block = |low: Vec3, high: Vec3| ([low, high], [0.4; 3]);
    let scenes: [(&str, Vec<Block>, (Vec3, Vec3)); 6] = [
        (
            "a box above the ground",
            vec![ground, block([-0.85, 0.35, -0.3], [0.85, 0.9, 0.3])],
            ([0.0, 1.6, 4.0], [0.0, 0.2, 0.0]),
        ),
        (
            "the same from above",
            vec![ground, block([-0.85, 0.35, -0.3], [0.85, 0.9, 0.3])],
            ([1.6, 1.6, 1.6], [0.0; 3]),
        ),
        (
            "a crate",
            vec![ground, block([-0.5, 0.0, -0.5], [0.5, 1.0, 0.5])],
            ([1.8, 1.6, 2.4], [0.0, 0.3, 0.0]),
        ),
        (
            "a corner",
            vec![
                ground,
                block([-4.0, 0.0, -2.3], [4.0, 3.0, -2.0]),
                block([-2.3, 0.0, -2.0], [-2.0, 3.0, 4.0]),
            ],
            ([1.0, 1.6, 1.5], [-1.5, 0.6, -1.5]),
        ),
        (
            "posts",
            (0..5)
                .map(|i| {
                    let x = i as f32 * 0.4 - 0.8;
                    block([x, 0.0, -0.05], [x + 0.08, 1.2, 0.03])
                })
                .chain([ground])
                .collect(),
            ([0.6, 1.5, 2.6], [0.0, 0.4, 0.0]),
        ),
        (
            "a table before a wall",
            vec![
                ground,
                block([-4.0, 0.0, -1.3], [4.0, 3.0, -1.0]),
                block([-0.8, 0.7, -0.8], [0.8, 0.75, 0.1]),
                block([-0.75, 0.0, -0.75], [-0.69, 0.7, -0.69]),
                block([0.69, 0.0, -0.75], [0.75, 0.7, -0.69]),
                block([-0.75, 0.0, 0.0], [-0.69, 0.7, 0.06]),
                block([0.69, 0.0, 0.0], [0.75, 0.7, 0.06]),
            ],
            ([0.4, 1.5, 2.6], [0.0, 0.4, -0.4]),
        ),
    ];
    // What a highlight adds to open ground, which sends back that much of the light of the sky.
    let bare = Frame::new(
        Camera::look_at([0.0, 2.0, 0.5], [0.0; 3], 0.5),
        bouncing(uniform(0.8)),
    );
    let open = after(&mut capture(&world_of(&[ground])), &bare, 200);
    let gain = light_of(mean(&open, 28..36, 28..36)[1]) / (0.4 * 0.8);
    println!("highlights add {:.3} to open ground", gain - 1.0);
    let mut sum = 0.0;
    for (name, blocks, view) in scenes {
        let [off, dark, worst] = shade_off(&blocks, view, gain);
        println!("{name}: {off:.2} off, {dark:.2} of it too dark, by {worst:.0} at most");
        sum += off / 6.0;
    }
    println!("{sum:.2} off");
    // 4.2 without any corners, and 3.7 where they take a second time what bounced light knows.
    assert!(sum < 3.4, "{sum}");
}
