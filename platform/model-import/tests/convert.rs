//! Reads files from other programs and looks at what the game's own reader finds in the result.
use std::path::{Path, PathBuf};

use image::{DynamicImage, RgbImage};
use model_import::{Converted, Options, convert, one_file, reads, turned};
use scene::gltf::{
    GlbAlphaMode, GlbDocument, GlbInterpolation, GlbTrackValues, import_glb, import_gltf_file,
};

type Rows = [[f64; 4]; 4];

/// A folder that goes away again.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("model-import-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn put(&self, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read(path: &Path) -> (Converted, GlbDocument) {
    let made = convert(path, &Options::default()).expect("converts");
    let document = import_glb(&made.glb).expect("the game reads it");
    (made, document)
}

fn times(a: Rows, b: Rows) -> Rows {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| a[r][k] * b[k][c]).sum()))
}

fn placed(translation: [f32; 3], q: [f32; 4], scale: [f32; 3]) -> Rows {
    let [x, y, z, w] = q.map(f64::from);
    let turn = [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - z * w),
            2.0 * (x * z + y * w),
        ],
        [
            2.0 * (x * y + z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - x * w),
        ],
        [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ];
    let mut out = [[0.0; 4]; 4];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = turn[r][c] * f64::from(scale[c]);
        }
        out[r][3] = f64::from(translation[r]);
    }
    out[3][3] = 1.0;
    out
}

/// Where the corners of all surfaces are, at rest or at the end of a movement.
fn corners(document: &GlbDocument, clip: Option<usize>) -> Vec<[f64; 3]> {
    let mut places: Vec<_> = document.nodes.iter().map(|node| node.place).collect();
    let mut weights: Vec<Option<Vec<f32>>> = vec![None; document.nodes.len()];
    for track in clip
        .iter()
        .flat_map(|clip| &document.animations[*clip].tracks)
    {
        let place = &mut places[track.node];
        // The last key; that of a cubic movement has a slope behind it.
        let back = match track.interpolation {
            GlbInterpolation::CubicSpline => 2,
            _ => 1,
        };
        match &track.values {
            GlbTrackValues::Translation(v) => place.translation = v[v.len() - back],
            GlbTrackValues::Rotation(v) => place.rotation = v[v.len() - back],
            GlbTrackValues::Scale(v) => place.scale = v[v.len() - back],
            GlbTrackValues::MorphWeights(v) => {
                weights[track.node] = Some(v[v.len() - v.len() / track.times.len()..].to_vec());
            }
        }
    }
    let world = |mut node: usize| {
        let own = |node: usize| {
            placed(
                places[node].translation,
                places[node].rotation,
                places[node].scale,
            )
        };
        let mut out = own(node);
        while let Some(parent) = document.nodes[node].parent {
            out = times(own(parent), out);
            node = parent;
        }
        out
    };
    let mut out = Vec::new();
    for (at, node) in document.nodes.iter().enumerate() {
        let Some(mesh) = node.mesh.map(|mesh| &document.meshes[mesh]) else {
            continue;
        };
        let shares = weights[at].as_ref().unwrap_or(&mesh.morph_weights);
        for part in &mesh.primitives {
            for corner in 0..part.positions.len() {
                let mut p = part.positions[corner].map(f64::from);
                for (target, share) in part.morph_targets.iter().zip(shares) {
                    for k in 0..3 {
                        p[k] += f64::from(target.positions[corner][k] * share);
                    }
                }
                let through = |m: Rows| -> [f64; 3] {
                    std::array::from_fn(|r| {
                        m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3]
                    })
                };
                out.push(match node.skin.map(|skin| &document.skins[skin]) {
                    None => through(world(at)),
                    Some(skin) => {
                        let mut sum = [0.0; 3];
                        for k in 0..4 {
                            let (joint, share) =
                                (part.joints[corner][k] as usize, part.weights[corner][k]);
                            let moved =
                                through(times(world(skin.joints[joint]), skin.inverse_bind[joint]));
                            for k in 0..3 {
                                sum[k] += moved[k] * f64::from(share);
                            }
                        }
                        sum
                    }
                });
            }
        }
    }
    out
}

/// Each of these has a corner, and no corner is anywhere else.
fn same_places(found: &[[f64; 3]], wanted: &[[f64; 3]]) {
    let near = |a: &[f64; 3], b: &[f64; 3]| (0..3).all(|k| (a[k] - b[k]).abs() < 1e-3);
    for place in wanted {
        assert!(
            found.iter().any(|it| near(it, place)),
            "nothing at {place:?}: {found:?}"
        );
    }
    for place in found {
        assert!(
            wanted.iter().any(|it| near(it, place)),
            "something at {place:?}"
        );
    }
}

fn paint(color: [u8; 3]) -> DynamicImage {
    RgbImage::from_pixel(8, 8, image::Rgb(color)).into()
}

fn bytes_of(image: &DynamicImage, format: image::ImageFormat) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, format).unwrap();
    bytes.into_inner()
}

#[test]
fn a_figure_comes_with_skeleton_face_movement_and_pictures() {
    let folder = Folder::new("figure");
    let file = folder.put("models/flag.fbx", include_bytes!("files/flag.fbx"));
    // The file names a place on another computer, and another way to write the name.
    let print = image::RgbaImage::from_fn(8, 8, |x, _| {
        image::Rgba([200, 40, 30, if x < 4 { 0 } else { 255 }])
    });
    folder.put(
        "Textures/print.TGA",
        bytes_of(&print.into(), image::ImageFormat::Tga),
    );
    let (made, document) = read(&file);
    assert_eq!((made.triangles, made.joints, made.materials), (4, 2, 2));
    assert_eq!(made.movements, ["wave"]);

    // Centimetres with Z up are metres with Y up now. A quarter of the face shape shows at rest.
    let at_rest = [
        [0.0, 0.0, 0.0],
        [1.025, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [1.0, 1.0, 0.0],
        [0.0, 2.0, 0.0],
        [1.0, 2.0, 0.0],
    ];
    same_places(&corners(&document, None), &at_rest);
    // The upper half has turned about its joint, and what both joints hold is halfway between them.
    let turned = [
        [0.0, 0.0, 0.0],
        [1.1, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.5, 0.5, 0.0],
        [1.0, 1.0, 0.0],
        [1.0, 0.0, 0.0],
    ];
    same_places(&corners(&document, Some(0)), &turned);
    let times = document.animations[0]
        .tracks
        .iter()
        .map(|track| *track.times.last().unwrap());
    assert!(times.into_iter().all(|time| (time - 1.0).abs() < 1e-4));

    let named = |name: &str| {
        document
            .materials
            .iter()
            .find(|it| it.name.as_deref() == Some(name))
            .unwrap()
    };
    let cloth = named("cloth");
    assert_eq!(cloth.base_color_factor, [0.2, 0.4, 0.6, 1.0]);
    assert!(cloth.base_color_texture.is_none() && cloth.metallic_factor == 0.0);
    let print = named("print");
    let texture = print
        .base_color_texture
        .as_ref()
        .expect("its picture")
        .index;
    let picture = &document.images[document.textures[texture].unwrap()];
    let picture = image::load_from_memory(&picture.data.read().unwrap())
        .unwrap()
        .to_rgba8();
    let sides = [picture.get_pixel(1, 4).0, picture.get_pixel(6, 4).0];
    assert_eq!(sides, [[200, 40, 30, 0], [200, 40, 30, 255]]);
    assert_eq!(
        (print.alpha_mode, cloth.alpha_mode),
        (GlbAlphaMode::Mask, GlbAlphaMode::Opaque)
    );
    // The top of the picture is at the top of the flag, which its node turns up.
    let upper = &document.meshes[0].primitives[1];
    for (place, uv) in upper.positions.iter().zip(&upper.texcoords) {
        assert!(
            (uv[1] - (1.0 - place[2] / 2.0)).abs() < 1e-5,
            "{place:?} {uv:?}"
        );
    }
    // It says what it did not find, and brings the rest.
    assert!(print.normal_texture.is_none());
    assert_eq!(made.notes.len(), 1, "{:?}", made.notes);
    assert!(made.notes[0].contains("gone.png"), "{:?}", made.notes);
}

#[test]
fn a_movement_without_a_name_gets_that_of_its_file() {
    let folder = Folder::new("names");
    let text = include_str!("files/flag.fbx").replace("Armature|wave", "Take 001");
    let (made, _) = read(&folder.put("sit down.max.fbx", &text));
    assert_eq!(made.movements, ["sit down"]);
    let (made, _) = read(&folder.put("other.fbx", text.replace("Take 001", "takeoff")));
    assert_eq!(made.movements, ["takeoff"]);
}

#[test]
fn figures_look_the_way_of_the_engine() {
    let folder = Folder::new("facing");
    let text = include_str!("files/flag.fbx");
    let at = "\"Lcl Translation\", \"\", \"A\",0,0,100";
    assert_eq!(text.matches(at).count(), 1);
    let sided = text
        .replace("Model::Foot", "Model::Hand.L")
        .replace("Model::Top", "Model::Hand.R");
    // Where the right hand is from the left one, across the ground of a file with Z up, and where the
    // corner of the flag at (1.025, 0, 0) goes when the right hand comes to +X.
    for (hand, corner) in [
        ("100,0,0", [1.025, 0.0, 0.0]),
        ("-100,0,0", [-1.025, 0.0, 0.0]),
        ("0,100,0", [0.0, 0.0, 1.025]),
        ("0,-100,0", [0.0, 0.0, -1.025]),
        // Not quite straight.
        ("-100,30,20", [-1.025, 0.0, 0.0]),
        // One above the other, so nothing can be said.
        ("0,0,100", [1.025, 0.0, 0.0]),
    ] {
        let hand_at = at.replace("0,0,100", hand);
        let file = folder.put("figure.fbx", sided.replace(at, &hand_at));
        let (_, document) = read(&file);
        let found = corners(&document, None);
        let near = |it: &[f64; 3]| (0..3).all(|k| (it[k] - corner[k]).abs() < 1e-3);
        assert!(found.iter().any(near), "{hand}: {found:?}");
        let joint = |name: &str| {
            let mut all = document.nodes.iter();
            let node = all.find(|node| node.name.as_deref() == Some(name));
            let place = node.unwrap().place;
            placed(place.translation, place.rotation, place.scale)
        };
        // The right one hangs on the left one.
        let world = times(joint("Hand.L"), joint("Hand.R"));
        let place = [world[0][3], world[2][3]];
        if hand != "0,0,100" {
            assert!(place[0] > 0.9 && place[1].abs() < 0.31, "{hand}: {place:?}");
        }
    }
}

#[test]
fn an_obj_comes_with_its_materials() {
    let folder = Folder::new("obj");
    let file = folder.put(
        "box.OBJ",
        "mtllib box.mtl\nv 0 0 0\nv 2 0 0\nv 2 3 0\nv 0 3 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\n\
         usemtl painted\nf 1/1 2/2 3/3 4/4\nusemtl glass\nf 4/4 3/3 2/2 1/1\n",
    );
    folder.put(
        "box.mtl",
        "newmtl painted\nKd 1 1 1\nmap_Kd leaf.png\nmap_d holes.png\nPr 0.25\nPm 1\n\
         newmtl glass\nKd 0.1 0.2 0.3\nd 0.5\nmap_Bump dents.png\n",
    );
    folder.put(
        "leaf.png",
        bytes_of(&paint([10, 200, 10]), image::ImageFormat::Png),
    );
    let holes = image::GrayImage::from_fn(8, 8, |x, _| image::Luma([if x < 4 { 0 } else { 255 }]));
    folder.put(
        "holes.png",
        bytes_of(&holes.into(), image::ImageFormat::Png),
    );
    let dents = image::GrayImage::from_fn(1024, 8, |x, _| image::Luma([(x % 8 * 30) as u8]));
    folder.put(
        "dents.png",
        bytes_of(&dents.into(), image::ImageFormat::Png),
    );
    assert!(reads(&file) && !reads(Path::new("box.mtl")));
    let (made, document) = read(&file);
    assert_eq!(
        (made.triangles, made.materials, made.notes.len()),
        (4, 2, 0),
        "{:?}",
        made.notes
    );
    same_places(
        &corners(&document, None),
        &[
            [0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [2.0, 3.0, 0.0],
            [0.0, 3.0, 0.0],
        ],
    );

    let open = |index: usize| {
        let picture = &document.images[document.textures[index].unwrap()];
        image::load_from_memory(&picture.data.read().unwrap())
            .unwrap()
            .to_rgba8()
    };
    let painted = &document.materials[0];
    assert_eq!(painted.alpha_mode, GlbAlphaMode::Mask);
    assert!(
        (painted.roughness_factor - 0.25).abs() < 1e-3
            && painted.metallic_factor == 1.0
            && painted.double_sided
    );
    let leaf = open(painted.base_color_texture.as_ref().unwrap().index);
    assert_eq!(
        (leaf.get_pixel(1, 1).0, leaf.get_pixel(6, 1).0),
        ([10, 200, 10, 0], [10, 200, 10, 255])
    );
    let glass = &document.materials[1];
    assert_eq!(
        (glass.alpha_mode, glass.base_color_factor),
        (GlbAlphaMode::Blend, [0.1, 0.2, 0.3, 0.5])
    );
    // Heights that rise to the right are a surface that faces left.
    let [x, y, z, _] = open(glass.normal_texture.as_ref().unwrap().index)
        .get_pixel(4, 4)
        .0;
    assert!(x < 126 && y.abs_diff(128) < 2 && z > 200, "{x} {y} {z}");
}

#[test]
fn what_is_no_model_is_refused_in_words() {
    let folder = Folder::new("refused");
    for (name, bytes) in [
        ("a.fbx", &b"this is a letter"[..]),
        ("b.fbx", b""),
        ("c.obj", b"# nothing\n"),
        ("d.fbx", b"Kaydara FBX Binary  \0\x1a\0"),
    ] {
        let file = folder.put(name, bytes);
        let said = convert(&file, &Options::default()).expect_err(name);
        assert!(said.len() >= 10, "{name}: {said}");
    }
    // A file that ends too early is refused, or read as far as it goes.
    let whole = include_bytes!("files/flag.fbx");
    let mut refused = 0;
    for end in (100..whole.len()).step_by(271) {
        let file = folder.put("cut.fbx", &whole[..end]);
        match convert(&file, &Options::default()) {
            Ok(made) => drop(import_glb(&made.glb).expect("the game reads it")),
            Err(_) => refused += 1,
        }
    }
    assert!(refused > 10, "{refused}");
}

/// Somebody with two arms, held by a skeleton that walks and turns, beside a post that a matrix puts there. The
/// left arm is at `left`, seen from the hips.
fn somebody(left: [f32; 2]) -> (String, Vec<u8>) {
    let mut bin: Vec<u8> = Vec::new();
    let mut views = Vec::new();
    let mut add = |bytes: Vec<u8>| {
        bin.resize(bin.len().next_multiple_of(4), 0);
        views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            bin.len(),
            bytes.len()
        ));
        bin.extend(bytes);
    };
    let floats = |all: &[f32]| {
        all.iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<u8>>()
    };
    let [x, z] = left;
    add(floats(&[
        0.0, 1.0, 0.0, x, 1.5, z, -x, 1.5, -z, 0.1, 2.0, 0.3,
    ]));
    add(vec![0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]);
    add(floats(&[1.0, 0.0, 0.0, 0.0].repeat(4)));
    add([0_u16, 1, 2, 0, 1, 3]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect());
    // By column, from the world to each joint.
    let back = |x: f32, y: f32, z: f32| {
        [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -x, -y, -z, 1.0,
        ]
    };
    add(floats(
        &[back(0.0, 1.0, 0.0), back(x, 1.5, z), back(-x, 1.5, -z)].concat(),
    ));
    add(floats(&[0.0, 1.0]));
    add(floats(&[0.0, 1.0, 0.0, 0.7, 1.1, 2.0]));
    // Each key has two slopes beside it.
    let still = [0.0; 4];
    let turns = [
        still,
        [0.0, 0.0, 0.0, 1.0],
        still,
        still,
        [0.36, 0.48, 0.0, 0.8],
        still,
    ];
    add(floats(turns.as_flattened()));
    let views = views.join(",");
    let text = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0,3,4]}}],
        "buffers":[{{"uri":"some%20body.bin","byteLength":{}}}],"bufferViews":[{views}],
        "accessors":[
            {{"bufferView":0,"componentType":5126,"count":4,"type":"VEC3"}},
            {{"bufferView":1,"componentType":5121,"count":4,"type":"VEC4"}},
            {{"bufferView":2,"componentType":5126,"count":4,"type":"VEC4"}},
            {{"bufferView":3,"componentType":5123,"count":6,"type":"SCALAR"}},
            {{"bufferView":4,"componentType":5126,"count":3,"type":"MAT4"}},
            {{"bufferView":5,"componentType":5126,"count":2,"type":"SCALAR"}},
            {{"bufferView":6,"componentType":5126,"count":2,"type":"VEC3"}},
            {{"bufferView":7,"componentType":5126,"count":6,"type":"VEC4"}}],
        "images":[{{"uri":"skin.png"}}],"textures":[{{"source":0}}],
        "materials":[{{"name":"skin","pbrMetallicRoughness":{{"baseColorTexture":{{"index":0}}}},
            "extensions":{{"KHR_materials_sheen":{{"sheenRoughnessFactor":0.5}}}}}}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"JOINTS_0":1,"WEIGHTS_0":2}},"indices":3,"material":0}}]}},
            {{"primitives":[{{"attributes":{{"POSITION":0}},"indices":3}}]}}],
        "skins":[{{"joints":[0,1,2],"inverseBindMatrices":4}}],
        "nodes":[{{"name":"Hips","translation":[0,1,0],"children":[1,2]}},
            {{"name":"LeftArm","translation":[{x:?},0.5,{z:?}]}},
            {{"name":"RightArm","translation":[{:?},0.5,{:?}]}},
            {{"mesh":0,"skin":0}},
            {{"mesh":1,"matrix":[0,0,-2,0,0,1,0,0,1,0,0,0,3,0,1,1]}}],
        "animations":[{{"name":"walk","samplers":[{{"input":5,"output":6}},
            {{"input":5,"output":7,"interpolation":"CUBICSPLINE"}}],
            "channels":[{{"sampler":0,"target":{{"node":0,"path":"translation"}}}},
            {{"sampler":1,"target":{{"node":0,"path":"rotation"}}}},
            {{"sampler":0,"target":{{"node":1,"path":"translation"}}}}]}}]}}"#,
        bin.len(),
        -x,
        -z
    );
    (text, bin)
}

#[test]
fn gltf_figures_are_turned_with_their_movements() {
    let folder = Folder::new("turned");
    let picture = bytes_of(&paint([200, 90, 40]), image::ImageFormat::Png);
    folder.put("skin.png", &picture);
    let read = |name: &str| std::fs::read(folder.0.join(name)).map_err(|it| it.to_string());
    // Where the left arm is, and what turns it to -X.
    for (left, turn) in [
        ([0.6, 0.0], Some([[-1.0, 0.0], [0.0, -1.0]])),
        ([0.0, -0.6], Some([[0.0, 1.0], [-1.0, 0.0]])),
        ([0.0, 0.6], Some([[0.0, -1.0], [1.0, 0.0]])),
        ([-0.6, 0.0], None),
    ] {
        let (text, bin) = somebody(left);
        folder.put("some body.bin", &bin);
        let file = folder.put("figure.gltf", &text);
        let before = import_gltf_file(text.as_bytes(), read).unwrap();
        let glb = turned(&file).unwrap();
        assert_eq!(glb.is_some(), turn.is_some());
        let one = one_file(&file).unwrap();
        assert_eq!(glb.unwrap_or_else(|| one.clone()), one);
        let after = import_glb(&one).expect("the game reads it");
        let [[a, b], [c, d]] = turn.unwrap_or([[1.0, 0.0], [0.0, 1.0]]);
        for clip in [None, Some(0)] {
            let wanted: Vec<[f64; 3]> = corners(&before, clip)
                .iter()
                .map(|[x, y, z]| [a * x + b * z, *y, c * x + d * z])
                .collect();
            let found = corners(&after, clip);
            assert_eq!(found.len(), wanted.len());
            for (found, wanted) in found.iter().zip(&wanted) {
                let off = (0..3).map(|k| (found[k] - wanted[k]).abs());
                assert!(
                    off.fold(0.0, f64::max) < 1e-5,
                    "{left:?} {clip:?}: {found:?} {wanted:?}"
                );
            }
        }
        // The rest is what it was, and all of it in one file.
        assert_eq!(after.materials, before.materials);
        assert_eq!(**after.images[0].data.read().unwrap(), picture);
        assert_eq!(after.images[0].name.as_deref(), Some("skin"));
        let paths = |document: &GlbDocument| {
            let tracks = document.animations[0].tracks.iter();
            tracks
                .map(|it| (it.node, it.interpolation, it.times.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(&after), paths(&before));
        // Once is enough, and a GLB is turned like the other.
        let glb = folder.put("figure.glb", &one);
        assert!(turned(&glb).unwrap().is_none());
    }
}

#[test]
fn what_is_no_figure_stays_as_it_is() {
    let folder = Folder::new("doors");
    let (text, bin) = somebody([0.6, 0.0]);
    folder.put("some body.bin", bin);
    folder.put(
        "skin.png",
        bytes_of(&paint([1, 2, 3]), image::ImageFormat::Png),
    );
    // Two doors that open: things with sides, but no skeleton holds a surface.
    let text = text.replace(
        r#""skins":[{"joints":[0,1,2],"inverseBindMatrices":4}],"#,
        "",
    );
    let doors = text.replace(r#","skin":0"#, "").replace("Arm", "Door");
    assert!(turned(&folder.put("house.gltf", doors)).unwrap().is_none());
    // Views that are packed stay packed.
    let sample =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../core/scene/tests/fixtures/gltf/meshopt");
    let packed = std::fs::read_to_string(sample.join("MeshoptCubeTest.gltf")).unwrap();
    for name in ["MeshoptCubeTest.bin", "MeshoptCubeTestFallback.bin"] {
        folder.put(name, std::fs::read(sample.join(name)).unwrap());
    }
    for name in ["row", "col"] {
        for i in 0..5 {
            folder.put(&format!("{name}{i}.png"), [0x89, b'P', b'N', b'G']);
        }
    }
    let read = |name: &str| std::fs::read(folder.0.join(name)).map_err(|it| it.to_string());
    for text in [
        packed.clone(),
        packed.replace(r#""uri": "MeshoptCubeTestFallback.bin","#, ""),
    ] {
        let before = import_gltf_file(text.as_bytes(), read).unwrap();
        let after = import_glb(&one_file(&folder.put("cubes.gltf", text)).unwrap()).unwrap();
        assert!(after.meshes == before.meshes && after.nodes == before.nodes);
        assert_eq!(after.animations, before.animations);
    }
}
