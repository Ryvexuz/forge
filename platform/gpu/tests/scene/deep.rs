//! Surfaces from pictures with a real depth, against where light has to go in them.
use super::graphs::{all, def, word};
use super::ground::ground;
use super::models::{File, HERE, factors};
use super::*;
use gpu::scene::{
    Display, Ground, GroundLayer, GroundLaying, Picture, PictureFile, Placed, Quality,
};
use materials::{Value, compile};
use std::sync::Arc;

/// Metres that a picture covers. Its first half is high and its second one low.
const SIZE: f32 = 4.0;
/// Where the end of what is high throws its shade, or hides what lies behind it.
const LOW_ENDS: f32 = 4.0;

/// A picture of what changes along x, in metres.
fn along(texel: impl Fn(f32) -> [u8; 4]) -> Picture {
    let (width, height) = (1024, 64);
    Picture {
        width,
        height,
        rgba: (0..width * height)
            .flat_map(|i| texel(((i % width) as f32 + 0.5) / width as f32 * SIZE))
            .collect(),
    }
}

fn is_high(x: f32) -> bool {
    x < SIZE * 0.5
}

/// Occlusion, roughness and height.
fn heights() -> Picture {
    along(|x| [255, 255, if is_high(x) { 255 } else { 0 }, 255])
}

/// A bright stripe on something dark.
fn stripe([from, to]: [f32; 2]) -> Picture {
    along(|x| {
        [
            [if (from..to).contains(&x) { 230 } else { 30 }; 3].as_slice(),
            &[255],
        ]
        .concat()
        .try_into()
        .unwrap()
    })
}

/// A camera above the low half that looks over it at the high one before that. The next low half, four metres
/// further on, is not in its picture.
fn over(eye: [f32; 3]) -> Camera {
    Camera::look_at(eye, [3.3, 0.0, eye[2]], 0.3)
}

/// Where the eye has to look at the plane of what is high to see a place `depth` metres below it.
fn seen_at(eye: [f32; 3], x: f32, depth: f32) -> f32 {
    // On the straight line from the eye to that place.
    x + (eye[0] - x) * depth / (eye[1] + depth)
}

struct Look {
    depth: f32,
    color: Picture,
    lit: bool,
    quality: Quality,
}

impl Look {
    fn new(depth: f32, color: Picture) -> Self {
        Self {
            depth,
            color,
            lit: false,
            quality: Quality::default(),
        }
    }

    /// On a model that wears a material of nodes.
    fn on_a_model(&self, camera: Camera, env: Environment) -> CapturedImage {
        let mut show = def(&[
            (
                "surface",
                &[],
                &[
                    ("color", word("color.png")),
                    ("relief", word("relief.png")),
                    ("data", word("data.png")),
                    ("size", Value::of(&[SIZE, SIZE])),
                    ("lay", word("tiles")),
                    ("depth", Value::Number(self.depth)),
                ],
            ),
            ("output", &[("color", "1"), ("normal", "1.normal")], &[]),
        ]);
        show.unlit = !self.lit;
        let mut scene = capture(&World::default());
        scene.renderer_mut().set_quality(self.quality);
        let model = File::new(&plane(20.0), &factors([0.5; 3], 0.0, 1.0)).read();
        let model = scene.renderer_mut().add_model(&model).unwrap();
        let compiled = Arc::new(compile(&show, false).unwrap());
        let loader = scene.renderer().loader();
        let pictures: Vec<_> = (compiled.pictures.iter())
            .map(|read| {
                let picture = match read.file.as_deref() {
                    Some("color.png") => self.color.clone(),
                    Some("relief.png") => along(|_| [128, 128, 255, 255]),
                    _ => heights(),
                };
                Some(loader.graph_picture(&picture.into(), read.shows).unwrap())
            })
            .collect();
        let id = scene.renderer_mut().add_graph(compiled, &pictures);
        let dress = [all(id, &[])];
        let models = [Placed {
            dresses: &dress,
            ..Placed::new(model, HERE)
        }];
        let frame = Frame {
            models: &models,
            display: if self.lit {
                Display::Lit
            } else {
                Display::Flat
            },
            ..Frame::new(camera, env)
        };
        scene.capture(&frame, 400, 400).unwrap()
    }

    /// On a layer of the ground.
    fn on_the_ground(&self, camera: Camera, env: Environment) -> CapturedImage {
        let [color, data] = [self.color.clone(), heights()].map(|p| Arc::new(PictureFile::from(p)));
        let layers = [GroundLayer {
            color: Some(&color),
            data: Some(&data),
            tile: SIZE,
            laying: Some(GroundLaying {
                up: SIZE,
                cells: [1.0; 2],
                kind: 2,
                turned: false,
                dirt: 0.0,
                dirt_color: [0.0; 3],
                depth: self.depth,
            }),
            ..GroundLayer::default()
        }];
        let flat = [0.0; 25];
        let mut scene = capture(&World::default());
        scene.renderer_mut().set_quality(self.quality);
        let id = scene.renderer_mut().add_ground(&Ground {
            layers: &layers,
            ..ground(5, 5, 10.0, &flat)
        });
        let ids = [id.unwrap()];
        let mut frame = Frame::new(camera, env);
        frame.grounds = &ids;
        scene.capture(&frame, 400, 400).unwrap()
    }
}

/// The rows in the middle column where bright begins or ends.
fn borders(image: &CapturedImage, limit: u8) -> Vec<u32> {
    let bright = |y: u32| image.pixel(200, y)[1] > limit;
    (1..400).filter(|&y| bright(y) != bright(y - 1)).collect()
}

/// A stripe on the bottom, seen from two places, is where the straight line from the eye to it goes through
/// the plane of what is high. So it stays in its place when the eye moves.
#[test]
fn the_bottom_is_seen_where_a_straight_line_leads_to_it() {
    let _gpu = serial();
    let (depth, place) = (0.2, [2.9, 3.15]);
    for eye in [[8.0, 3.0, 0.7], [6.0, 4.0, 1.9]] {
        let expected = place.map(|x| seen_at(eye, x, depth));
        assert!(
            expected[1] < LOW_ENDS && expected[0] - place[0] > 0.1,
            "{expected:?}"
        );
        let deep = Look::new(depth, stripe(place));
        let there = Look::new(0.0, stripe(expected));
        let env = uniform(1.0);
        for (on, a, b, limit) in [
            (
                "model",
                deep.on_a_model(over(eye), dark()),
                there.on_a_model(over(eye), dark()),
                120,
            ),
            (
                "ground",
                deep.on_the_ground(over(eye), env),
                there.on_the_ground(over(eye), env),
                120,
            ),
        ] {
            let [a, b] = [a, b].map(|image| borders(&image, limit));
            println!("{on} {eye:?}: {a:?} for {b:?}");
            assert_eq!(b.len(), 2, "{on}: {b:?}");
            assert_eq!(a.len(), 2, "{on}: {a:?}");
            assert!(
                a.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) <= 1),
                "{on} {eye:?}: {a:?} {b:?}"
            );
        }
    }
}

/// From the other side the stones hide what is right behind them.
#[test]
fn what_is_high_hides_what_is_behind_it() {
    let _gpu = serial();
    let depth = 0.2;
    // Low is from 2 to 4 m, so the eye looks over the edge at 2 m from below 0.
    let eye = [-3.0, 3.0, 0.7];
    // The first place on the bottom that the eye sees past the edge.
    let first = 2.0 + (2.0 - eye[0]) * depth / eye[1];
    // So narrow that the next low place, 4 m further on, is not in the picture.
    let camera = Camera::look_at(eye, [2.4, 0.0, eye[2]], 0.3);
    let shown = |stripe_at| {
        let look = Look::new(depth, stripe(stripe_at));
        borders(&look.on_a_model(camera, dark()), 120).len()
    };
    assert_eq!(shown([2.05, first - 0.05]), 0, "{first}");
    assert_eq!(shown([first + 0.05, first + 0.3]), 2, "{first}");
}

/// The shade of a step is as long as its height and the height of the sun say.
#[test]
fn a_step_throws_its_shade() {
    let _gpu = serial();
    let (depth, slope) = (0.3, 0.5);
    let length = depth / slope;
    let env = sunny(unit([1.0, slope, 0.0]), 4.0);
    let camera = overhead(LOW_ENDS - length, 0.7, 4.0);
    let mut look = Look::new(depth, along(|_| [200, 200, 200, 255]));
    look.lit = true;
    // One metre is a hundred pixels, and x goes to the right.
    let light = |image: &CapturedImage, x: f32| {
        let at = 200.0 + (x - (LOW_ENDS - length)) * 100.0;
        image.pixel(at as u32, 200)[1]
    };
    for image in [
        look.on_a_model(camera, env),
        look.on_the_ground(camera, env),
    ] {
        let inside = [0.2, 0.5, 0.8].map(|part| light(&image, LOW_ENDS - length * part));
        let outside = [1.1, 1.5, 2.0].map(|part| light(&image, LOW_ENDS - length * part));
        println!("{inside:?} {outside:?}");
        assert!(inside.iter().all(|l| *l < 20), "{inside:?}");
        assert!(outside.iter().all(|l| *l > 60), "{outside:?}");
        // What is high has the sun.
        assert!(light(&image, LOW_ENDS + 0.3) > 60);
    }
    // From the other side nothing stands before the sun there.
    let turned = sunny(unit([-1.0, slope, 0.0]), 4.0);
    let image = look.on_a_model(camera, turned);
    assert!(light(&image, LOW_ENDS - length * 0.5) > 60);
}

#[test]
fn without_depth_nothing_is_different() {
    let _gpu = serial();
    let surface = |depth: Option<f32>| {
        let mut set = vec![
            ("color", word("a.png")),
            ("relief", word("b.png")),
            ("data", word("c.png")),
        ];
        set.extend(depth.map(|depth| ("depth", Value::Number(depth))));
        let show = def(&[("surface", &[], &set), ("output", &[("color", "1")], &[])]);
        compile(&show, false).unwrap().text
    };
    // The shader is the same, and has nothing of what depth takes.
    assert_eq!(surface(None), surface(Some(0.0)));
    assert!(!surface(None).contains("graph_walk") && surface(Some(0.01)).contains("graph_walk"));
    // With a low quality a deep one looks like one without.
    let eye = [8.0, 3.0, 0.7];
    let look = |depth, quality| {
        let mut look = Look::new(depth, stripe([2.9, 3.15]));
        look.quality = quality;
        [
            look.on_a_model(over(eye), dark()),
            look.on_the_ground(over(eye), uniform(1.0)),
        ]
        .map(|image| image.rgba)
    };
    let off = Quality {
        depth: false,
        ..Quality::default()
    };
    let [flat, low, deep] = [
        look(0.0, Quality::default()),
        look(0.2, off),
        look(0.2, Quality::default()),
    ];
    assert!(flat == low);
    assert!(flat[0] != deep[0] && flat[1] != deep[1]);
    const { assert!(!Quality::LOW.depth && Quality::MEDIUM.depth && Quality::HIGH.depth) };
}

/// Two centimetres are there where a pixel is a few millimetres, and gone where it is seven centimetres.
#[test]
fn depth_fades_with_distance() {
    let _gpu = serial();
    let place = [3.0, 0.0, 0.7];
    let near = Camera::look_at([7.0, 4.0, 0.7], place, 0.4);
    let look = |depth| {
        borders(
            &Look::new(depth, stripe([2.9, 3.15])).on_a_model(near, dark()),
            120,
        )
    };
    let [flat, deep] = [look(0.0), look(0.02)];
    assert_eq!((flat.len(), deep.len()), (2, 2), "{flat:?} {deep:?}");
    assert!(flat[0].abs_diff(deep[0]) >= 1, "{flat:?} {deep:?}");
    let far = Camera::look_at([43.0, 40.0, 0.7], place, 0.5);
    let look = |depth| {
        let mut look = Look::new(depth, stripe([2.9, 3.15]));
        look.lit = true;
        look.on_a_model(far, sunny(unit([1.0, 0.5, 0.0]), 4.0)).rgba
    };
    assert!(look(0.0) == look(0.02));
}
