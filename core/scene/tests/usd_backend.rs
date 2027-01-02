use foundation::native::{NativeLib, resolve_from_manifest_or_cwd};
use scene::openusd_bridge::UsdLoadOptions;
use scene::usd_backend::{
    PixarNativeUsdBackend, PureRustUsdBackend, UsdBackend, UsdBackendCapabilities, UsdBackendError,
    UsdBackendKind, UsdBackendSelector, UsdCameraSpec, UsdLightKind, UsdLightSpec, UsdMaterialSpec,
    UsdRenderScene, UsdSelectionPolicy, UsdStageMetrics, UsdWorkloadHints, load_render_scene,
    load_render_scene_auto, load_render_scene_with,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn assert_send_sync<T: Send + Sync>() {}

fn temp_test_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "broadsword_usd_backend_{prefix}_{}_{}",
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn usd_backend_types_are_send_and_sync() {
    assert_send_sync::<UsdBackendKind>();
    assert_send_sync::<UsdBackendCapabilities>();
    assert_send_sync::<UsdBackendError>();
    assert_send_sync::<UsdStageMetrics>();
    assert_send_sync::<UsdCameraSpec>();
    assert_send_sync::<UsdLightSpec>();
    assert_send_sync::<UsdMaterialSpec>();
    assert_send_sync::<UsdRenderScene>();
    assert_send_sync::<PureRustUsdBackend>();
    assert_send_sync::<PixarNativeUsdBackend>();
}

fn nonexistent_bridge_path() -> &'static Path {
    #[cfg(windows)]
    {
        Path::new("C:/nonexistent_broadsword_dir/bsw_usd_bridge.dll")
    }
    #[cfg(not(windows))]
    {
        Path::new("/nonexistent_broadsword_dir/libpxr_usd_c_bridge.so")
    }
}

#[test]
fn pixar_native_missing_bridge_returns_clean_not_provisioned_error() {
    let missing = nonexistent_bridge_path();
    let backend = PixarNativeUsdBackend::from_dll_path(missing, true);
    assert_eq!(backend.kind(), UsdBackendKind::PixarNative);
    let caps = backend.capabilities();
    assert!(!caps.available);
    assert_eq!(caps.backend_version, "not yet provisioned");

    let err = backend
        .load_render_scene(Path::new("scene.usda"), &UsdLoadOptions::default())
        .expect_err("missing bridge must fail cleanly");
    assert!(
        matches!(err, UsdBackendError::NotProvisioned(_)),
        "err={err:?}"
    );
    assert!(err.to_string().contains("not yet provisioned"));

    // Verify `load_render_scene_with(PixarNative)` either succeeds via NativeLib::OpenUsd
    // (failing on nonexistent stage file with NativeFailure) or fails cleanly with NotProvisioned.
    let err2 = load_render_scene_with(
        UsdBackendKind::PixarNative,
        Path::new("nonexistent_stage_for_test.usda"),
        &UsdLoadOptions::default(),
    )
    .expect_err("nonexistent stage must fail");
    assert!(
        matches!(
            err2,
            UsdBackendError::NotProvisioned(_) | UsdBackendError::NativeFailure(_)
        ),
        "err2={err2:?}"
    );
}

#[test]
fn pure_rust_extracts_cameras_lights_materialx_and_skel_timesamples() {
    let dir = temp_test_dir("render_scene");
    fs::write(dir.join("albedo.png"), b"PNG").expect("write albedo");
    fs::write(dir.join("env.exr"), b"EXR").expect("write env");
    fs::write(dir.join("softbox.exr"), b"EXR").expect("write softbox");

    let usda = dir.join("stage.usda");
    fs::write(
        &usda,
        r#"#usda 1.0
(
    defaultPrim = "World"
    upAxis = "Y"
    metersPerUnit = 1
    startTimeCode = 0
    endTimeCode = 24
    timeCodesPerSecond = 24
)

def Xform "World"
{
    def Camera "MainCam"
    {
        float focalLength = 35.0
        float horizontalAperture = 36.0
        float verticalAperture = 24.0
        float fStop = 2.8
        float focusDistance = 4.5
        float2 clippingRange = (0.1, 500.0)
        double3 xformOp:translate = (0, 1.5, 5.0)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }

    def RectLight "KeyRect"
    {
        float inputs:width = 2.5
        float inputs:height = 1.25
        float inputs:intensity = 12.0
        float inputs:exposure = 1.0
        color3f inputs:color = (1.0, 0.9, 0.8)
        asset inputs:texture:file = @./softbox.exr@
        double3 xformOp:translate = (2, 3, 2)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }

    def DistantLight "Sun"
    {
        float inputs:angle = 0.53
        float inputs:intensity = 3.0
        bool inputs:enableColorTemperature = 1
        float inputs:colorTemperature = 5500.0
    }

    def DomeLight "Sky"
    {
        float inputs:intensity = 1.5
        asset inputs:texture:file = @./env.exr@
        token inputs:texture:format = "latlong"
    }

    def SphereLight "Bulb"
    {
        float inputs:radius = 0.15
        bool treatAsPoint = 1
        float inputs:intensity = 800.0
    }

    def Material "HybridMat"
    {
        token outputs:surface.connect = </World/HybridMat/Preview.outputs:surface>
        token outputs:mtlx:surface.connect = </World/HybridMat/MtlxSurface.outputs:out>

        def Shader "Preview"
        {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor.connect = </World/HybridMat/DiffuseTex.outputs:rgb>
            float inputs:metallic = 0.2
            float inputs:roughness = 0.4
            token outputs:surface
        }

        def Shader "DiffuseTex"
        {
            uniform token info:id = "UsdUVTexture"
            asset inputs:file = @./albedo.png@
            float3 outputs:rgb
        }

        def Shader "MtlxSurface"
        {
            uniform token info:id = "ND_standard_surface_surfaceshader"
            float inputs:base = 0.9
            color3f inputs:base_color = (0.8, 0.2, 0.1)
            float inputs:specular_roughness = 0.35
            token outputs:out
        }
    }

    def Mesh "Quad" (
        prepend apiSchemas = ["MaterialBindingAPI"]
    )
    {
        int[] faceVertexCounts = [4]
        int[] faceVertexIndices = [0, 1, 2, 3]
        point3f[] points = [(-1, 0, 0), (1, 0, 0), (1, 2, 0), (-1, 2, 0)]
        rel material:binding = </World/HybridMat>
    }

    def SkelRoot "Actor"
    {
        def Skeleton "Rig" (
            prepend apiSchemas = ["SkelBindingAPI"]
        )
        {
            uniform token[] joints = ["Root", "Root/Head"]
            uniform matrix4d[] bindTransforms = [
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) ),
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 1.6, 0, 1) )
            ]
            uniform matrix4d[] restTransforms = [
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1) ),
                ( (1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 1.6, 0, 1) )
            ]
            rel skel:animationSource = </World/Actor/Walk>
        }

        def SkelAnimation "Walk"
        {
            uniform token[] joints = ["Root", "Root/Head"]
            float3[] translations.timeSamples = {
                0: [(0, 0, 0), (0, 1.6, 0)],
                12: [(0, 0.2, 0), (0, 1.8, 0)],
                24: [(0, 0, 0), (0, 2.0, 0)],
            }
            quatf[] rotations = [(1, 0, 0, 0), (1, 0, 0, 0)]
            half3[] scales = [(1, 1, 1), (1, 1, 1)]
        }
    }
}
"#,
    )
    .expect("write stage.usda");

    let backend = PureRustUsdBackend::new(true);
    let caps = backend.capabilities();
    assert!(caps.available);
    assert!(caps.supports_cameras);
    assert!(caps.supports_lights);
    assert!(caps.supports_materialx);
    assert!(caps.supports_usd_skel);

    let scene = load_render_scene(
        &usda,
        &UsdLoadOptions {
            time_code: Some(12.0),
            ..Default::default()
        },
    )
    .expect("load_render_scene");

    assert_eq!(scene.backend, UsdBackendKind::PureRust);
    assert_eq!(scene.metrics.default_prim.as_deref(), Some("World"));
    assert!(scene.metrics.composition_errors.is_empty());

    // Camera
    let cam = scene.primary_camera().expect("MainCam");
    assert_eq!(cam.path, "/World/MainCam");
    assert!((cam.focal_length - 35.0).abs() < 1e-4);
    assert!((cam.horizontal_aperture - 36.0).abs() < 1e-4);
    assert!((cam.f_stop - 2.8).abs() < 1e-4);
    assert!((cam.focus_distance - 4.5).abs() < 1e-4);
    assert!((cam.world_eye()[2] - 5.0).abs() < 1e-5);
    assert!((cam.fov_y_deg() - 37.8492888).abs() < 1e-3);

    // 4 lights
    assert_eq!(scene.lights.len(), 4);
    let rect = scene
        .lights
        .iter()
        .find(|l| l.path == "/World/KeyRect")
        .expect("RectLight");
    match &rect.kind {
        UsdLightKind::RectLight {
            width,
            height,
            texture_file,
        } => {
            assert!((*width - 2.5).abs() < 1e-4);
            assert!((*height - 1.25).abs() < 1e-4);
            assert_eq!(
                texture_file.as_ref().map(|t| t.asset_path.as_str()),
                Some("./softbox.exr")
            );
        }
        other => panic!("expected RectLight, got {other:?}"),
    }
    assert!((rect.effective_radiance()[0] - 24.0).abs() < 1e-3);

    let sun = scene
        .lights
        .iter()
        .find(|l| l.path == "/World/Sun")
        .expect("DistantLight");
    assert!(
        matches!(sun.kind, UsdLightKind::DistantLight { angle_deg } if (angle_deg - 0.53).abs() < 1e-4)
    );
    assert!(sun.enable_color_temperature);

    let sky = scene
        .lights
        .iter()
        .find(|l| l.path == "/World/Sky")
        .expect("DomeLight");
    match &sky.kind {
        UsdLightKind::DomeLight {
            texture_file,
            texture_format,
        } => {
            assert_eq!(
                texture_file.as_ref().map(|t| t.asset_path.as_str()),
                Some("./env.exr")
            );
            assert_eq!(texture_format.as_deref(), Some("latlong"));
        }
        other => panic!("expected DomeLight, got {other:?}"),
    }

    let bulb = scene
        .lights
        .iter()
        .find(|l| l.path == "/World/Bulb")
        .expect("SphereLight");
    assert!(matches!(
        bulb.kind,
        UsdLightKind::SphereLight {
            radius,
            treat_as_point: true
        } if (radius - 0.15).abs() < 1e-4
    ));

    // Material: UsdPreviewSurface + MaterialX metadata + flattened texture bindings
    let mat = scene
        .materials
        .iter()
        .find(|m| m.path == "/World/HybridMat")
        .expect("HybridMat");
    assert!(mat.preview_surface.is_some());
    assert!(
        mat.texture_bindings
            .iter()
            .any(|b| b.channel == "diffuseColor" && b.texture.asset_path == "./albedo.png")
    );
    let mtlx = mat.materialx.as_ref().expect("MaterialX metadata");
    assert_eq!(mtlx.render_context, "mtlx");
    assert_eq!(
        mtlx.node_def.as_deref(),
        Some("ND_standard_surface_surfaceshader")
    );
    assert!(mtlx.inputs.iter().any(|(k, _)| k == "base_color"));

    // UsdSkel time samples
    assert_eq!(scene.skel_tracks.len(), 1);
    let track = &scene.skel_tracks[0];
    assert_eq!(track.skeleton_path, "/World/Actor/Rig");
    assert_eq!(track.time_samples.len(), 3);
    assert_eq!(track.time_samples[0].time_code, 0.0);
    assert_eq!(track.time_samples[1].time_code, 12.0);
    assert_eq!(track.time_samples[2].time_code, 24.0);
    assert!((track.time_samples[2].world_joint_transforms_f64[1][1][3] - 2.0).abs() < 1e-4);

    // Converts cleanly to Broadsword Scene
    let core_scene = scene.to_scene().expect("to_scene");
    assert_eq!(core_scene.meshes.len(), 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn kitchen_set_loads_via_unified_usd_backend() {
    let fixtures_dir =
        resolve_from_manifest_or_cwd(NativeLib::UsdFixtures, Some(env!("CARGO_MANIFEST_DIR")))
            .expect("resolve openusd-fixtures");
    let kitchen_path = fixtures_dir.join("Kitchen_set.usd");
    let scene =
        load_render_scene(&kitchen_path, &UsdLoadOptions::default()).expect("load Kitchen_set");
    assert_eq!(scene.prims.len(), 2742);
    assert_eq!(scene.meshes.len(), 1788);
    assert_eq!(scene.total_triangle_count(), 536_949);
    assert!(scene.metrics.composition_errors.is_empty());
}

fn original_stage_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("original_stage")
}

#[test]
fn original_atelier_stage_loads_via_unified_usd_backend() {
    let stage_dir = original_stage_dir();
    let stage_path = stage_dir.join("atelier_stage.usda");
    let instanced_path = stage_dir.join("atelier_stage_instanced.usda");
    let missing_ref_path = stage_dir.join("atelier_stage_missing_ref.usda");

    let scene =
        load_render_scene(&stage_path, &UsdLoadOptions::default()).expect("load atelier_stage");
    assert_eq!(scene.prims.len(), 5372);
    assert_eq!(scene.meshes.len(), 2188);
    assert_eq!(scene.total_vertex_count(), 102_154);
    assert_eq!(scene.total_triangle_count(), 98_124);
    assert_eq!(scene.materials.len(), 1248);
    assert!(scene.metrics.composition_errors.is_empty());

    let inst_scene = load_render_scene(&instanced_path, &UsdLoadOptions::default())
        .expect("load atelier_stage_instanced");
    assert_eq!(inst_scene.prims.len(), 5372);
    assert_eq!(inst_scene.meshes.len(), 2188);
    assert_eq!(inst_scene.total_vertex_count(), 102_154);
    assert_eq!(inst_scene.total_triangle_count(), 98_124);
    assert_eq!(inst_scene.materials.len(), 1248);
    assert!(inst_scene.metrics.composition_errors.is_empty());

    let missing_scene = load_render_scene(&missing_ref_path, &UsdLoadOptions::default())
        .expect("load atelier_stage_missing_ref");
    assert_eq!(missing_scene.prims.len(), 5373);
    assert_eq!(missing_scene.meshes.len(), 2188);
    assert!(
        !missing_scene.metrics.composition_errors.is_empty(),
        "missing reference must populate metrics.composition_errors"
    );
    assert!(
        missing_scene
            .metrics
            .composition_errors
            .iter()
            .any(|e| e.contains("deliberately_missing_asset.usda")),
        "unexpected composition_errors: {:?}",
        missing_scene.metrics.composition_errors
    );
}

#[test]
fn usd_backend_selector_policy_and_fallback_work_cleanly() {
    let fixtures_dir =
        resolve_from_manifest_or_cwd(NativeLib::UsdFixtures, Some(env!("CARGO_MANIFEST_DIR")))
            .expect("resolve openusd-fixtures");
    let kitchen_path = fixtures_dir.join("Kitchen_set.usd");

    // 1. Default hints on small/standard stage -> PureRust (even if PixarNative is provisioned)
    let selector_default = UsdBackendSelector::default();
    let d_default = selector_default.select(Some(&kitchen_path), &UsdWorkloadHints::default());
    assert_eq!(d_default.chosen, UsdBackendKind::PureRust);
    assert!(!d_default.fallback_used);
    assert!(d_default.capability_notice.is_none());

    // 2. When PixarNative is NOT provisioned, requesting Hydra/MaterialX/large stage falls back cleanly to PureRust
    let missing_dll = nonexistent_bridge_path();
    let unprovisioned_selector = UsdBackendSelector::with_native_backend(
        UsdSelectionPolicy::default(),
        PixarNativeUsdBackend::from_dll_path(missing_dll, true),
    );
    for hints in [
        UsdWorkloadHints {
            requires_materialx: true,
            ..Default::default()
        },
        UsdWorkloadHints {
            requires_hydra: true,
            ..Default::default()
        },
        UsdWorkloadHints {
            requires_plugin_discovery: true,
            ..Default::default()
        },
        UsdWorkloadHints {
            estimated_prim_count: Some(50_000),
            ..Default::default()
        },
        UsdWorkloadHints {
            stage_file_bytes: Some(64 * 1024 * 1024),
            ..Default::default()
        },
    ] {
        let dec = unprovisioned_selector.select(Some(&kitchen_path), &hints);
        assert_eq!(dec.chosen, UsdBackendKind::PureRust, "dec={dec:?}");
        assert!(!dec.native_provisioned);
        assert!(dec.fallback_used);
        let notice = dec
            .capability_notice
            .as_deref()
            .expect("fallback must emit capability notice");
        assert!(notice.contains("openusd-native"), "notice={notice}");
    }

    // End-to-end load through unprovisioned selector falls back cleanly to PureRust
    let (loaded, dec) = unprovisioned_selector
        .load_render_scene(
            &kitchen_path,
            &UsdLoadOptions::default(),
            &UsdWorkloadHints {
                requires_materialx: true,
                ..Default::default()
            },
        )
        .expect("fallback load succeeds");
    assert_eq!(loaded.backend, UsdBackendKind::PureRust);
    assert!(dec.fallback_used);
    assert_eq!(loaded.prims.len(), 2742);
}

#[test]
fn original_atelier_usd_backend_selector_policy_and_fallback_work_cleanly() {
    let stage_path = original_stage_dir().join("atelier_stage.usda");

    // 1. Default hints on small/standard stage -> PureRust (even if PixarNative is provisioned)
    let selector_default = UsdBackendSelector::default();
    let d_default = selector_default.select(Some(&stage_path), &UsdWorkloadHints::default());
    assert_eq!(d_default.chosen, UsdBackendKind::PureRust);
    assert!(!d_default.fallback_used);
    assert!(d_default.capability_notice.is_none());

    // 2. When PixarNative is NOT provisioned, requesting Hydra/MaterialX/large stage falls back cleanly to PureRust
    let missing_dll = nonexistent_bridge_path();
    let unprovisioned_selector = UsdBackendSelector::with_native_backend(
        UsdSelectionPolicy::default(),
        PixarNativeUsdBackend::from_dll_path(missing_dll, true),
    );
    for hints in [
        UsdWorkloadHints {
            requires_materialx: true,
            ..Default::default()
        },
        UsdWorkloadHints {
            requires_hydra: true,
            ..Default::default()
        },
        UsdWorkloadHints {
            requires_plugin_discovery: true,
            ..Default::default()
        },
        UsdWorkloadHints {
            estimated_prim_count: Some(50_000),
            ..Default::default()
        },
        UsdWorkloadHints {
            stage_file_bytes: Some(64 * 1024 * 1024),
            ..Default::default()
        },
    ] {
        let dec = unprovisioned_selector.select(Some(&stage_path), &hints);
        assert_eq!(dec.chosen, UsdBackendKind::PureRust, "dec={dec:?}");
        assert!(!dec.native_provisioned);
        assert!(dec.fallback_used);
        let notice = dec
            .capability_notice
            .as_deref()
            .expect("fallback must emit capability notice");
        assert!(notice.contains("openusd-native"), "notice={notice}");
    }

    // End-to-end load through unprovisioned selector falls back cleanly to PureRust
    let (loaded, dec) = unprovisioned_selector
        .load_render_scene(
            &stage_path,
            &UsdLoadOptions::default(),
            &UsdWorkloadHints {
                requires_materialx: true,
                ..Default::default()
            },
        )
        .expect("fallback load succeeds");
    assert_eq!(loaded.backend, UsdBackendKind::PureRust);
    assert!(dec.fallback_used);
    assert_eq!(loaded.prims.len(), 5372);
    assert_eq!(loaded.meshes.len(), 2188);
}

#[test]
fn pixar_native_live_load_and_auto_selector_match_pure_rust_parity() {
    let native = PixarNativeUsdBackend::new(true);
    let caps = native.capabilities();
    if !caps.available && std::env::var_os("CI").is_some() {
        // Optional `openusd-native` is not staged in default CI runs.
        return;
    }
    assert!(
        caps.available,
        "PixarNativeUsdBackend must be provisioned locally (`openusd-native` + build_bridge.py); got: {:?}",
        caps.backend_version
    );
    assert!(caps.supports_materialx);
    assert!(caps.supports_hydra);
    assert!(caps.supports_plugin_discovery);

    let fixtures_dir =
        resolve_from_manifest_or_cwd(NativeLib::UsdFixtures, Some(env!("CARGO_MANIFEST_DIR")))
            .expect("resolve openusd-fixtures");
    let kitchen_path = fixtures_dir.join("Kitchen_set.usd");

    // 1. Auto-selector picks PureRust for default hints, PixarNative for MaterialX/Hydra/size thresholds
    let selector = UsdBackendSelector::default();
    let d_plain = selector.select(Some(&kitchen_path), &UsdWorkloadHints::default());
    assert_eq!(d_plain.chosen, UsdBackendKind::PureRust);
    assert!(d_plain.native_provisioned);

    let (nat_kitchen, d_mtlx) = load_render_scene_auto(
        &kitchen_path,
        &UsdLoadOptions::default(),
        &UsdSelectionPolicy::default(),
        &UsdWorkloadHints {
            requires_materialx: true,
            ..Default::default()
        },
    )
    .expect("auto-selected PixarNative load Kitchen_set");
    assert_eq!(d_mtlx.chosen, UsdBackendKind::PixarNative);
    assert!(!d_mtlx.fallback_used);
    assert!(d_mtlx.capability_notice.is_none());
    assert_eq!(nat_kitchen.backend, UsdBackendKind::PixarNative);

    let d_hydra = selector.select(
        Some(&kitchen_path),
        &UsdWorkloadHints {
            requires_hydra: true,
            ..Default::default()
        },
    );
    assert_eq!(d_hydra.chosen, UsdBackendKind::PixarNative);

    let d_prims = selector.select(
        Some(&kitchen_path),
        &UsdWorkloadHints {
            estimated_prim_count: Some(30_000),
            ..Default::default()
        },
    );
    assert_eq!(d_prims.chosen, UsdBackendKind::PixarNative);

    // 2. Compare PureRust vs PixarNative parity on Kitchen_set.usd
    let rust_kitchen = PureRustUsdBackend::new(true)
        .load_render_scene(&kitchen_path, &UsdLoadOptions::default())
        .expect("PureRust load Kitchen_set");
    assert_eq!(nat_kitchen.prims.len(), rust_kitchen.prims.len());
    assert_eq!(nat_kitchen.meshes.len(), rust_kitchen.meshes.len());
    assert_eq!(
        nat_kitchen.total_triangle_count(),
        rust_kitchen.total_triangle_count()
    );
    assert!(
        nat_kitchen.metrics.composition_errors.is_empty(),
        "nat_kitchen composition_errors: {:?}",
        nat_kitchen.metrics.composition_errors
    );

    let mut max_xform_diff = 0.0_f64;
    for (rp, np) in rust_kitchen.prims.iter().zip(nat_kitchen.prims.iter()) {
        assert_eq!(rp.path, np.path);
        for r in 0..4 {
            for c in 0..4 {
                max_xform_diff = max_xform_diff
                    .max((rp.world_transform_f64[r][c] - np.world_transform_f64[r][c]).abs());
            }
        }
    }
    assert!(
        max_xform_diff <= 5.2e-13,
        "Kitchen_set world_transform_f64 parity diff {max_xform_diff:e} > 5.2e-13"
    );
}

#[test]
fn original_atelier_pixar_native_live_load_and_auto_selector_match_pure_rust_parity() {
    let native = PixarNativeUsdBackend::new(true);
    let caps = native.capabilities();
    if !caps.available && std::env::var_os("CI").is_some() {
        // Optional `openusd-native` is not staged in default CI runs.
        return;
    }
    assert!(
        caps.available,
        "PixarNativeUsdBackend must be provisioned locally (`openusd-native` + build_bridge.py); got: {:?}",
        caps.backend_version
    );
    assert!(caps.supports_materialx);
    assert!(caps.supports_hydra);
    assert!(caps.supports_plugin_discovery);

    let stage_dir = original_stage_dir();
    let stage_path = stage_dir.join("atelier_stage.usda");
    let instanced_path = stage_dir.join("atelier_stage_instanced.usda");
    let missing_ref_path = stage_dir.join("atelier_stage_missing_ref.usda");

    // 1. Auto-selector picks PureRust for default hints, PixarNative for MaterialX/Hydra/size thresholds
    let selector = UsdBackendSelector::default();
    let d_plain = selector.select(Some(&stage_path), &UsdWorkloadHints::default());
    assert_eq!(d_plain.chosen, UsdBackendKind::PureRust);
    assert!(d_plain.native_provisioned);

    let (nat_stage, d_mtlx) = load_render_scene_auto(
        &stage_path,
        &UsdLoadOptions::default(),
        &UsdSelectionPolicy::default(),
        &UsdWorkloadHints {
            requires_materialx: true,
            ..Default::default()
        },
    )
    .expect("auto-selected PixarNative load atelier_stage");
    assert_eq!(d_mtlx.chosen, UsdBackendKind::PixarNative);
    assert!(!d_mtlx.fallback_used);
    assert!(d_mtlx.capability_notice.is_none());
    assert_eq!(nat_stage.backend, UsdBackendKind::PixarNative);

    let d_hydra = selector.select(
        Some(&stage_path),
        &UsdWorkloadHints {
            requires_hydra: true,
            ..Default::default()
        },
    );
    assert_eq!(d_hydra.chosen, UsdBackendKind::PixarNative);

    let d_prims = selector.select(
        Some(&stage_path),
        &UsdWorkloadHints {
            estimated_prim_count: Some(30_000),
            ..Default::default()
        },
    );
    assert_eq!(d_prims.chosen, UsdBackendKind::PixarNative);

    // 2. Compare PureRust vs PixarNative parity on uninstanced and instanced stages
    let pure_rust = PureRustUsdBackend::new(true);
    let rust_stage = pure_rust
        .load_render_scene(&stage_path, &UsdLoadOptions::default())
        .expect("PureRust load atelier_stage");
    assert_eq!(nat_stage.prims.len(), 5372);
    assert_eq!(nat_stage.meshes.len(), 2188);
    assert_eq!(nat_stage.prims.len(), rust_stage.prims.len());
    assert_eq!(nat_stage.meshes.len(), rust_stage.meshes.len());
    assert_eq!(
        nat_stage.total_vertex_count(),
        rust_stage.total_vertex_count()
    );
    assert_eq!(
        nat_stage.total_triangle_count(),
        rust_stage.total_triangle_count()
    );
    assert!(
        nat_stage.metrics.composition_errors.is_empty(),
        "nat_stage composition_errors: {:?}",
        nat_stage.metrics.composition_errors
    );

    let mut max_xform_diff = 0.0_f64;
    for (rp, np) in rust_stage.prims.iter().zip(nat_stage.prims.iter()) {
        assert_eq!(rp.path, np.path);
        for r in 0..4 {
            for c in 0..4 {
                max_xform_diff = max_xform_diff
                    .max((rp.world_transform_f64[r][c] - np.world_transform_f64[r][c]).abs());
            }
        }
    }
    assert!(
        max_xform_diff <= 5.2e-13,
        "atelier_stage world_transform_f64 parity diff {max_xform_diff:e} > 5.2e-13"
    );

    for (rm, nm) in rust_stage.meshes.iter().zip(nat_stage.meshes.iter()) {
        assert_eq!(rm.path, nm.path);
        assert_eq!(
            rm.material_path, nm.material_path,
            "material binding parity mismatch at {}",
            rm.path
        );
    }

    // 3. Instanced stage parity (proxies enabled and disabled)
    let nat_inst = native
        .load_render_scene(&instanced_path, &UsdLoadOptions::default())
        .expect("PixarNative load atelier_stage_instanced");
    let rust_inst = pure_rust
        .load_render_scene(&instanced_path, &UsdLoadOptions::default())
        .expect("PureRust load atelier_stage_instanced");
    assert_eq!(nat_inst.prims.len(), 5372);
    assert_eq!(nat_inst.meshes.len(), 2188);
    assert_eq!(nat_inst.prims.len(), rust_inst.prims.len());
    assert_eq!(nat_inst.meshes.len(), rust_inst.meshes.len());
    assert_eq!(
        nat_inst.total_triangle_count(),
        rust_inst.total_triangle_count()
    );
    assert!(nat_inst.metrics.composition_errors.is_empty());

    let mut max_inst_diff = 0.0_f64;
    for (rp, np) in rust_inst.prims.iter().zip(nat_inst.prims.iter()) {
        assert_eq!(rp.path, np.path);
        for r in 0..4 {
            for c in 0..4 {
                max_inst_diff = max_inst_diff
                    .max((rp.world_transform_f64[r][c] - np.world_transform_f64[r][c]).abs());
            }
        }
    }
    assert!(
        max_inst_diff <= 5.2e-13,
        "atelier_stage_instanced world_transform_f64 parity diff {max_inst_diff:e} > 5.2e-13"
    );

    let no_proxy_opts = UsdLoadOptions {
        traverse_instance_proxies: false,
        ..Default::default()
    };
    let nat_no_proxies = native
        .load_render_scene(&instanced_path, &no_proxy_opts)
        .expect("PixarNative load instanced without proxies");
    let rust_no_proxies = pure_rust
        .load_render_scene(&instanced_path, &no_proxy_opts)
        .expect("PureRust load instanced without proxies");
    assert_eq!(nat_no_proxies.prims.len(), 348);
    assert_eq!(nat_no_proxies.meshes.len(), 0);
    assert_eq!(nat_no_proxies.prims.len(), rust_no_proxies.prims.len());
    assert_eq!(nat_no_proxies.meshes.len(), rust_no_proxies.meshes.len());

    // 4. Deliberately missing reference parity: both backends load valid prims and report errors
    let nat_missing = native
        .load_render_scene(&missing_ref_path, &UsdLoadOptions::default())
        .expect("PixarNative load atelier_stage_missing_ref");
    let rust_missing = pure_rust
        .load_render_scene(&missing_ref_path, &UsdLoadOptions::default())
        .expect("PureRust load atelier_stage_missing_ref");
    assert_eq!(nat_missing.prims.len(), 5373);
    assert_eq!(nat_missing.meshes.len(), 2188);
    assert_eq!(nat_missing.prims.len(), rust_missing.prims.len());
    assert_eq!(nat_missing.meshes.len(), rust_missing.meshes.len());
    assert!(
        !nat_missing.metrics.composition_errors.is_empty(),
        "PixarNative must report composition error for missing reference"
    );
    assert!(
        !rust_missing.metrics.composition_errors.is_empty(),
        "PureRust must report composition error for missing reference"
    );
    assert!(
        nat_missing
            .metrics
            .composition_errors
            .iter()
            .any(|e| e.contains("deliberately_missing_asset.usda")),
        "PixarNative composition_errors: {:?}",
        nat_missing.metrics.composition_errors
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_maps_selected_openusd_runtime_and_sidecar_bridge() {
    use std::collections::BTreeSet;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let native = PixarNativeUsdBackend::new(true);
    let caps = native.capabilities();
    assert!(
        caps.available,
        "PixarNativeUsdBackend must be provisioned locally on Linux; got: {}",
        caps.backend_version
    );

    let openusd_dir =
        resolve_from_manifest_or_cwd(NativeLib::OpenUsd, Some(env!("CARGO_MANIFEST_DIR")))
            .expect("resolve NativeLib::OpenUsd");
    let bridge_dir = foundation::native::resolve_bridge_dir(
        &openusd_dir,
        "openusd-native",
        Some(scene::usd_backend::ENV_OPENUSD_BRIDGE_DIR),
        Some(env!("CARGO_MANIFEST_DIR")),
    )
    .expect("resolve sidecar OpenUSD bridge dir");
    let expected_bridge = bridge_dir
        .join("libpxr_usd_c_bridge.so")
        .canonicalize()
        .expect("canonicalize sidecar libpxr_usd_c_bridge.so");
    let expected_lib_dir = openusd_dir
        .join("lib")
        .canonicalize()
        .expect("canonicalize OpenUSD lib/");
    let expected_usd_lib = expected_lib_dir
        .join("libusd_usd.so")
        .canonicalize()
        .expect("canonicalize libusd_usd.so");

    let maps = fs::read("/proc/self/maps").expect("read /proc/self/maps");
    let paths: BTreeSet<&Path> = maps
        .split(|&b| b == b'\n')
        .filter_map(|line| {
            let start = line.iter().position(|&b| b == b'/')?;
            Some(Path::new(OsStr::from_bytes(&line[start..])))
        })
        .collect();
    assert!(
        paths.contains(expected_bridge.as_path()),
        "missing /proc/self/maps entry for sidecar bridge {}",
        expected_bridge.display()
    );
    assert!(
        paths.contains(expected_usd_lib.as_path()),
        "missing /proc/self/maps entry for OpenUSD runtime {}",
        expected_usd_lib.display()
    );

    let usd_libs: Vec<_> = paths
        .iter()
        .copied()
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.as_bytes().starts_with(b"libusd_"))
        })
        .collect();
    assert!(
        usd_libs.len() >= 11,
        "expected at least 11 mapped libusd_* libraries, found {}: {usd_libs:?}",
        usd_libs.len()
    );
    for usd_lib in &usd_libs {
        assert!(
            usd_lib.starts_with(&expected_lib_dir),
            "OpenUSD library {} was not loaded from selected SDK lib dir {}",
            usd_lib.display(),
            expected_lib_dir.display()
        );
    }

    let tbb_libs: Vec<_> = paths
        .iter()
        .copied()
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.as_bytes().starts_with(b"libtbb"))
        })
        .collect();
    assert!(
        !tbb_libs.is_empty(),
        "expected mapped bundled libtbb* library under {}",
        expected_lib_dir.display()
    );
    for tbb_lib in &tbb_libs {
        assert!(
            tbb_lib.starts_with(&expected_lib_dir),
            "TBB library {} was not loaded from selected SDK lib dir {}",
            tbb_lib.display(),
            expected_lib_dir.display()
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_bridge_dir_override_rejects_traversal() {
    use std::process::Command;

    const PASS_MARKER: &str = "OPENUSD_TRAVERSAL_REJECTED_OK";

    if std::env::var(scene::usd_backend::ENV_OPENUSD_BRIDGE_DIR)
        .ok()
        .as_deref()
        == Some("../escape")
    {
        let backend = PixarNativeUsdBackend::new(true);
        assert!(!backend.capabilities().available);
        let err = backend
            .load_render_scene(Path::new("scene.usda"), &UsdLoadOptions::default())
            .expect_err("traversal in FORGE_OPENUSD_BRIDGE_DIR must fail closed");
        assert!(
            matches!(err, UsdBackendError::NotProvisioned(_)),
            "expected NotProvisioned for traversal override, got {err:?}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("invalid OpenUSD bridge directory"),
            "expected invalid OpenUSD bridge directory error, got: {msg}"
        );
        println!("{PASS_MARKER}");
        return;
    }

    let output = Command::new(std::env::current_exe().expect("current_exe"))
        .args([
            "--exact",
            "linux_bridge_dir_override_rejects_traversal",
            "--nocapture",
        ])
        .env_remove(scene::usd_backend::ENV_USD_BRIDGE_DLL)
        .env_remove("BROADSWORD_USD_BRIDGE_DLL")
        .env(scene::usd_backend::ENV_OPENUSD_BRIDGE_DIR, "../escape")
        .output()
        .expect("spawn traversal check");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains(PASS_MARKER),
        "traversal rejection subprocess failed or did not run: status={:?} stdout={stdout} stderr={stderr}",
        output.status
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_openusd_preload_fails_closed_when_sdk_or_lib_missing() {
    use std::process::Command;

    const MODE_ENV: &str = "FORGE_TEST_OPENUSD_PRELOAD_MODE";
    const PASS_MARKER: &str = "OPENUSD_PRELOAD_FAIL_CLOSED_OK";

    if let Ok(mode) = std::env::var(MODE_ENV) {
        let backend = PixarNativeUsdBackend::new(true);
        assert!(!backend.capabilities().available);
        let err = backend
            .load_render_scene(Path::new("scene.usda"), &UsdLoadOptions::default())
            .expect_err("missing OpenUSD SDK or preload lib must fail closed");
        let msg = match err {
            UsdBackendError::NotProvisioned(msg) => msg,
            other => panic!("expected NotProvisioned for mode={mode}, got {other:?}"),
        };
        match mode.as_str() {
            "missing_preload_lib" => {
                assert!(
                    msg.contains("libtbb.so.12"),
                    "expected missing libtbb.so.12 detail, got: {msg}"
                );
            }
            "missing_sdk_lib_dir" => {
                assert!(
                    msg.contains("OpenUSD SDK lib directory not found"),
                    "expected missing SDK lib directory detail, got: {msg}"
                );
            }
            other => panic!("unexpected mode: {other}"),
        }
        println!("{PASS_MARKER}:{mode}");
        return;
    }

    let openusd_dir =
        resolve_from_manifest_or_cwd(NativeLib::OpenUsd, Some(env!("CARGO_MANIFEST_DIR")))
            .expect("resolve NativeLib::OpenUsd");
    let bridge_dir = foundation::native::resolve_bridge_dir(
        &openusd_dir,
        "openusd-native",
        Some(scene::usd_backend::ENV_OPENUSD_BRIDGE_DIR),
        Some(env!("CARGO_MANIFEST_DIR")),
    )
    .expect("resolve sidecar OpenUSD bridge dir");
    let real_bridge = bridge_dir.join("libpxr_usd_c_bridge.so");
    assert!(
        real_bridge.is_file(),
        "expected staged bridge at {}",
        real_bridge.display()
    );

    let tmp = temp_test_dir("preload_fail_closed");

    // Case 1: SDK `lib/` exists with bridge beside it, but `libtbb.so.12` is missing.
    let incomplete_root = tmp.join("incomplete_native");
    let incomplete_lib = incomplete_root.join("openusd-26.08/lib");
    let incomplete_bridge_dir = incomplete_root.join("bridges/openusd-native");
    fs::create_dir_all(&incomplete_lib).expect("create incomplete lib dir");
    fs::create_dir_all(&incomplete_bridge_dir).expect("create incomplete bridge dir");
    fs::copy(
        &real_bridge,
        incomplete_bridge_dir.join("libpxr_usd_c_bridge.so"),
    )
    .expect("copy bridge");

    let out1 = Command::new(std::env::current_exe().expect("current_exe"))
        .args([
            "--exact",
            "linux_openusd_preload_fails_closed_when_sdk_or_lib_missing",
            "--nocapture",
        ])
        .env_remove(scene::usd_backend::ENV_USD_BRIDGE_DLL)
        .env_remove("BROADSWORD_USD_BRIDGE_DLL")
        .env_remove(scene::usd_backend::ENV_OPENUSD_BRIDGE_DIR)
        .env_remove("FORGE_OPENUSD_DIR")
        .env_remove("BROADSWORD_OPENUSD_DIR")
        .env("FORGE_NATIVE_ROOT", &incomplete_root)
        .env(MODE_ENV, "missing_preload_lib")
        .output()
        .expect("spawn missing_preload_lib check");
    let stdout1 = String::from_utf8_lossy(&out1.stdout);
    let stderr1 = String::from_utf8_lossy(&out1.stderr);
    assert!(
        out1.status.success() && stdout1.contains(&format!("{PASS_MARKER}:missing_preload_lib")),
        "missing_preload_lib check failed: status={:?} stdout={stdout1} stderr={stderr1}",
        out1.status
    );

    // Case 2: Explicit bridge DLL set while SDK has no `lib/` directory.
    let empty_root = tmp.join("empty_native");
    fs::create_dir_all(&empty_root).expect("create empty native root");
    let out2 = Command::new(std::env::current_exe().expect("current_exe"))
        .args([
            "--exact",
            "linux_openusd_preload_fails_closed_when_sdk_or_lib_missing",
            "--nocapture",
        ])
        .env(scene::usd_backend::ENV_USD_BRIDGE_DLL, &real_bridge)
        .env_remove("BROADSWORD_USD_BRIDGE_DLL")
        .env_remove(scene::usd_backend::ENV_OPENUSD_BRIDGE_DIR)
        .env_remove("FORGE_OPENUSD_DIR")
        .env_remove("BROADSWORD_OPENUSD_DIR")
        .env("FORGE_NATIVE_ROOT", &empty_root)
        .env(MODE_ENV, "missing_sdk_lib_dir")
        .output()
        .expect("spawn missing_sdk_lib_dir check");
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    let stderr2 = String::from_utf8_lossy(&out2.stderr);
    assert!(
        out2.status.success() && stdout2.contains(&format!("{PASS_MARKER}:missing_sdk_lib_dir")),
        "missing_sdk_lib_dir check failed: status={:?} stdout={stdout2} stderr={stderr2}",
        out2.status
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_proc_self_status_vm_hwm_and_usd_bench_report_positive_peak_rss() {
    use std::process::Command;

    struct CleanupDir(PathBuf);
    impl Drop for CleanupDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    // Note: `examples/usd_bench.rs` directly unit-tests its shipped `parse_proc_status_vm_hwm_mb`
    // and `peak_rss_mb()` under `app::tests`; this integration test verifies live `/proc/self/status`
    // `VmHWM:` telemetry and executes the built `examples/usd_bench` binary when present.
    fn parse_vm_hwm_mb(status: &str) -> Option<f64> {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmHWM:") {
                let mut parts = rest.split_whitespace();
                let kb: u64 = parts.next()?.parse().ok()?;
                // Linux `/proc/<pid>/status` reports `VmHWM` in kB; treat a unitless value as kB.
                if let Some(unit) = parts.next()
                    && !unit.eq_ignore_ascii_case("kB")
                {
                    return None;
                }
                return Some(kb as f64 / 1024.0);
            }
        }
        None
    }

    // Live /proc/self/status VmHWM read must report positive finite MiB on Linux.
    let status = fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    let live_mb = parse_vm_hwm_mb(&status).expect("parse live VmHWM from /proc/self/status");
    assert!(
        live_mb.is_finite() && live_mb > 0.0,
        "expected positive finite live VmHWM MiB, got {live_mb}"
    );

    // Locate `target/<profile>/examples/usd_bench` from either `target/<profile>/deps/<bin>`
    // or `target/<profile>/build/<pkg>/<hash>/out/<bin>` (if neither layout applies, an outer
    // ancestor named `build` may match harmlessly and fall through to the "not found" note).
    let exe = std::env::current_exe().expect("current_exe");
    let usd_bench = exe
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|n| n == "deps" || n == "build"))
        .and_then(Path::parent)
        .map(|profile_dir| profile_dir.join("examples").join("usd_bench"));
    if let Some(bin) = usd_bench.as_deref().filter(|p| p.is_file()) {
        let tmp = CleanupDir(temp_test_dir("usd_bench_rss"));
        let stage = tmp.0.join("tiny.usda");
        fs::write(
            &stage,
            r#"#usda 1.0
(
    defaultPrim = "Root"
)

def Xform "Root"
{
    def Mesh "Tri"
    {
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 1, 2]
        point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]
    }
}
"#,
        )
        .expect("write tiny.usda");
        let output = Command::new(bin)
            .args(["--mode", "single", "--path"])
            .arg(&stage)
            .args(["--runs", "1"])
            .output()
            .expect("run usd_bench example");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "usd_bench failed: status={:?} stdout={stdout} stderr={stderr}",
            output.status
        );
        let rss_token = stdout
            .split_whitespace()
            .find_map(|tok| tok.strip_prefix("peak_rss_mb="))
            .unwrap_or_else(|| panic!("missing peak_rss_mb= token in usd_bench stdout: {stdout}"));
        let bench_rss_mb: f64 = rss_token
            .parse()
            .unwrap_or_else(|e| panic!("invalid peak_rss_mb={rss_token}: {e}"));
        assert!(
            bench_rss_mb.is_finite() && bench_rss_mb > 0.0,
            "expected usd_bench peak_rss_mb > 0.0 on Linux, got {bench_rss_mb} (stdout={stdout})"
        );
    } else {
        eprintln!(
            "note: examples/usd_bench binary not found at {}; build with `cargo build -p scene --example usd_bench` to also run the live subprocess check",
            usd_bench
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<unknown>".to_string())
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_kitchen_set_openusd_native_export_reimport_roundtrip_parity() {
    use scene::openusd_bridge::export_scene;

    struct CleanupDir(PathBuf);
    impl Drop for CleanupDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let native = PixarNativeUsdBackend::new(true);
    let caps = native.capabilities();
    if !caps.available && std::env::var_os("CI").is_some() {
        eprintln!(
            "skipping linux_kitchen_set_openusd_native_export_reimport_roundtrip_parity: openusd-native is not staged in CI"
        );
        return;
    }
    assert!(
        caps.available,
        "PixarNativeUsdBackend must be provisioned locally on Linux; got: {}",
        caps.backend_version
    );

    let fixtures_dir =
        resolve_from_manifest_or_cwd(NativeLib::UsdFixtures, Some(env!("CARGO_MANIFEST_DIR")))
            .expect("resolve openusd-fixtures");
    let kitchen_path = fixtures_dir.join("Kitchen_set.usd");

    let opts = UsdLoadOptions::default();
    let nat_orig = native
        .load_render_scene(&kitchen_path, &opts)
        .expect("PixarNative load Kitchen_set.usd");
    assert_eq!(nat_orig.backend, UsdBackendKind::PixarNative);
    assert_eq!(nat_orig.prims.len(), 2742);
    assert_eq!(nat_orig.meshes.len(), 1788);
    assert_eq!(nat_orig.total_triangle_count(), 536_949);
    assert!(
        nat_orig.metrics.composition_errors.is_empty(),
        "nat_orig composition_errors: {:?}",
        nat_orig.metrics.composition_errors
    );

    let core_scene = nat_orig
        .to_scene()
        .expect("convert native Kitchen_set to Scene");
    assert_eq!(core_scene.hierarchy.nodes.len(), nat_orig.prims.len());
    assert_eq!(core_scene.meshes.len(), nat_orig.meshes.len());

    let tmp = CleanupDir(temp_test_dir("kitchen_native_roundtrip"));
    let pure_rust = PureRustUsdBackend::new(true);

    for ext in ["usda", "usdc"] {
        let exported_path = tmp.0.join(format!("kitchen_roundtrip.{ext}"));
        export_scene(&core_scene, &exported_path)
            .unwrap_or_else(|e| panic!("export Kitchen_set to .{ext}: {e}"));
        let meta = fs::metadata(&exported_path).expect("stat exported stage");
        assert!(meta.len() > 0, "exported .{ext} stage must be non-empty");

        let nat_re = native
            .load_render_scene(&exported_path, &opts)
            .unwrap_or_else(|e| panic!("PixarNative re-import .{ext}: {e}"));
        let rust_re = pure_rust
            .load_render_scene(&exported_path, &opts)
            .unwrap_or_else(|e| panic!("PureRust re-import .{ext}: {e}"));

        assert_eq!(nat_re.backend, UsdBackendKind::PixarNative);
        assert_eq!(rust_re.backend, UsdBackendKind::PureRust);
        assert!(
            nat_re.metrics.composition_errors.is_empty(),
            ".{ext} native re-import composition_errors: {:?}",
            nat_re.metrics.composition_errors
        );
        assert!(
            rust_re.metrics.composition_errors.is_empty(),
            ".{ext} pure-rust re-import composition_errors: {:?}",
            rust_re.metrics.composition_errors
        );

        // Structural counts preserved through export -> native & pure-rust re-import.
        assert_eq!(
            nat_re.prims.len(),
            nat_orig.prims.len(),
            ".{ext} prim count"
        );
        assert_eq!(
            nat_re.meshes.len(),
            nat_orig.meshes.len(),
            ".{ext} mesh count"
        );
        assert_eq!(
            nat_re.total_triangle_count(),
            nat_orig.total_triangle_count(),
            ".{ext} triangle count"
        );
        assert_eq!(
            nat_re.total_vertex_count(),
            nat_orig.total_vertex_count(),
            ".{ext} vertex count"
        );
        assert_eq!(
            rust_re.prims.len(),
            nat_re.prims.len(),
            ".{ext} rust vs native prims"
        );
        assert_eq!(
            rust_re.meshes.len(),
            nat_re.meshes.len(),
            ".{ext} rust vs native meshes"
        );
        assert_eq!(
            rust_re.total_triangle_count(),
            nat_re.total_triangle_count(),
            ".{ext} rust vs native tris"
        );
        assert_eq!(
            rust_re.total_vertex_count(),
            nat_re.total_vertex_count(),
            ".{ext} rust vs native verts"
        );

        // Prim-by-prim world transform parity between PixarNative and PureRust on the re-imported stage.
        let mut max_xform_diff = 0.0_f64;
        for (rp, np) in rust_re.prims.iter().zip(nat_re.prims.iter()) {
            assert_eq!(rp.path, np.path, ".{ext} prim path order mismatch");
            for r in 0..4 {
                for c in 0..4 {
                    max_xform_diff = max_xform_diff
                        .max((rp.world_transform_f64[r][c] - np.world_transform_f64[r][c]).abs());
                }
            }
        }
        assert!(
            max_xform_diff <= 1e-4,
            ".{ext} re-import world_transform_f64 parity diff {max_xform_diff:e} > 1e-4"
        );

        // Mesh topology and vertex coordinate parity across all 1788 re-imported meshes.
        let mut max_pos_diff = 0.0_f32;
        for (rm, nm) in rust_re.meshes.iter().zip(nat_re.meshes.iter()) {
            assert_eq!(rm.path, nm.path, ".{ext} mesh path mismatch");
            assert_eq!(rm.points.len(), nm.points.len(), ".{ext} mesh points len");
            assert_eq!(
                rm.triangle_indices, nm.triangle_indices,
                ".{ext} mesh triangle indices mismatch at {}",
                rm.path
            );
            for (rp, np) in rm.points.iter().zip(nm.points.iter()) {
                for axis in 0..3 {
                    max_pos_diff = max_pos_diff.max((rp[axis] - np[axis]).abs());
                }
            }
        }
        assert!(
            max_pos_diff <= 1e-5,
            ".{ext} re-import mesh vertex parity diff {max_pos_diff:e} > 1e-5"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_original_atelier_openusd_native_export_reimport_roundtrip_parity() {
    use scene::openusd_bridge::export_scene;

    struct CleanupDir(PathBuf);
    impl Drop for CleanupDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let native = PixarNativeUsdBackend::new(true);
    let caps = native.capabilities();
    if !caps.available && std::env::var_os("CI").is_some() {
        eprintln!(
            "skipping linux_original_atelier_openusd_native_export_reimport_roundtrip_parity: openusd-native is not staged in CI"
        );
        return;
    }
    assert!(
        caps.available,
        "PixarNativeUsdBackend must be provisioned locally on Linux; got: {}",
        caps.backend_version
    );

    let stage_path = original_stage_dir().join("atelier_stage.usda");

    let opts = UsdLoadOptions::default();
    let nat_orig = native
        .load_render_scene(&stage_path, &opts)
        .expect("PixarNative load atelier_stage.usda");
    assert_eq!(nat_orig.backend, UsdBackendKind::PixarNative);
    assert_eq!(nat_orig.prims.len(), 5372);
    assert_eq!(nat_orig.meshes.len(), 2188);
    assert_eq!(nat_orig.total_vertex_count(), 102_154);
    assert_eq!(nat_orig.total_triangle_count(), 98_124);
    assert!(
        nat_orig.metrics.composition_errors.is_empty(),
        "nat_orig composition_errors: {:?}",
        nat_orig.metrics.composition_errors
    );

    let core_scene = nat_orig
        .to_scene()
        .expect("convert native atelier_stage to Scene");
    assert_eq!(core_scene.hierarchy.nodes.len(), nat_orig.prims.len());
    assert_eq!(core_scene.meshes.len(), nat_orig.meshes.len());

    let tmp = CleanupDir(temp_test_dir("atelier_native_roundtrip"));
    let pure_rust = PureRustUsdBackend::new(true);

    for ext in ["usda", "usdc"] {
        let exported_path = tmp.0.join(format!("atelier_roundtrip.{ext}"));
        export_scene(&core_scene, &exported_path)
            .unwrap_or_else(|e| panic!("export atelier_stage to .{ext}: {e}"));
        let meta = fs::metadata(&exported_path).expect("stat exported stage");
        assert!(meta.len() > 0, "exported .{ext} stage must be non-empty");

        let nat_re = native
            .load_render_scene(&exported_path, &opts)
            .unwrap_or_else(|e| panic!("PixarNative re-import .{ext}: {e}"));
        let rust_re = pure_rust
            .load_render_scene(&exported_path, &opts)
            .unwrap_or_else(|e| panic!("PureRust re-import .{ext}: {e}"));

        assert_eq!(nat_re.backend, UsdBackendKind::PixarNative);
        assert_eq!(rust_re.backend, UsdBackendKind::PureRust);
        assert!(
            nat_re.metrics.composition_errors.is_empty(),
            ".{ext} native re-import composition_errors: {:?}",
            nat_re.metrics.composition_errors
        );
        assert!(
            rust_re.metrics.composition_errors.is_empty(),
            ".{ext} pure-rust re-import composition_errors: {:?}",
            rust_re.metrics.composition_errors
        );

        assert_eq!(
            nat_re.prims.len(),
            nat_orig.prims.len(),
            ".{ext} prim count"
        );
        assert_eq!(
            nat_re.meshes.len(),
            nat_orig.meshes.len(),
            ".{ext} mesh count"
        );
        assert_eq!(
            nat_re.total_triangle_count(),
            nat_orig.total_triangle_count(),
            ".{ext} triangle count"
        );
        assert_eq!(
            nat_re.total_vertex_count(),
            nat_orig.total_vertex_count(),
            ".{ext} vertex count"
        );
        assert_eq!(
            rust_re.prims.len(),
            nat_re.prims.len(),
            ".{ext} rust vs native prims"
        );
        assert_eq!(
            rust_re.meshes.len(),
            nat_re.meshes.len(),
            ".{ext} rust vs native meshes"
        );
        assert_eq!(
            rust_re.total_triangle_count(),
            nat_re.total_triangle_count(),
            ".{ext} rust vs native tris"
        );
        assert_eq!(
            rust_re.total_vertex_count(),
            nat_re.total_vertex_count(),
            ".{ext} rust vs native verts"
        );

        let mut max_xform_diff = 0.0_f64;
        for (rp, np) in rust_re.prims.iter().zip(nat_re.prims.iter()) {
            assert_eq!(rp.path, np.path, ".{ext} prim path order mismatch");
            for r in 0..4 {
                for c in 0..4 {
                    max_xform_diff = max_xform_diff
                        .max((rp.world_transform_f64[r][c] - np.world_transform_f64[r][c]).abs());
                }
            }
        }
        assert!(
            max_xform_diff <= 1e-4,
            ".{ext} re-import world_transform_f64 parity diff {max_xform_diff:e} > 1e-4"
        );

        let mut max_pos_diff = 0.0_f32;
        for (rm, nm) in rust_re.meshes.iter().zip(nat_re.meshes.iter()) {
            assert_eq!(rm.path, nm.path, ".{ext} mesh path mismatch");
            assert_eq!(rm.points.len(), nm.points.len(), ".{ext} mesh points len");
            assert_eq!(
                rm.triangle_indices, nm.triangle_indices,
                ".{ext} mesh triangle indices mismatch at {}",
                rm.path
            );
            for (rp, np) in rm.points.iter().zip(nm.points.iter()) {
                for axis in 0..3 {
                    max_pos_diff = max_pos_diff.max((rp[axis] - np[axis]).abs());
                }
            }
        }
        assert!(
            max_pos_diff <= 1e-5,
            ".{ext} re-import mesh vertex parity diff {max_pos_diff:e} > 1e-5"
        );
    }
}
