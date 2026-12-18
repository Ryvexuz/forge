//! GAP8-02: real `.glb` files on disk through import, UV rasterization, 3D
//! painting with undo/redo, high-to-low baking, layer flattening and wear
//! bundle export, read back from disk.

use std::fs;
use std::path::{Path, PathBuf};

use texture_author::export::decode_wear_bundle;
use texture_author::*;

// ---------- minimal binary glTF 2.0 writer ----------

#[derive(Default)]
struct Prim {
    positions: Vec<[f32; 3]>,
    normals: Option<Vec<[f32; 3]>>,
    uvs: Option<Vec<[f32; 2]>>,
    tangents: Option<Vec<[f32; 4]>>,
    indices: Option<Vec<u16>>,
    material: Option<usize>,
}

struct Node {
    name: &'static str,
    mesh: Option<usize>,
    children: Vec<usize>,
    /// Either `"translation":[..],"rotation":[..],"scale":[..]` or `"matrix":[..]`.
    xform: String,
}

struct Glb {
    bin: Vec<u8>,
    views: Vec<String>,
    accessors: Vec<String>,
}

impl Glb {
    fn push(
        &mut self,
        bytes: &[u8],
        count: usize,
        kind: &str,
        component: u32,
        target: u32,
    ) -> usize {
        while !self.bin.len().is_multiple_of(4) {
            self.bin.push(0);
        }
        let offset = self.bin.len();
        self.bin.extend_from_slice(bytes);
        self.views.push(format!(
            r#"{{"buffer":0,"byteOffset":{offset},"byteLength":{},"target":{target}}}"#,
            bytes.len()
        ));
        self.accessors.push(format!(
            r#"{{"bufferView":{},"componentType":{component},"count":{count},"type":"{kind}"}}"#,
            self.views.len() - 1
        ));
        self.accessors.len() - 1
    }

    fn floats<const N: usize>(&mut self, data: &[[f32; N]], kind: &str) -> usize {
        let bytes: Vec<u8> = data
            .iter()
            .flatten()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        self.push(&bytes, data.len(), kind, 5126, 34962)
    }
}

fn build_glb(meshes: &[Vec<Prim>], nodes: &[Node], materials: &[&str]) -> Vec<u8> {
    let mut g = Glb {
        bin: Vec::new(),
        views: Vec::new(),
        accessors: Vec::new(),
    };
    let mut mesh_json = Vec::new();
    for prims in meshes {
        let mut prim_json = Vec::new();
        for p in prims {
            let mut attrs = vec![format!(r#""POSITION":{}"#, g.floats(&p.positions, "VEC3"))];
            if let Some(n) = &p.normals {
                attrs.push(format!(r#""NORMAL":{}"#, g.floats(n, "VEC3")));
            }
            if let Some(t) = &p.uvs {
                attrs.push(format!(r#""TEXCOORD_0":{}"#, g.floats(t, "VEC2")));
            }
            if let Some(t) = &p.tangents {
                attrs.push(format!(r#""TANGENT":{}"#, g.floats(t, "VEC4")));
            }
            let mut json = format!(r#"{{"attributes":{{{}}}"#, attrs.join(","));
            if let Some(idx) = &p.indices {
                let bytes: Vec<u8> = idx.iter().flat_map(|i| i.to_le_bytes()).collect();
                json += &format!(
                    r#","indices":{}"#,
                    g.push(&bytes, idx.len(), "SCALAR", 5123, 34963)
                );
            }
            if let Some(m) = p.material {
                json += &format!(r#","material":{m}"#);
            }
            prim_json.push(json + "}");
        }
        mesh_json.push(format!(r#"{{"primitives":[{}]}}"#, prim_json.join(",")));
    }
    let node_json: Vec<String> = nodes
        .iter()
        .map(|n| {
            let mut s = format!(r#"{{"name":"{}""#, n.name);
            if let Some(m) = n.mesh {
                s += &format!(r#","mesh":{m}"#);
            }
            if !n.children.is_empty() {
                let c: Vec<String> = n.children.iter().map(ToString::to_string).collect();
                s += &format!(r#","children":[{}]"#, c.join(","));
            }
            if !n.xform.is_empty() {
                s += &format!(",{}", n.xform);
            }
            s + "}"
        })
        .collect();
    let roots: Vec<String> = (0..nodes.len())
        .filter(|i| !nodes.iter().any(|n| n.children.contains(i)))
        .map(|i| i.to_string())
        .collect();
    let mats: Vec<String> = materials
        .iter()
        .map(|m| format!(r#"{{"name":"{m}","pbrMetallicRoughness":{{"metallicFactor":0.0}}}}"#))
        .collect();
    while !g.bin.len().is_multiple_of(4) {
        g.bin.push(0);
    }
    let mut json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[{}]}}],"nodes":[{}],"meshes":[{}],"materials":[{}],"buffers":[{{"byteLength":{}}}],"bufferViews":[{}],"accessors":[{}]}}"#,
        roots.join(","),
        node_json.join(","),
        mesh_json.join(","),
        mats.join(","),
        g.bin.len(),
        g.views.join(","),
        g.accessors.join(",")
    )
    .into_bytes();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let total = 12 + 8 + json.len() + 8 + g.bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2_u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes());
    out.extend_from_slice(&json);
    out.extend_from_slice(&(g.bin.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x004E_4942_u32.to_le_bytes());
    out.extend_from_slice(&g.bin);
    out
}

// ---------- fixtures ----------

const W: usize = 32;
const H: usize = 16;
/// Low-poly node: translation (1,2,3), +90 degrees about X, uniform scale 2.
/// Model (x, y, z) maps to world (1 + 2x, 2 - 2z, 3 + 2y).
const LOW_TRS: &str =
    r#""translation":[1,2,3],"rotation":[0.70710677,0,0,0.70710677],"scale":[2,2,2]"#;

fn low_world(x: f64, y: f64, z: f64) -> Vec3 {
    Vec3::new(1. + 2. * x, 2. - 2. * z, 3. + 2. * y)
}

/// One quad in the XY plane, facing +Z. `u0 -> u1` runs along +X (texel units of a 32x16 map)
/// and V runs 2..14 texels along +Y, matching the `wear` test layout.
fn quad_corners(x0: f32, x1: f32, u0: f32, u1: f32) -> ([[f32; 3]; 4], [[f32; 2]; 4]) {
    let p = [[x0, -0.4, 0.], [x1, -0.4, 0.], [x1, 0.4, 0.], [x0, 0.4, 0.]];
    let t = [[u0, 2.], [u1, 2.], [u1, 14.], [u0, 14.]].map(|[u, v]| [u / W as f32, v / H as f32]);
    (p, t)
}

/// Low-poly mesh: two mirrored UV islands as two primitives. The left island is
/// non-indexed (its shared diagonal is duplicated vertices), the right one is indexed.
fn low_mesh(with_tangents: bool) -> Vec<Prim> {
    let (lp, lt) = quad_corners(-0.4, 0., 2., 14.);
    let order = [0, 1, 2, 0, 2, 3];
    let left = Prim {
        positions: order.map(|i| lp[i]).to_vec(),
        normals: Some(vec![[0., 0., 1.]; 6]),
        uvs: Some(order.map(|i| lt[i]).to_vec()),
        tangents: with_tangents.then(|| vec![[1., 0., 0., 1.]; 6]),
        indices: None,
        material: Some(0),
    };
    let (rp, rt) = quad_corners(0., 0.4, 30., 18.);
    let right = Prim {
        positions: rp.to_vec(),
        normals: Some(vec![[0., 0., 1.]; 4]),
        uvs: Some(rt.to_vec()),
        tangents: with_tangents.then(|| vec![[-1., 0., 0., -1.]; 4]),
        indices: Some(vec![0, 1, 2, 0, 2, 3]),
        material: Some(1),
    };
    vec![left, right]
}

const SLOPE: f32 = 0.6;

/// High-poly relief z = 0.02 + SLOPE*|x| - 0.25*y: a tilted V-groove along the
/// island seam (x = 0). Each facet is its own 4x8 grid with split crease vertices,
/// no NORMAL and no TANGENT, so both are derived.
fn high_mesh() -> Vec<Prim> {
    let mut positions = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();
    for (x0, x1) in [(-0.4_f32, 0.0_f32), (0.0, 0.4)] {
        let base = positions.len() as u16;
        let (nx, ny) = (4, 8);
        for j in 0..=ny {
            for i in 0..=nx {
                let x = x0 + (x1 - x0) * i as f32 / nx as f32;
                let y = -0.4 + 0.8 * j as f32 / ny as f32;
                positions.push([x, y, 0.02 + SLOPE * x.abs() - 0.25 * y]);
                uvs.push([(x + 0.4) / 0.8, (y + 0.4) / 0.8]);
            }
        }
        let stride = nx + 1;
        for j in 0..ny {
            for i in 0..nx {
                let a = base + (j * stride + i) as u16;
                let (b, c, d) = (a + 1, a + 1 + stride as u16, a + stride as u16);
                indices.extend_from_slice(&[a, b, c, a, c, d]);
            }
        }
    }
    vec![Prim {
        positions,
        normals: None,
        uvs: Some(uvs),
        tangents: None,
        indices: Some(indices),
        material: Some(0),
    }]
}

/// Column-major glTF matrix for +90 degrees about X with uniform scale 2.
const HIGH_CHILD_MATRIX: &str = r#""matrix":[2,0,0,0, 0,0,2,0, 0,-2,0,0, 0,0,0,1]"#;

fn write_fixtures(dir: &Path) -> (PathBuf, PathBuf) {
    // A decoy node instances a primitive without TEXCOORD_0; the selector skips it.
    let decoy = vec![Prim {
        positions: vec![[0., 0., 5.], [1., 0., 5.], [0., 1., 5.]],
        normals: Some(vec![[0., 0., 1.]; 3]),
        ..Prim::default()
    }];
    let low = build_glb(
        &[low_mesh(false), decoy],
        &[
            Node {
                name: "low",
                mesh: Some(0),
                children: vec![],
                xform: LOW_TRS.into(),
            },
            Node {
                name: "decoy",
                mesh: Some(1),
                children: vec![],
                xform: String::new(),
            },
        ],
        &["painted_metal", "trim"],
    );
    // Same world placement through a parent translation and a child matrix.
    let high = build_glb(
        &[high_mesh()],
        &[
            Node {
                name: "high_root",
                mesh: None,
                children: vec![1],
                xform: r#""translation":[1,2,3]"#.into(),
            },
            Node {
                name: "high",
                mesh: Some(0),
                children: vec![],
                xform: HIGH_CHILD_MATRIX.into(),
            },
        ],
        &["sculpt"],
    );
    let low_path = dir.join("crate_low.glb");
    let high_path = dir.join("crate_high.glb");
    fs::write(&low_path, low).unwrap();
    fs::write(&high_path, high).unwrap();
    (low_path, high_path)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "texture-author-gap8-02-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn select_node(node: usize) -> GltfImportOptions {
    GltfImportOptions {
        node: Some(node),
        ..GltfImportOptions::default()
    }
}

fn close(a: Vec3, b: Vec3, eps: f64) -> bool {
    (a - b).length() <= eps
}

fn angle_deg(a: Vec3, b: Vec3) -> f64 {
    (a.dot(b) / (a.length() * b.length()))
        .clamp(-1., 1.)
        .acos()
        .to_degrees()
}

/// World-space facet normal of the high-poly groove for model-space x side.
fn facet_world_normal(left: bool) -> Vec3 {
    let s = f64::from(SLOPE);
    let model = if left {
        Vec3::new(s, 0.25, 1.)
    } else {
        Vec3::new(-s, 0.25, 1.)
    };
    // R_x(90): (x, y, z) -> (x, -z, y); uniform scale keeps directions.
    Vec3::new(model.x, -model.z, model.y)
}

// ---------- tests ----------

#[test]
fn glb_to_disk_pbr_bundle_round_trip() {
    let dir = scratch("pipeline");
    let (low_path, high_path) = write_fixtures(&dir);

    // Import: selector picks the low node; the high file uses a parent chain.
    let low = load_glb_surface_from_path(&low_path, &select_node(0)).unwrap();
    let high = load_glb_surface_from_path(&high_path, &GltfImportOptions::default()).unwrap();
    assert_eq!(low.primitives.len(), 2);
    assert_eq!(high.primitives.len(), 1);
    assert_eq!(high.primitives[0].node, 1);
    assert_eq!(high.primitives[0].node_name.as_deref(), Some("high"));
    let (lp0, lp1) = (&low.primitives[0], &low.primitives[1]);
    assert_eq!(
        (lp0.vertex_count, lp0.triangle_count, lp0.material_id),
        (6, 2, 1)
    );
    assert_eq!(
        (lp1.vertex_count, lp1.triangle_count, lp1.material_id),
        (4, 2, 2)
    );
    assert_eq!(lp0.material_name.as_deref(), Some("painted_metal"));
    assert_eq!(lp1.material_name.as_deref(), Some("trim"));
    assert!(
        low.primitives
            .iter()
            .all(|p| p.derived_tangents && !p.derived_normals && !p.mirrored)
    );
    assert!(high.primitives[0].derived_tangents && high.primitives[0].derived_normals);
    assert!(
        low.primitives
            .iter()
            .chain(&high.primitives)
            .all(|p| p.fallback_tangent_vertices == 0)
    );

    // Islands: the duplicated-diagonal left quad is one island, the mirrored right quad
    // shares world positions on the seam but not UVs, so it is a second island.
    assert_eq!(low.island_count, 2);
    let islands: Vec<u32> = low.surface.triangles.iter().map(|t| t.island_id).collect();
    assert_eq!(islands, [1, 1, 2, 2]);
    let mats: Vec<u32> = low
        .surface
        .triangles
        .iter()
        .map(|t| t.material_id)
        .collect();
    assert_eq!(mats, [1, 1, 2, 2]);
    // The groove facets use split crease vertices with equal positions and UVs, so the
    // relief stays one island even though its normals are discontinuous.
    assert_eq!(high.island_count, 1);

    // World transforms and tangent frames.
    let (lp, _) = quad_corners(-0.4, 0., 2., 14.);
    let order = [0, 1, 2, 0, 2, 3];
    for (k, &c) in order.iter().enumerate() {
        let [x, y, z] = lp[c].map(f64::from);
        let v = low.surface.vertices[k];
        assert!(close(v.pos, low_world(x, y, z), 1e-6), "{k}: {:?}", v.pos);
    }
    for (k, v) in low.surface.vertices.iter().enumerate() {
        let left = k < 6;
        assert!(close(v.normal, Vec3::new(0., -1., 0.), 1e-6));
        // dP/du runs along +X on the left island and -X on the mirrored right one;
        // dP/dv runs along world +Z on both, so the right island is left-handed.
        let t = if left {
            Vec3::new(1., 0., 0.)
        } else {
            Vec3::new(-1., 0., 0.)
        };
        assert!(close(v.tangent, t, 1e-6), "{k}: {:?}", v.tangent);
        assert_eq!(v.bitangent_sign, if left { 1. } else { -1. });
        assert!(close(
            v.normal.cross(v.tangent) * v.bitangent_sign,
            Vec3::new(0., 0., 1.),
            1e-6
        ));
    }
    for v in &high.surface.vertices {
        assert!(
            v.pos.y >= 2. - 2. * 0.37 && v.pos.y <= 2. + 0.17,
            "{:?}",
            v.pos
        );
        let n_left = facet_world_normal(true).normalize();
        let n_right = facet_world_normal(false).normalize();
        assert!(
            close(v.normal, n_left, 1e-6) || close(v.normal, n_right, 1e-6),
            "{:?}",
            v.normal
        );
        assert!(v.normal.dot(v.tangent).abs() < 1e-9);
        assert!((v.tangent.length() - 1.).abs() < 1e-9);
    }

    // UV rasterization of the low-poly surface.
    let samples = low.surface.rasterize_uv_samples(W, H, 64).unwrap();
    let covered: Vec<usize> = (0..W * H).filter(|&i| samples[i].is_some()).collect();
    assert_eq!(covered.len(), 288);
    for &i in &covered {
        let s = samples[i].as_ref().unwrap();
        assert_eq!(s.island_id, if i % W < 16 { 1 } else { 2 });
        assert!(close(s.bitangent, Vec3::new(0., 0., 1.), 1e-9));
    }

    // 3D paint stroke with undo/redo, centred on the left island away from the groove.
    let stroke = MeshBrushStroke {
        world_center: low_world(-0.3, 0.2, 0.),
        radius: 0.3,
        strength: 1.,
        rgba: [0.9, 0.1, 0.05, 1.],
        roughness: 0.2,
        metallic: 0.9,
    };
    let mut paint = PaintLayerBuffer::new(W, H, 64).unwrap();
    let blank = paint.clone();
    let touched = paint.apply_mesh_stroke(&samples, &stroke).unwrap();
    let expected_touched = covered
        .iter()
        .filter(|&&i| {
            (samples[i].as_ref().unwrap().world_pos - stroke.world_center).length() <= stroke.radius
        })
        .count();
    assert_eq!(touched, expected_touched);
    assert!(touched >= 20, "touched={touched}");
    let painted = paint.clone();
    paint.undo().unwrap();
    assert_eq!(
        (&paint.albedo, &paint.roughness, &paint.metallic),
        (&blank.albedo, &blank.roughness, &blank.metallic)
    );
    paint.redo().unwrap();
    assert_eq!(
        (&paint.albedo, &paint.roughness, &paint.metallic),
        (&painted.albedo, &painted.roughness, &painted.metallic)
    );
    assert_eq!(paint.undo_depth(), 1);
    // Every painted texel lies on the left island.
    for i in 0..W * H {
        if paint.albedo[i][3] > 0. {
            assert_eq!(samples[i].as_ref().unwrap().island_id, 1);
        }
    }

    // High-to-low bake with AO for the groove.
    let opts = BakeOptions {
        width: W,
        height: H,
        max_dim: 64,
        padding_px: 1,
        cage_distance: 1.0,
        ao_samples: 64,
        ao_radius: 1.5,
        compute_curvature: false,
        compute_ao: true,
        compute_thickness: false,
        curvature_step: 0.01,
    };
    let bake = bake_high_to_low(&low.surface, &high.surface, &opts).unwrap();
    assert_eq!(bake.hit_mask.iter().filter(|&&h| h).count(), 288);
    let mut peak = 0.0_f64;
    for &i in &covered {
        let s = samples[i].as_ref().unwrap();
        let reference = facet_world_normal(s.island_id == 1);
        let err = tangent_normal_error_deg(s, bake.tangent_normals[i], reference);
        assert!(err < 2.0, "texel {i}: {err} degrees");
        let rgba = bake.tangent_normals_rgba8[i];
        let quantized = [rgba[0], rgba[1], rgba[2]].map(|c| f32::from(c) / 127.5 - 1.);
        let err8 = tangent_normal_error_deg(s, quantized, reference);
        assert!(err8 < 2.0, "texel {i}: 8-bit {err8} degrees");
        peak = peak.max(err).max(err8);
    }
    // AO darkens texels next to the groove floor and leaves the outer rims brighter.
    let ao_at = |px: usize| -> f32 {
        let col: Vec<f32> = (2..14).map(|py| bake.ao[py * W + px]).collect();
        col.iter().sum::<f32>() / col.len() as f32
    };
    let (groove, rim) = (ao_at(13), ao_at(2));
    assert!(groove + 0.05 < rim, "groove ao {groove} vs rim ao {rim}");

    // Flatten base, paint and smart wear.
    let mut stack = MaterialStack::new(W, H, 4, 64).unwrap();
    stack
        .push_layer(PbrLayer::solid("base", W, H, [0.18, 0.18, 0.2, 1.], 0.6, 0.0).unwrap())
        .unwrap();
    stack
        .push_layer(PbrLayer {
            name: "paint".into(),
            visible: true,
            opacity: 1.,
            blend_mode: BlendMode::Normal,
            // The paint buffer accumulates colour over transparent black, so its RGB is
            // premultiplied by coverage; the stack expects straight alpha.
            albedo: paint
                .albedo
                .iter()
                .map(|&[r, g, b, a]| {
                    if a > 0. {
                        [r / a, g / a, b / a, a]
                    } else {
                        [r, g, b, a]
                    }
                })
                .collect(),
            roughness: paint.roughness.clone(),
            metallic: paint.metallic.clone(),
            mask: vec![1.; W * H],
        })
        .unwrap();
    let wear = SmartWearParams {
        edge_curvature_gain: 1.,
        cavity_ao_gain: 2.,
        wear_albedo: [0.9, 0.75, 0.12],
        wear_roughness: 0.15,
        wear_metallic: 0.85,
        cavity_albedo: [0.02, 0.04, 0.03],
        cavity_roughness: 0.95,
    };
    stack
        .add_smart_wear_layer("grime", &bake.curvature, &bake.ao, &bake.island_ids, &wear)
        .unwrap();
    let flat = stack.flatten();

    // Export to disk, then read every file back from disk.
    let out = dir.join("bundle");
    let manifest = export_wear_bundle(&out, "gap8-02 glb", &flat, &bake).unwrap();
    assert_eq!((manifest.width, manifest.height), (W, H));
    let read = |name: &str| fs::read(out.join(name)).unwrap();
    let manifest_text = String::from_utf8(read("material_manifest.json")).unwrap();
    let maps = decode_wear_bundle(
        &manifest_text,
        &read("albedo.png"),
        &read("orm.png"),
        &read("normal.png"),
    )
    .unwrap();
    assert_eq!((maps.width, maps.height), (W as u32, H as u32));
    let px = |buf: &[u8], i: usize| -> [u8; 4] { buf[i * 4..i * 4 + 4].try_into().unwrap() };

    // Stroke pixels: the texel nearest the stroke centre carries the stroke colour and
    // material, an unpainted texel on the same island row keeps the base.
    let centre = *covered
        .iter()
        .min_by(|&&a, &&b| {
            let da = (samples[a].as_ref().unwrap().world_pos - stroke.world_center).length();
            let db = (samples[b].as_ref().unwrap().world_pos - stroke.world_center).length();
            da.total_cmp(&db)
        })
        .unwrap();
    assert!(
        flat.albedo[centre][0] > 0.6 && flat.albedo[centre][1] < 0.2,
        "{:?}",
        flat.albedo[centre]
    );
    let a = px(&maps.albedo, centre);
    assert!(
        a[0] > 200 && a[1] < 120 && a[2] < 100 && a[3] > 200,
        "{a:?}"
    );
    // ORM carries baked AO and the flattened roughness/metallic exactly (8-bit linear).
    let q = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    let orm = px(&maps.orm, centre);
    assert_eq!(
        orm,
        [
            q(bake.ao[centre]),
            q(flat.roughness[centre]),
            q(flat.metallic[centre]),
            255
        ]
    );
    assert!(
        flat.roughness[centre] < 0.45 && flat.metallic[centre] > 0.4,
        "{orm:?}"
    );
    let far = (centre / W) * W + 12;
    assert_eq!(paint.albedo[far][3], 0.);
    let base = px(&maps.albedo, far);
    assert!(
        base[0] < 140 && (i32::from(base[0]) - i32::from(base[2])).abs() < 20,
        "{base:?}"
    );

    // Wear contrast: the groove side is darker in both AO and albedo than the rim.
    let row = 8 * W;
    let (g, r) = (row + 13, row + 2);
    let (og, or) = (px(&maps.orm, g), px(&maps.orm, r));
    assert!(og[0] + 10 < or[0], "orm ao groove {og:?} rim {or:?}");
    let (ag, ar) = (px(&maps.albedo, g), px(&maps.albedo, r));
    let luma = |p: [u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
    assert!(luma(ag) + 15 < luma(ar), "albedo groove {ag:?} rim {ar:?}");
    assert!(og[1] > or[1], "cavity roughness groove {og:?} rim {or:?}");

    // Normal orientation: both mirrored islands encode the same +X/+Y-tilted normal.
    let expected = Vec3::new(f64::from(SLOPE), 0.25, 1.).normalize();
    for &i in &covered {
        let n = px(&maps.normal, i);
        assert_eq!(n[3], 255);
        let v = Vec3::new(
            f64::from(n[0]) - 127.5,
            f64::from(n[1]) - 127.5,
            f64::from(n[2]) - 127.5,
        );
        assert!(angle_deg(v, expected) < 2.0, "texel {i}: {n:?}");
        assert!(n[0] > 128 && n[1] > 128 && n[2] > 200);
    }
    println!(
        "covered=288 touched={touched} peak_deg={peak:.3} ao_groove={groove:.3} ao_rim={rim:.3}"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn mirrored_instance_reverses_winding_and_handedness() {
    let dir = scratch("mirror");
    let mesh = |tangents| {
        build_glb(
            &[low_mesh(tangents)],
            &[Node {
                name: "mirror",
                mesh: Some(0),
                children: vec![],
                xform: r#""scale":[-1,1,1]"#.into(),
            }],
            &["a", "b"],
        )
    };
    let mut frames = Vec::new();
    for tangents in [false, true] {
        let path = dir.join(format!("mirror_{tangents}.glb"));
        fs::write(&path, mesh(tangents)).unwrap();
        let import = load_glb_surface_from_path(&path, &GltfImportOptions::default()).unwrap();
        assert!(
            import
                .primitives
                .iter()
                .all(|p| p.mirrored && p.derived_tangents != tangents)
        );
        let s = &import.surface;
        for t in &s.triangles {
            let [a, b, c] = t.indices.map(|i| s.vertices[i]);
            let face = (b.pos - a.pos).cross(c.pos - a.pos);
            assert!(
                face.dot(a.normal) > 0.,
                "winding must follow the reflected normal"
            );
        }
        for (k, v) in s.vertices.iter().enumerate() {
            let left_src = k < 6;
            assert!(close(v.normal, Vec3::new(0., 0., 1.), 1e-9));
            let t = if left_src {
                Vec3::new(-1., 0., 0.)
            } else {
                Vec3::new(1., 0., 0.)
            };
            assert!(close(v.tangent, t, 1e-9), "{k}: {:?}", v.tangent);
            assert_eq!(v.bitangent_sign, if left_src { -1. } else { 1. });
        }
        // Rasterized bitangents follow +V, which stays world +Y after the reflection.
        let samples = s.rasterize_uv_samples(W, H, 64).unwrap();
        assert_eq!(samples.iter().flatten().count(), 288);
        for sample in samples.iter().flatten() {
            assert!(close(sample.bitangent, Vec3::new(0., 1., 0.), 1e-9));
        }
        frames.push(s.vertices.clone());
    }
    // Derived and supplied tangents agree after the reflection.
    assert_eq!(frames[0], frames[1]);
    fs::remove_dir_all(&dir).unwrap();
}

fn one_triangle(
    positions: [[f32; 3]; 3],
    normals: Option<[[f32; 3]; 3]>,
    uvs: Option<[[f32; 2]; 3]>,
) -> Vec<u8> {
    build_glb(
        &[vec![Prim {
            positions: positions.to_vec(),
            normals: normals.map(|n| n.to_vec()),
            uvs: uvs.map(|t| t.to_vec()),
            ..Prim::default()
        }]],
        &[Node {
            name: "tri",
            mesh: Some(0),
            children: vec![],
            xform: String::new(),
        }],
        &[],
    )
}

const TRI: [[f32; 3]; 3] = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]];
const TRI_UV: [[f32; 2]; 3] = [[0., 0.], [1., 0.], [0., 1.]];

#[test]
fn rejects_invalid_glb_inputs() {
    let dir = scratch("reject");
    let (low_path, _) = write_fixtures(&dir);
    let opts = GltfImportOptions::default();
    let load = |bytes: &[u8]| load_glb_surface_from_bytes(bytes, &opts);

    // The baseline triangle imports, so each rejection below is caused by its one defect.
    let ok = load(&one_triangle(TRI, None, Some(TRI_UV))).unwrap();
    assert_eq!(ok.surface.triangles[0].material_id, 1);
    assert_eq!(ok.primitives[0].material, None);

    // Missing TEXCOORD_0: without a selector the decoy node is imported too.
    assert_eq!(
        load_glb_surface_from_path(&low_path, &opts),
        Err(GltfImportError::MissingTexcoord {
            node: 1,
            mesh: 1,
            primitive: 0
        })
    );
    assert!(matches!(
        load(&one_triangle(TRI, None, None)),
        Err(GltfImportError::MissingTexcoord { .. })
    ));
    assert_eq!(
        load_glb_surface_from_path(&low_path, &select_node(7)),
        Err(GltfImportError::NoMatchingPrimitive)
    );

    // Non-finite positions and UVs stored in the binary chunk.
    let mut nan_pos = TRI;
    nan_pos[1][0] = f32::NAN;
    assert!(matches!(
        load(&one_triangle(nan_pos, None, Some(TRI_UV))),
        Err(GltfImportError::Gltf(_))
    ));
    let mut inf_uv = TRI_UV;
    inf_uv[2][1] = f32::INFINITY;
    assert!(matches!(
        load(&one_triangle(TRI, None, Some(inf_uv))),
        Err(GltfImportError::Gltf(_))
    ));
    // World transforms that are singular, or whose scale chain overflows f64, are refused.
    let scaled = |scales: &[&str]| {
        let nodes: Vec<Node> = scales
            .iter()
            .enumerate()
            .map(|(i, s)| Node {
                name: "chain",
                mesh: (i + 1 == scales.len()).then_some(0),
                children: if i + 1 == scales.len() {
                    vec![]
                } else {
                    vec![i + 1]
                },
                xform: format!(r#""scale":[{s},{s},{s}]"#),
            })
            .collect();
        build_glb(
            &[vec![Prim {
                positions: TRI.to_vec(),
                uvs: Some(TRI_UV.to_vec()),
                ..Prim::default()
            }]],
            &nodes,
            &[],
        )
    };
    // A 1e90 world scale is extreme but finite: positions scale, frames stay unit length.
    let big = load(&scaled(&["1e30", "1e30", "1e30"])).unwrap();
    for v in &big.surface.vertices {
        assert!(close(v.normal, Vec3::new(0., 0., 1.), 1e-9));
        assert!(close(v.tangent, Vec3::new(1., 0., 0.), 1e-9));
    }
    assert!((big.surface.vertices[1].pos.x / 1e90 - 1.).abs() < 1e-6);
    assert_eq!(
        load(&scaled(&["1e30", "1e30", "1e30", "1e30"])),
        Err(GltfImportError::DegenerateTransform { node: 3 })
    );
    assert_eq!(
        load(&scaled(&["1", "0"])),
        Err(GltfImportError::DegenerateTransform { node: 1 })
    );

    // Degenerate zero-normal primitives: collinear positions without NORMAL, or zero NORMAL.
    let collinear = [[0., 0., 0.], [1., 0., 0.], [2., 0., 0.]];
    assert_eq!(
        load(&one_triangle(collinear, None, Some(TRI_UV))),
        Err(GltfImportError::DegenerateNormal {
            node: 0,
            mesh: 0,
            primitive: 0
        })
    );
    assert_eq!(
        load(&one_triangle(
            TRI,
            Some([[0., 0., 1.], [0., 0., 0.], [0., 0., 1.]]),
            Some(TRI_UV)
        )),
        Err(GltfImportError::DegenerateNormal {
            node: 0,
            mesh: 0,
            primitive: 0
        })
    );

    // Vertex and triangle ceilings, measured on the selected low node (10 vertices, 4 triangles).
    let capped = |max_vertices, max_triangles| GltfImportOptions {
        max_vertices,
        max_triangles,
        ..select_node(0)
    };
    assert!(load_glb_surface_from_path(&low_path, &capped(10, 4)).is_ok());
    assert_eq!(
        load_glb_surface_from_path(&low_path, &capped(9, 4)),
        Err(GltfImportError::TooManyVertices { count: 10, max: 9 })
    );
    assert_eq!(
        load_glb_surface_from_path(&low_path, &capped(10, 3)),
        Err(GltfImportError::TooManyTriangles { count: 4, max: 3 })
    );

    // Byte ceiling on both entry points.
    let size = fs::metadata(&low_path).unwrap().len();
    let small = GltfImportOptions {
        max_file_bytes: size - 1,
        ..select_node(0)
    };
    assert_eq!(
        load_glb_surface_from_path(&low_path, &small),
        Err(GltfImportError::FileTooLarge {
            bytes: size,
            max: size - 1
        })
    );
    let bytes = fs::read(&low_path).unwrap();
    assert!(matches!(
        load_glb_surface_from_bytes(&bytes, &small),
        Err(GltfImportError::FileTooLarge { .. })
    ));

    // Bad GLB magic, both in memory and on disk.
    let mut bad = bytes.clone();
    bad[0] = b'x';
    assert_eq!(load(&bad), Err(GltfImportError::BadMagic));
    let bad_path = dir.join("bad_magic.glb");
    fs::write(&bad_path, &bad).unwrap();
    assert_eq!(
        load_glb_surface_from_path(&bad_path, &opts),
        Err(GltfImportError::BadMagic)
    );

    // Directories are not files.
    assert_eq!(
        load_glb_surface_from_path(&dir, &opts),
        Err(GltfImportError::NotAFile)
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_input_path() {
    let dir = scratch("symlink");
    let (low_path, _) = write_fixtures(&dir);
    let link = dir.join("link.glb");
    std::os::unix::fs::symlink(&low_path, &link).unwrap();
    assert!(load_glb_surface_from_path(&low_path, &select_node(0)).is_ok());
    assert_eq!(
        load_glb_surface_from_path(&link, &select_node(0)),
        Err(GltfImportError::Symlink)
    );
    fs::remove_dir_all(&dir).unwrap();
}
