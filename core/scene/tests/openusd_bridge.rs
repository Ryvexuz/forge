use foundation::native::{NativeLib, resolve_from_manifest_or_cwd};
use scene::hierarchy::Node;
use scene::math::{Quat, Vec3};
use scene::openusd_bridge::{
    export_scene, load_stage, package_usdz, sample_world_transforms_at, OpenUsdError, UsdChannel,
    UsdInterpolation, UsdLoadOptions, UsdMaterial, UsdMesh, UsdPreviewSurfaceData, UsdPrimInfo,
    UsdSceneSnapshot, UsdSkeletonData, UsdSkinnedMeshBinding,
};
use scene::scene::{Mesh, Scene};
use scene::transform::Transform;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

fn assert_send_sync<T: Send + Sync>() {}

fn temp_test_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "broadsword_scene_{prefix}_{}_{}",
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn mat_max_abs_diff(a: &[[f64; 4]; 4], b: &[[f64; 4]; 4]) -> f64 {
    let mut max_diff = 0.0_f64;
    for r in 0..4 {
        for c in 0..4 {
            let d = (a[r][c] - b[r][c]).abs();
            if d > max_diff {
                max_diff = d;
            }
        }
    }
    max_diff
}

#[test]
fn snapshot_types_are_send_and_sync() {
    assert_send_sync::<UsdSceneSnapshot>();
    assert_send_sync::<UsdLoadOptions>();
    assert_send_sync::<UsdPrimInfo>();
    assert_send_sync::<UsdMesh>();
    assert_send_sync::<UsdMaterial>();
    assert_send_sync::<UsdPreviewSurfaceData>();
    assert_send_sync::<UsdSkeletonData>();
    assert_send_sync::<UsdSkinnedMeshBinding>();
    assert_send_sync::<OpenUsdError>();
}

#[test]
fn kitchen_set_and_instanced_full_composition() {
    let fixtures_dir = resolve_from_manifest_or_cwd(
        NativeLib::UsdFixtures,
        Some(env!("CARGO_MANIFEST_DIR")),
    )
    .expect("resolve openusd-fixtures");
    let kitchen_path = fixtures_dir.join("Kitchen_set.usd");
    let instanced_path = fixtures_dir.join("Kitchen_set_instanced.usd");
    assert!(kitchen_path.is_file(), "missing {}", kitchen_path.display());
    assert!(
        instanced_path.is_file(),
        "missing {}",
        instanced_path.display()
    );

    let opts = UsdLoadOptions::default();

    let t0 = Instant::now();
    let snap = load_stage(&kitchen_path, &opts).expect("load Kitchen_set.usd");
    let kitchen_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let snap_inst = load_stage(&instanced_path, &opts).expect("load Kitchen_set_instanced.usd");
    let inst_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let vis_meshes = snap.meshes.iter().filter(|m| m.visible).count();
    let vis_meshes_inst = snap_inst.meshes.iter().filter(|m| m.visible).count();

    println!(
        "[Kitchen_set.usd] time={kitchen_ms:.2}ms prims={} meshes={} (visible={vis_meshes}) verts={} faces={} tris={} comp_errors={}",
        snap.prims.len(),
        snap.meshes.len(),
        snap.total_vertex_count(),
        snap.total_face_count(),
        snap.total_triangle_count(),
        snap.composition_errors.len()
    );
    println!(
        "[Kitchen_set_instanced.usd] time={inst_ms:.2}ms prims={} meshes={} (visible={vis_meshes_inst}) verts={} faces={} tris={} comp_errors={}",
        snap_inst.prims.len(),
        snap_inst.meshes.len(),
        snap_inst.total_vertex_count(),
        snap_inst.total_face_count(),
        snap_inst.total_triangle_count(),
        snap_inst.composition_errors.len()
    );

    // Exact Pixar pxr.Usd 26.11 baseline counts for Kitchen_set.usd / Kitchen_set_instanced.usd:
    assert_eq!(snap.composition_errors, Vec::<String>::new());
    assert_eq!(snap.prims.len(), 2742);
    assert_eq!(snap.meshes.len(), 1788);
    assert_eq!(vis_meshes, 1788);
    assert_eq!(snap.total_vertex_count(), 272_793);
    assert_eq!(snap.total_face_count(), 275_656);
    assert_eq!(snap.total_triangle_count(), 536_949);

    assert_eq!(snap_inst.composition_errors, Vec::<String>::new());
    assert_eq!(snap_inst.prims.len(), 2742);
    assert_eq!(snap_inst.meshes.len(), 1788);
    assert_eq!(vis_meshes_inst, 1788);
    assert_eq!(snap_inst.total_vertex_count(), 272_793);
    assert_eq!(snap_inst.total_face_count(), 275_656);
    assert_eq!(snap_inst.total_triangle_count(), 536_949);

    // Also verify default non-proxy traversal on instanced stage stops at instance roots
    let snap_no_proxies = load_stage(
        &instanced_path,
        &UsdLoadOptions {
            traverse_instance_proxies: false,
            ..Default::default()
        },
    )
    .expect("load instanced without proxies");
    assert_eq!(snap_no_proxies.prims.len(), 452);
    assert_eq!(snap_no_proxies.meshes.len(), 0);

    if let Ok(eval_dir) = std::env::var("FORGE_USD_EVAL_OUT")
        .or_else(|_| std::env::var("BROADSWORD_USD_EVAL_OUT"))
    {
        let out_dir = PathBuf::from(eval_dir);
        fs::create_dir_all(&out_dir).expect("create eval dir");
        dump_snapshot_json(&snap, kitchen_ms, &out_dir.join("kitchen_rust.json"));
        dump_snapshot_json(&snap_inst, inst_ms, &out_dir.join("kitchen_inst_rust.json"));
    }
}

fn original_stage_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("original_stage")
}

#[test]
fn original_atelier_stage_and_instanced_full_composition() {
    let stage_dir = original_stage_dir();
    let stage_path = stage_dir.join("atelier_stage.usda");
    let instanced_path = stage_dir.join("atelier_stage_instanced.usda");
    assert!(stage_path.is_file(), "missing {}", stage_path.display());
    assert!(
        instanced_path.is_file(),
        "missing {}",
        instanced_path.display()
    );

    let opts = UsdLoadOptions::default();

    let t0 = Instant::now();
    let snap = load_stage(&stage_path, &opts).expect("load atelier_stage.usda");
    let stage_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let snap_inst = load_stage(&instanced_path, &opts).expect("load atelier_stage_instanced.usda");
    let inst_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let vis_meshes = snap.meshes.iter().filter(|m| m.visible).count();
    let vis_meshes_inst = snap_inst.meshes.iter().filter(|m| m.visible).count();

    println!(
        "[atelier_stage.usda] time={stage_ms:.2}ms prims={} meshes={} (visible={vis_meshes}) verts={} faces={} tris={} mats={} comp_errors={}",
        snap.prims.len(),
        snap.meshes.len(),
        snap.total_vertex_count(),
        snap.total_face_count(),
        snap.total_triangle_count(),
        snap.materials.len(),
        snap.composition_errors.len()
    );
    println!(
        "[atelier_stage_instanced.usda] time={inst_ms:.2}ms prims={} meshes={} (visible={vis_meshes_inst}) verts={} faces={} tris={} mats={} comp_errors={}",
        snap_inst.prims.len(),
        snap_inst.meshes.len(),
        snap_inst.total_vertex_count(),
        snap_inst.total_face_count(),
        snap_inst.total_triangle_count(),
        snap_inst.materials.len(),
        snap_inst.composition_errors.len()
    );

    // Exact deterministic counts from generate_original_stage.py:
    assert_eq!(snap.composition_errors, Vec::<String>::new());
    assert_eq!(snap.prims.len(), 5372);
    assert_eq!(snap.meshes.len(), 2188);
    assert!(snap.meshes.len() >= 1788);
    assert_eq!(vis_meshes, 2188);
    assert_eq!(snap.total_vertex_count(), 102_154);
    assert_eq!(snap.total_face_count(), 46_402);
    assert_eq!(snap.total_triangle_count(), 98_124);
    assert_eq!(snap.materials.len(), 1248);

    assert_eq!(snap_inst.composition_errors, Vec::<String>::new());
    assert_eq!(snap_inst.prims.len(), 5372);
    assert_eq!(snap_inst.meshes.len(), 2188);
    assert_eq!(vis_meshes_inst, 2188);
    assert_eq!(snap_inst.total_vertex_count(), 102_154);
    assert_eq!(snap_inst.total_face_count(), 46_402);
    assert_eq!(snap_inst.total_triangle_count(), 98_124);
    assert_eq!(snap_inst.materials.len(), 1248);

    // Verify prim paths and world transforms match between uninstanced and instanced stages.
    let mut max_diff = 0.0_f64;
    for (p, pi) in snap.prims.iter().zip(snap_inst.prims.iter()) {
        assert_eq!(p.path, pi.path);
        max_diff = max_diff.max(mat_max_abs_diff(
            &p.world_transform_f64,
            &pi.world_transform_f64,
        ));
    }
    assert!(
        max_diff <= 1e-12,
        "instanced vs uninstanced transform drift {max_diff:e} > 1e-12"
    );

    // Verify material bindings match on every mesh across both stages.
    for (m, mi) in snap.meshes.iter().zip(snap_inst.meshes.iter()) {
        assert_eq!(m.path, mi.path);
        assert_eq!(
            m.material_path, mi.material_path,
            "material binding mismatch at {}",
            m.path
        );
        let bound = m
            .material_path
            .as_deref()
            .unwrap_or_else(|| panic!("expected material binding on {}", m.path));
        assert!(
            bound.starts_with("/Atelier/Materials/") || bound.contains("/Looks/"),
            "unexpected material path {bound} on {}",
            m.path
        );
    }

    // Verify sublayer overrides (variants, transforms, and inherited/variant material bindings).
    for s in [&snap, &snap_inst] {
        assert!(
            s.mesh("/Atelier/Furnishings/Bay_01/Workbench_01/SteelOverlay")
                .is_some(),
            "overrides.usda must switch Workbench_01 to HeavyDuty variant"
        );
        assert!(
            s.mesh("/Atelier/Furnishings/StorageAisles/StorageRack_04/CrateA0")
                .is_some(),
            "overrides.usda must switch StorageRack_04 to Loaded variant"
        );
        assert!(
            s.mesh("/Atelier/Architecture/WallsNorth/Wall_01/GlassPane")
                .is_some(),
            "overrides.usda must switch Wall_01 to Windowed variant"
        );
        assert!(
            s.mesh("/Atelier/Furnishings/PartsBench/PartsTray_15/HexNut0")
                .is_some(),
            "overrides.usda must switch PartsTray_15 to Fasteners variant"
        );

        let wb1 = s
            .prim("/Atelier/Furnishings/Bay_01/Workbench_01")
            .expect("Workbench_01");
        assert!((wb1.world_transform_f64[0][3] - (-7.65)).abs() < 1e-9);
        assert!((wb1.world_transform_f64[2][3] - (-4.15)).abs() < 1e-9);

        let plinth1_pedestal = s
            .mesh("/Atelier/Furnishings/ShowcaseGallery/DisplayPlinth_01/Pedestal")
            .expect("DisplayPlinth_01/Pedestal");
        assert_eq!(
            plinth1_pedestal.material_path.as_deref(),
            Some("/Atelier/Materials/OiledOak")
        );
        let plinth2_pedestal = s
            .mesh("/Atelier/Furnishings/ShowcaseGallery/DisplayPlinth_02/Pedestal")
            .expect("DisplayPlinth_02/Pedestal");
        assert_eq!(
            plinth2_pedestal.material_path.as_deref(),
            Some("/Atelier/Furnishings/ShowcaseGallery/DisplayPlinth_02/Looks/SlateStone")
        );

        let tile1 = s
            .mesh("/Atelier/Architecture/FloorGrid/Tile_01/Slab")
            .expect("Tile_01/Slab");
        assert_eq!(
            tile1.material_path.as_deref(),
            Some("/Atelier/Architecture/FloorGrid/Tile_01/Looks/SlateStone")
        );
        let tile2 = s
            .mesh("/Atelier/Architecture/FloorGrid/Tile_02/Slab")
            .expect("Tile_02/Slab");
        assert_eq!(
            tile2.material_path.as_deref(),
            Some("/Atelier/Architecture/FloorGrid/Tile_02/Looks/ConcreteFloor")
        );
    }

    // Also verify default non-proxy traversal on instanced stage stops at instance roots.
    let snap_no_proxies = load_stage(
        &instanced_path,
        &UsdLoadOptions {
            traverse_instance_proxies: false,
            ..Default::default()
        },
    )
    .expect("load instanced atelier without proxies");
    assert_eq!(snap_no_proxies.prims.len(), 348);
    assert_eq!(snap_no_proxies.meshes.len(), 0);
}

#[test]
fn original_atelier_stage_missing_reference_reports_composition_error() {
    let missing_ref_path = original_stage_dir().join("atelier_stage_missing_ref.usda");
    assert!(
        missing_ref_path.is_file(),
        "missing {}",
        missing_ref_path.display()
    );

    let snap = load_stage(&missing_ref_path, &UsdLoadOptions::default())
        .expect("load atelier_stage_missing_ref.usda");

    assert_eq!(snap.prims.len(), 5373);
    assert_eq!(snap.meshes.len(), 2188);
    assert_eq!(snap.total_vertex_count(), 102_154);
    assert_eq!(snap.total_face_count(), 46_402);
    assert_eq!(snap.total_triangle_count(), 98_124);
    assert!(
        snap.prim("/Atelier/MissingReferenceProbe").is_some(),
        "missing reference probe prim should still compose as an empty Xform"
    );
    assert!(
        !snap.composition_errors.is_empty(),
        "deliberately missing reference must record at least one composition error"
    );
    assert!(
        snap.composition_errors
            .iter()
            .any(|err| err.contains("deliberately_missing_asset.usda")),
        "composition errors should mention missing asset, got: {:?}",
        snap.composition_errors
    );
}

fn dump_snapshot_json(snap: &UsdSceneSnapshot, load_ms: f64, out_path: &Path) {
    let mut s = String::with_capacity(512 * 1024);
    writeln!(s, "{{").unwrap();
    writeln!(s, "  \"load_ms\": {load_ms:.4},").unwrap();
    writeln!(s, "  \"prim_count\": {},", snap.prims.len()).unwrap();
    writeln!(s, "  \"mesh_count\": {},", snap.meshes.len()).unwrap();
    writeln!(s, "  \"vertex_count\": {},", snap.total_vertex_count()).unwrap();
    writeln!(s, "  \"face_count\": {},", snap.total_face_count()).unwrap();
    writeln!(s, "  \"triangle_count\": {},", snap.total_triangle_count()).unwrap();
    writeln!(s, "  \"composition_error_count\": {},", snap.composition_errors.len()).unwrap();
    writeln!(s, "  \"prims\": {{").unwrap();
    for (idx, p) in snap.prims.iter().enumerate() {
        let comma = if idx + 1 < snap.prims.len() { "," } else { "" };
        let m = &p.world_transform_f64;
        writeln!(
            s,
            "    \"{}\": [[{:.12},{:.12},{:.12},{:.12}],[{:.12},{:.12},{:.12},{:.12}],[{:.12},{:.12},{:.12},{:.12}],[{:.12},{:.12},{:.12},{:.12}]]{comma}",
            p.path,
            m[0][0], m[0][1], m[0][2], m[0][3],
            m[1][0], m[1][1], m[1][2], m[1][3],
            m[2][0], m[2][1], m[2][2], m[2][3],
            m[3][0], m[3][1], m[3][2], m[3][3]
        )
        .unwrap();
    }
    writeln!(s, "  }}").unwrap();
    writeln!(s, "}}").unwrap();
    fs::write(out_path, s).expect("write snapshot json");
}

#[test]
fn complex_composition_triangulation_shade_timesamples_skel_and_usdz() {
    let dir = temp_test_dir("complex");

    // 1) Binary .usdc base sublayer with a concave L-shaped polygon + quad + UVs + normals
    let mut base_scene = Scene::default();
    base_scene.hierarchy.nodes.push(Node {
        parent: None,
        mesh: Some(0),
        transform: Transform {
            translation: Vec3::new(1.0, 2.0, 3.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::new(1.0, 1.0, 1.0),
        },
    });
    base_scene.meshes.push(Mesh {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![0, 1, 2],
    });
    let base_usdc = dir.join("base_layer.usdc");
    export_scene(&base_scene, &base_usdc).expect("export base_layer.usdc");

    // 2) Referenced .usdc asset
    let mut ref_scene = Scene::default();
    ref_scene.hierarchy.nodes.push(Node {
        parent: None,
        mesh: Some(0),
        transform: Transform::default(),
    });
    ref_scene.meshes.push(Mesh {
        positions: vec![[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
        indices: vec![0, 1, 2],
    });
    let ref_usdc = dir.join("ref_asset.usdc");
    export_scene(&ref_scene, &ref_usdc).expect("export ref_asset.usdc");

    // 3) Payload .usda layer
    let payload_usda = dir.join("payload_asset.usda");
    fs::write(
        &payload_usda,
        r#"#usda 1.0
(
    defaultPrim = "PayloadGroup"
)

def Xform "PayloadGroup"
{
    def Mesh "ConcaveL"
    {
        int[] faceVertexCounts = [6]
        int[] faceVertexIndices = [0, 1, 2, 3, 4, 5]
        point3f[] points = [(0, 0, 0), (2, 0, 0), (2, 1, 0), (1, 1, 0), (1, 2, 0), (0, 2, 0)]
        normal3f[] normals = [(0, 0, 1), (0, 0, 1), (0, 0, 1), (0, 0, 1), (0, 0, 1), (0, 0, 1)] (
            interpolation = "vertex"
        )
        texCoord2f[] primvars:st = [(0, 0), (1, 0), (1, 0.5), (0.5, 0.5), (0.5, 1), (0, 1)] (
            interpolation = "faceVarying"
        )
        int[] primvars:st:indices = [0, 1, 2, 3, 4, 5]
    }
}
"#,
    )
    .expect("write payload_asset.usda");

    // 4) Texture placeholder referenced by UsdUVTexture
    let tex_path = dir.join("albedo.png");
    fs::write(&tex_path, b"PNG_PLACEHOLDER").expect("write albedo.png");

    // 5) Root .usda combining subLayers, reference, payload, variantSet, timeSamples, UsdShade, UsdSkel
    let root_usda = dir.join("root.usda");
    fs::write(
        &root_usda,
        r#"#usda 1.0
(
    defaultPrim = "World"
    upAxis = "Y"
    metersPerUnit = 1
    startTimeCode = 0
    endTimeCode = 24
    timeCodesPerSecond = 24
    subLayers = [
        @./base_layer.usdc@
    ]
)

def Xform "World" (
    prepend variantSets = "modelingVariant"
    variants = {
        string modelingVariant = "Textured"
    }
)
{
    double3 xformOp:translate.timeSamples = {
        0: (0, 0, 0),
        24: (24, 0, 0),
    }
    float3 xformOp:rotateXYZ.timeSamples = {
        0: (0, 0, 0),
        24: (0, 90, 0),
    }
    uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]

    def Material "PbrMat"
    {
        token outputs:surface.connect = </World/PbrMat/Preview.outputs:surface>

        def Shader "Preview"
        {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor.connect = </World/PbrMat/AlbedoTex.outputs:rgb>
            float inputs:metallic = 0.85
            float inputs:roughness = 0.25
            token outputs:surface
        }

        def Shader "AlbedoTex"
        {
            uniform token info:id = "UsdUVTexture"
            asset inputs:file = @./albedo.png@
            float3 outputs:rgb
        }
    }

    def Xform "RefProp" (
        prepend references = @./ref_asset.usdc@</n0>
    )
    {
        double3 xformOp:translate = (10, 5, -2)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }

    def Xform "PayloadProp" (
        prepend payload = @./payload_asset.usda@</PayloadGroup>
    )
    {
    }

    def SkelRoot "Hero"
    {
        def Skeleton "Rig" (
            prepend apiSchemas = ["SkelBindingAPI"]
        )
        {
            uniform token[] joints = ["Root", "Root/Spine"]
            uniform matrix4d[] bindTransforms = [
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) ),
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 1, 0, 1) )
            ]
            uniform matrix4d[] restTransforms = [
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) ),
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 1, 0, 1) )
            ]
            rel skel:animationSource = </World/Hero/Anim>
        }

        def SkelAnimation "Anim"
        {
            uniform token[] joints = ["Root", "Root/Spine"]
            float3[] translations.timeSamples = {
                0: [(0, 0, 0), (0, 1, 0)],
                24: [(0, 0, 0), (0, 2, 0)],
            }
            quatf[] rotations = [(1, 0, 0, 0), (1, 0, 0, 0)]
            half3[] scales = [(1, 1, 1), (1, 1, 1)]
        }

        def Mesh "SkinnedQuad" (
            prepend apiSchemas = ["SkelBindingAPI", "MaterialBindingAPI"]
        )
        {
            int[] faceVertexCounts = [4]
            int[] faceVertexIndices = [0, 1, 2, 3]
            point3f[] points = [(-1, 0, 0), (1, 0, 0), (1, 2, 0), (-1, 2, 0)]
            int[] primvars:skel:jointIndices = [0, 0, 1, 1] (
                elementSize = 1
                interpolation = "vertex"
            )
            float[] primvars:skel:jointWeights = [1, 1, 1, 1] (
                elementSize = 1
                interpolation = "vertex"
            )
            rel skel:skeleton = </World/Hero/Rig>
            rel material:binding = </World/PbrMat>
        }
    }

    variantSet "modelingVariant" = {
        "Textured" {
            over "PayloadProp" {
                over "ConcaveL" (
                    prepend apiSchemas = ["MaterialBindingAPI"]
                ) {
                    rel material:binding = </World/PbrMat>
                }
            }
        }
        "Untextured" {
            over "PayloadProp" {
                over "ConcaveL" {
                    bool doubleSided = 1
                }
            }
        }
    }
}
"#,
    )
    .expect("write root.usda");

    // Load at t = 12.0 with payloads enabled
    let snap = load_stage(
        &root_usda,
        &UsdLoadOptions {
            time_code: Some(12.0),
            load_payloads: true,
            ..Default::default()
        },
    )
    .expect("load complex root.usda");

    assert!(
        snap.composition_errors.is_empty(),
        "unexpected composition errors: {:?}",
        snap.composition_errors
    );
    assert_eq!(snap.default_prim.as_deref(), Some("World"));
    assert_eq!(snap.up_axis.as_deref(), Some("Y"));
    assert_eq!(snap.meters_per_unit, Some(1.0));
    assert_eq!(snap.start_time_code, Some(0.0));
    assert_eq!(snap.end_time_code, Some(24.0));
    assert_eq!(snap.time_codes_per_second, Some(24.0));

    // Sublayer prim /n0 from base_layer.usdc
    let sublayer_prim = snap.prim("/n0").expect("/n0 from subLayer base_layer.usdc");
    assert!((sublayer_prim.world_transform.m[0][3] - 1.0).abs() < 1e-5);
    assert!((sublayer_prim.world_transform.m[1][3] - 2.0).abs() < 1e-5);
    assert!((sublayer_prim.world_transform.m[2][3] - 3.0).abs() < 1e-5);

    // Animated timeSamples at t=12: World translate = (12, 0, 0), rotateY = 45 deg.
    // RefProp local translate = (10, 5, -2) -> world = World * RefProp
    let world_prim = snap.prim("/World").expect("/World");
    let p_origin = world_prim.world_transform.transform_point3(Vec3::new(0.0, 0.0, 0.0));
    assert!((p_origin.x - 12.0).abs() < 1e-4, "p_origin={p_origin:?}");
    assert!(p_origin.y.abs() < 1e-4);
    assert!(p_origin.z.abs() < 1e-4);

    let ref_prop = snap.prim("/World/RefProp").expect("/World/RefProp");
    let ref_expected = world_prim
        .world_transform
        .transform_point3(Vec3::new(10.0, 5.0, -2.0));
    let ref_actual = ref_prop.world_transform.transform_point3(Vec3::new(0.0, 0.0, 0.0));
    assert!((ref_actual.x - ref_expected.x).abs() < 1e-4);
    assert!((ref_actual.y - ref_expected.y).abs() < 1e-4);
    assert!((ref_actual.z - ref_expected.z).abs() < 1e-4);

    // Concave L-shaped 6-gon from payload + variantSet material binding
    let concave = snap
        .mesh("/World/PayloadProp/ConcaveL")
        .expect("ConcaveL mesh");
    assert_eq!(concave.points.len(), 6);
    assert_eq!(concave.triangle_indices.len(), 12); // 6-gon -> 4 triangles = 12 indices
    // Verify signed area in XY of triangulated ConcaveL matches true L-shape area = 3.0 (not 4.0!)
    let mut area_sum = 0.0_f64;
    for tri in concave.triangle_indices.as_chunks::<3>().0 {
        let a = concave.points[tri[0] as usize];
        let b = concave.points[tri[1] as usize];
        let c = concave.points[tri[2] as usize];
        let cross_z = f64::from(b[0] - a[0]) * f64::from(c[1] - a[1])
            - f64::from(b[1] - a[1]) * f64::from(c[0] - a[0]);
        area_sum += 0.5 * cross_z.abs();
    }
    assert!(
        (area_sum - 3.0).abs() < 1e-5,
        "ear-clipping must preserve L-shape area 3.0, got {area_sum}"
    );
    assert_eq!(concave.normals_interpolation, Some(UsdInterpolation::Vertex));
    assert_eq!(concave.triangle_corner_normals.len(), 12);
    assert_eq!(concave.st_interpolation, Some(UsdInterpolation::FaceVarying));
    assert_eq!(concave.triangle_corner_uvs.len(), 12);
    assert_eq!(concave.material_path.as_deref(), Some("/World/PbrMat"));

    // UsdShade UsdPreviewSurface extraction
    let pbr_mat = snap
        .materials
        .iter()
        .find(|m| m.path == "/World/PbrMat")
        .expect("PbrMat");
    let preview = pbr_mat.preview_surface.as_ref().expect("UsdPreviewSurface");
    assert_eq!(preview.metallic, UsdChannel::Value(0.85));
    assert_eq!(preview.roughness, UsdChannel::Value(0.25));
    let tex = preview
        .diffuse_color
        .texture()
        .expect("diffuseColor texture");
    assert_eq!(tex.asset_path, "./albedo.png");

    // UsdSkel skeleton + skinned binding at t=12
    assert_eq!(snap.skeletons.len(), 1);
    let skel = &snap.skeletons[0];
    assert_eq!(skel.joints, vec!["Root", "Root/Spine"]);
    assert_eq!(skel.parent_indices, vec![-1, 0]);
    assert_eq!(skel.world_joint_transforms_f64.len(), 2);
    // At t=12, Spine local y = 1.5, World translate = (12, 0, 0) -> Spine world translation y == 1.5
    assert!((skel.world_joint_transforms_f64[1][1][3] - 1.5).abs() < 1e-4);

    assert_eq!(snap.skinned_bindings.len(), 1);
    let skin_bind = &snap.skinned_bindings[0];
    assert_eq!(skin_bind.mesh_path, "/World/Hero/SkinnedQuad");
    assert_eq!(skin_bind.joint_indices, vec![0, 0, 1, 1]);
    assert_eq!(skin_bind.joint_weights, vec![1.0, 1.0, 1.0, 1.0]);

    // Check LoadNone suppresses payload prims
    let snap_unloaded = load_stage(
        &root_usda,
        &UsdLoadOptions {
            time_code: Some(12.0),
            load_payloads: false,
            ..Default::default()
        },
    )
    .expect("load with LoadNone");
    assert!(snap_unloaded.mesh("/World/PayloadProp/ConcaveL").is_none());

    // Multi-frame timeSamples sampling
    let frames = sample_world_transforms_at(
        &root_usda,
        &["/World", "/World/RefProp"],
        &[0.0, 6.0, 12.0, 24.0],
        &UsdLoadOptions::default(),
    )
    .expect("sample world transforms");
    assert_eq!(frames.len(), 4);
    assert!((frames[0][0].m[0][3] - 0.0).abs() < 1e-5);
    assert!((frames[1][0].m[0][3] - 6.0).abs() < 1e-5);
    assert!((frames[2][0].m[0][3] - 12.0).abs() < 1e-5);
    assert!((frames[3][0].m[0][3] - 24.0).abs() < 1e-5);

    // Export Scene -> .usda, .usdc, .usdz and round-trip load back
    let rt_scene = snap.to_scene().expect("to_scene");
    for ext in ["usda", "usdc", "usdz"] {
        let out = dir.join(format!("roundtrip.{ext}"));
        export_scene(&rt_scene, &out).expect("export roundtrip");
        let reloaded = load_stage(&out, &UsdLoadOptions::default()).expect("reload roundtrip");
        assert_eq!(reloaded.meshes.len(), snap.meshes.len(), "ext={ext}");
        assert_eq!(
            reloaded.total_triangle_count(),
            snap.total_triangle_count(),
            "ext={ext}"
        );
        for (orig, rt) in snap.prims.iter().zip(reloaded.prims.iter()) {
            let diff = mat_max_abs_diff(&orig.local_transform_f64, &rt.local_transform_f64);
            assert!(diff < 1e-3, "ext={ext} prim={} diff={diff}", orig.path);
        }
    }

    // Package multi-layer complex scene + assets + textures into .usdz and reload
    let complex_usdz = dir.join("complex_pkg.usdz");
    let skipped = package_usdz(&root_usda, &complex_usdz).expect("package complex_pkg.usdz");
    assert!(skipped.is_empty(), "skipped deps: {skipped:?}");
    let pkg_snap = load_stage(
        &complex_usdz,
        &UsdLoadOptions {
            time_code: Some(12.0),
            load_payloads: true,
            ..Default::default()
        },
    )
    .expect("load complex_pkg.usdz");
    assert_eq!(pkg_snap.prims.len(), snap.prims.len());
    assert_eq!(pkg_snap.meshes.len(), snap.meshes.len());
    assert_eq!(pkg_snap.total_triangle_count(), snap.total_triangle_count());
    assert_eq!(pkg_snap.skeletons.len(), snap.skeletons.len());

    if let Ok(eval_dir) = std::env::var("FORGE_USD_EVAL_OUT")
        .or_else(|_| std::env::var("BROADSWORD_USD_EVAL_OUT"))
    {
        let out_dir = PathBuf::from(eval_dir);
        fs::create_dir_all(&out_dir).expect("create eval dir");
        // Copy complex fixture + exported roundtrip files for Pixar pxr.Usd oracle check
        let complex_dir = out_dir.join("complex_fixture");
        fs::create_dir_all(&complex_dir).expect("create complex_dir");
        for name in ["base_layer.usdc", "ref_asset.usdc", "payload_asset.usda", "albedo.png", "root.usda"] {
            fs::copy(dir.join(name), complex_dir.join(name)).expect("copy complex fixture file");
        }
        fs::copy(&complex_usdz, out_dir.join("complex_pkg.usdz")).expect("copy complex_pkg.usdz");
        dump_snapshot_json(&snap, 0.0, &out_dir.join("complex_rust.json"));
        for ext in ["usda", "usdc", "usdz"] {
            let out = out_dir.join(format!("roundtrip.{ext}"));
            export_scene(&rt_scene, &out).expect("export eval roundtrip");
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn population_mask_and_fail_closed_errors() {
    let dir = temp_test_dir("errors");
    let bad_path = dir.join("does_not_exist.usd");
    assert!(matches!(
        load_stage(&bad_path, &UsdLoadOptions::default()),
        Err(OpenUsdError::Open(_))
    ));

    let bad_topo = dir.join("bad_topo.usda");
    fs::write(
        &bad_topo,
        r#"#usda 1.0
def Mesh "Broken"
{
    int[] faceVertexCounts = [3]
    int[] faceVertexIndices = [0, 1, 99]
    point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]
}
"#,
    )
    .expect("write bad_topo.usda");
    assert!(matches!(
        load_stage(&bad_topo, &UsdLoadOptions::default()),
        Err(OpenUsdError::InvalidTopology(_))
    ));

    let masked = dir.join("masked.usda");
    fs::write(
        &masked,
        r#"#usda 1.0
def Xform "Keep"
{
    def Mesh "M1"
    {
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 1, 2]
        point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]
    }
}
def Xform "Skip"
{
    def Mesh "M2"
    {
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 1, 2]
        point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]
    }
}
"#,
    )
    .expect("write masked.usda");
    let snap = load_stage(
        &masked,
        &UsdLoadOptions {
            population_mask: vec!["/Keep".to_owned()],
            ..Default::default()
        },
    )
    .expect("load masked");
    assert!(snap.prim("/Keep/M1").is_some());
    assert!(snap.prim("/Skip/M2").is_none());

    let _ = fs::remove_dir_all(&dir);
}
