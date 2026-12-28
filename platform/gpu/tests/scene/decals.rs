//! Decals and tracks: what they do to a surface has to look like a surface that was made that way.
use super::models::{File, HERE, at, factors, furthest};
use super::*;
use gpu::scene::{
    Decal, DecalPicture, DecalPictureId, Display, Ground, MAX_DECALS, Picture, Placed, Rows, Track,
    TrackPoint,
};

const RED: [f32; 3] = [0.5, 0.06, 0.04];

fn picture(width: u32, height: u32, texel: impl Fn(u32, u32) -> [u8; 4]) -> Picture {
    let texels = (0..width * height).flat_map(|i| texel(i % width, i / width));
    Picture {
        width,
        height,
        rgba: texels.collect(),
    }
}

/// A picture of one colour that covers everything.
pub(super) fn white(scene: &mut SceneCapture) -> DecalPictureId {
    let white = picture(4, 4, |_, _| [255; 4]);
    add(
        scene,
        &DecalPicture {
            color: Some(&white),
            ..DecalPicture::default()
        },
    )
}

fn add(scene: &mut SceneCapture, picture: &DecalPicture) -> DecalPictureId {
    let renderer = scene.renderer_mut();
    renderer.add_decal_picture(picture).expect("a picture")
}

/// A box on the ground around a place, this wide along X, up and along Z.
pub(super) fn on_ground([x, y, z]: Vec3, [wide, high, deep]: Vec3) -> Rows {
    [
        [wide, 0.0, 0.0, x],
        [0.0, high, 0.0, y],
        [0.0, 0.0, deep, z],
    ]
}

fn paint(picture: DecalPictureId, transform: Rows) -> Decal {
    Decal {
        tint: RED,
        roughness: 0.4,
        ..Decal::new(picture, transform)
    }
}

/// With sides of one, each of them flat.
fn cube() -> Mesh {
    let mut mesh = Mesh {
        vertices: Vec::new(),
        indices: Vec::new(),
    };
    for (axis, side) in (0..3).flat_map(|axis| [(axis, 0.5), (axis, -0.5)]) {
        let first = mesh.vertices.len() as u32;
        let mut normal = [0.0; 3];
        normal[axis] = 2.0 * side;
        for (a, b) in [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)] {
            let mut place = [side; 3];
            // Turns the same way seen from outside on both sides.
            (place[(axis + 1) % 3], place[(axis + 2) % 3]) = (a, b * 2.0 * side);
            mesh.vertices.push(Vertex::new(place, normal));
        }
        let corners = [0, 1, 2, 0, 2, 3];
        mesh.indices.extend(corners.map(|i| first + i));
    }
    mesh
}

/// Sun from the side, light from the sky, and a lamp.
pub(super) fn lit() -> (Environment, [PointLight; 1]) {
    let mut env = uniform(0.4);
    env.sun = sunny([0.5, 0.8, 0.3], 2.0).sun;
    let lamp = PointLight {
        position: [-1.0, 1.0, 0.5],
        color: [3.0, 2.0, 1.0],
        range: 6.0,
        ..PointLight::default()
    };
    (env, [lamp])
}

fn shot(scene: &mut SceneCapture, frame: &Frame) -> CapturedImage {
    let (env, lights) = lit();
    let frame = Frame {
        environment: env,
        lights: &lights,
        ..*frame
    };
    scene.capture(&frame, 256, 256).expect("capture")
}

fn above() -> Camera {
    Camera::look_at([0.0, 3.0, 2.0], [0.0, 0.0, 0.0], 0.9)
}

pub(super) fn view() -> Frame<'static> {
    Frame::new(above(), dark())
}

pub(super) fn floor() -> SceneCapture {
    capture(&World {
        meshes: vec![plane(4.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    })
}

/// A floor of a world and a floor that is a model, both of one colour, with a small roof that
/// throws a shadow on it.
fn floors(color: [f32; 3], roughness: f32) -> (SceneCapture, SceneCapture, Placed<'static>) {
    let material: Material = Surface {
        base_color: color,
        roughness,
        ..Surface::default()
    }
    .into();
    let mesh = capture(&World {
        meshes: vec![plane(4.0), plane(0.4)],
        materials: vec![material],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 0, [0.3, 0.8, 0.0]),
        ],
        ..World::default()
    });
    let mut model = capture(&World {
        meshes: vec![plane(0.4)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.3, 0.8, 0.0])],
        ..World::default()
    });
    let file = File::new(&plane(4.0), &factors(color, 0.0, roughness));
    let id = model.renderer_mut().add_model(&file.read()).unwrap();
    (mesh, model, Placed::new(id, HERE))
}

#[test]
fn a_decal_looks_like_a_surface_made_that_way() {
    let _gpu = serial();
    let (mut bare_mesh, mut bare_model, bare) = floors([0.3, 0.4, 0.5], 0.9);
    let (mut red_mesh, mut red_model, red) = floors(RED, 0.4);
    // Over everything in view, but not over the roof.
    let over = on_ground([0.0; 3], [12.0, 0.6, 12.0]);
    for (scene, want, placed, painted) in [
        (&mut bare_mesh, &mut red_mesh, None, None),
        (&mut bare_model, &mut red_model, Some(bare), Some(red)),
    ] {
        let (placed, painted) = (placed.as_slice(), painted.as_slice());
        let decals = [paint(white(scene), over)];
        let plain = shot(
            scene,
            &Frame {
                models: placed,
                ..view()
            },
        );
        let got = shot(
            scene,
            &Frame {
                models: placed,
                decals: &decals,
                ..view()
            },
        );
        assert_eq!(scene.renderer().stats().decals, 1);
        let want = shot(
            want,
            &Frame {
                models: painted,
                ..view()
            },
        );
        // The roof covers pixels in the middle and is red in one of the pictures.
        let (mut off, mut changed) = (0, 0);
        for y in (0..256).filter(|y| !(60..=140).contains(y)) {
            for x in 0..256 {
                let [a, b, c] = [&got, &want, &plain].map(|image| image.pixel(x, y));
                for k in 0..3 {
                    off = off.max(a[k].abs_diff(b[k]));
                    changed = changed.max(a[k].abs_diff(c[k]));
                }
            }
        }
        assert!(off <= 1, "{off} of 255 from a red floor");
        assert!(changed > 60, "{changed}");
    }
}

#[test]
fn ground_takes_decals_too() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let heights = [0.0; 81];
    let ground = |color: [f32; 3], roughness: f32| gpu::scene::GroundLayer {
        tint: color,
        roughness,
        ..gpu::scene::GroundLayer::default()
    };
    let mut lay = |color, roughness| {
        let layers = [ground(color, roughness)];
        let ground = Ground {
            center: [0.0; 3],
            size: [8.0; 2],
            columns: 9,
            rows: 9,
            heights: &heights,
            layers: &layers,
            mix: None,
        };
        scene.renderer_mut().add_ground(&ground).unwrap()
    };
    let (green, red) = (lay([0.1, 0.4, 0.1], 0.9), lay(RED, 0.4));
    let decals = [paint(
        white(&mut scene),
        on_ground([0.0; 3], [12.0, 1.0, 12.0]),
    )];
    let got = shot(
        &mut scene,
        &Frame {
            grounds: &[green],
            decals: &decals,
            ..view()
        },
    );
    let want = shot(
        &mut scene,
        &Frame {
            grounds: &[red],
            ..view()
        },
    );
    assert!(furthest(&got, &want) <= 1, "{}", furthest(&got, &want));
    // Those for other layers do not lie on it, unless it is told to take them.
    let others = [Decal {
        on: !1,
        ..decals[0]
    }];
    let frame = Frame {
        grounds: &[green],
        decals: &others,
        ..view()
    };
    let bare = shot(
        &mut scene,
        &Frame {
            decals: &[],
            ..frame
        },
    );
    // The shader with decals may round the last step in another way than the one without.
    assert!(furthest(&shot(&mut scene, &frame), &bare) <= 1);
    let all = Frame {
        ground_takes: 2,
        ..frame
    };
    assert!(furthest(&shot(&mut scene, &all), &want) <= 1);
}

#[test]
fn a_decal_ends_at_its_box_and_shows_its_picture_upright() {
    let _gpu = serial();
    let mut scene = floor();
    // Four colours, see-through in the lower right, where a bright green is hidden.
    let four = picture(64, 32, |x, y| match (x < 32, y < 16) {
        (true, true) => [255, 0, 0, 255],
        (false, true) => [0, 0, 255, 255],
        (true, false) => [255, 255, 255, 255],
        (false, false) => [0, 255, 0, 0],
    });
    let id = add(
        &mut scene,
        &DecalPicture {
            color: Some(&four),
            ..DecalPicture::default()
        },
    );
    let camera = overhead(0.0, 0.0, 5.0);
    let frame = Frame::new(camera, dark());
    let decal = Decal::new(id, on_ground([0.0; 3], [2.0, 0.5, 1.0]));
    let plain = shot(&mut scene, &frame);
    let mut draw = |decal: Decal| {
        shot(
            &mut scene,
            &Frame {
                decals: &[decal],
                ..frame
            },
        )
    };
    let got = draw(decal);
    // Where the camera shows a place on the floor.
    let half = 128.0 / (camera.fov_y * 0.5).tan() / 5.0;
    let pixel = |x: f32, z: f32| ((128.0 + x * half) as u32, (128.0 + z * half) as u32);
    let up_is_far = camera.up[2] < 0.0;
    assert!(
        up_is_far,
        "the camera of the tests looks along -Y with -Z up"
    );
    let see = |image: &CapturedImage, x: f32, z: f32| {
        let (x, y) = pixel(x, z);
        image.pixel(x, y).map(i32::from)
    };
    let [r, g, b] = see(&got, -0.8, -0.3);
    assert!(
        r > g + 60 && r > b + 60,
        "red at the upper left: {r} {g} {b}"
    );
    let [r, g, b] = see(&got, 0.8, -0.3);
    assert!(
        b > r + 60 && b > g + 60,
        "blue at the upper right: {r} {g} {b}"
    );
    let [white, grey] = [&got, &plain].map(|i| see(i, -0.8, 0.3)[1]);
    assert!(white > grey + 10, "white at the lower left: {white} {grey}");
    for (x, z) in [(0.8, 0.3), (-1.1, 0.0), (1.1, 0.0), (0.0, 0.6), (0.0, -0.6)] {
        let (a, b) = (see(&got, x, z), see(&plain, x, z));
        assert_eq!(a, b, "at {x} {z} the floor stays as it is");
    }
    // Only the blue part of it, over all of the box.
    let blue = draw(Decal {
        part: [0.5, 0.0, 0.5, 0.5],
        ..decal
    });
    for x in [-0.8, 0.8] {
        let [r, g, b] = see(&blue, x, 0.3);
        assert!(b > r + 60 && b > g + 60, "{r} {g} {b}");
    }
    // Half of it lets half of the floor through.
    let half = draw(Decal {
        opacity: 0.5,
        ..decal
    });
    let red = [&plain, &half, &got].map(|i| see(i, -0.8, -0.3)[1]);
    assert!(red[0] > red[1] + 10 && red[1] > red[2] + 10, "{red:?}");
}

#[test]
fn layers_angles_and_order_decide_where_a_decal_lies() {
    let _gpu = serial();
    // A cube on a floor, each with layers of its own.
    let mut scene = SceneCapture::new().expect("a Vulkan or DX12 adapter");
    let cube = File::new(&cube(), &factors([0.5; 3], 0.0, 1.0)).read();
    let floor = File::new(&plane(4.0), &factors([0.5; 3], 0.0, 1.0)).read();
    let renderer = scene.renderer_mut();
    let [cube, floor] = [&cube, &floor].map(|m| renderer.add_model(m).unwrap());
    let things = |cube_takes: u8| {
        [
            Placed {
                takes: cube_takes,
                ..Placed::new(cube, at([0.0, 0.5, 0.0]))
            },
            Placed {
                takes: 1,
                ..Placed::new(floor, HERE)
            },
        ]
    };
    let id = white(&mut scene);
    // Holds the cube and the floor around it.
    let big = Decal {
        on: 1,
        end_fade: 0.0,
        ..paint(id, on_ground([0.0, 0.5, 0.0], [3.0, 1.4, 3.0]))
    };
    let camera = Camera::look_at([0.0, 2.5, 4.0], [0.0, 0.5, 0.0], 0.7);
    let mut draw = |takes: u8, decals: &[Decal]| {
        let models = things(takes);
        let frame = Frame {
            models: &models,
            decals,
            ..Frame::new(camera, dark())
        };
        shot(&mut scene, &frame)
    };
    let red = |image: &CapturedImage, (x, y): (u32, u32)| {
        let [r, g, _] = image.pixel(x, y);
        i32::from(r) - i32::from(g) > 40
    };
    // On top of the cube, on its front, and on the floor before it.
    let (top, front, floor) = ((128, 95), (128, 140), (128, 205));
    let places = |image: &CapturedImage| [top, front, floor].map(|p| red(image, p));
    let plain = draw(1, &[]);
    assert_eq!(places(&plain), [false; 3]);
    assert_eq!(
        places(&draw(1, &[big])),
        [true, false, true],
        "nothing on the sides"
    );
    assert_eq!(
        places(&draw(2, &[big])),
        [false, false, true],
        "not on other layers"
    );
    assert_eq!(places(&draw(0, &[big])), [false, false, true]);
    let all_round = Decal {
        angle_fade: [3.0, 3.1],
        ..big
    };
    assert!(places(&draw(1, &[all_round]))[0]);
    assert_eq!(places(&draw(1, &[Decal { on: 2, ..big }])), [false; 3]);
    // What comes later or has more order lies on top.
    let blue = Decal {
        tint: [0.02, 0.05, 0.6],
        ..big
    };
    assert!(!red(&draw(1, &[big, blue]), floor));
    assert!(red(&draw(1, &[blue, big]), floor));
    assert!(red(&draw(1, &[Decal { order: 1, ..big }, blue]), floor));
}

#[test]
fn relief_of_a_decal_turns_towards_the_light() {
    let _gpu = serial();
    let mut scene = floor();
    // Leans to the right of the picture by 45 degrees.
    let lean = picture(8, 8, |_, _| [218, 128, 218, 255]);
    let id = add(
        &mut scene,
        &DecalPicture {
            normal: Some(&lean),
            ..DecalPicture::default()
        },
    );
    let mut draw = |sun: Vec3, decals: &[Decal]| {
        let frame = Frame {
            decals,
            ..Frame::new(overhead(0.0, 0.0, 3.0), sunny(sun, 2.0))
        };
        mean(&scene.capture(&frame, 256, 256).unwrap(), 60..70, 180..190)[1]
    };
    let decal = Decal::new(id, on_ground([0.0; 3], [6.0, 0.4, 6.0]));
    // Colour and roughness stay, so only the angle to the light counts.
    let (right, left) = ([1.0, 1.0, 0.0], [-1.0, 1.0, 0.0]);
    let (flat, toward, away) = (
        draw(right, &[]),
        draw(right, &[decal]),
        draw(left, &[decal]),
    );
    assert!(toward > flat + 20.0, "{toward} {flat}");
    assert!(
        away < 6.0,
        "light along the slope does not reach it: {away}"
    );
    // Turned a quarter around, the picture's right is the world's -Z.
    let turned: Rows = [
        [0.0, 0.0, 6.0, 0.0],
        [0.0, 0.4, 0.0, 0.0],
        [-6.0, 0.0, 0.0, 0.0],
    ];
    let turned = Decal {
        transform: turned,
        ..decal
    };
    let lit = draw([0.0, 1.0, -1.0], &[turned]);
    assert!((lit - toward).abs() < 2.0, "{lit} {toward}");
}

#[test]
fn glow_and_colour_show_without_light() {
    let _gpu = serial();
    let (_, mut scene, floor) = floors([0.5; 3], 1.0);
    let id = white(&mut scene);
    let decal = Decal {
        glow: [0.0, 0.5, 0.0],
        ..paint(id, on_ground([0.0; 3], [12.0, 0.4, 12.0]))
    };
    let models = [floor];
    let frame = Frame {
        models: &models,
        ..Frame::new(above(), dark())
    };
    let night = scene.capture(&frame, 64, 64).unwrap();
    let glows = scene
        .capture(
            &Frame {
                decals: &[decal],
                ..frame
            },
            64,
            64,
        )
        .unwrap();
    assert_eq!(night.pixel(32, 60), [0; 3]);
    let want = shown([0.0, 0.5, 0.0]);
    let got = mean(&glows, 28..36, 56..64);
    assert!(
        (0..3).all(|k| (got[k] - want[k]).abs() < 2.0),
        "{got:?} {want:?}"
    );
    // In the view without light it shows its colour.
    let flat = Frame {
        decals: &[Decal {
            glow: [0.0; 3],
            ..decal
        }],
        display: Display::Flat,
        ..frame
    };
    let got = mean(&scene.capture(&flat, 64, 64).unwrap(), 28..36, 56..64);
    let want = RED.map(|v| 255.0 * (1.055 * v.powf(1.0 / 2.4) - 0.055));
    assert!(
        (0..3).all(|k| (got[k] - want[k]).abs() < 3.0),
        "{got:?} {want:?}"
    );
}

/// A bend to the right, this many points along it.
fn bend(count: usize) -> Vec<TrackPoint> {
    let point = |i: usize| {
        let turn = i as f32 / 199.0 * PI;
        TrackPoint {
            position: [-1.2 * turn.cos(), 0.0, 0.8 - 1.2 * turn.sin()],
            normal: [0.0, 1.0, 0.0],
            width: 0.3,
            opacity: 1.0,
        }
    };
    (0..count).map(point).collect()
}

#[test]
fn a_track_that_grows_is_the_same_as_one_that_was_there_at_once() {
    let _gpu = serial();
    let mut scene = floor();
    let id = white(&mut scene);
    let points = bend(200);
    let frame = Frame::new(overhead(0.0, 0.0, 5.0), dark());
    let track = |key: u64, dropped: usize, points| Track {
        dropped: dropped as u64,
        tint: [0.02; 3],
        ..Track::new(key, id, points)
    };
    let plain = shot(&mut scene, &frame);
    let whole = shot(
        &mut scene,
        &Frame {
            tracks: &[track(1, 0, &points)],
            ..frame
        },
    );
    assert!(furthest(&plain, &whole) > 60);
    // It is as dark all the way, without gaps between its pieces.
    let half = 128.0 / (frame.camera.fov_y * 0.5).tan() / 5.0;
    let see = |image: &CapturedImage, [x, _, z]: Vec3| {
        let [_, g, _] = image.pixel((128.0 + x * half) as u32, (128.0 + z * half) as u32);
        g
    };
    let along: Vec<u8> = points[3..197]
        .iter()
        .map(|p| see(&whole, p.position))
        .collect();
    let bare = see(&plain, points[100].position);
    assert!(along.iter().all(|v| v + 30 < bare), "{along:?} {bare}");

    // One point more in each frame, and the last one is dragged along before it stays.
    let mut have: Vec<TrackPoint> = Vec::new();
    for (i, point) in points.iter().enumerate() {
        let mut early = *point;
        early.position[0] += 0.02;
        have.push(early);
        let mut draw = |have: &[TrackPoint]| {
            let tracks = [Track {
                tint: [0.02; 3],
                ..Track::new(2, id, have)
            }];
            let frame = Frame {
                tracks: &tracks,
                ..frame
            };
            scene.draw(&frame, 64, 64).unwrap();
            scene.renderer().stats().track_points
        };
        if i % 3 == 0 {
            draw(&have);
        }
        have[i] = *point;
        if i % 3 == 1 {
            let sent = draw(&have);
            assert!(sent <= 5, "{sent} points for one or two new ones");
        }
    }
    let grown = shot(
        &mut scene,
        &Frame {
            tracks: &[track(2, 0, &have)],
            ..frame
        },
    );
    assert!(
        furthest(&grown, &whole) <= 1,
        "{}",
        furthest(&grown, &whole)
    );

    // The first two thirds go away, and the rest stays as it was.
    let cut = Frame {
        tracks: &[track(2, 140, &have[140..])],
        ..frame
    };
    let short = shot(&mut scene, &cut);
    assert_eq!(
        scene.renderer().stats().track_points,
        2,
        "only the end, which may have moved"
    );
    assert_eq!(
        see(&short, points[40].position),
        see(&plain, points[40].position)
    );
    let (left, before) = (
        see(&short, points[190].position),
        see(&whole, points[190].position),
    );
    assert!(left.abs_diff(before) <= 1, "{left} {before}");
    // And with none of it nothing is left.
    let gone = shot(&mut scene, &frame);
    assert_eq!(furthest(&gone, &plain), 0);
}

#[test]
fn thousands_of_decals_are_sorted_out() {
    let _gpu = serial();
    let mut scene = floor();
    let id = white(&mut scene);
    // Ten thousand far away or behind the camera, and one in view.
    let small = |i: u32| {
        let place = [
            (i % 100) as f32 * 0.5 - 25.0,
            0.0,
            30.0 + (i / 100) as f32 * 0.5,
        ];
        paint(id, on_ground(place, [0.3, 0.3, 0.3]))
    };
    let mut decals: Vec<Decal> = (0..10_000).map(small).collect();
    let one = paint(id, on_ground([0.0, 0.0, 1.0], [0.5, 0.3, 0.5]));
    let alone = shot(
        &mut scene,
        &Frame {
            decals: &[one],
            ..view()
        },
    );
    decals.push(one);
    let many = shot(
        &mut scene,
        &Frame {
            decals: &decals,
            ..view()
        },
    );
    assert_eq!(scene.renderer().stats().decals, 1);
    assert_eq!(furthest(&alone, &many), 0);
    // More in view than there is room for: the large one stays.
    let mut crowd: Vec<Decal> = (0..3_000)
        .map(|i| {
            let place = [
                (i % 60) as f32 * 0.03 - 0.9,
                0.0,
                (i / 60) as f32 * 0.03 - 1.5,
            ];
            paint(id, on_ground(place, [0.02, 0.05, 0.02]))
        })
        .collect();
    crowd.push(one);
    let crowded = shot(
        &mut scene,
        &Frame {
            decals: &crowd,
            ..view()
        },
    );
    assert_eq!(scene.renderer().stats().decals, MAX_DECALS as u32);
    let [[r, g, _], [want, ..]] = [&crowded, &alone].map(|i| {
        let [r, g, b] = mean(i, 126..130, 195..199);
        [r, g, b]
    });
    assert!(r > g + 30.0 && (r - want).abs() < 2.0, "{r} {g} {want}");
}

#[test]
fn pictures_of_decals_come_and_go() {
    let _gpu = serial();
    let mut scene = floor();
    let over = on_ground([0.0; 3], [12.0, 0.4, 12.0]);
    // Without light every picture shows the colour that is in the file.
    let view = || Frame {
        display: Display::Flat,
        ..view()
    };
    let plain = shot(&mut scene, &view());
    // More than the first texture has layers for, which moves them to a larger one.
    let colors: Vec<[u8; 4]> = (0..9_u8).map(|i| [i * 28, 255 - i * 28, 40, 255]).collect();
    let ids: Vec<DecalPictureId> = colors
        .iter()
        .map(|color| {
            let one = picture(2, 2, |_, _| *color);
            add(
                &mut scene,
                &DecalPicture {
                    color: Some(&one),
                    ..DecalPicture::default()
                },
            )
        })
        .collect();
    let draw = |scene: &mut SceneCapture, id| {
        let decal = Decal::new(id, over);
        mean(
            &shot(
                scene,
                &Frame {
                    decals: &[decal],
                    ..view()
                },
            ),
            20..40,
            200..220,
        )
    };
    let seen: Vec<_> = ids.iter().map(|id| draw(&mut scene, *id)).collect();
    for (seen, color) in seen.iter().zip(&colors) {
        let off = (0..3).map(|k| (seen[k] - f32::from(color[k])).abs());
        assert!(off.fold(0.0, f32::max) <= 1.0, "{seen:?} {color:?}");
    }
    scene.renderer_mut().remove_decal_picture(ids[4]);
    scene.renderer_mut().remove_decal_picture(ids[4]);
    let gone = draw(&mut scene, ids[4]);
    assert_eq!(
        gone,
        mean(&plain, 20..40, 200..220),
        "its decals are left out"
    );
    let new = white(&mut scene);
    assert_ne!(new, ids[4]);
    assert_eq!(draw(&mut scene, ids[4]), gone);
    assert_eq!(draw(&mut scene, ids[8]), seen[8]);
    let nothing = scene
        .renderer_mut()
        .add_decal_picture(&DecalPicture::default());
    assert!(matches!(nothing, Err(GpuError::InvalidInput(_))));
    let broken = Picture {
        width: 3,
        height: 3,
        rgba: vec![0; 5],
    };
    let broken = DecalPicture {
        glow: Some(&broken),
        ..DecalPicture::default()
    };
    assert!(scene.renderer_mut().add_decal_picture(&broken).is_err());
}
