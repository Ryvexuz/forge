//! What materials of nodes cost: on the graphics card for a surface that fills the picture, to
//! compile, and with a hundred of them in one level. Usage:
//! `graph_cost [--pictures <folder>] [part of a name...]`, or
//! `graph_cost --surfaces <folder> [part of a name...]` to see those that wear pictures: each on a
//! ball, a wall and a floor, from half a metre, and over 60 metres.
//!
//! Draws at 1080p in bursts with as much rest. Set `MESA_SHADER_CACHE_DISABLE=true` for times to
//! compile, or the driver may know the shaders from an earlier run.
use gpu::scene::{
    Camera, Dress, Environment, Frame, GraphId, GraphState, GraphValue, Model, ModelId,
    PictureFile, Placed, SceneCapture, check_graph,
};
use materials::{MaterialDef, MaterialFile, READY_MADE, Value, compile};
use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SIZE: (u32, u32) = (1920, 1080);
const BUILT_IN: &str = "built in";

type Points = Vec<[[f32; 3]; 2]>;

/// A model of these places and normals, with a material of plain numbers.
fn model(points: &Points, corners: &[u32]) -> Result<Model, Box<dyn Error>> {
    let floats = |all: &mut dyn Iterator<Item = f32>| all.flat_map(f32::to_le_bytes).collect();
    let places: Vec<u8> = floats(&mut points.iter().flat_map(|[at, _]| *at));
    let normals: Vec<u8> = floats(&mut points.iter().flat_map(|[_, normal]| *normal));
    let uvs: Vec<u8> = floats(&mut points.iter().flat_map(|[at, _]| [at[0], -at[1]]));
    let indices: Vec<u8> = corners.iter().flat_map(|c| c.to_le_bytes()).collect();
    let mut from = 0;
    let views: Vec<String> = [&places, &normals, &uvs, &indices]
        .map(|part| {
            let view = format!(
                r#"{{"buffer":0,"byteOffset":{from},"byteLength":{}}}"#,
                part.len()
            );
            from += part.len();
            view
        })
        .into();
    let side = |pick: fn(f32, f32) -> f32| {
        [0, 1, 2].map(|k| {
            points
                .iter()
                .map(|[at, _]| at[k])
                .fold(points[0][0][k], pick)
        })
    };
    let (low, high, count) = (side(f32::min), side(f32::max), points.len());
    let text = format!(
        r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"uri":"all","byteLength":{from}}}],
        "bufferViews":[{}],"accessors":[
        {{"bufferView":0,"componentType":5126,"count":{count},"type":"VEC3","min":{low:?},"max":{high:?}}},
        {{"bufferView":1,"componentType":5126,"count":{count},"type":"VEC3"}},
        {{"bufferView":2,"componentType":5126,"count":{count},"type":"VEC2"}},
        {{"bufferView":3,"componentType":5125,"count":{},"type":"SCALAR"}}],
        "materials":[{{"pbrMetallicRoughness":{{"metallicFactor":0,"roughnessFactor":0.6,
        "baseColorFactor":[0.5,0.45,0.4,1]}}}}],
        "meshes":[{{"primitives":[{{"indices":3,"material":0,
        "attributes":{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2}}}}]}}],
        "nodes":[{{"mesh":0}}],"scenes":[{{"nodes":[0]}}],"scene":0}}"#,
        views.join(","),
        corners.len()
    );
    let all = [places, normals, uvs, indices].concat();
    Ok(Model::from_gltf(text.as_bytes(), |_| Ok(all.clone()))?)
}

/// Rows of `n` by `n` squares of which `at` says the places and normals.
fn sheet(n: u32, at: impl Fn(f32, f32) -> [[f32; 3]; 2]) -> Result<Model, Box<dyn Error>> {
    let step = |i: u32| i as f32 / n as f32;
    let points = (0..=n).flat_map(|y| (0..=n).map(move |x| (x, y)));
    let points = points.map(|(x, y)| at(step(x), step(y))).collect();
    let squares = (0..n).flat_map(|y| (0..n).map(move |x| y * (n + 1) + x));
    let corners = squares.flat_map(|a| [a, a + n + 1, a + 1, a + 1, a + n + 1, a + n + 2]);
    model(&points, &corners.collect::<Vec<_>>())
}

fn place([x, y, z]: [f32; 3]) -> [[f32; 4]; 3] {
    [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, y], [0.0, 0.0, 1.0, z]]
}

fn ready(name: &str) -> Result<MaterialDef, Box<dyn Error>> {
    let found = READY_MADE.iter().find(|ready| ready.name == name);
    match MaterialFile::from_json(found.ok_or("no such material")?.text)? {
        MaterialFile::Nodes(def) => Ok(*def),
        MaterialFile::Instance(_) => Err("an instance".into()),
    }
}

/// Colour, relief and roughness from three sides.
fn sides(repeats: &str) -> Result<MaterialDef, Box<dyn Error>> {
    let mut def = MaterialDef::default();
    for (kind, picture, shows, input) in [
        ("triplanar", "color", "color", "color"),
        ("triplanar_relief", "relief", "", "normal"),
        ("triplanar", "data", "data", "roughness"),
    ] {
        let id = def.add(kind, [0.0; 2]);
        let node = def.node_mut(id).ok_or("no node")?;
        let mut put =
            |name: &str, text: String| node.set.insert(name.to_owned(), Value::Text(text));
        put("picture", format!("pictures/soil_{picture}.jpg"));
        put("repeats", repeats.to_owned());
        if !shows.is_empty() {
            put("as", shows.to_owned());
        }
        let output = match input {
            "roughness" => "g",
            "normal" => "out",
            _ => "color",
        };
        let from = materials::Wire {
            node: id,
            output: output.to_owned(),
        };
        def.connect(from, 0, input)?;
    }
    Ok(def)
}

/// Another shader for each `i`, because the numbers of nodes are part of it.
fn another(i: usize) -> Result<MaterialDef, Box<dyn Error>> {
    let mut def = ready(READY_MADE[i % READY_MADE.len()].name)?;
    let id = def.add("saturation", [0.0; 2]);
    let input = materials::inputs_of(def.node(id).ok_or("no node")?);
    let share = input.last().ok_or("no inputs")?.0.clone();
    let color = def.output.wires.get("color").cloned();
    let node = def.node_mut(id).ok_or("no node")?;
    node.set
        .insert(share, Value::Number(0.6 + i as f32 * 0.005));
    if let Some(wire) = color {
        def.connect(wire, id, &input[0].0)?;
    }
    let from = materials::Wire {
        node: id,
        output: "out".to_owned(),
    };
    def.connect(from, 0, "color")?;
    Ok(def)
}

fn middle(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples.get(samples.len() / 2).copied().unwrap_or(f64::NAN)
}

struct Cost {
    depth: f64,
    lit: f64,
    total: f64,
    prepared: f64,
}

fn measure(scene: &mut SceneCapture, frame: &Frame<'_>) -> Result<Cost, Box<dyn Error>> {
    let mut times: [Vec<f64>; 3] = Default::default();
    let mut prepared = Vec::new();
    for _ in 0..3 {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(500) {
            for _ in 0..3 {
                scene.renderer_mut().take_gpu_times();
                let start = Instant::now();
                scene.draw(frame, SIZE.0, SIZE.1)?;
                prepared.push(start.elapsed().as_secs_f64() * 1e3);
            }
            gpu::wait_idle(&scene.renderer().context().device);
            // The clock goes up first.
            let settled = start.elapsed() > Duration::from_millis(200);
            if let (Some(t), true) = (scene.renderer_mut().take_gpu_times(), settled) {
                let all = [t.depth_ms, t.scene_ms, t.total_ms];
                times.iter_mut().zip(all).for_each(|(s, t)| s.push(t));
            }
        }
        std::thread::sleep(start.elapsed());
    }
    let [depth, lit, total] = times.map(middle);
    Ok(Cost {
        depth,
        lit,
        total,
        prepared: middle(prepared),
    })
}

fn wear(
    scene: &mut SceneCapture,
    def: &MaterialDef,
) -> Result<(GraphId, f64, usize), Box<dyn Error>> {
    let start = Instant::now();
    let compiled = compile(def, false).map_err(|e| e.to_string())?;
    let took = start.elapsed().as_secs_f64() * 1e3;
    let long = compiled.text.len();
    let mut pictures = Vec::new();
    for of in &compiled.pictures {
        let ready = READY_MADE.iter().flat_map(|ready| ready.files);
        let found = ready
            .into_iter()
            .find(|(path, _)| Some(*path) == of.file.as_deref());
        let (_, bytes) = found.ok_or("a picture that is not ready-made")?;
        let picture = PictureFile::open(&Arc::from(*bytes))?;
        let loader = scene.renderer().loader();
        pictures.push(Some(loader.graph_picture(&picture, of.kept())?));
    }
    Ok((
        scene
            .renderer_mut()
            .add_graph(Arc::new(compiled), &pictures),
        took,
        long,
    ))
}

/// Pictures of those that are made of pictures.
fn surfaces(
    scene: &mut SceneCapture,
    folder: &std::path::Path,
    wanted: impl Fn(&str) -> bool,
) -> Result<(), Box<dyn Error>> {
    let ball = sheet(48, |x, y| {
        let (around, down) = (x * std::f32::consts::TAU, y * std::f32::consts::PI);
        let normal = [
            around.cos() * down.sin(),
            down.cos(),
            -around.sin() * down.sin(),
        ];
        [normal.map(|v| v * 0.75), normal]
    })?;
    let wall = sheet(1, |x, y| {
        [[x * 60.0 - 30.0, 12.0 - y * 12.0, -1.0], [0.0, 0.0, 1.0]]
    })?;
    let floor = sheet(1, |x, y| {
        [[x * 60.0 - 30.0, 0.0, y * 61.0 - 1.0], [0.0, 1.0, 0.0]]
    })?;
    let ids = [ball, wall, floor].map(|model| scene.renderer_mut().add_model(&model));
    let [ball, wall, floor] = ids;
    let (ball, wall, floor) = (ball?, wall?, floor?);
    let mut env = Environment::default();
    env.sun.direction = [0.55, 0.65, 0.6];
    let views = [
        ("", [1.6, 1.9, 4.6], [0.1, 1.0, 0.0], 0.75),
        ("_near", [1.8, 1.4, -0.5], [1.75, 1.38, -1.0], 0.9),
        ("_far", [-14.0, 5.0, 30.0], [2.0, 2.0, -1.0], 0.8),
    ];
    for ready_made in READY_MADE.iter().filter(|made| !made.files.is_empty()) {
        if !wanted(ready_made.name) {
            continue;
        }
        let (graph, _, _) = wear(scene, &ready(ready_made.name)?)?;
        let dress = [Dress {
            material: None,
            graph,
            values: &[],
        }];
        let placed = [
            (ball, [0.0, 0.75, 0.6]),
            (wall, [0.0; 3]),
            (floor, [0.0; 3]),
        ];
        let placed = placed.map(|(model, at)| Placed {
            dresses: &dress,
            ..Placed::new(model, place(at))
        });
        for (name, eye, target, fov) in views {
            let mut frame = Frame::new(Camera::look_at(eye, target, fov), env);
            frame.models = &placed;
            let (wide, high) = (960, 720);
            // It is plain until its shader is made, beside the drawing.
            scene.capture(&frame, wide, high)?;
            while scene.renderer().graph_state(graph) == Some(GraphState::Compiling) {
                std::thread::sleep(Duration::from_millis(20));
                scene.capture(&frame, wide, high)?;
            }
            let state = scene.renderer().graph_state(graph);
            if state != Some(GraphState::Ready) {
                return Err(format!("{}: {state:?}", ready_made.name).into());
            }
            let image = scene.capture(&frame, wide, high)?;
            let png = mediaio::png::export_rgba_png_bytes(wide, high, &image.rgba)?;
            std::fs::write(folder.join(format!("{}{name}.png", ready_made.name)), png)?;
        }
        scene.renderer_mut().remove_graph(graph);
    }
    Ok(())
}

fn save(
    scene: &mut SceneCapture,
    frame: &Frame<'_>,
    folder: Option<&PathBuf>,
    name: &str,
) -> Result<(), Box<dyn Error>> {
    if let Some(folder) = folder {
        let image = scene.capture(frame, SIZE.0, SIZE.1)?;
        let png = mediaio::png::export_rgba_png_bytes(SIZE.0, SIZE.1, &image.rgba)?;
        std::fs::write(folder.join(format!("{}.png", name.replace(' ', "-"))), png)?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut only: Vec<String> = std::env::args().skip(1).collect();
    let mut folder = None;
    let mut seen = None;
    if only.first().is_some_and(|word| word == "--surfaces") {
        let to = only.get(1).ok_or("--surfaces needs a folder")?;
        seen = Some(PathBuf::from(to));
        only.drain(..2);
    }
    if only.first().is_some_and(|word| word == "--pictures") {
        let to = only.get(1).ok_or("--pictures needs a folder")?;
        folder = Some(PathBuf::from(to));
        only.drain(..2);
    }
    let folder = folder.as_ref();
    let wanted = |name: &str| only.is_empty() || only.iter().any(|part| name.contains(part));
    let mut scene = SceneCapture::new()?;
    let name = scene.renderer().context().adapter_info.name.clone();
    gpu::require_named_adapter(&name)?;
    println!("{name}");
    if let Some(folder) = seen {
        return surfaces(&mut scene, &folder, wanted);
    }
    // It is larger than the picture, which shows nothing else.
    let wall = sheet(32, |x, y| {
        [[x * 16.0 - 8.0, 5.0 - y * 10.0, 0.0], [0.0, 0.0, 1.0]]
    })?;
    let ball = sheet(24, |x, y| {
        let (around, down) = (x * std::f32::consts::TAU, y * std::f32::consts::PI);
        let normal = [
            around.cos() * down.sin(),
            down.cos(),
            -around.sin() * down.sin(),
        ];
        [normal.map(|v| v * 0.42), normal]
    })?;
    let wall: ModelId = scene.renderer_mut().add_model(&wall)?;
    let ball: ModelId = scene.renderer_mut().add_model(&ball)?;
    let mut env = Environment::default();
    env.sun.direction = [0.35, 0.6, 0.7];
    let camera = Camera::look_at([1.2, 0.8, 6.0], [0.0, 0.0, 0.0], 0.9);

    println!("One surface all over 1920 × 1080:");
    println!("  depth  scene  total   more ms on the GPU | text ms  checked  first picture ms");
    let mut whole = None;
    let mut plain = MaterialDef::default();
    plain
        .output
        .set
        .insert("roughness".to_owned(), Value::Number(0.6));
    let mut all = vec![(BUILT_IN, None), ("only numbers", Some(plain))];
    for made in READY_MADE {
        all.push((made.name, Some(ready(made.name)?)));
    }
    for repeats in ["yes", "no"] {
        let name = format!("three sides, repeats: {repeats}");
        all.push((String::leak(name), Some(sides(repeats)?)));
    }
    let bare = [Placed::new(wall, place([0.0; 3]))];
    let mut frame = Frame::new(camera, env);
    (frame.models, frame.time) = (&bare, 1.3);
    // What every first picture has to make.
    scene.capture(&frame, SIZE.0, SIZE.1)?;
    for (name, def) in all {
        if !wanted(name) && name != BUILT_IN {
            continue;
        }
        let mut made = None;
        let mut dress = Vec::new();
        if let Some(def) = &def {
            let (id, text, _) = wear(&mut scene, def)?;
            let start = Instant::now();
            check_graph(&compile(def, false).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            made = Some((text, start.elapsed().as_secs_f64() * 1e3));
            dress.push(Dress {
                material: None,
                graph: id,
                values: &[],
            });
        }
        let worn = [Placed {
            dresses: &dress,
            ..bare[0]
        }];
        let frame = Frame {
            models: &worn,
            ..frame
        };
        let start = Instant::now();
        scene.capture(&frame, SIZE.0, SIZE.1)?;
        let first = start.elapsed().as_secs_f64() * 1e3;
        let cost = measure(&mut scene, &frame)?;
        save(&mut scene, &frame, folder, name)?;
        for dress in &dress {
            assert_eq!(
                scene.renderer().graph_state(dress.graph),
                Some(GraphState::Ready)
            );
        }
        let more = cost.total - *whole.get_or_insert(cost.total);
        let made = made.map_or(String::new(), |(text, checked)| {
            format!("{text:7.2} {checked:8.1} {first:10.0}")
        });
        println!(
            "{:7.2} {:6.2} {:6.2} {more:6.2}                 | {made:28} {name}",
            cost.depth, cost.lit, cost.total
        );
    }

    println!("100 balls in 1920 × 1080:");
    println!(
        "  depth  scene  total ms on the GPU, ms to prepare, ms until all shaders are there, ways to draw"
    );
    let camera = Camera::look_at([0.0, 0.0, 14.0], [0.0, 0.0, 0.0], 0.75);
    let mut frame = Frame::new(camera, env);
    frame.time = 1.3;
    let spot = |i: usize| {
        let (column, row) = (i % 10, i / 10);
        place([(column as f32 - 4.5) * 1.0, (row as f32 - 4.5) * 1.0, 0.0])
    };
    let lines = ready("pulsing_lines")?;
    let number = lines
        .parameters
        .iter()
        .find(|p| p.kind.numbers().len() == 1);
    let number = number.ok_or("no number")?;
    let values: Vec<[GraphValue; 1]> = (0..100)
        .map(|i| {
            let value = number.kind.numbers()[0] * (0.5 + i as f32 / 100.0);
            [GraphValue::new(&number.name, &[value])]
        })
        .collect();
    for name in [
        "100 built in",
        "100 of one material",
        "100 with other numbers",
        "100 instances",
        "100 shaders",
    ] {
        if !wanted(name) {
            continue;
        }
        let mut graphs = Vec::new();
        match name {
            "100 built in" => {}
            "100 of one material" | "100 with other numbers" => {
                graphs = vec![wear(&mut scene, &lines)?.0; 100];
            }
            "100 instances" => {
                for i in 0..100 {
                    let mut own = lines.clone();
                    let parameter = own.parameters.iter_mut().find(|p| p.name == number.name);
                    let value = number.kind.numbers()[0] * (0.5 + i as f32 / 100.0);
                    parameter
                        .ok_or("no parameter")?
                        .kind
                        .give(&Value::Number(value));
                    graphs.push(wear(&mut scene, &own)?.0);
                }
            }
            _ => {
                for i in 0..100 {
                    graphs.push(wear(&mut scene, &another(i)?)?.0);
                }
            }
        }
        let dresses: Vec<[Dress; 1]> = (graphs.iter().zip(&values))
            .map(|(graph, values)| {
                [Dress {
                    material: None,
                    graph: *graph,
                    values: match name {
                        "100 with other numbers" => values,
                        _ => &[],
                    },
                }]
            })
            .collect();
        let placed: Vec<Placed> = (0..100)
            .map(|i| Placed {
                dresses: dresses.get(i).map_or(&[], |dress| dress),
                ..Placed::new(ball, spot(i))
            })
            .collect();
        let frame = Frame {
            models: &placed,
            ..frame
        };
        // Pictures go on while shaders are compiled, as in a game.
        let start = Instant::now();
        scene.renderer_mut().set_wait_for_shaders(false);
        loop {
            scene.draw(&frame, SIZE.0, SIZE.1)?;
            gpu::wait_idle(&scene.renderer().context().device);
            if !scene.renderer().stats().compiling {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let first = start.elapsed().as_secs_f64() * 1e3;
        scene.renderer_mut().set_wait_for_shaders(true);
        let cost = measure(&mut scene, &frame)?;
        save(&mut scene, &frame, folder, name)?;
        println!(
            "{:7.2} {:6.2} {:6.2} {:13.2} {first:16.0} {:13}  {name}",
            cost.depth,
            cost.lit,
            cost.total,
            cost.prepared,
            scene.renderer().stats().draws
        );
        graphs.dedup();
        for graph in graphs {
            scene.renderer_mut().remove_graph(graph);
        }
    }
    Ok(())
}
