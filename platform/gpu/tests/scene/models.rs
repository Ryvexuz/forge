//! glTF models, panoramas and transparent pictures.
use super::*;
use gpu::scene::{Backdrop, Model, ModelId, Panorama, Placed, Quality, Rows, Surrounded, Tone};
use std::fmt::Write as _;

pub(super) const HERE: Rows = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

pub(super) fn at(p: Vec3) -> Rows {
    std::array::from_fn(|r| std::array::from_fn(|c| if c == 3 { p[r] } else { HERE[r][c] }))
}

/// A glTF file with one mesh, built from text and one outside buffer.
pub(super) struct File {
    accessors: String,
    views: String,
    count: usize,
    bin: Vec<u8>,
    pub(super) attributes: String,
    /// Properties of its node, each after a comma.
    pub(super) place: String,
    targets: String,
    /// One or more, with commas between them.
    material: String,
    /// More primitives after the first, each after a comma.
    pieces: String,
    /// Properties of the root, each after a comma.
    pub(super) more: String,
    skinned: bool,
}

impl File {
    pub(super) fn new(mesh: &Mesh, material: &str) -> Self {
        let mut file = Self {
            accessors: String::new(),
            views: String::new(),
            count: 0,
            bin: Vec::new(),
            attributes: String::new(),
            place: String::new(),
            targets: String::new(),
            material: material.into(),
            pieces: String::new(),
            more: String::new(),
            skinned: false,
        };
        let indices = mesh.indices.iter().flat_map(|i| i.to_le_bytes()).collect();
        file.accessor(indices, 5125, "SCALAR", mesh.indices.len(), "");
        let corners = &mesh.vertices;
        file.attribute("POSITION", corners.iter().map(|v| v.position));
        file.attribute("NORMAL", corners.iter().map(|v| v.normal));
        file.attribute("TEXCOORD_0", corners.iter().map(|v| v.uv));
        file
    }

    fn accessor(&mut self, bytes: Vec<u8>, kind: u32, shape: &str, count: usize, more: &str) {
        let comma = if self.count == 0 { "" } else { "," };
        let (from, len, view) = (self.bin.len(), bytes.len(), self.count);
        write!(
            self.views,
            r#"{comma}{{"buffer":0,"byteOffset":{from},"byteLength":{len}}}"#
        )
        .unwrap();
        write!(
            self.accessors,
            r#"{comma}{{"bufferView":{view},"componentType":{kind},"type":"{shape}","count":{count}{more}}}"#
        )
        .unwrap();
        self.bin.extend(bytes);
        self.count += 1;
    }

    pub(super) fn floats<const N: usize>(
        &mut self,
        values: impl Iterator<Item = [f32; N]>,
    ) -> usize {
        let values: Vec<[f32; N]> = values.collect();
        let bytes = values.iter().flatten().flat_map(|v| v.to_le_bytes());
        let bound = |pick: fn(f32, f32) -> f32| {
            let all = values.iter().copied();
            all.reduce(|a, b| std::array::from_fn(|k| pick(a[k], b[k])))
        };
        let more = format!(
            r#","min":{:?},"max":{:?}"#,
            bound(f32::min).unwrap(),
            bound(f32::max).unwrap()
        );
        let shape = ["", "SCALAR", "VEC2", "VEC3", "VEC4"][N];
        self.accessor(bytes.collect(), 5126, shape, values.len(), &more);
        self.count - 1
    }

    pub(super) fn attribute<const N: usize>(
        &mut self,
        name: &str,
        values: impl Iterator<Item = [f32; N]>,
    ) {
        let at = self.floats(values);
        let comma = if self.attributes.is_empty() { "" } else { "," };
        write!(self.attributes, r#"{comma}"{name}":{at}"#).unwrap();
    }

    /// More triangles between the same corners.
    pub(super) fn piece(&mut self, indices: &[u32], material: usize) {
        let bytes = indices.iter().flat_map(|i| i.to_le_bytes()).collect();
        self.accessor(bytes, 5125, "SCALAR", indices.len(), "");
        let (at, attributes) = (self.count - 1, &self.attributes);
        write!(
            self.pieces,
            r#",{{"attributes":{{{attributes}}},"indices":{at},"material":{material}}}"#
        )
        .unwrap();
    }

    pub(super) fn target(&mut self, moves: impl Iterator<Item = Vec3>) {
        let at = self.floats(moves);
        self.targets = format!(r#","targets":[{{"POSITION":{at}}}]"#);
    }

    /// Two joints at the origin, and how much of the second one each corner follows.
    pub(super) fn skin(&mut self, second: impl Iterator<Item = f32>) {
        let shares: Vec<f32> = second.collect();
        let joints = shares.iter().flat_map(|_| [0, 1, 0, 0]).collect();
        self.accessor(joints, 5121, "VEC4", shares.len(), "");
        let joints = self.count - 1;
        let weights = self.floats(shares.iter().map(|w| [1.0 - w, *w, 0.0, 0.0]));
        write!(
            self.attributes,
            r#","JOINTS_0":{joints},"WEIGHTS_0":{weights}"#
        )
        .unwrap();
        self.skinned = true;
    }

    /// An image of four texels, clamped and not filtered, as texture 0.
    pub(super) fn picture(&mut self, texels: [[u8; 4]; 4]) {
        self.image(2, &texels, 9728);
    }

    /// The same for one that is `width` texels wide, with this filter where it is large.
    pub(super) fn image(&mut self, width: usize, texels: &[[u8; 4]], filter: u32) {
        let (wide, rows) = (width as u32, (texels.len() / width) as u32);
        let png = mediaio::png::export_rgba_png_bytes(wide, rows, texels.as_flattened()).unwrap();
        self.image_file(&png, r#""source":0"#, filter);
    }

    /// The same for a whole file, and how the texture names it.
    pub(super) fn image_file(&mut self, bytes: &[u8], source: &str, filter: u32) {
        let (from, len, view) = (self.bin.len(), bytes.len(), self.count);
        write!(
            self.views,
            r#",{{"buffer":0,"byteOffset":{from},"byteLength":{len}}}"#
        )
        .unwrap();
        self.bin.extend(bytes);
        // Between levels too, unless it is not filtered at all.
        let small = if filter == 9728 { 9728 } else { 9987 };
        write!(
            self.more,
            r#","images":[{{"bufferView":{view}}}],
            "samplers":[{{"magFilter":{filter},"minFilter":{small},"wrapS":33071,"wrapT":33071}}],
            "textures":[{{{source},"sampler":0}}]"#
        )
        .unwrap();
    }

    pub(super) fn read(&self) -> Model {
        self.try_read().expect("a valid file")
    }

    pub(super) fn try_read(&self) -> Result<Model, String> {
        let (skin, more) = if self.skinned {
            (
                r#","skin":0},{"name":"a"},{"name":"b""#,
                r#","skins":[{"joints":[1,2]}]"#,
            )
        } else {
            ("", "")
        };
        let nodes = if self.skinned { "0,1,2" } else { "0" };
        let text = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[{nodes}]}}],
            "nodes":[{{"mesh":0{}{skin}}}]{more}{},"materials":[{}],
            "meshes":[{{"primitives":[{{"attributes":{{{}}},"indices":0,"material":0{}}}{}]}}],
            "buffers":[{{"uri":"b.bin","byteLength":{}}}],
            "bufferViews":[{}],"accessors":[{}]}}"#,
            self.place,
            self.more,
            self.material,
            self.attributes,
            self.targets,
            self.pieces,
            self.bin.len(),
            self.views,
            self.accessors,
        );
        let mut document = ::scene::gltf::import_gltf_file(text.as_bytes(), |uri| {
            assert_eq!(uri, "b.bin");
            Ok(self.bin.clone())
        })
        .map_err(|e| e.to_string())?;
        // As whoever plays does it.
        document.skin_moving_parts();
        Model::from_document(&document)
    }
}

pub(super) fn factors(base: Vec3, metallic: f32, roughness: f32) -> String {
    let [r, g, b] = base;
    format!(
        r#"{{"pbrMetallicRoughness":{{"baseColorFactor":[{r:?},{g:?},{b:?},1],
        "metallicFactor":{metallic:?},"roughnessFactor":{roughness:?}}}}}"#
    )
}

pub(super) fn ball(rings: u32) -> Mesh {
    let mut mesh = Mesh::default();
    for ring in 0..=rings {
        let (s, c) = (PI * ring as f32 / rings as f32).sin_cos();
        for side in 0..=2 * rings {
            let (t, u) = (PI * side as f32 / rings as f32).sin_cos();
            let n = [s * u, c, s * t];
            mesh.vertices.push(Vertex::new(n, n));
        }
    }
    let row = 2 * rings + 1;
    for ring in 0..rings {
        for side in 0..2 * rings {
            let a = ring * row + side;
            mesh.indices
                .extend([a, a + 1, a + row, a + 1, a + row + 1, a + row]);
        }
    }
    mesh
}

/// One light from `direction` on things in front of nothing.
fn lamp(direction: Vec3) -> Environment {
    let mut env = uniform(0.0);
    env.sun = sunny(unit(direction), 3.0).sun;
    env
}

pub(super) fn front(distance: f32) -> Camera {
    Camera {
        eye: [0.0, 0.0, distance],
        forward: [0.0, 0.0, -1.0],
        up: [0.0, 1.0, 0.0],
        fov_y: 2.0 * 0.5_f32.atan(),
        near: 0.1,
        parallel: None,
    }
}

pub(super) fn shot(
    scene: &mut SceneCapture,
    camera: Camera,
    environment: &Environment,
    models: &[Placed],
) -> CapturedImage {
    let frame = Frame {
        models,
        ..Frame::new(camera, *environment)
    };
    scene.capture(&frame, 128, 128).expect("capture")
}

/// Draws all triangles of every model from now on, to compare it with something that has as many.
fn exactly(scene: &mut SceneCapture) {
    scene.renderer_mut().set_quality(Quality {
        models: 0,
        ..Quality::HIGH
    });
}

pub(super) fn furthest(a: &CapturedImage, b: &CapturedImage) -> u8 {
    let pairs = a.rgba.iter().zip(&b.rgba);
    pairs.map(|(a, b)| a.abs_diff(*b)).max().unwrap()
}

fn centre(image: &CapturedImage) -> [f32; 3] {
    mean(image, 60..68, 60..68)
}

#[test]
fn a_model_looks_like_the_same_mesh_in_a_world() {
    let _gpu = serial();
    for (base, metallic, roughness) in [([0.8, 0.3, 0.1], 0.0, 0.5), ([0.9, 0.7, 0.3], 1.0, 0.3)] {
        let mesh = ball(64);
        let model = File::new(&mesh, &factors(base, metallic, roughness)).read();
        let world = World {
            meshes: vec![mesh],
            materials: vec![
                Surface {
                    base_color: base,
                    metallic,
                    roughness,
                    ..Surface::default()
                }
                .into(),
            ],
            instances: vec![Instance::at(0, 0, [0.0; 3])],
            ..World::default()
        };
        let mut env = uniform(0.4);
        env.sun.direction = unit([0.5, 0.6, 0.8]);
        env.sun.color = [3.0; 3];
        let camera = front(4.0);
        let mut scene = capture(&world);
        exactly(&mut scene);
        let from_world = shot(&mut scene, camera, &env, &[]);
        scene.load(&World::default()).unwrap();
        let id = scene.renderer_mut().add_model(&model).unwrap();
        let from_model = shot(&mut scene, camera, &env, &[Placed::new(id, HERE)]);
        assert!(centre(&from_model)[0] > 60.0);
        let off = furthest(&from_world, &from_model);
        assert!(off <= 3, "{off} levels apart, metallic {metallic}");
    }
}

#[test]
fn joints_and_morph_targets_move_a_model_like_moved_geometry() {
    let _gpu = serial();
    let mesh = ball(32);
    let paint = factors([0.7; 3], 0.0, 0.6);
    let mut scene = capture(&World::default());
    exactly(&mut scene);
    let env = lamp([0.0, 0.0, 1.0]);
    let camera = front(6.0);

    // A quarter turn that also moves, told once by the joints and once by the placement.
    let turned: Rows = [
        [0.0, -1.0, 0.0, 0.7],
        [1.0, 0.0, 0.0, -0.2],
        [0.0, 0.0, 1.0, 0.0],
    ];
    let mut skinned = File::new(&mesh, &paint);
    skinned.skin(mesh.vertices.iter().map(|v| 0.5 + 0.5 * v.position[1]));
    let skinned = skinned.read();
    assert_eq!(skinned.joints(), 2);
    let renderer = scene.renderer_mut();
    let id = renderer.add_model(&skinned).unwrap();
    let rigid = renderer
        .add_model(&File::new(&mesh, &paint).read())
        .unwrap();
    let pose = [turned; 2];
    let posed = Placed {
        joints: &pose,
        ..Placed::new(id, HERE)
    };
    let by_joints = shot(&mut scene, camera, &env, &[posed]);
    let by_place = shot(&mut scene, camera, &env, &[Placed::new(rigid, turned)]);
    assert!(furthest(&by_joints, &by_place) <= 3);

    // Only what follows the second joint moves with it.
    let pose = [HERE, at([0.0, 1.0, 0.0])];
    let stretched = Placed {
        joints: &pose,
        ..Placed::new(id, HERE)
    };
    let tall = shot(&mut scene, camera, &env, &[stretched]);
    let rest = shot(&mut scene, camera, &env, &[Placed::new(id, HERE)]);
    let lit = |image: &CapturedImage, y| mean(image, 62..66, y)[1] > 20.0;
    // One metre is 21 pixels at this distance.
    assert!(lit(&tall, 24..28) && !lit(&rest, 24..28));
    assert!(lit(&tall, 80..82) && lit(&rest, 80..82));
    assert!(!lit(&tall, 88..92) && !lit(&rest, 88..92));

    let mut morphed = File::new(&mesh, &paint);
    morphed.target(mesh.vertices.iter().map(|_| [1.0, 0.5, 0.0]));
    let id = scene.renderer_mut().add_model(&morphed.read()).unwrap();
    let half = Placed {
        weights: &[0.5],
        ..Placed::new(id, HERE)
    };
    let by_weight = shot(&mut scene, camera, &env, &[half]);
    let place = Placed::new(rigid, at([0.5, 0.25, 0.0]));
    let by_place = shot(&mut scene, camera, &env, &[place]);
    assert!(furthest(&by_weight, &by_place) <= 3);

    // Poses of one model in one image stay apart.
    let away = at([-1.2, 0.0, 0.0]);
    let two = [
        Placed {
            weights: &[1.0],
            ..Placed::new(id, HERE)
        },
        Placed::new(id, away),
    ];
    let both = shot(&mut scene, camera, &env, &two);
    let same = [
        Placed::new(rigid, at([1.0, 0.5, 0.0])),
        Placed::new(rigid, away),
    ];
    let same = shot(&mut scene, camera, &env, &same);
    assert!(furthest(&both, &same) <= 3);
}

#[test]
fn a_model_keeps_its_pose_after_one_before_it_has_gone() {
    let _gpu = serial();
    let mesh = ball(16);
    let mut scene = capture(&World::default());
    let env = lamp([0.0, 0.0, 1.0]);
    let camera = front(6.0);
    let mut file = File::new(&mesh, &factors([0.7; 3], 0.0, 0.6));
    file.skin(mesh.vertices.iter().map(|v| 0.5 + 0.5 * v.position[1]));
    let file = file.read();
    let renderer = scene.renderer_mut();
    let ids = [(); 3].map(|()| renderer.add_model(&file).unwrap());
    let poses = [-0.8, 0.0, 0.8].map(|x| [HERE, at([x, 0.5, 0.0])]);
    let [first, second, third] = [0, 1, 2].map(|i| Placed {
        joints: &poses[i],
        ..Placed::new(ids[i], at([i as f32 * 2.0 - 2.0, 0.0, 0.0]))
    });
    shot(&mut scene, camera, &env, &[first, second, third]);
    let wanted = shot(&mut scene, camera, &env, &[second, third]);
    // Long enough for the pose of the first to be forgotten.
    for _ in 0..12 {
        let left = shot(&mut scene, camera, &env, &[second, third]);
        assert_eq!(furthest(&left, &wanted), 0);
    }
}

#[test]
fn holes_in_a_model_let_the_view_and_the_sun_through() {
    let _gpu = serial();
    // The left half of the sheet is there, the right half is not.
    let mut sheet = File::new(
        &plane(1.0),
        r#"{"alphaMode":"MASK","alphaCutoff":0.5,"doubleSided":true,
        "pbrMetallicRoughness":{"baseColorTexture":{"index":0},"metallicFactor":0}}"#,
    );
    let corners = plane(1.0).vertices;
    sheet.attributes.clear();
    sheet.attribute("POSITION", corners.iter().map(|v| v.position));
    sheet.attribute("NORMAL", corners.iter().map(|v| v.normal));
    let uv = corners.iter().map(|v| v.uv.map(|c| 0.5 + 0.5 * c));
    sheet.attribute("TEXCOORD_0", uv);
    let (red, none) = ([255, 0, 0, 255], [255, 0, 0, 0]);
    sheet.picture([red, none, red, none]);
    let mut scene = capture(&World {
        meshes: vec![plane(20.0)],
        materials: vec![grey(0.6, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let id = scene.renderer_mut().add_model(&sheet.read()).unwrap();
    // The sun comes from -X at 45 degrees, so the sheet at 3 metres shades the ground 3 metres
    // further along +X.
    let env = sunny(unit([-1.0, 1.0, 0.0]), 4.0);
    let raised = [Placed::new(id, at([0.0, 3.0, 0.0]))];
    let over_sheet = shot(&mut scene, overhead(0.0, 0.0, 7.0), &env, &raised);
    // Four metres above the sheet one metre is 32 pixels.
    let there = mean(&over_sheet, 40..56, 56..72);
    let hole = mean(&over_sheet, 72..88, 56..72);
    assert!(there[0] > 80.0 && there[1] < 20.0, "{there:?}");
    assert!(
        (hole[0] - hole[1]).abs() < 3.0 && hole[1] > 80.0,
        "{hole:?}"
    );
    // On the ground one metre is 18 pixels, and the camera looks at the middle of the shadow.
    let shadow = shot(&mut scene, overhead(3.0, 0.0, 7.0), &env, &raised);
    let dark = mean(&shadow, 50..58, 60..68);
    let light = mean(&shadow, 70..78, 60..68);
    assert!(dark[1] < 0.3 * light[1], "{dark:?} {light:?}");
}

/// Light from one half of the sky, around `toward`.
fn one_sided(toward: Vec3) -> Panorama {
    let (width, height) = (64, 32);
    let pixels = (0..height).flat_map(|y| {
        (0..width).map(move |x| {
            let round = ((x as f32 + 0.5) / width as f32 - 0.5) * 2.0 * PI;
            let up = (0.5 - (y as f32 + 0.5) / height as f32) * PI;
            let to = [up.cos() * round.cos(), up.sin(), up.cos() * round.sin()];
            [if dot(to, toward) > 0.0 { 1.0 } else { 0.0 }; 3]
        })
    });
    Panorama {
        width,
        height,
        pixels: pixels.collect(),
    }
}

pub(super) fn surrounded(turn: f32) -> Environment {
    let mut env = dark();
    env.sky.ambient = 1.0;
    env.sky.panorama = Some(Surrounded {
        turn,
        strength: 1.0,
    });
    env
}

#[test]
fn an_even_panorama_hides_a_white_ball_and_shows_its_own_light() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let even = Panorama {
        width: 32,
        height: 16,
        pixels: vec![[0.5; 3]; 512],
    };
    scene.renderer_mut().set_panorama(Some(&even)).unwrap();
    let camera = front(4.0);
    let env = surrounded(0.0);
    let empty = shot(&mut scene, camera, &env, &[]);
    let expected = shown([0.5; 3]);
    let sky = mean(&empty, 0..128, 0..128);
    assert!((sky[0] - expected[0]).abs() < 1.5, "{sky:?} {expected:?}");
    for (metallic, roughness) in [(1.0, 0.0), (1.0, 0.5), (1.0, 1.0), (0.0, 0.2), (0.0, 1.0)] {
        let paint = factors([1.0; 3], metallic, roughness);
        let model = File::new(&ball(48), &paint).read();
        let id = scene.renderer_mut().add_model(&model).unwrap();
        let image = shot(&mut scene, camera, &env, &[Placed::new(id, HERE)]);
        let off = furthest(&image, &empty);
        assert!(
            off <= 5,
            "metallic {metallic} roughness {roughness}: {off} levels from the surroundings"
        );
        scene.renderer_mut().remove_model(id);
    }
}

/// Bumps stand on something. Where they turn to the side they have it before them and not only the surroundings, and a
/// mirror shows it, with the surroundings in it once more.
#[test]
fn relief_has_the_surface_that_carries_it_before_it() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let even = Panorama {
        width: 32,
        height: 16,
        pixels: vec![[0.5; 3]; 512],
    };
    scene.renderer_mut().set_panorama(Some(&even)).unwrap();
    let mut light = |degrees: f32, metallic: f32| {
        let (side, up) = degrees.to_radians().sin_cos();
        let [side, up] = [side, up].map(|v| (127.5 + 127.5 * v).round() as u8);
        let paint = format!(
            r#"{{"pbrMetallicRoughness":{{"baseColorFactor":[0.6,0.6,0.6,1],"metallicFactor":{metallic:?},
            "roughnessFactor":{:?}}},"normalTexture":{{"index":0}}}}"#,
            1.0 - metallic
        );
        let mut file = File::new(&plane(1.0), &paint);
        file.picture([[side, 128, up, 255]; 4]);
        let id = scene.renderer_mut().add_model(&file.read()).unwrap();
        let camera = overhead(0.0, 0.0, 1.5);
        let image = shot(
            &mut scene,
            camera,
            &surrounded(0.0),
            &[Placed::new(id, HERE)],
        );
        scene.renderer_mut().remove_model(id);
        super::bounce::light_of(centre(&image)[1])
    };
    // A mirror that is turned by 20 degrees still shows the surroundings, and one turned by 60 the plate.
    let [flat, some, more] = [0.0, 20.0, 60.0].map(|degrees| light(degrees, 1.0));
    assert!(
        (flat - 0.3).abs() < 0.01 && (some - flat).abs() < 0.01,
        "{flat} {some}"
    );
    assert!((more / flat - 0.6).abs() < 0.03, "{more} of {flat}");
    // A quarter of what is around the turned one is the plate, which sends back six tenths.
    let [flat, more] = [0.0, 60.0].map(|degrees| light(degrees, 0.0));
    assert!((more / flat - 0.9).abs() < 0.02, "{more} of {flat}");
}

#[test]
fn a_panorama_lights_from_where_its_light_is_and_turns() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let paint = factors([0.8; 3], 0.0, 1.0);
    let model = File::new(&ball(48), &paint).read();
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let sides = |scene: &mut SceneCapture, turn| {
        let ball = [Placed::new(id, HERE)];
        let image = shot(scene, front(4.0), &surrounded(turn), &ball);
        // The ball is 33 pixels in radius.
        let left = mean(&image, 40..46, 60..68)[1];
        let right = mean(&image, 82..88, 60..68)[1];
        (left, right, mean(&image, 60..68, 40..46)[1])
    };
    let mut to = |toward, turn| {
        let picture = one_sided(toward);
        scene.renderer_mut().set_panorama(Some(&picture)).unwrap();
        sides(&mut scene, turn)
    };
    let (left, right, _) = to([1.0, 0.0, 0.0], 0.0);
    assert!(right > left + 60.0, "+X: {left} {right}");
    let (left, right, _) = to([1.0, 0.0, 0.0], PI);
    assert!(left > right + 60.0, "+X turned half: {left} {right}");
    let (left, right, up) = to([0.0, 1.0, 0.0], 0.0);
    assert!((left - right).abs() < 4.0 && up > left + 30.0, "+Y");
    // A quarter turn takes +Z to +X.
    let (left, right, _) = to([0.0, 0.0, 1.0], PI / 2.0);
    assert!(right > left + 60.0, "+Z turned a quarter: {left} {right}");
}

#[test]
fn backs_of_leaves_keep_a_normal_that_faces_the_eye() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let paint =
        r#"{"doubleSided":true,"pbrMetallicRoughness":{"metallicFactor":0,"roughnessFactor":1}}"#;
    // A square, seen from its front or from behind, with this normal.
    let mut look = |normal: Vec3, front_seen: bool, light: Vec3| {
        let corners = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
        let corners = corners.map(|[x, y]| Vertex::new([x, y, 0.0], unit(normal)));
        let square = Mesh {
            vertices: corners.to_vec(),
            indices: match front_seen {
                true => vec![0, 1, 2, 0, 2, 3],
                false => vec![0, 2, 1, 0, 3, 2],
            },
        };
        let picture = one_sided(light);
        scene.renderer_mut().set_panorama(Some(&picture)).unwrap();
        let id = scene
            .renderer_mut()
            .add_model(&File::new(&square, paint).read())
            .unwrap();
        let image = shot(
            &mut scene,
            front(4.0),
            &surrounded(0.0),
            &[Placed::new(id, HERE)],
        );
        scene.renderer_mut().remove_model(id);
        centre(&image)[1]
    };
    let (up, eye) = ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
    // Leaves of a hedge that all have normals which lead up.
    let hedge = [0.0, 0.9, 0.3];
    let [ahead, behind] = [true, false].map(|seen| look(hedge, seen, up));
    assert!(
        ahead > 100.0 && (ahead - behind).abs() < 1.0,
        "{ahead} {behind}"
    );
    // The back of a sheet has the light on its own side.
    let ahead = look(eye, true, eye);
    let behind = look([0.0, 0.0, -1.0], false, eye);
    assert!(
        ahead > 100.0 && (ahead - behind).abs() < 1.0,
        "{ahead} {behind}"
    );
}

/// A leaf that a file has once for each side is drawn once, and looks the same.
#[test]
fn leaves_with_a_triangle_for_either_side_are_drawn_once() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let paint = r#"{"alphaMode":"MASK","pbrMetallicRoughness":{"metallicFactor":0,"roughnessFactor":1},
        "extensions":{"KHR_materials_diffuse_transmission":{"diffuseTransmissionFactor":0.4}}}"#;
    let corners = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
    let corners = corners.map(|[x, y]| Vertex::new([x, y, 0.0], unit([0.2, 0.9, 0.3])));
    let sheet = [0, 1, 2, 0, 2, 3, 2, 1, 0, 3, 2, 0];
    let once = Mesh {
        vertices: corners.to_vec(),
        indices: sheet.to_vec(),
    };
    // Nothing says that these are the same corners.
    let twice = Mesh {
        vertices: [corners, corners].concat(),
        indices: (0..12)
            .map(|i| sheet[i] + if i < 6 { 0 } else { 4 })
            .collect(),
    };
    for behind in [false, true] {
        let mut look = |mesh: &Mesh| {
            let id = scene
                .renderer_mut()
                .add_model(&File::new(mesh, paint).read());
            let id = id.unwrap();
            let turned: Rows = if behind {
                [
                    [-1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, -1.0, 0.0],
                ]
            } else {
                HERE
            };
            let env = lamp([0.3, 0.5, 0.8]);
            let image = shot(&mut scene, front(4.0), &env, &[Placed::new(id, turned)]);
            let triangles = scene.renderer().stats().triangles;
            scene.renderer_mut().remove_model(id);
            (image, triangles)
        };
        let ((one, few), (two, many)) = (look(&once), look(&twice));
        assert!(few > 0 && few * 2 == many, "{few} and {many}");
        // The side that is turned away gets little light, so ask what is there without the leaf.
        let bare = shot(&mut scene, front(4.0), &lamp([0.3, 0.5, 0.8]), &[]);
        let middle = (60..68).flat_map(|y| (60..68).map(move |x| (y * 128 + x) * 4 + 1));
        let least = middle
            .map(|i| i32::from(one.rgba[i]) - i32::from(bare.rgba[i]))
            .min();
        let wanted = if behind { 5 } else { 160 };
        assert!(least > Some(wanted), "{least:?}");
        let off = one.rgba.iter().zip(&two.rgba);
        let off = off.map(|(a, b)| a.abs_diff(*b)).max();
        assert!(off <= Some(1), "{off:?}");
    }
}

#[test]
fn rough_surfaces_reflect_what_a_sum_over_all_directions_says() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    // What is expected is that of a ball which is round.
    exactly(&mut scene);
    // Brighter towards one side, evenly.
    let light = |to: Vec3| 0.3 + 0.27 * to[0];
    let (width, height) = (128, 64);
    let pixels = (0..width * height).map(|i| {
        let round = (((i % width) as f32 + 0.5) / width as f32 - 0.5) * 2.0 * PI;
        let up = (0.5 - ((i / width) as f32 + 0.5) / height as f32) * PI;
        [light([up.cos() * round.cos(), up.sin(), up.cos() * round.sin()]); 3]
    });
    let picture = Panorama {
        width,
        height,
        pixels: pixels.collect(),
    };
    scene.renderer_mut().set_panorama(Some(&picture)).unwrap();
    let camera = front(4.0);
    let kinds = [0.3, 0.5, 0.7, 0.85, 1.0].map(|r| [(1.0, r), (0.0, r)]);
    for (metallic, roughness) in kinds.into_iter().flatten() {
        // White metal, or black plastic under brighter light.
        let strength = 1.0 + 9.0 * (1.0 - metallic);
        let mut env = surrounded(0.0);
        env.sky.panorama.as_mut().unwrap().strength = strength;
        let paint = factors([metallic; 3], metallic, roughness);
        let model = File::new(&ball(48), &paint).read();
        let id = scene.renderer_mut().add_model(&model).unwrap();
        let image = shot(&mut scene, camera, &env, &[Placed::new(id, HERE)]);
        for x in [36, 42, 50, 64, 78, 86, 92] {
            let across = ((x as f32 + 0.5) / 128.0 * 2.0 - 1.0) * 0.5;
            let ray = unit([across, 0.0, -1.0]);
            let b = dot(camera.eye, ray);
            let t = -b - (b * b - dot(camera.eye, camera.eye) + 1.0).sqrt();
            let n: Vec3 = std::array::from_fn(|k| camera.eye[k] + ray[k] * t);
            let v = ray.map(|v| -v);
            let mut sent = over_all(n, v, |l| {
                light(l) * reflect(n, v, l, [metallic; 3], metallic, roughness)[0]
            });
            // Later bounces come from all sides, and each of them takes its share (Fdez-Aguera 2019).
            let front = if metallic > 0.0 { 1.0 } else { 0.04 };
            let mean = front + (1.0 - front) / 21.0;
            let even = over_all(n, v, |l| {
                reflect(n, v, l, [metallic; 3], metallic, roughness)[0]
            });
            let lost = 1.0 - first_bounce(n, v, roughness);
            let later = even * mean * lost / (1.0 - mean * lost);
            sent += later * (0.3 + 0.27 * n[0] * 2.0 / 3.0);
            let expected = shown([sent * strength; 3])[1];
            let got = f32::from(image.pixel(x, 64)[1]);
            assert!(
                (got - expected).abs() <= 4.0,
                "metallic {metallic} roughness {roughness} at {x}: {got} not {expected}"
            );
        }
        scene.renderer_mut().remove_model(id);
    }
}

#[test]
fn a_clear_backdrop_leaves_the_rest_transparent() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = File::new(&ball(48), &factors([0.8; 3], 0.0, 1.0)).read();
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let models = [Placed::new(id, HERE)];
    let env = uniform(0.5);
    let frame = Frame {
        models: &models,
        backdrop: Backdrop::Clear,
        ..Frame::new(front(4.0), env)
    };
    let clear = scene.capture(&frame, 128, 128).unwrap();
    let solid = shot(&mut scene, front(4.0), &env, &models);
    let alpha = |x: usize, y: usize| clear.rgba[4 * (y * 128 + x) + 3];
    assert_eq!((alpha(2, 2), alpha(64, 5), alpha(64, 64)), (0, 0, 255));
    assert!(clear.pixel(64, 64)[0].abs_diff(solid.pixel(64, 64)[0]) <= 1);
    // The colour of the edge is that of the ball, not mixed with black.
    let edge = (0..64).find(|&x| alpha(x, 64) > 0).unwrap();
    if alpha(edge, 64) < 255 {
        let (rim, inside) = (
            clear.pixel(edge as u32, 64),
            clear.pixel(edge as u32 + 2, 64),
        );
        assert!(rim[0] + 25 > inside[0], "{rim:?} {inside:?}");
    }
}

#[test]
fn clear_and_blended_parts_show_what_is_behind_them() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(20.0)],
        materials: vec![grey(0.6, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let red = r#"{"extensions":{"KHR_materials_transmission":{"transmissionFactor":1}},
        "pbrMetallicRoughness":{"baseColorFactor":[1,0,0,1],"metallicFactor":0,"roughnessFactor":0}}"#;
    let blue = r#"{"alphaMode":"BLEND","pbrMetallicRoughness":
        {"baseColorFactor":[0,0,1,0.5],"metallicFactor":0}}"#;
    let mut add = |paint: &str| {
        let model = File::new(&plane(0.6), paint).read();
        scene.renderer_mut().add_model(&model).unwrap()
    };
    let (filter, film) = (add(red), add(blue));
    let env = uniform(0.5);
    let camera = overhead(0.0, 0.0, 7.0);
    let bare = centre(&shot(&mut scene, camera, &env, &[]));
    let place = |id, y| Placed::new(id, at([0.0, y, 0.0]));
    let through = centre(&shot(&mut scene, camera, &env, &[place(filter, 2.0)]));
    assert!((through[0] - bare[0]).abs() < 12.0, "{bare:?} {through:?}");
    // Only the reflection of the front is not red.
    assert!(through[1] < 0.5 * bare[1], "{bare:?} {through:?}");
    let blended = centre(&shot(&mut scene, camera, &env, &[place(film, 2.0)]));
    assert!(
        blended[2] > blended[0] + 10.0 && blended[0] > 40.0,
        "{blended:?}"
    );
    // The nearer film covers half of the filter's light, whatever the order in the list.
    let one = [place(film, 3.0), place(filter, 2.0)];
    let other = [place(filter, 2.0), place(film, 3.0)];
    let one = shot(&mut scene, camera, &env, &one);
    let other = shot(&mut scene, camera, &env, &other);
    assert_eq!(furthest(&one, &other), 0);
    let both = centre(&one);
    assert!(
        both[2] > through[2] + 20.0 && both[0] < through[0] - 20.0,
        "{both:?}"
    );
}

#[test]
fn models_come_and_go_one_by_one() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let paint = |c| File::new(&ball(24), &factors(c, 0.0, 1.0)).read();
    let (red, green) = (paint([0.8, 0.0, 0.0]), paint([0.0, 0.8, 0.0]));
    let env = uniform(0.6);
    let camera = front(6.0);
    let look = |scene: &mut SceneCapture, id: ModelId| {
        centre(&shot(scene, camera, &env, &[Placed::new(id, HERE)]))
    };
    let a = scene.renderer_mut().add_model(&red).unwrap();
    let b = scene.renderer_mut().add_model(&green).unwrap();
    let [red_a, green_b] = [look(&mut scene, a), look(&mut scene, b)];
    assert!(red_a[0] > red_a[1] + 50.0 && green_b[1] > green_b[0] + 50.0);

    scene.renderer_mut().replace_model(a, &green).unwrap();
    assert_eq!(look(&mut scene, a), green_b);

    scene.renderer_mut().remove_model(a);
    scene.renderer_mut().remove_model(a);
    assert_eq!(look(&mut scene, b), green_b);
    let c = scene.renderer_mut().add_model(&red).unwrap();
    assert_ne!(a, c);
    assert_eq!(look(&mut scene, c), red_a);
    let gone = [Placed::new(a, HERE)];
    let frame = Frame {
        models: &gone,
        ..Frame::new(camera, env)
    };
    assert!(matches!(
        scene.capture(&frame, 64, 64),
        Err(GpuError::InvalidInput(_))
    ));
    assert!(scene.renderer_mut().replace_model(a, &red).is_err());

    // Too few joints, too many weights, no number, and no panorama.
    let wrong = [
        Placed {
            joints: &[HERE],
            ..Placed::new(c, HERE)
        },
        Placed {
            weights: &[1.0],
            ..Placed::new(c, HERE)
        },
        Placed::new(c, at([f32::NAN, 0.0, 0.0])),
    ];
    for placed in wrong {
        let models = [placed];
        let frame = Frame {
            models: &models,
            ..Frame::new(camera, env)
        };
        assert!(scene.capture(&frame, 64, 64).is_err(), "{placed:?}");
    }
    let frame = Frame::new(camera, surrounded(0.0));
    assert!(scene.capture(&frame, 64, 64).is_err());
}

#[test]
fn solid_pieces_of_a_model_hide_and_shade_together() {
    let _gpu = serial();
    let floor = World {
        meshes: vec![plane(6.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0, -1.2, 0.0])],
        ..World::default()
    };
    let whole = ball(24);
    // Two that hide, one that is cut away altogether, and one to see through.
    let part = whole.indices.len() / 4;
    let pieces: Vec<&[u32]> = whole.indices.chunks(part).collect();
    let paint = |mode: &str, color: [f32; 4]| {
        let [r, g, b, a] = color;
        format!(
            r#"{{"alphaMode":"{mode}","pbrMetallicRoughness":{{"metallicFactor":0,
            "baseColorFactor":[{r},{g},{b},{a}]}}}}"#
        )
    };
    let paints = [
        paint("OPAQUE", [0.7, 0.1, 0.1, 1.0]),
        paint("OPAQUE", [0.1, 0.1, 0.7, 1.0]),
        paint("MASK", [0.1, 0.7, 0.1, 0.2]),
        paint("BLEND", [0.7, 0.7, 0.1, 0.5]),
    ];
    let mesh = |indices: &[u32]| Mesh {
        indices: indices.to_vec(),
        ..whole.clone()
    };
    let mut file = File::new(&mesh(pieces[0]), &paints.join(","));
    for (i, piece) in pieces.iter().enumerate().skip(1) {
        file.piece(piece, i);
    }
    let one = file.read();
    let apart = pieces.iter().zip(&paints);
    let apart: Vec<Model> = apart
        .map(|(piece, paint)| File::new(&mesh(piece), paint).read())
        .collect();

    let mut scene = capture(&floor);
    exactly(&mut scene);
    let env = sunny(unit([0.5, 1.0, 0.4]), 3.0);
    let camera = Camera::look_at([3.0, 2.5, 5.0], [0.0; 3], 0.8);
    let mut look = |models: &[Model]| {
        let renderer = scene.renderer_mut();
        let ids: Vec<ModelId> = models
            .iter()
            .map(|m| renderer.add_model(m).unwrap())
            .collect();
        // Turned over, too: the bottom of the ball lets light through then.
        let mirrored = [[1.0, 0.0, 0.0, 0.0], [0.0, -1.0, 0.0, 0.0], HERE[2]];
        [HERE, mirrored].map(|place| {
            let placed: Vec<Placed> = ids.iter().map(|id| Placed::new(*id, place)).collect();
            // What stands still is in the shadow maps from the first picture on.
            shot(&mut scene, camera, &env, &placed);
            let image = shot(&mut scene, camera, &env, &placed);
            (image, scene.renderer().stats().draws)
        })
    };
    let (together, apart) = (look(&[one]), look(&apart));
    for ((a, few), (b, many)) in together.iter().zip(&apart) {
        assert!(furthest(a, b) <= 1, "{}", furthest(a, b));
        // One draw less for depth, and one for each of the three maps of the sun that
        // the ball is in, which is one at least.
        assert!((few + 2..=few + 4).contains(many), "{few} {many}");
    }
    assert!(furthest(&together[0].0, &together[1].0) > 40);
}

#[test]
fn a_map_that_is_missing_is_like_a_white_one() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let mut environment = uniform(0.5);
    environment.sun = sunny(unit([0.4, 0.5, 1.0]), 2.0).sun;
    // A slightly metallic ball that glows a little, with one of its maps.
    let mut look = |map: &str, texel: [u8; 4]| {
        let with = |name: &str| match name == map {
            true => format!(r#","{name}Texture":{{"index":0}}"#),
            false => String::new(),
        };
        let paint = format!(
            r#"{{"pbrMetallicRoughness":{{"baseColorFactor":[0.7,0.5,0.3,1],"metallicFactor":0.2,
            "roughnessFactor":0.3{}}}{}{},"emissiveFactor":[0.1,0.05,0.2],"extensions":{{
            "KHR_materials_specular":{{"specularFactor":0.8,"specularColorFactor":[1,0.6,0.9]{}{}}}}}}}"#,
            with("metallicRoughness"),
            with("occlusion"),
            with("emissive"),
            with("specular"),
            with("specularColor"),
        );
        let mut file = File::new(&ball(24), &paint);
        file.picture([texel; 4]);
        let id = scene.renderer_mut().add_model(&file.read()).unwrap();
        let placed = [Placed::new(id, HERE)];
        let image = shot(&mut scene, front(6.0), &environment, &placed);
        scene.renderer_mut().remove_model(id);
        image
    };
    let bare = look("", [255; 4]);
    for map in [
        "metallicRoughness",
        "occlusion",
        "emissive",
        "specular",
        "specularColor",
    ] {
        let away = furthest(&bare, &look(map, [255; 4]));
        assert!(away <= 1, "white {map}: {away}");
        let away = furthest(&bare, &look(map, [0; 4]));
        assert!(away > 4, "black {map}: {away}");
    }
}

#[test]
fn models_with_the_same_picture_share_one_texture() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let paint = |more: &str| {
        format!(
            r#"{{"pbrMetallicRoughness":{{"baseColorTexture":{{"index":0}},"metallicFactor":0{more}}}}}"#
        )
    };
    let file = |mesh: &Mesh, more: &str, texels| {
        let mut file = File::new(mesh, &paint(more));
        file.picture(texels);
        file.read()
    };
    let [red, blue] = [[200, 20, 20, 255], [20, 20, 200, 255]];
    // The same picture on the whole thing and on a piece of it.
    let whole = file(&ball(24), "", [red; 4]);
    let piece = file(&ball(8), "", [red; 4]);
    let look = |scene: &mut SceneCapture, id: ModelId| {
        shot(scene, front(6.0), &uniform(0.6), &[Placed::new(id, HERE)]).rgba
    };
    let a = scene.renderer_mut().add_model(&whole).unwrap();
    assert_eq!(scene.renderer().model_textures(), 1);
    let b = scene.renderer_mut().add_model(&piece).unwrap();
    assert_eq!(scene.renderer().model_textures(), 1);
    let [first, second] = [a, b].map(|id| look(&mut scene, id));
    assert!(first[4 * (64 * 128 + 64)] > first[4 * (64 * 128 + 64) + 2] + 50);

    // Whichever goes, the other keeps its picture.
    scene.renderer_mut().remove_model(a);
    assert_eq!(scene.renderer().model_textures(), 1);
    assert_eq!(look(&mut scene, b), second);
    let a = scene.renderer_mut().add_model(&whole).unwrap();
    scene.renderer_mut().remove_model(b);
    assert_eq!(look(&mut scene, a), first);

    // Other pixels need a texture of their own, and so does a map that holds no colours.
    let other = scene
        .renderer_mut()
        .add_model(&file(&ball(24), "", [blue; 4]))
        .unwrap();
    assert_eq!(scene.renderer().model_textures(), 2);
    let both = r#","metallicRoughnessTexture":{"index":0}"#;
    let mixed = file(&ball(24), both, [red; 4]);
    let mixed = scene.renderer_mut().add_model(&mixed).unwrap();
    assert_eq!(scene.renderer().model_textures(), 3);
    assert_eq!(look(&mut scene, a), first);

    // What a model leaves behind when it is replaced goes too.
    scene.renderer_mut().replace_model(other, &whole).unwrap();
    assert_eq!(scene.renderer().model_textures(), 2);
    assert_eq!(look(&mut scene, other), first);
    for id in [a, other, mixed] {
        scene.renderer_mut().remove_model(id);
    }
    assert_eq!(scene.renderer().model_textures(), 0);
}

#[test]
fn models_on_their_way_share_a_picture_that_is_whole_for_both() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let file = |rings| {
        let paint = r#"{"pbrMetallicRoughness":{"baseColorTexture":{"index":0}}}"#;
        let mut file = File::new(&ball(rings), paint);
        file.image(256, &vec![[200, 20, 20, 255]; 256 * 256], 9729);
        file.read()
    };
    let loader = scene.renderer_mut().loader();
    let load = |rings| {
        let (loader, model) = (loader.clone(), file(rings));
        std::thread::spawn(move || loader.load(&model).unwrap())
    };
    let [first, mut second] = [load(24), load(8)].map(|thread| thread.join().unwrap());
    assert_eq!(scene.renderer().model_textures(), 1);
    // The first is given up before the card has anything of it.
    drop(first);
    let renderer = scene.renderer_mut();
    let id = renderer.take_model(&mut second, &mut u64::MAX.clone());
    let id = id.unwrap().unwrap();
    let image = shot(
        &mut scene,
        front(6.0),
        &uniform(0.6),
        &[Placed::new(id, HERE)],
    );
    let [red, _, blue] = image.pixel(64, 64);
    assert!(red > blue + 50, "{red} {blue}");
}

#[test]
fn models_come_in_pieces_from_another_thread() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let mut wall = Mesh::default();
    for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        wall.vertices.push(Vertex {
            uv: [0.5 + 0.5 * x, 0.5 - 0.5 * y],
            ..Vertex::new([x, y, 0.0], [0.0, 0.0, 1.0])
        });
    }
    wall.indices = vec![0, 1, 2, 0, 2, 3];
    // Eight bands down and across, and dots that only the smaller levels turn into an even tone.
    let picture = |width: usize, rows: usize, dots: bool| {
        let texel = |i: usize| {
            let (x, y) = (i % width, i / width);
            let band = |at: usize, of: usize| 40 + 20 * (at * 8 / of) as u8;
            let green = if dots { (x + y) as u8 % 2 * 255 } else { 188 };
            [band(y, rows), green, band(x, width), 255]
        };
        let paint = r#"{"extensions":{"KHR_materials_unlit":{}},"pbrMetallicRoughness":
            {"baseColorTexture":{"index":0}}}"#;
        let mut file = File::new(&wall, paint);
        let texels: Vec<[u8; 4]> = (0..width * rows).map(texel).collect();
        file.image(width, &texels, if dots { 9729 } else { 9728 });
        file.read()
    };
    // Rows of 5,200 bytes, which is no multiple of 256, and more of them than one piece holds.
    let large = picture(1300, 1100, true);
    let loader = scene.renderer_mut().loader();
    let mut loaded = std::thread::spawn(move || loader.load(&large).unwrap())
        .join()
        .unwrap();

    let all = loaded.bytes_left();
    assert!(all > 1300 * 1100 * 4, "{all}");
    let renderer = scene.renderer_mut();
    assert_eq!(renderer.take_model(&mut loaded, &mut 0).unwrap(), None);
    assert_eq!(loaded.bytes_left(), all);
    let mut frames = 1;
    let id = loop {
        let mut budget = 1;
        let left = loaded.bytes_left();
        if let Some(id) = renderer.take_model(&mut loaded, &mut budget).unwrap() {
            break id;
        }
        assert!(budget == 0 && loaded.bytes_left() < left);
        frames += 1;
    };
    assert!(frames >= 3, "{frames}");
    assert_eq!(loaded.bytes_left(), 0);

    let plain = renderer.add_model(&picture(8, 8, false)).unwrap();
    let env = uniform(0.0);
    let [got, want] =
        [id, plain].map(|id| shot(&mut scene, front(2.0), &env, &[Placed::new(id, HERE)]));
    for band in 0..64 {
        let [x, y] = [band % 8, band / 8].map(|b| b * 16 + 5..b * 16 + 11);
        let [got, want] = [&got, &want].map(|image| mean(image, x.clone(), y.clone()));
        for (got, want) in got.iter().zip(want) {
            assert!((got - want).abs() < 2.0, "band {band}: {got} for {want}");
        }
    }
}

#[test]
fn still_models_shade_the_distance_until_they_are_gone() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(200.0)],
        materials: vec![grey(0.6, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let model = File::new(&ball(24), &factors([0.5; 3], 0.0, 1.0)).read();
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let mut env = sunny(unit([-1.0, 1.0, 0.0]), 4.0);
    env.sun.shadow_distance = 60.0;
    // In the last third of the shadows.
    let mut camera = overhead(6.0, 0.0, 45.0);
    camera.fov_y = 0.2;
    let raised = |x: f32| Placed {
        still: true,
        ..Placed::new(id, at([x, 6.0, 0.0]))
    };
    let mut green = |models: &[Placed]| centre(&shot(&mut scene, camera, &env, models))[1];
    let open = green(&[]);
    let shaded = green(&[raised(0.0)]);
    assert!(shaded < 0.4 * open, "{shaded} {open}");
    assert_eq!(green(&[raised(0.0)]), shaded);
    let moved = green(&[raised(-9.0)]);
    assert!((moved - open).abs() < 2.0, "{moved} {open}");
}

#[test]
fn each_placement_has_its_own_tint_and_glow_and_can_be_hidden() {
    let _gpu = serial();
    let mesh = ball(16);
    let mut scene = capture(&World::default());
    let env = lamp([0.0, 0.0, 1.0]);
    let camera = front(6.0);
    let paint = |base: Vec3, glow: Vec3| {
        let pbr = factors(base, 0.0, 0.6);
        let glow = format!(
            r#","emissiveFactor":[{},{},{}]}}"#,
            glow[0], glow[1], glow[2]
        );
        File::new(&mesh, &(pbr.trim_end_matches('}').to_owned() + "}" + &glow)).read()
    };
    let renderer = scene.renderer_mut();
    let plain = renderer
        .add_model(&paint([0.8; 3], [0.1, 0.05, 0.0]))
        .unwrap();
    let red = renderer
        .add_model(&paint([0.8, 0.2, 0.4], [0.2, 0.1, 0.3]))
        .unwrap();
    // Two of one model, and only one of them is changed.
    let [left, right] = [-1.2, 1.2].map(|x| at([x, 0.0, 0.0]));
    let changed = Placed {
        tint: [1.0, 0.25, 0.5],
        glow: [0.1, 0.05, 0.3],
        ..Placed::new(plain, left)
    };
    let one = shot(
        &mut scene,
        camera,
        &env,
        &[changed, Placed::new(plain, right)],
    );
    let other = [Placed::new(red, left), Placed::new(plain, right)];
    let other = shot(&mut scene, camera, &env, &other);
    assert!(furthest(&one, &other) <= 2, "{}", furthest(&one, &other));
    let untouched = shot(
        &mut scene,
        camera,
        &env,
        &[left, right].map(|p| Placed::new(plain, p)),
    );
    assert!(furthest(&one, &untouched) > 40);

    // Without light, and with something behind showing through.
    let flat = |base: [f32; 4]| {
        let [r, g, b, a] = base;
        let paint = format!(
            r#"{{"extensions":{{"KHR_materials_unlit":{{}}}},"alphaMode":"BLEND",
            "pbrMetallicRoughness":{{"baseColorFactor":[{r},{g},{b},{a}]}}}}"#
        );
        File::new(&mesh, &paint).read()
    };
    let renderer = scene.renderer_mut();
    let grey = renderer.add_model(&flat([0.4, 0.4, 0.4, 0.5])).unwrap();
    let mixed = renderer.add_model(&flat([0.3, 0.1, 0.4, 0.5])).unwrap();
    let changed = Placed {
        tint: [0.5, 0.25, 0.0],
        glow: [0.1, 0.0, 0.4],
        ..Placed::new(grey, HERE)
    };
    let [got, want] = [changed, Placed::new(mixed, HERE)]
        .map(|front_one| shot(&mut scene, camera, &env, &[front_one]));
    assert!(furthest(&got, &want) <= 1, "{}", furthest(&got, &want));
    let [red, green, blue] = got.pixel(64, 64);
    assert!(blue > red && red > green + 20, "{red} {green} {blue}");

    let hidden = Placed {
        visible: false,
        ..Placed::new(plain, left)
    };
    let gone = shot(
        &mut scene,
        camera,
        &env,
        &[hidden, Placed::new(plain, right)],
    );
    let alone = shot(&mut scene, camera, &env, &[Placed::new(plain, right)]);
    assert_eq!(furthest(&gone, &alone), 0);
}

#[test]
fn mirrored_models_keep_their_outside() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    exactly(&mut scene);
    let model = File::new(&ball(48), &factors([0.7; 3], 0.0, 0.5)).read();
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let env = lamp([0.4, 0.5, 0.8]);
    let mirrored: Rows = [
        [-1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
    ];
    let as_is = shot(&mut scene, front(4.0), &env, &[Placed::new(id, HERE)]);
    let other = shot(&mut scene, front(4.0), &env, &[Placed::new(id, mirrored)]);
    assert!(centre(&as_is)[0] > 60.0);
    // Triangles meet along the other diagonals, which shows a little where light grazes them.
    let pairs = as_is.rgba.iter().zip(&other.rgba);
    let apart = pairs.filter(|(a, b)| a.abs_diff(**b) > 3).count();
    assert!(apart < as_is.rgba.len() / 100, "{apart} values apart");
}

/// A trunk with bright walls further back on both sides, which only its outline mirrors.
#[test]
fn the_outline_of_a_trunk_shines_no_more_than_the_light_on_it() {
    let _gpu = serial();
    let sides = 24;
    let mut trunk = Mesh::default();
    for side in 0..=sides {
        let round = side as f32 / sides as f32;
        let (z, x) = (2.0 * PI * round).sin_cos();
        for (y, down) in [(1.5, 0.0), (-1.5, 1.0)] {
            let mut corner = Vertex::new([0.3 * x, y, 0.3 * z], [x, 0.0, z]);
            corner.uv = [round, down];
            trunk.vertices.push(corner);
        }
        if side < sides {
            let a = 2 * side;
            trunk.indices.extend([a, a + 2, a + 1, a + 2, a + 3, a + 1]);
        }
    }
    let texels: Vec<[u8; 4]> = (0..256 * 256)
        .map(|i| {
            let (x, y) = ((i % 256) as f32, (i / 256) as f32);
            let lean = 0.7 * ((x + 6.0 * (y * 0.1).sin()) * PI / 4.0).sin();
            let to = |v: f32| (v * 127.5 + 127.5).round() as u8;
            [to(lean), 128, to((1.0 - lean * lean).sqrt()), 255]
        })
        .collect();
    let mut wall = grey(0.0, 1.0);
    wall.surface.emissive = [20.0; 3];
    let mut scene = capture(&World {
        meshes: vec![Mesh::cuboid([3.0, 3.0, 0.1])],
        materials: vec![wall],
        instances: vec![
            Instance::at(0, 0, [6.0, 0.0, -5.0]),
            Instance::at(0, 0, [-6.0, 0.0, -5.0]),
        ],
        ..World::default()
    });
    exactly(&mut scene);
    let mut env = dark();
    env.bounce = 1.0;
    let camera = Camera::look_at([0.0, 0.0, 4.0], [0.0; 3], 0.4);
    let light: [f32; 256] = std::array::from_fn(|value| super::bounce::light_of(value as f32));
    let shines = |scene: &mut SceneCapture, depth: f32| {
        let material = format!(
            r#"{{"normalTexture":{{"index":0,"scale":{depth:?}}},"pbrMetallicRoughness":{{
            "baseColorFactor":[0.05,0.05,0.05,1],"metallicFactor":0,"roughnessFactor":0.9}}}}"#
        );
        let mut file = File::new(&trunk, &material);
        file.image(256, &texels, 9729);
        let trunk = scene.renderer_mut().add_model(&file.read()).expect("model");
        let models = [Placed::new(trunk, HERE)];
        let frame = Frame {
            models: &models,
            backdrop: Backdrop::Clear,
            ..Frame::new(camera, env)
        };
        for _ in 0..60 {
            scene.capture(&frame, 64, 64).expect("render");
        }
        let image = scene.capture(&frame, 512, 512).expect("render");
        scene.renderer_mut().remove_model(trunk);
        move |x: u32, y: u32| light[usize::from(image.pixel(x, y)[1])]
    };
    // What a sum over the light of both walls says about a smooth trunk.
    let smooth = shines(&mut scene, 0.0);
    let mut brightest = 0.0_f32;
    for x in [339_u32, 345, 349] {
        let across = ((x as f32 + 0.5) / 256.0 - 1.0) * 0.2_f32.tan();
        let ray = unit([across, 0.0, -1.0]);
        let b = 4.0 * ray[2];
        let far = -b - (b * b - 16.0 + 0.09).sqrt();
        let p = [ray[0] * far, 0.0, 4.0 + ray[2] * far];
        let (n, v) = (unit(p), ray.map(|c| -c));
        let expected = over_all(n, v, |l| {
            let far = (-4.9 - p[2]) / l[2].min(-1e-6);
            let (x, y) = ((p[0] + l[0] * far).abs(), (l[1] * far).abs());
            if l[2] < 0.0 && (3.0..9.0).contains(&x) && y < 3.0 {
                20.0 * reflect(n, v, l, [0.05; 3], 0.0, 0.9)[0]
            } else {
                0.0
            }
        });
        let got = (250..262).map(|y| smooth(x, y)).sum::<f32>() / 12.0;
        println!("column {x}: {got:.3}, and {expected:.3} by the sum");
        assert!((0.4..1.1).contains(&(got / expected)), "{got} {expected}");
        brightest = brightest.max(expected);
    }
    // Grooves turn some of it to the walls and some away from the eye, which does not see that then.
    let grooved = shines(&mut scene, 1.0);
    let mut seen: Vec<f32> = (40..472)
        .flat_map(|y| (161..181).chain(331..351).map(move |x| (x, y)))
        .map(|(x, y)| grooved(x, y))
        .collect();
    seen.sort_by(f32::total_cmp);
    let spots = seen[seen.len() * 99 / 100];
    println!("the brightest spots with grooves: {spots:.3}");
    assert!(spots < 1.1 * brightest, "{spots} {brightest}");
}

#[test]
fn the_film_curve_gives_its_published_colours() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    // Khronos UnlitTest, and what three.js and Filament show for it.
    let mut paint = factors([1.0, 0.217_637_64, 0.0], 0.0, 1.0);
    paint.insert_str(1, r#""extensions":{"KHR_materials_unlit":{}},"#);
    let model = File::new(&ball(24), &paint).read();
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let mut env = uniform(0.0);
    env.post.tone = Tone::Film;
    let film = centre(&shot(
        &mut scene,
        front(4.0),
        &env,
        &[Placed::new(id, HERE)],
    ));
    for (got, want) in film.iter().zip([239.6, 151.6, 33.6]) {
        assert!((got - want).abs() < 1.5, "{film:?}");
    }
}
