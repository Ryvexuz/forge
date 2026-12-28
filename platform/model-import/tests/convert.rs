//! Reads files from other programs and looks at what the game's own reader finds in the result.
use std::path::{Path, PathBuf};

use image::{DynamicImage, RgbImage};
use model_import::{Converted, Options, convert, reads};
use scene::gltf::{GlbAlphaMode, GlbDocument, GlbTrackValues, import_glb};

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
        match &track.values {
            GlbTrackValues::Translation(v) => place.translation = *v.last().unwrap(),
            GlbTrackValues::Rotation(v) => place.rotation = *v.last().unwrap(),
            GlbTrackValues::Scale(v) => place.scale = *v.last().unwrap(),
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
