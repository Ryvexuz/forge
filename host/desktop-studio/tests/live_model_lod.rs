//! W10-G: Real mesh to LOD chain bridge entry point and live model adapter tests.

use desktop_studio::dcc_lod_bridge;

#[path = "../src/live_adapters/model_lod.rs"]
mod model_lod;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use adaptive_geom::SourceMesh;
use asset_db::{AssetDb, sha256_hex};
use dcc_lod_bridge::{
    DCC_LOD_SCHEMA, DccBaseShape, DccLodBridgeError, DccLodBridgeSpec, DccLodLevel, DccMeshLodSpec,
    MIN_TRIANGLE_FLOOR, SculptSpec, build_lod_chain_from_mesh, run_dcc_lod_bridge,
    run_dcc_lod_bridge_from_mesh,
};
use foundation::json::{JsonValue, parse_json};
use model_lod::{
    build_lod_chain_for_model_scene, extract_from_model_scene, run_lod_bridge_for_model_scene,
    run_lod_bridge_for_scene, run_lod_bridge_for_sculpt_mesh, run_lod_bridge_for_source_mesh,
};
use procedural_geometry::asset::build_default_building_asset;
use procedural_geometry::config::ProceduralConfig;
use scene::format::SceneFile;
use scene::hierarchy::Node;
use scene::math::Vec3 as SceneVec3;
use scene::scene::{Mesh as SceneMesh, Scene};
use scene::transform::Transform;
use sculpt_model::config::SculptConfig;
use sculpt_model::mesh::SculptMesh;
use sculpt_model::model_scene::{Edit, ModelScene};

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path =
            std::env::temp_dir().join(format!("forge_w10g_live_model_lod_{label}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn load_model_configs() -> (ProceduralConfig, SculptConfig) {
    let proc_cfg = ProceduralConfig::from_bytes(include_bytes!(
        "../../../domains/model/procedural-geometry/broadsword.toml"
    ))
    .expect("load procedural config");
    let sculpt_cfg = SculptConfig::from_bytes(include_bytes!(
        "../../../domains/model/sculpting/broadsword.toml"
    ))
    .expect("load sculpt config");
    (proc_cfg, sculpt_cfg)
}

fn build_live_model_scene() -> ModelScene {
    let (proc_cfg, sculpt_cfg) = load_model_configs();
    let mut file = SceneFile::default();
    file.node_names.push("Building".into());
    file.scene.hierarchy.nodes.push(Node {
        parent: None,
        mesh: None,
        transform: Transform::default(),
    });
    let generator = build_default_building_asset(&proc_cfg).expect("build default building asset");
    ModelScene::new(file, 0, generator, &proc_cfg, &sculpt_cfg).expect("create model scene")
}

fn icosphere_mesh(subdiv: u32, radius: f64) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let ico = mesh_kernel::r#gen::icosphere(subdiv).expect("generate icosphere");
    let positions = ico
        .vertices
        .iter()
        .map(|p| [p[0] * radius, p[1] * radius, p[2] * radius])
        .collect();
    let triangles = ico
        .triangles
        .iter()
        .map(|t| [t[0] as u32, t[1] as u32, t[2] as u32])
        .collect();
    (positions, triangles)
}

fn assert_monotonic_closed_chain(levels: &[DccLodLevel]) {
    assert!(levels.len() >= 2, "expected at least LOD0 and LOD1");
    for (idx, level) in levels.iter().enumerate() {
        assert_eq!(level.lod, idx);
        let m = &level.metrics;
        assert!(m.watertight, "LOD{idx} must be watertight");
        assert!(m.manifold, "LOD{idx} must be manifold");
        assert_eq!(m.boundary_edges, 0, "LOD{idx} must have no boundary edges");
        assert_eq!(
            m.non_manifold_edges, 0,
            "LOD{idx} must have no non-manifold edges"
        );
        assert_eq!(
            m.degenerate_triangles, 0,
            "LOD{idx} must have no degenerate triangles"
        );
        assert!(m.volume > 0.0, "LOD{idx} must have positive volume");
        assert_eq!(level.positions.len(), m.vertex_count);
        assert_eq!(level.triangles.len(), m.triangle_count);
    }
    for pair in levels.windows(2) {
        let (prev, cur) = (&pair[0], &pair[1]);
        assert!(
            cur.metrics.triangle_count <= prev.metrics.triangle_count,
            "LOD{} triangles ({}) exceeded LOD{} triangles ({})",
            cur.lod,
            cur.metrics.triangle_count,
            prev.lod,
            prev.metrics.triangle_count
        );
    }
}

fn assert_rejected_no_side_effects(
    positions: &[[f64; 3]],
    triangles: &[[u32; 3]],
    spec: &DccMeshLodSpec,
    label: &str,
) -> DccLodBridgeError {
    let tmp = TempDir::new("reject");
    let mut db = AssetDb::new();
    let err = run_dcc_lod_bridge_from_mesh(spec, positions, triangles, tmp.path(), &mut db)
        .expect_err(label);
    assert_eq!(
        db.asset_count(),
        0,
        "{label}: rejected run must not publish"
    );
    assert_eq!(
        fs::read_dir(tmp.path()).expect("read temp dir").count(),
        0,
        "{label}: rejected run must not write files"
    );
    let mem_err = build_lod_chain_from_mesh(spec, positions, triangles)
        .expect_err(&format!("{label} (in-memory)"));
    assert_eq!(err, mem_err, "{label}: in-memory and bridge errors match");
    err
}

#[test]
fn live_model_scene_builds_monotonic_lod_chain_and_publishes_artifacts() {
    let mut model = build_live_model_scene();
    model.edit(Edit::Width(5.0)).expect("set width");
    model.edit(Edit::Floors(2)).expect("set floors");
    model.edit(Edit::Subdivide(1)).expect("subdivide 1");

    let extracted = extract_from_model_scene(&model).expect("extract live model mesh");
    // 2 floors * 6 quads * 6 triangles per quad after 1 subdivision = 144 triangles.
    assert_eq!(extracted.triangles.len(), 144);

    let tmp = TempDir::new("model-scene");
    let mut db = AssetDb::new();
    let spec = DccMeshLodSpec::new("live_building");
    let report = run_lod_bridge_for_model_scene(&model, &spec, tmp.path(), &mut db)
        .expect("run LOD bridge on live ModelScene");

    assert_eq!(report.schema, DCC_LOD_SCHEMA);
    assert_eq!(report.name, "live_building");
    assert_eq!(report.base.triangle_count, 144);
    assert_eq!(report.lods.len(), spec.lod_ratios.len() + 1);
    assert_monotonic_closed_chain(&report.lods);
    assert!(
        report.lods.last().expect("last lod").metrics.triangle_count
            < report.lods[0].metrics.triangle_count,
        "subdivided live model must actually reduce across LODs"
    );

    let mem_lods =
        build_lod_chain_for_model_scene(&model, &spec).expect("in-memory LOD chain for model");
    assert_eq!(mem_lods, report.lods);

    // Every artifact is written, matches its SHA-256, and is published in AssetDb.
    assert_eq!(db.asset_count(), report.artifacts.len());
    for a in &report.artifacts {
        let bytes = fs::read(&a.path).expect("artifact on disk");
        assert_eq!(bytes.len(), a.byte_len);
        assert_eq!(sha256_hex(&bytes), a.sha256);
        let rec = db.get_by_uri(&a.uri).expect("published in AssetDb");
        assert_eq!(rec.id, a.asset_id);
        assert_eq!(
            rec.metadata.get("source").map(String::as_str),
            Some("explicit_mesh")
        );
    }

    let manifest_text =
        fs::read_to_string(&report.artifact("manifest").expect("manifest").path).expect("read");
    let root = parse_json(&manifest_text).expect("parse manifest json");
    let base_shape = root
        .get("base_shape")
        .and_then(JsonValue::as_object)
        .expect("base_shape object");
    assert_eq!(
        base_shape.get("kind").and_then(JsonValue::as_str),
        Some("explicit_mesh")
    );
    assert_eq!(
        base_shape.get("triangles").and_then(JsonValue::as_i64),
        Some(144)
    );
}

#[test]
fn coarse_multi_component_model_scene_stays_monotonic_and_watertight() {
    // Default ModelScene is 3 stacked disjoint boxes = 36 triangles.
    let model = build_live_model_scene();
    let spec = DccMeshLodSpec::new("coarse_building");
    let tmp = TempDir::new("coarse");
    let mut db = AssetDb::new();
    let report = run_lod_bridge_for_model_scene(&model, &spec, tmp.path(), &mut db)
        .expect("coarse 3-box model succeeds cleanly");

    assert_eq!(report.base.triangle_count, 36);
    assert_monotonic_closed_chain(&report.lods);
    // 3 disjoint closed components can never drop below 3 * 4 = 12 triangles.
    for level in &report.lods {
        assert!(
            level.metrics.triangle_count >= 12,
            "LOD{} dropped below 3-component tetrahedron floor: {}",
            level.lod,
            level.metrics.triangle_count
        );
    }
}

#[test]
fn reflected_scene_transform_preserves_outward_winding_and_monotonic_lods() {
    let (pos_f64, tris) = icosphere_mesh(2, 1.5);
    let mut scene = Scene::default();
    scene.meshes.push(SceneMesh {
        positions: pos_f64
            .iter()
            .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
            .collect(),
        indices: tris.iter().flatten().copied().collect(),
    });
    let tf = Transform {
        translation: SceneVec3::new(2.0, -1.0, 0.5),
        scale: SceneVec3::new(-1.0, 1.0, 1.0),
        ..Transform::default()
    };
    scene.hierarchy.nodes.push(Node {
        parent: None,
        mesh: Some(0),
        transform: tf,
    });

    let tmp = TempDir::new("reflected");
    let mut db = AssetDb::new();
    let spec = DccMeshLodSpec::new("reflected_ico");
    let report = run_lod_bridge_for_scene(&scene, &spec, tmp.path(), &mut db)
        .expect("reflected scene builds valid outward-wound LOD chain");

    assert_eq!(report.base.triangle_count, 320);
    assert_monotonic_closed_chain(&report.lods);
    assert!(report.lods[1].metrics.triangle_count <= 160);
    assert!(report.lods[2].metrics.triangle_count <= 80);
    assert!(report.lods[3].metrics.triangle_count <= 40);
}

#[test]
fn sculpt_mesh_and_source_mesh_adapters_produce_deterministic_monotonic_lods() {
    let (_, sculpt_cfg) = load_model_configs();
    let (positions, tris_u32) = icosphere_mesh(2, 1.0);
    let tris_usize: Vec<[usize; 3]> = tris_u32
        .iter()
        .map(|t| [t[0] as usize, t[1] as usize, t[2] as usize])
        .collect();
    let masks = vec![1.0; positions.len()];
    let sculpt_mesh =
        SculptMesh::from_parts(positions.clone(), masks, tris_usize, &sculpt_cfg).expect("sculpt");
    let source_mesh = SourceMesh {
        positions: positions
            .iter()
            .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
            .collect(),
        normals: vec![[0.0, 1.0, 0.0]; positions.len()],
        colors: vec![[0.8, 0.8, 0.8]; positions.len()],
        indices: tris_u32,
        is_foliage: false,
    };

    let spec = DccMeshLodSpec::new("adapter_ico");
    let (t1, t2) = (TempDir::new("sculpt-a"), TempDir::new("sculpt-b"));
    let (mut db1, mut db2) = (AssetDb::new(), AssetDb::new());
    let r1 = run_lod_bridge_for_sculpt_mesh(&sculpt_mesh, &spec, t1.path(), &mut db1)
        .expect("sculpt mesh run 1");
    let r2 = run_lod_bridge_for_sculpt_mesh(&sculpt_mesh, &spec, t2.path(), &mut db2)
        .expect("sculpt mesh run 2");

    assert_monotonic_closed_chain(&r1.lods);
    assert_eq!(r1.lods, r2.lods);
    assert_eq!(r1.artifacts.len(), r2.artifacts.len());
    for (a, b) in r1.artifacts.iter().zip(&r2.artifacts) {
        assert_eq!(a.sha256, b.sha256);
        assert_eq!(
            fs::read(&a.path).expect("read a"),
            fs::read(&b.path).expect("read b")
        );
    }

    let t3 = TempDir::new("source");
    let mut db3 = AssetDb::new();
    let r3 = run_lod_bridge_for_source_mesh(&source_mesh, &spec, t3.path(), &mut db3)
        .expect("source mesh run");
    assert_monotonic_closed_chain(&r3.lods);
    assert_eq!(r3.base.triangle_count, 320);
}

#[test]
fn non_manifold_and_invalid_mesh_inputs_are_rejected_fail_closed() {
    let spec = DccMeshLodSpec::new("bad_mesh");
    let (base_pos, base_tris) = icosphere_mesh(1, 1.0);

    // 1. Non-manifold edge: attach an extra fin triangle sharing edge (a, b) of the first triangle.
    {
        let mut pos = base_pos.clone();
        let mut tris = base_tris.clone();
        let tip = pos.len() as u32;
        pos.push([0.0, 0.0, 3.0]);
        let [a, b, _] = tris[0];
        tris.push([a, b, tip]);
        let err = assert_rejected_no_side_effects(&pos, &tris, &spec, "non-manifold fin edge");
        assert!(
            matches!(err, DccLodBridgeError::Geometry(ref m) if m.contains("non-manifold")),
            "expected non-manifold error, got {err:?}"
        );
    }

    // 2. Duplicate triangle / inconsistent winding (directed edge used twice).
    {
        let mut tris = base_tris.clone();
        tris.push(tris[0]);
        let err = assert_rejected_no_side_effects(&base_pos, &tris, &spec, "duplicate triangle");
        assert!(
            matches!(err, DccLodBridgeError::Geometry(ref m) if m.contains("non-manifold")),
            "expected non-manifold error, got {err:?}"
        );
    }

    // 3. Non-manifold vertex (bowtie: two closed icospheres touching at vertex 0).
    {
        let mut pos = base_pos.clone();
        let mut tris = base_tris.clone();
        let offset = (pos.len() - 1) as u32;
        // Translate the second sphere so its vertex 0 coincides with sphere 1's vertex 0.
        let shared_p = base_pos[0];
        let shift = [shared_p[0] * 2.0, shared_p[1] * 2.0, shared_p[2] * 2.0];
        for &p in &base_pos[1..] {
            pos.push([
                p[0] - shared_p[0] + shift[0],
                p[1] - shared_p[1] + shift[1],
                p[2] - shared_p[2] + shift[2],
            ]);
        }
        let remap = |idx: u32| if idx == 0 { 0 } else { idx + offset };
        for &[a, b, c] in &base_tris {
            tris.push([remap(a), remap(b), remap(c)]);
        }
        let err = assert_rejected_no_side_effects(&pos, &tris, &spec, "non-manifold pinch vertex");
        assert!(
            matches!(err, DccLodBridgeError::Geometry(_)),
            "expected Geometry error for pinch vertex, got {err:?}"
        );
    }

    // 4. Open boundary mesh (remove one face from a closed sphere).
    {
        let tris = &base_tris[1..];
        let err = assert_rejected_no_side_effects(&base_pos, tris, &spec, "open boundary mesh");
        assert!(
            matches!(err, DccLodBridgeError::Geometry(ref m) if m.contains("boundary")),
            "expected boundary error, got {err:?}"
        );
    }

    // 5. Out-of-range vertex index.
    {
        let mut tris = base_tris.clone();
        tris[0][2] = base_pos.len() as u32 + 5;
        let err = assert_rejected_no_side_effects(&base_pos, &tris, &spec, "out-of-range index");
        assert!(
            matches!(err, DccLodBridgeError::Geometry(ref m) if m.contains("out-of-range")),
            "expected out-of-range error, got {err:?}"
        );
    }

    // 6. Duplicate vertex index in a triangle.
    {
        let mut tris = base_tris.clone();
        tris[0] = [tris[0][0], tris[0][0], tris[0][2]];
        let err = assert_rejected_no_side_effects(&base_pos, &tris, &spec, "repeated vertex index");
        assert!(
            matches!(err, DccLodBridgeError::Geometry(ref m) if m.contains("duplicate")),
            "expected duplicate index error, got {err:?}"
        );
    }

    // 7. Non-finite coordinates (NaN and Infinity).
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut pos = base_pos.clone();
        pos[0][1] = bad;
        let err = assert_rejected_no_side_effects(&pos, &base_tris, &spec, "non-finite coord");
        assert!(
            matches!(err, DccLodBridgeError::Geometry(ref m) if m.contains("non-finite")),
            "expected non-finite error, got {err:?}"
        );
    }

    // 8. Degenerate zero-area triangle (collapse two distinct vertices to identical coordinates).
    {
        let mut pos = base_pos.clone();
        let [a, b, _] = base_tris[0];
        pos[b as usize] = pos[a as usize];
        let err = assert_rejected_no_side_effects(&pos, &base_tris, &spec, "degenerate triangle");
        assert!(
            matches!(err, DccLodBridgeError::Geometry(ref m) if m.contains("degenerate")),
            "expected degenerate triangle error, got {err:?}"
        );
    }

    // 9. Inverted winding (negative volume).
    {
        let flipped: Vec<[u32; 3]> = base_tris.iter().map(|&[a, b, c]| [a, c, b]).collect();
        let err = assert_rejected_no_side_effects(&base_pos, &flipped, &spec, "inverted winding");
        assert!(
            matches!(err, DccLodBridgeError::Geometry(ref m) if m.contains("volume")),
            "expected negative volume error, got {err:?}"
        );
    }

    // 10. Unreferenced / orphan vertex.
    {
        let mut pos = base_pos.clone();
        pos.push([10.0, 10.0, 10.0]);
        let err = assert_rejected_no_side_effects(&pos, &base_tris, &spec, "unreferenced vertex");
        assert!(
            matches!(err, DccLodBridgeError::Geometry(ref m) if m.contains("unreferenced")),
            "expected unreferenced vertex error, got {err:?}"
        );
    }

    // 11. Empty positions or empty triangles.
    assert!(matches!(
        assert_rejected_no_side_effects(&[], &base_tris, &spec, "empty positions"),
        DccLodBridgeError::Geometry(_)
    ));
    assert!(matches!(
        assert_rejected_no_side_effects(&base_pos, &[], &spec, "empty triangles"),
        DccLodBridgeError::Geometry(_)
    ));

    // 12. Triangle budget exceeded and below min_triangles.
    let tight_budget = DccMeshLodSpec {
        max_triangles: 40,
        ..DccMeshLodSpec::new("tight_budget")
    };
    assert!(matches!(
        assert_rejected_no_side_effects(&base_pos, &base_tris, &tight_budget, "over budget"),
        DccLodBridgeError::TriangleBudget {
            requested: 80,
            budget: 40
        }
    ));
    let high_floor = DccMeshLodSpec {
        min_triangles: 100,
        ..DccMeshLodSpec::new("high_floor")
    };
    assert!(matches!(
        assert_rejected_no_side_effects(&base_pos, &base_tris, &high_floor, "below floor"),
        DccLodBridgeError::Geometry(_)
    ));
}

#[test]
fn overflowing_nan_or_infinite_volume_is_rejected_fail_closed() {
    let spec = DccMeshLodSpec::new("huge_mesh");
    let (base_pos, base_tris) = icosphere_mesh(1, 1.0);

    // Every coordinate and edge length stays finite, but the signed volume overflows:
    // at 4.5e102 each term is finite and their sum is +inf, while at 1e105 single terms
    // overflow to both signs and give NaN. Both pass a bare `volume <= 0.0` check.
    for (scale, expected) in [
        (4.5e102, "non-finite volume inf"),
        (1e105, "non-finite volume NaN"),
    ] {
        let pos: Vec<[f64; 3]> = base_pos
            .iter()
            .map(|p| [p[0] * scale, p[1] * scale, p[2] * scale])
            .collect();
        assert!(pos.iter().flatten().all(|c| c.is_finite()));
        let err = assert_rejected_no_side_effects(&pos, &base_tris, &spec, expected);
        assert!(
            matches!(err, DccLodBridgeError::Geometry(ref m) if m.contains(expected)),
            "expected {expected} error, got {err:?}"
        );
    }
}

#[test]
fn scene_adapter_rejects_missing_mesh_bad_indices_and_singular_transform() {
    let spec = DccMeshLodSpec::new("bad_scene");
    let tmp = TempDir::new("bad-scene");
    let mut db = AssetDb::new();

    // Empty scene (no mesh-bearing node).
    let empty_scene = Scene::default();
    assert!(run_lod_bridge_for_scene(&empty_scene, &spec, tmp.path(), &mut db).is_err());

    // Node referencing missing mesh index.
    let mut missing_mesh = Scene::default();
    missing_mesh.hierarchy.nodes.push(Node {
        parent: None,
        mesh: Some(3),
        transform: Transform::default(),
    });
    assert!(run_lod_bridge_for_scene(&missing_mesh, &spec, tmp.path(), &mut db).is_err());

    // Non-multiple-of-3 index buffer.
    let mut odd_indices = Scene::default();
    odd_indices.meshes.push(SceneMesh {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![0, 1, 2, 0],
    });
    odd_indices.hierarchy.nodes.push(Node {
        parent: None,
        mesh: Some(0),
        transform: Transform::default(),
    });
    assert!(run_lod_bridge_for_scene(&odd_indices, &spec, tmp.path(), &mut db).is_err());

    // Singular (zero-scale) transform.
    let (pos_f64, tris) = icosphere_mesh(1, 1.0);
    let mut singular = Scene::default();
    singular.meshes.push(SceneMesh {
        positions: pos_f64
            .iter()
            .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
            .collect(),
        indices: tris.iter().flatten().copied().collect(),
    });
    let bad_tf = Transform {
        scale: SceneVec3::new(1.0, 0.0, 1.0),
        ..Transform::default()
    };
    singular.hierarchy.nodes.push(Node {
        parent: None,
        mesh: Some(0),
        transform: bad_tf,
    });
    assert!(run_lod_bridge_for_scene(&singular, &spec, tmp.path(), &mut db).is_err());

    assert_eq!(db.asset_count(), 0);
    assert_eq!(fs::read_dir(tmp.path()).expect("read dir").count(), 0);
}

#[test]
fn real_mesh_runs_are_deterministic_byte_for_byte() {
    let mut model = build_live_model_scene();
    model.edit(Edit::Floors(1)).expect("1 floor");
    model.edit(Edit::Subdivide(2)).expect("subdivide 2");

    let spec = DccMeshLodSpec::new("det_live_model");
    let (d1, d2) = (TempDir::new("det-a"), TempDir::new("det-b"));
    let (mut db1, mut db2) = (AssetDb::new(), AssetDb::new());

    let r1 = run_lod_bridge_for_model_scene(&model, &spec, d1.path(), &mut db1).expect("run 1");
    let r2 = run_lod_bridge_for_model_scene(&model, &spec, d2.path(), &mut db2).expect("run 2");

    assert_eq!(r1.base, r2.base);
    assert_eq!(r1.sculpt, r2.sculpt);
    assert_eq!(r1.lods, r2.lods);
    assert_eq!(r1.artifacts.len(), r2.artifacts.len());
    for (a, b) in r1.artifacts.iter().zip(&r2.artifacts) {
        assert_eq!(a.role, b.role);
        assert_eq!(a.sha256, b.sha256);
        assert_eq!(a.byte_len, b.byte_len);
        assert_eq!(
            fs::read(&a.path).expect("read a"),
            fs::read(&b.path).expect("read b")
        );
    }
}

#[test]
fn existing_procedural_bridge_demo_artifacts_are_unchanged_and_byte_identical() {
    // DccBaseShape must remain Copy.
    fn assert_copy<T: Copy>() {}
    assert_copy::<DccBaseShape>();

    let box_spec = DccLodBridgeSpec::new("crate_hero");
    let ico_spec = DccLodBridgeSpec {
        base: DccBaseShape::Icosphere { radius: 1.25 },
        subdivision_level: 3,
        sculpt: SculptSpec {
            amplitude: 0.1,
            frequency: 5.0,
            seed: 42,
        },
        lod_ratios: vec![0.6, 0.3, 0.15, 0.08],
        ..DccLodBridgeSpec::new("rock_sculpt")
    };

    for (spec, expected_tris, expected_source) in [
        (&box_spec, vec![768, 384, 192, 96], "subdivided_box"),
        (&ico_spec, vec![1280, 768, 384, 192, 102], "icosphere"),
    ] {
        let (d1, d2) = (TempDir::new("demo-a"), TempDir::new("demo-b"));
        let (mut db1, mut db2) = (AssetDb::new(), AssetDb::new());

        let r1 = run_dcc_lod_bridge(spec, d1.path(), &mut db1).expect("demo run 1");
        let r2 = run_dcc_lod_bridge(spec, d2.path(), &mut db2).expect("demo run 2");

        let actual_tris: Vec<usize> = r1.lods.iter().map(|l| l.metrics.triangle_count).collect();
        assert_eq!(actual_tris, expected_tris);
        assert_eq!(r1.lods, r2.lods);
        assert_eq!(r1.base, r2.base);
        assert_eq!(r1.sculpt, r2.sculpt);

        let roles: BTreeSet<&str> = r1.artifacts.iter().map(|a| a.role.as_str()).collect();
        assert!(roles.contains("base_mesh"));
        assert!(roles.contains("metrics_csv"));
        assert!(roles.contains("preview_png"));
        assert!(roles.contains("manifest"));

        for (a, b) in r1.artifacts.iter().zip(&r2.artifacts) {
            assert_eq!(a.sha256, b.sha256);
            assert_eq!(
                fs::read(&a.path).expect("read demo a"),
                fs::read(&b.path).expect("read demo b")
            );
            let rec = db1.get_by_uri(&a.uri).expect("asset published");
            assert_eq!(
                rec.metadata.get("source").map(String::as_str),
                Some(expected_source)
            );
        }
    }

    // DccMeshLodSpec::from_bridge_spec preserves LOD/budget/preview configuration cleanly.
    let adapted = DccMeshLodSpec::from_bridge_spec(&box_spec);
    assert_eq!(adapted.name, box_spec.name);
    assert_eq!(adapted.lod_ratios, box_spec.lod_ratios);
    assert_eq!(adapted.max_triangles, box_spec.max_triangles);
    assert_eq!(adapted.min_triangles, box_spec.min_triangles);
    assert!(adapted.min_triangles >= MIN_TRIANGLE_FLOOR);
}
