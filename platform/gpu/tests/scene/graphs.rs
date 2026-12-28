//! Materials made of nodes.
use super::models::{File, HERE, at, ball, factors, furthest};
use super::*;
use gpu::scene::{Dress, GraphId, GraphState, GraphValue, ModelId, Picture, Placed};
use materials::{
    As, Blend, MaterialDef, MaterialFile, Parameter, ParameterKind, PictureOf, READY_MADE, Sides,
    Value, Wire, Wrap, compile,
};
use std::sync::Arc;

/// Nodes in a short form: kind, wires and settings. The last one is the output.
pub(super) type Short<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a [(&'a str, Value)]);

pub(super) fn def(nodes: &[Short]) -> MaterialDef {
    let mut def = MaterialDef::default();
    for (kind, wires, set) in nodes {
        let id = match *kind {
            "output" => 0,
            kind => def.add(kind, [0.0; 2]),
        };
        for (name, value) in *set {
            let node = def.node_mut(id).unwrap();
            node.set.insert((*name).to_owned(), value.clone());
        }
        for (input, from) in *wires {
            let (node, output) = from.split_once('.').unwrap_or((from, ""));
            let wire = Wire {
                node: node.parse().unwrap(),
                output: output.to_owned(),
            };
            def.connect(wire, id, input).unwrap();
        }
    }
    def
}

pub(super) fn word(text: &str) -> Value {
    Value::Text(text.to_owned())
}

fn number(name: &str, value: f32) -> Parameter {
    Parameter {
        name: name.to_owned(),
        about: String::new(),
        kind: ParameterKind::Number { value, range: None },
    }
}

pub(super) fn wear(scene: &mut SceneCapture, def: &MaterialDef) -> GraphId {
    let compiled = compile(def, false).unwrap_or_else(|e| panic!("{e}"));
    let id = scene.renderer_mut().add_graph(Arc::new(compiled), &[]);
    if let Some(GraphState::Wrong(fault)) = scene.renderer().graph_state(id) {
        panic!("{fault}");
    }
    id
}

pub(super) const fn all(graph: GraphId, values: &[GraphValue]) -> Dress<'_> {
    Dress {
        material: None,
        graph,
        values,
    }
}

fn camera() -> Camera {
    Camera::look_at([1.5, 2.5, 5.0], [0.0, 0.5, 0.0], 0.7)
}

/// A floor with nothing on it.
fn floor() -> World {
    World {
        meshes: vec![plane(6.0)],
        materials: vec![grey(0.6, 0.9)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    }
}

fn shot(scene: &mut SceneCapture, models: &[Placed], env: Environment, time: f32) -> CapturedImage {
    let mut frame = Frame::new(camera(), env);
    (frame.models, frame.time) = (models, time);
    let image = scene.capture(&frame, 320, 240).expect("capture");
    for id in models.iter().flat_map(|p| p.dresses).map(|d| d.graph) {
        let state = scene.renderer().graph_state(id);
        assert_eq!(state, Some(GraphState::Ready));
    }
    image
}

fn day() -> Environment {
    let mut env = uniform(0.4);
    env.sun = sunny(unit([0.4, 0.8, 0.3]), 3.0).sun;
    env
}

fn add_ball(scene: &mut SceneCapture, material: &str) -> ModelId {
    let model = File::new(&ball(32), material).read();
    scene.renderer_mut().add_model(&model).unwrap()
}

/// A floor on which models have all of their triangles, also those that go without a simpler shape
/// because a material moves their points.
fn floor_in_full() -> SceneCapture {
    let mut scene = capture(&floor());
    let quality = Quality {
        models: 0,
        ..Quality::default()
    };
    scene.renderer_mut().set_quality(quality);
    scene
}

/// Writes a picture into the folder that `GRAPH_PICTURES` names, for people to look at.
fn keep(image: &CapturedImage, name: &str) {
    if let Some(folder) = std::env::var_os("GRAPH_PICTURES") {
        let (width, height) = (image.width, image.height);
        let png = mediaio::png::export_rgba_png_bytes(width, height, &image.rgba).unwrap();
        std::fs::write(
            std::path::Path::new(&folder).join(format!("{name}.png")),
            png,
        )
        .unwrap();
    }
}

/// How many pixels of two pictures are more than `far` apart.
fn others(a: &CapturedImage, b: &CapturedImage, far: u8) -> usize {
    let pixels = a
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.rgba.as_chunks::<4>().0);
    let apart = |(a, b): (&[u8; 4], &[u8; 4])| a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > far);
    pixels.filter(|pair| apart(*pair)).count()
}

#[test]
fn numbers_look_like_the_same_numbers_in_a_file() {
    let _gpu = serial();
    let mut scene = capture(&floor());
    let known = add_ball(&mut scene, &factors([0.7, 0.3, 0.1], 0.6, 0.35));
    let other = add_ball(&mut scene, &factors([0.1, 0.1, 0.9], 0.0, 1.0));
    let made = wear(
        &mut scene,
        &def(&[(
            "output",
            &[],
            &[
                ("color", Value::of(&[0.7, 0.3, 0.1])),
                ("metallic", Value::Number(0.6)),
                ("roughness", Value::Number(0.35)),
            ],
        )]),
    );
    let tinted = |model, dresses| {
        [Placed {
            tint: [0.5, 1.0, 0.8],
            glow: [0.0, 0.1, 0.0],
            dresses,
            ..Placed::new(model, at([0.0, 1.0, 0.0]))
        }]
    };
    let dress = [all(made, &[])];
    let want = shot(&mut scene, &tinted(known, &[]), day(), 0.0);
    let have = shot(&mut scene, &tinted(other, &dress), day(), 0.0);
    assert!(furthest(&want, &have) <= 1, "{}", furthest(&want, &have));
    let plain = shot(&mut scene, &tinted(other, &[]), day(), 0.0);
    assert!(others(&want, &plain, 20) > 1000);
}

#[test]
fn the_models_own_material_goes_through_nodes_unchanged() {
    let _gpu = serial();
    let mut scene = capture(&floor());
    let texels = [
        [200, 40, 90, 255],
        [90, 200, 40, 255],
        [40, 90, 220, 120],
        [160, 160, 60, 255],
    ];
    let maps = r#"{"pbrMetallicRoughness":{"baseColorTexture":{"index":0},
        "metallicRoughnessTexture":{"index":0},"roughnessFactor":0.8,"metallicFactor":0.7},
        "normalTexture":{"index":0,"scale":0.6},"occlusionTexture":{"index":0,"strength":0.5},
        "emissiveTexture":{"index":0},"emissiveFactor":[0.2,0.1,0.3]MODE}"#;
    let own = |blend| {
        let mut own = def(&[
            ("own", &[], &[]),
            (
                "output",
                &[
                    ("color", "1.color"),
                    ("metallic", "1.metallic"),
                    ("roughness", "1.roughness"),
                    ("normal", "1.normal"),
                    ("glow", "1.glow"),
                    ("occlusion", "1.occlusion"),
                ],
                &[],
            ),
        ]);
        own.blend = blend;
        own
    };
    for mode in [
        "",
        r#","alphaMode":"MASK","alphaCutoff":0.7,"doubleSided":true"#,
        r#","alphaMode":"BLEND""#,
    ] {
        let mut file = File::new(&ball(32), &maps.replace("MODE", mode));
        file.picture(texels);
        let id = scene.renderer_mut().add_model(&file.read()).unwrap();
        let made = wear(&mut scene, &own(Blend::Own));
        let dress = [all(made, &[])];
        let want = shot(
            &mut scene,
            &[Placed::new(id, at([0.0, 1.0, 0.0]))],
            day(),
            0.0,
        );
        let dressed = Placed {
            dresses: &dress,
            ..Placed::new(id, at([0.0, 1.0, 0.0]))
        };
        let have = shot(&mut scene, &[dressed], day(), 0.0);
        let far = furthest(&want, &have);
        // The normal comes from other instructions, and a hole may end a hair elsewhere.
        assert!(others(&want, &have, 3) < 40, "{mode}: {far}");
    }
}

#[test]
fn points_move_in_every_pass() {
    let _gpu = serial();
    let mut scene = floor_in_full();
    let model = add_ball(&mut scene, &factors([0.5; 3], 0.0, 0.5));
    let mut moved = def(&[(
        "output",
        &[],
        &[
            ("color", Value::of(&[0.5; 3])),
            ("offset", Value::of(&[0.8, 1.0, 0.0])),
        ],
    )]);
    moved.reach = 2.0;
    let made = wear(&mut scene, &moved);
    let dress = [all(made, &[])];
    let mut env = day();
    env.post.occlusion = 1.0;
    let there = [Placed::new(model, at([0.8, 2.0, 0.0]))];
    let want = shot(&mut scene, &there, env, 0.0);
    let here = Placed {
        dresses: &dress,
        ..Placed::new(model, at([0.0, 1.0, 0.0]))
    };
    let have = shot(&mut scene, &[here], env, 0.0);
    keep(&want, "moved-want");
    keep(&have, "moved-have");
    // Its shadow, what it hides and the light around it are where it seems to be.
    assert!(others(&want, &have, 4) < 60, "{}", others(&want, &have, 4));

    // It goes no farther than it says.
    moved.reach = 0.5;
    let near = wear(&mut scene, &moved);
    let dress = [all(near, &[])];
    let far = (0.8_f32 * 0.8 + 1.0).sqrt();
    let there = at([0.8 * 0.5 / far, 1.0 + 0.5 / far, 0.0]);
    let want = shot(&mut scene, &[Placed::new(model, there)], env, 0.0);
    let here = Placed {
        dresses: &dress,
        ..here
    };
    let have = shot(&mut scene, &[here], env, 0.0);
    assert!(others(&want, &have, 4) < 60);
}

#[test]
fn holes_let_the_view_and_the_light_through() {
    let _gpu = serial();
    let mut scene = capture(&floor());
    let model = add_ball(&mut scene, &factors([0.5; 3], 0.0, 0.5));
    let mut half = def(&[
        ("position", &[], &[("in", word("model"))]),
        ("add", &[("a", "1.y")], &[("b", Value::Number(0.5))]),
        (
            "output",
            &[("alpha", "2")],
            &[("color", Value::of(&[0.5; 3]))],
        ),
    ]);
    (half.blend, half.sides) = (Blend::Cut, Sides::Both);
    let cut = wear(&mut scene, &half);
    let model = Placed::new(model, at([0.0, 1.0, 0.0]));
    let dress = [all(cut, &[])];
    let dressed = Placed {
        dresses: &dress,
        ..model
    };
    let none = shot(&mut scene, &[], day(), 0.0);
    let whole = shot(&mut scene, &[model], day(), 0.0);
    let have = shot(&mut scene, &[dressed], day(), 0.0);
    for (image, name) in [(&none, "none"), (&whole, "whole"), (&have, "half")] {
        keep(image, &format!("holes-{name}"));
    }
    // Only the upper half of the ball and of its shadow is left.
    let (all_of_it, left) = (others(&none, &whole, 6), others(&none, &have, 6));
    assert!(left < all_of_it, "{left} {all_of_it}");
    let at = |image: &CapturedImage, x: u32, y: u32| {
        let at = (y * image.width + x) as usize * 4;
        image.rgba[at..at + 3].to_vec()
    };
    // Right below its middle the floor is in the sun again, and then in the shadow of the rest.
    assert_eq!(at(&have, 160, 113), at(&none, 160, 113));
    assert_ne!(at(&whole, 160, 113), at(&none, 160, 113));
    assert!(at(&have, 145, 138)[0] + 40 < at(&none, 145, 138)[0]);
}

#[test]
fn shaders_compile_while_the_old_look_stays() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    scene.renderer_mut().set_wait_for_shaders(false);
    let model = add_ball(&mut scene, &factors([0.0, 0.0, 0.8], 0.0, 1.0));
    let paint = |color: [f32; 3]| def(&[("output", &[], &[("color", Value::of(&color))])]);
    let made = |def: &MaterialDef| Arc::new(compile(def, false).unwrap());
    let red = made(&paint([0.8, 0.0, 0.0]));
    let renderer = scene.renderer_mut();
    let id = renderer.add_graph(red.clone(), &[]);
    assert_eq!(renderer.graph_state(id), Some(GraphState::Compiling));
    let dress = [all(id, &[])];
    let placed = [Placed {
        dresses: &dress,
        ..Placed::new(model, HERE)
    }];
    let mut frame = Frame::new(camera(), uniform(1.0));
    frame.models = &placed;
    let color = |scene: &mut SceneCapture| {
        let image = scene.capture(&frame, 64, 48).unwrap();
        let [r, g, b] = mean(&image, 28..36, 20..28);
        let strongest = r.max(g).max(b);
        (r == strongest, g == strongest, b == strongest)
    };
    let (red_now, green_now, blue_now) = (
        (true, false, false),
        (false, true, false),
        (false, false, true),
    );
    assert_eq!(color(&mut scene), blue_now);
    let until = |scene: &mut SceneCapture, want| {
        for _ in 0..600 {
            if color(scene) == want {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    };
    assert!(until(&mut scene, red_now));
    assert_eq!(scene.renderer().graph_state(id), Some(GraphState::Ready));

    // A mistake says where it is, and the last good one stays.
    let mut broken = def(&[
        ("code", &[], &[("code", word("return colour;"))]),
        ("output", &[("color", "1")], &[]),
    ]);
    let renderer = scene.renderer_mut();
    renderer.replace_graph(id, made(&broken), &[]);
    for _ in 0..600 {
        assert_eq!(color(&mut scene), red_now);
        if scene.renderer().graph_state(id) != Some(GraphState::Compiling) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let Some(GraphState::Wrong(fault)) = scene.renderer().graph_state(id) else {
        panic!("{:?}", scene.renderer().graph_state(id));
    };
    assert_eq!(fault.node, Some(1), "{fault}");
    assert!(fault.text.contains("colour"), "{fault}");

    let node = broken.node_mut(1).unwrap();
    node.set.insert("gives".to_owned(), word("vector"));
    let code = "return vec3<f32>(0.0, 0.8, 0.0);";
    node.set.insert("code".to_owned(), word(code));
    scene.renderer_mut().replace_graph(id, made(&broken), &[]);
    assert!(until(&mut scene, green_now));
    assert_eq!(scene.renderer().graph_state(id), Some(GraphState::Ready));
    assert!(!scene.renderer().stats().compiling || until(&mut scene, green_now));

    scene.renderer_mut().remove_graph(id);
    assert_eq!(scene.renderer().graph_state(id), None);
    assert!(scene.capture(&frame, 64, 48).is_err());
}

#[test]
fn each_thing_has_values_of_its_own() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = add_ball(&mut scene, &factors([0.5; 3], 0.0, 1.0));
    let mut paint = def(&[
        ("parameter", &[], &[("name", word("paint"))]),
        ("parameter", &[], &[("name", word("shine"))]),
        ("output", &[("color", "1"), ("glow", "2")], &[]),
    ]);
    paint.parameters = vec![
        Parameter {
            name: "paint".to_owned(),
            about: String::new(),
            kind: ParameterKind::Color {
                value: [0.8, 0.0, 0.0, 1.0],
            },
        },
        number("shine", 0.0),
    ];
    let id = wear(&mut scene, &paint);
    let green = [GraphValue::new("paint", &[0.0, 0.8, 0.0])];
    let bright = [GraphValue::new("shine", &[3.0])];
    let (usual, green, bright) = ([all(id, &[])], [all(id, &green)], [all(id, &bright)]);
    let place = |x: f32, dresses| Placed {
        dresses,
        ..Placed::new(model, at([x, 0.5, 0.0]))
    };
    let mut camera = camera();
    (camera.eye, camera.forward) = ([0.0, 0.5, 12.0], [0.0, 0.0, -1.0]);
    let mut frame = Frame::new(camera, uniform(0.6));
    let models = [place(-3.0, &usual), place(0.0, &green), place(3.0, &bright)];
    frame.models = &models;
    let image = scene.capture(&frame, 320, 240).unwrap();
    let spot = |x: i32| {
        // 320 pixels show 12 · tan(0.35) · 2 · 4/3 metres.
        let middle = 160 + (x as f32 * 320.0 / (24.0 * 0.35_f32.tan() * 4.0 / 3.0)) as i32;
        mean(&image, (middle - 3) as u32..(middle + 3) as u32, 117..123)
    };
    let [left, middle, right] = [spot(-3), spot(0), spot(3)];
    assert!(left[0] > 2.0 * left[1], "{left:?}");
    assert!(middle[1] > 2.0 * middle[0], "{middle:?}");
    assert!(
        right[2] > 2.0 * left[2] && right[2] > 2.0 * middle[2],
        "{right:?}"
    );

    // Those that are the same are drawn at once.
    let draws = |scene: &mut SceneCapture, models: &[Placed]| {
        let frame = Frame {
            models,
            ..Frame::new(camera, uniform(0.6))
        };
        scene.capture(&frame, 64, 48).unwrap();
        scene.renderer().stats().draws
    };
    let many: Vec<Placed> = (0..9).map(|i| place(i as f32 - 4.0, &green)).collect();
    let one = draws(&mut scene, &many[..1]);
    assert_eq!(draws(&mut scene, &many), one);
    assert!(draws(&mut scene, &models) > one);
}

#[test]
fn pictures_are_read_as_they_are_meant() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = {
        let model = File::new(&plane(1.0), &factors([0.5; 3], 0.0, 1.0)).read();
        scene.renderer_mut().add_model(&model).unwrap()
    };
    // As a color it is shown as it is. As a number it is 0.737, which is 223 in sRGB.
    let gray = Picture {
        width: 2,
        height: 2,
        rgba: vec![188; 16],
    };
    let camera = overhead(0.0, 0.0, 2.0);
    let mut shown = |shows| {
        let mut show = def(&[
            ("picture", &[], &[("picture", word("gray"))]),
            ("output", &[("color", "1")], &[]),
        ]);
        show.unlit = true;
        show.parameters = vec![Parameter {
            name: "gray".to_owned(),
            about: String::new(),
            kind: ParameterKind::Picture(PictureOf {
                file: None,
                shows,
                wrap: Wrap::Repeat,
            }),
        }];
        let compiled = Arc::new(compile(&show, false).unwrap());
        let loader = scene.renderer().loader();
        let picture = loader.graph_picture(&gray.clone().into(), shows).unwrap();
        let id = scene.renderer_mut().add_graph(compiled, &[Some(picture)]);
        let dress = [all(id, &[])];
        let models = [Placed {
            dresses: &dress,
            ..Placed::new(model, HERE)
        }];
        let frame = Frame {
            models: &models,
            display: gpu::scene::Display::Flat,
            ..Frame::new(camera, dark())
        };
        let image = scene.capture(&frame, 64, 64).unwrap();
        mean(&image, 28..36, 28..36)[0]
    };
    let (color, data) = (shown(As::Color), shown(As::Data));
    assert!((color - 188.0).abs() < 2.0, "{color}");
    assert!((data - 223.0).abs() < 2.0, "{data}");
}

#[test]
fn what_time_moves_takes_its_shadow_along() {
    let _gpu = serial();
    let mut scene = floor_in_full();
    let model = add_ball(&mut scene, &factors([0.5; 3], 0.0, 0.5));
    let rising = def(&[
        ("time", &[], &[]),
        ("join", &[("y", "1")], &[]),
        (
            "output",
            &[("offset", "2")],
            &[("color", Value::of(&[0.5; 3]))],
        ),
    ]);
    let id = wear(&mut scene, &rising);
    let dress = [all(id, &[])];
    let mut env = dark();
    env.sky.ambient = 0.0;
    let lamp = PointLight {
        position: [0.0, 6.0, 0.0],
        color: [60.0; 3],
        range: 12.0,
        shadow: true,
        ..PointLight::default()
    };
    let mut draw = |height: f32, dresses: &[Dress], time: f32| {
        let models = [Placed {
            dresses,
            still: true,
            ..Placed::new(model, at([0.0, height, 0.0]))
        }];
        let lights = [lamp];
        let frame = Frame {
            models: &models,
            lights: &lights,
            time,
            ..Frame::new(camera(), env)
        };
        scene.capture(&frame, 320, 240).unwrap()
    };
    let low = draw(1.0, &[], 0.0);
    let start = draw(1.0, &dress, 0.0);
    keep(&low, "time-low");
    keep(&start, "time-start");
    assert!(others(&low, &start, 4) < 60, "{}", others(&low, &start, 4));
    // Nothing but the time is different, and still the map of the lamp has to be drawn again.
    let high = draw(2.0, &[], 0.0);
    let risen = draw(1.0, &dress, 1.0);
    assert!(
        others(&high, &risen, 4) < 60,
        "{}",
        others(&high, &risen, 4)
    );
    assert!(others(&low, &high, 4) > 500);
}

#[test]
fn every_ready_made_material_can_be_drawn() {
    let _gpu = serial();
    let mut scene = capture(&floor());
    let model = add_ball(&mut scene, &factors([0.6, 0.5, 0.4], 0.0, 0.6));
    let plain = shot(
        &mut scene,
        &[Placed::new(model, at([0.0, 1.0, 0.0]))],
        day(),
        1.0,
    );
    for ready in READY_MADE {
        let Ok(MaterialFile::Nodes(def)) = MaterialFile::from_json(ready.text) else {
            panic!("{}", ready.name);
        };
        let id = wear(&mut scene, &def);
        let dress = [all(id, &[])];
        let placed = Placed {
            dresses: &dress,
            ..Placed::new(model, at([0.0, 1.0, 0.0]))
        };
        let image = shot(&mut scene, &[placed], day(), 1.0);
        keep(&image, ready.name);
        assert!(others(&plain, &image, 8) > 2000, "{}", ready.name);
        scene.renderer_mut().remove_graph(id);
    }
}

/// Light that goes on from a material of nodes has its colour, also after a parameter changes.
#[test]
fn what_it_gives_off_and_reflects_reaches_its_surroundings() {
    let _gpu = serial();
    let mut scene = capture(&floor());
    let white = add_ball(&mut scene, &factors([0.8; 3], 0.0, 1.0));
    let red = add_ball(&mut scene, &factors([0.8, 0.05, 0.05], 0.0, 1.0));
    let mut paint = def(&[
        ("parameter", &[], &[("name", word("shine"))]),
        (
            "output",
            &[("glow", "1")],
            &[
                ("color", Value::of(&[0.8, 0.05, 0.05])),
                ("roughness", Value::Number(1.0)),
            ],
        ),
    ]);
    paint.parameters = vec![Parameter {
        name: "shine".to_owned(),
        about: String::new(),
        kind: ParameterKind::Color {
            value: [0.0, 0.0, 0.0, 1.0],
        },
    }];
    let id = wear(&mut scene, &paint);
    let sun = sunny(unit([1.0, 0.8, 0.0]), 3.0);
    // On the floor next to the side of the ball that the sun shines on.
    let floor = |scene: &mut SceneCapture, model, dresses, env| {
        let env = Environment { bounce: 1.0, ..env };
        let models = [Placed {
            dresses,
            ..Placed::new(model, at([-0.9, 1.0, 0.0]))
        }];
        let mut frame = Frame::new(overhead(0.5, 0.0, 2.0), env);
        frame.models = &models;
        for _ in 0..40 {
            scene.capture(&frame, 64, 64).unwrap();
        }
        mean(&scene.capture(&frame, 64, 64).unwrap(), 30..34, 30..34)
    };
    let dress = [all(id, &[])];
    let want = floor(&mut scene, red, &[], sun);
    let plain = floor(&mut scene, white, &[], sun);
    let have = floor(&mut scene, white, &dress, sun);
    println!("{want:?} in a file, {have:?} made of nodes, {plain:?} without");
    let reddish = |c: [f32; 3]| c[0] - c[1];
    assert!(reddish(want) > reddish(plain) + 3.0);
    for k in 0..3 {
        assert!((want[k] - have[k]).abs() < 2.0, "{want:?} {have:?}");
    }

    let green = [GraphValue::new("shine", &[0.0, 2.0, 0.0])];
    let glowing = [all(id, &green)];
    let off = floor(&mut scene, white, &dress, dark());
    let on = floor(&mut scene, white, &glowing, dark());
    let again = floor(&mut scene, white, &dress, dark());
    println!("{off:?} dark, {on:?} while it glows, {again:?} after that");
    assert!(on[1] > off[1] + 20.0 && on[1] > 4.0 * on[0]);
    assert!(again[1] < 0.3 * on[1]);
}

/// Things of one model and one material, each with a number of its own, from the front.
fn row(
    scene: &mut SceneCapture,
    model: ModelId,
    graph: GraphId,
    chances: [u32; 3],
) -> CapturedImage {
    let dress = [all(graph, &[])];
    let mut x = -4.4;
    let models = chances.map(|chance| {
        x += 2.2;
        Placed {
            dresses: &dress,
            chance,
            ..Placed::new(model, at([x, 0.7, 0.0]))
        }
    });
    let mut frame = Frame::new(camera(), day());
    frame.camera = Camera::look_at([0.0, 4.0, 7.0], [0.0, 0.3, 0.0], 0.6);
    frame.models = &models;
    scene.capture(&frame, 320, 240).unwrap()
}

/// What two pictures of a row have in each of three columns that is not the same.
fn columns(a: &CapturedImage, b: &CapturedImage) -> [usize; 3] {
    // Away from each other, for the light that they give each other is not the same.
    [52, 160, 268].map(|middle| {
        let side = |x: u32| x.abs_diff(middle) < 30;
        let pixels = (0..a.height).flat_map(|y| (0..a.width).map(move |x| (x, y)));
        let apart = |(x, y)| (0..3).any(|k| a.pixel(x, y)[k].abs_diff(b.pixel(x, y)[k]) > 6);
        pixels.filter(|&(x, y)| side(x) && apart((x, y))).count()
    })
}

#[test]
fn equal_things_differ_and_each_keeps_its_look() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = add_ball(&mut scene, &factors([0.5; 3], 0.0, 1.0));
    let chance = def(&[
        ("chance", &[], &[]),
        (
            "output",
            &[("color", "1")],
            &[("roughness", Value::Number(1.0))],
        ),
    ]);
    let half = def(&[(
        "output",
        &[],
        &[
            ("color", Value::of(&[0.5; 3])),
            ("roughness", Value::Number(1.0)),
        ],
    )]);
    let (chance, half) = (wear(&mut scene, &chance), wear(&mut scene, &half));
    // One without a number is the average.
    let usual = row(&mut scene, model, half, [0; 3]);
    let none = row(&mut scene, model, chance, [0; 3]);
    assert_eq!(columns(&usual, &none), [0; 3]);
    let first = row(&mut scene, model, chance, [7, 8, 9]);
    keep(&first, "chance");
    let apart = columns(&first, &none);
    assert!(apart.iter().all(|n| *n > 300), "{apart:?}");
    // The same number is the same look, whatever the others are.
    let [left, middle, right] = columns(&first, &row(&mut scene, model, chance, [7, 11, 9]));
    assert!(
        left == 0 && right == 0 && middle > 300,
        "{left} {middle} {right}"
    );
}

#[test]
fn what_chance_cuts_away_has_no_shadow() {
    let _gpu = serial();
    let mut scene = capture(&floor());
    let model = add_ball(&mut scene, &factors([0.5; 3], 0.0, 1.0));
    let mut some = def(&[
        ("chance", &[], &[]),
        ("split", &[("x", "1")], &[]),
        ("output", &[("alpha", "2.x")], &[]),
    ]);
    some.blend = Blend::Cut;
    let some = wear(&mut scene, &some);
    let mut empty = Frame::new(camera(), day());
    empty.camera = Camera::look_at([0.0, 4.0, 7.0], [0.0, 0.3, 0.0], 0.6);
    let empty = scene.capture(&empty, 320, 240).unwrap();
    let (mut there, mut gone) = (0, 0);
    for chance in 1..13 {
        let image = row(&mut scene, model, some, [chance; 3]);
        // Either all of the ball and its shadow, or nothing of both.
        match others(&image, &empty, 6) {
            0 => gone += 1,
            n if n > 3000 => there += 1,
            n => panic!("{chance}: {n} pixels are left"),
        }
    }
    assert!(there > 2 && gone > 2, "{there} {gone}");
}

/// A flat square that wears a material which reads one picture, straight from above.
fn from_above(show: &MaterialDef, picture: &Picture, chance: u32, tall: f32) -> CapturedImage {
    let mut scene = capture(&World::default());
    let model = File::new(&plane(20.0), &factors([0.5; 3], 0.0, 1.0)).read();
    let model = scene.renderer_mut().add_model(&model).unwrap();
    let compiled = Arc::new(compile(show, false).unwrap());
    let loader = scene.renderer().loader();
    let pictures: Vec<_> = (compiled.pictures.iter())
        .map(|read| Some(loader.graph_picture(&picture.clone().into(), read.shows).unwrap()))
        .collect();
    let id = scene.renderer_mut().add_graph(compiled, &pictures);
    let dress = [all(id, &[])];
    let models = [Placed {
        dresses: &dress,
        chance,
        ..Placed::new(model, HERE)
    }];
    let frame = Frame {
        models: &models,
        display: gpu::scene::Display::Flat,
        ..Frame::new(overhead(0.0, 0.0, tall), dark())
    };
    let image = scene.capture(&frame, 800, 800).unwrap();
    assert_eq!(scene.renderer().graph_state(id), Some(GraphState::Ready));
    image
}

/// 64 pieces on black joints, each with a gray of its own.
fn pieces() -> Picture {
    let gray = |x: u32, y: u32| match x % 16 < 2 || y % 16 < 2 {
        true => 0,
        false => 90 + ((x / 16 * 5 + y / 16 * 3) % 8 * 20) as u8,
    };
    Picture {
        width: 128,
        height: 128,
        rgba: (0..128 * 128)
            .flat_map(|i| [[gray(i % 128, i / 128); 3].as_slice(), &[255]].concat())
            .collect(),
    }
}

#[test]
fn pictures_can_go_on_without_repeats() {
    let _gpu = serial();
    // One bright spot in the dark, and eight pictures from side to side.
    let spot = |x: u32, y: u32| match (x / 8, y / 8) {
        (3, 5) => 255,
        _ => 40,
    };
    let picture = Picture {
        width: 64,
        height: 64,
        rgba: (0..64 * 64)
            .flat_map(|i| [[spot(i % 64, i / 64); 3].as_slice(), &[255]].concat())
            .collect(),
    };
    let again = |kind: &str, repeats: &str| {
        let mut show = def(&[
            (
                kind,
                &[],
                &[("picture", word("spot.png")), ("repeats", word(repeats))],
            ),
            ("output", &[("color", "1")], &[]),
        ]);
        show.unlit = true;
        let image = from_above(&show, &picture, 0, 8.0);
        keep(&image, &format!("repeats-{kind}-{repeats}"));
        let bright = |x: u32, y: u32| image.pixel(x, y)[1] > 120;
        let all = || (0..800).flat_map(|y| (0..700).map(move |x| (x, y)));
        let white = all().filter(|&(x, y)| bright(x, y)).count();
        let same = all().filter(|&(x, y)| bright(x, y) && bright(x + 100, y));
        (white as f32 / 560_000.0, same.count() as f32 / white as f32)
    };
    let (_, plain) = again("triplanar", "yes");
    assert!(plain > 0.9, "{plain}");
    let (white, same) = again("triplanar", "no");
    println!("{white} white, {same} of it again");
    assert!((0.005..0.03).contains(&white), "{white}");
    assert!(same < 0.3, "{same}");
}

#[test]
fn other_things_have_other_pieces_between_the_same_joints() {
    let _gpu = serial();
    let mut show = def(&[
        ("chance", &[], &[]),
        ("split", &[("x", "1")], &[]),
        (
            "surface",
            &[("other", "2.x")],
            &[
                ("color", word("a.png")),
                ("relief", word("a.png")),
                ("data", word("a.png")),
                ("size", Value::of(&[4.0, 4.0])),
                ("cells", Value::of(&[8.0, 8.0])),
                ("lay", word("tiles")),
            ],
        ),
        ("output", &[("color", "3")], &[]),
    ]);
    show.unlit = true;
    let [a, b, same] = [5, 6, 5].map(|chance| from_above(&show, &pieces(), chance, 8.0));
    keep(&a, "pieces-a");
    keep(&b, "pieces-b");
    assert_eq!(others(&a, &same, 0), 0);
    let joint = |image: &CapturedImage, x, y| image.pixel(x, y)[1] < 40;
    let pixels = || (0..800).flat_map(|y| (0..800).map(move |x| (x, y)));
    let joints = pixels().filter(|&(x, y)| joint(&a, x, y)).count();
    let moved = pixels().filter(|&(x, y)| joint(&a, x, y) != joint(&b, x, y));
    assert!(joints > 60_000, "{joints}");
    assert!(moved.count() < joints / 50);
    let changed = others(&a, &b, 12);
    assert!(changed > 300_000, "{changed}");
}

/// A block of 2 by 2 by 2 metres in which each side has corners of its own.
fn block() -> Mesh {
    let mut mesh = Mesh::default();
    for axis in 0..3 {
        for side in [-1.0_f32, 1.0] {
            let first = mesh.vertices.len() as u32;
            let mut normal = [0.0; 3];
            normal[axis] = side;
            for [a, b] in [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]] {
                let mut p = normal;
                (p[(axis + 1) % 3], p[(axis + 2) % 3]) = (a, b);
                mesh.vertices.push(Vertex::new(p, normal));
            }
            let corners = if side > 0.0 {
                [0, 1, 2, 0, 2, 3]
            } else {
                [0, 2, 1, 0, 3, 2]
            };
            mesh.indices.extend(corners.map(|corner| first + corner));
        }
    }
    mesh
}

#[test]
fn edges_are_known_in_metres() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let mut show = def(&[
        ("edges", &[], &[]),
        (
            "choose",
            &[("a", "1.edge")],
            &[
                ("b", Value::Number(0.2)),
                ("then", Value::Number(1.0)),
                ("else", Value::Number(0.0)),
            ],
        ),
        (
            "choose",
            &[("a", "1.foot")],
            &[
                ("b", Value::Number(1.5)),
                ("then", Value::Number(1.0)),
                ("else", Value::Number(0.0)),
            ],
        ),
        ("join", &[("x", "2"), ("y", "3")], &[]),
        ("output", &[("color", "4")], &[]),
    ]);
    show.unlit = true;
    let id = wear(&mut scene, &show);
    let dress = [all(id, &[])];
    let material = factors([0.5; 3], 0.0, 1.0);
    let models = [block(), ball(32)].map(|mesh| {
        let model = File::new(&mesh, &material).read();
        scene.renderer_mut().add_model(&model).unwrap()
    });
    let mut look = |model| {
        // Turned and moved: where it is in the world does not count.
        let models = [Placed {
            dresses: &dress,
            ..Placed::new(model, at([5.0, 3.0, -2.0]))
        }];
        let mut camera = overhead(0.0, 0.0, 4.0);
        (camera.eye, camera.forward) = ([5.0, 3.0, 3.0], [0.0, 0.0, -1.0]);
        camera.up = [0.0, 1.0, 0.0];
        let frame = Frame {
            models: &models,
            display: gpu::scene::Display::Flat,
            ..Frame::new(camera, dark())
        };
        scene.capture(&frame, 400, 400).unwrap()
    };
    let [cube, round] = models.map(&mut look);
    keep(&cube, "edges");
    // 100 pixels are a metre, and the side is from 100 to 300.
    let far = |x: u32, y: u32| cube.pixel(x, y)[0] > 128;
    let high = |x: u32, y: u32| cube.pixel(x, y)[1] > 128;
    for [x, y] in [[110, 200], [290, 200], [200, 110], [200, 290], [117, 283]] {
        assert!(!far(x, y), "{x} {y} is near an edge");
    }
    for [x, y] in [[124, 200], [276, 200], [200, 124], [200, 276], [200, 200]] {
        assert!(far(x, y), "{x} {y} is far from every edge");
    }
    // Half a metre below its top it is a metre and a half above its foot.
    assert!(high(200, 145) && !high(200, 155));
    assert!(round.pixel(200, 200)[0] > 128 && round.pixel(130, 200)[0] > 128);
}

#[test]
fn surfaces_can_follow_the_second_coordinates() {
    let _gpu = serial();
    // A square of eight metres whose second coordinates are turned by a quarter: rows of boards
    // that go from side to side then go from below to above.
    let rows = Picture {
        width: 64,
        height: 64,
        rgba: (0..64 * 64)
            .flat_map(|i| {
                [
                    [if i / 64 % 16 < 8 { 40 } else { 220 }; 3].as_slice(),
                    &[255],
                ]
                .concat()
            })
            .collect(),
    };
    let look = |along: f32| {
        let mut show = def(&[
            (
                "surface",
                &[],
                &[
                    ("color", word("a.png")),
                    ("relief", word("a.png")),
                    ("data", word("a.png")),
                    ("size", Value::of(&[4.0, 4.0])),
                    ("lay", word("tiles")),
                    ("along", Value::Number(along)),
                ],
            ),
            ("output", &[("color", "1")], &[]),
        ]);
        show.unlit = true;
        let mut scene = capture(&World::default());
        let mut file = File::new(&plane(20.0), &factors([0.5; 3], 0.0, 1.0));
        let turned: Vec<[f32; 2]> = (plane(20.0).vertices.iter())
            .map(|v| [v.position[2], -v.position[0]])
            .collect();
        file.attribute("TEXCOORD_1", turned.into_iter());
        let model = scene.renderer_mut().add_model(&file.read()).unwrap();
        let compiled = Arc::new(compile(&show, false).unwrap());
        let loader = scene.renderer().loader();
        let pictures: Vec<_> = (compiled.pictures.iter())
            .map(|read| Some(loader.graph_picture(&rows.clone().into(), read.shows).unwrap()))
            .collect();
        let id = scene.renderer_mut().add_graph(compiled, &pictures);
        let dress = [all(id, &[])];
        let models = [Placed {
            dresses: &dress,
            ..Placed::new(model, HERE)
        }];
        let frame = Frame {
            models: &models,
            display: gpu::scene::Display::Flat,
            ..Frame::new(overhead(0.0, 0.0, 8.0), dark())
        };
        let image = scene.capture(&frame, 320, 320).unwrap();
        keep(&image, &format!("along-{along}"));
        // How often it changes on the way across and down.
        let bright = |x: u32, y: u32| image.pixel(x, y)[1] > 128;
        let across = (1..320).filter(|&x| bright(x, 150) != bright(x - 1, 150));
        let down = (1..320).filter(|&y| bright(150, y) != bright(150, y - 1));
        (across.count(), down.count())
    };
    let (across, down) = look(0.0);
    assert!(across == 0 && (15..=17).contains(&down), "{across} {down}");
    let (across, down) = look(1.0);
    assert!(down == 0 && (15..=17).contains(&across), "{across} {down}");
}
