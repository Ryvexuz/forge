use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use gpu::compute_rt::{GpuRtMaterial, GpuRtTriangle, INVALID_ID, MAT_DIFFUSE, RtInstance, RtMeshPrototype, RtScene};
use path_tracer::embree_rt::{
    CpuRtAccel, CpuRtBackend, Embree4Accel, EmbreeApi, EmbreeDevice, EmbreeError, EmbreeScene,
    StudioBvhAccel, build_cpu_rt_accel_with_dir, resolve_hit_triangle,
};

fn temp_test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "broadsword_embree_adv_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
    ));
    fs::create_dir(&dir).expect("create fresh temp dir");
    dir
}

fn make_tri(p0: [f32; 3], p1: [f32; 3], p2: [f32; 3], mat_id: u32) -> GpuRtTriangle {
    let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
    let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
    let n = [0.0, 0.0, 1.0];
    GpuRtTriangle {
        p0,
        material_id: mat_id,
        e1,
        light_id: INVALID_ID,
        e2,
        flags: 0,
        n0: n,
        tangent_sign: 1.0,
        n1: n,
        _pad1: 0,
        n2: n,
        _pad2: 0,
        t0: [1.0, 0.0, 0.0],
        _pad3: 0,
        t1: [1.0, 0.0, 0.0],
        _pad4: 0,
        t2: [1.0, 0.0, 0.0],
        _pad5: 0,
        uv0: [0.0, 0.0],
        uv1: [1.0, 0.0],
        uv2: [0.0, 1.0],
        _pad6: [0, 0],
    }
}

fn single_tri_rt_scene() -> RtScene {
    let mut scene = RtScene::default();
    scene.materials.push(GpuRtMaterial {
        base_color: [0.7, 0.2, 0.2],
        material_type: MAT_DIFFUSE,
        ..GpuRtMaterial::default()
    });
    scene.triangles.push(make_tri(
        [-1.0, -1.0, 0.0],
        [1.0, -1.0, 0.0],
        [0.0, 1.0, 0.0],
        0,
    ));
    scene
}

fn instanced_rt_scene() -> RtScene {
    let mut scene = RtScene::default();
    scene.materials.push(GpuRtMaterial {
        base_color: [0.2, 0.6, 0.8],
        material_type: MAT_DIFFUSE,
        ..GpuRtMaterial::default()
    });
    scene.prototypes.push(RtMeshPrototype {
        tri_offset: 0,
        tri_count: 1,
    });
    scene.proto_triangles.push(make_tri(
        [-0.5, -0.5, 0.0],
        [0.5, -0.5, 0.0],
        [0.0, 0.5, 0.0],
        0,
    ));
    scene.instances.push(RtInstance {
        prototype_id: 0,
        material_id: 0,
        transform: [
            1.0, 0.0, 0.0, 2.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, -3.0,
        ],
    });
    scene
}

#[test]
fn missing_and_corrupt_dll_fallback_gracefully_to_builtin_bvh() {
    let missing_dir = temp_test_dir("missing").join("does_not_exist");
    assert!(matches!(
        EmbreeApi::load_from_dir(&missing_dir),
        Err(EmbreeError::MissingDirectory { .. })
    ));

    let scene = single_tri_rt_scene();

    // Auto falls back cleanly to StudioBvh when Embree directory is invalid.
    let accel_auto = build_cpu_rt_accel_with_dir(&scene, CpuRtBackend::Auto, Some(&missing_dir))
        .expect("Auto should fall back to BuiltinBvh on missing dir");
    assert_eq!(accel_auto.backend(), CpuRtBackend::BuiltinBvh);
    assert!(accel_auto.intersect_closest([0.0, 0.0, 2.0], [0.0, 0.0, -1.0], 1e-4, 100.0).is_some());

    // Explicit Embree4 returns Err cleanly without panic.
    assert!(build_cpu_rt_accel_with_dir(&scene, CpuRtBackend::Embree4, Some(&missing_dir)).is_err());

    // Corrupt DLL bytes inside bin/embree4.dll must fail DynLib load and fall back cleanly.
    let corrupt_dir = temp_test_dir("corrupt");
    let bin_dir = corrupt_dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("create corrupt bin dir");
    #[cfg(windows)]
    let dll_name = "embree4.dll";
    #[cfg(target_os = "linux")]
    let dll_name = "libembree4.so";
    #[cfg(target_os = "macos")]
    let dll_name = "libembree4.dylib";
    fs::write(bin_dir.join(dll_name), b"not a valid PE/ELF shared library").expect("write fake dll");

    assert!(matches!(
        EmbreeApi::load_from_dir(&corrupt_dir),
        Err(EmbreeError::DynLib(_))
    ));
    let accel_fallback = build_cpu_rt_accel_with_dir(&scene, CpuRtBackend::Auto, Some(&corrupt_dir))
        .expect("Auto must survive corrupt DLL and fall back to BuiltinBvh");
    assert_eq!(accel_fallback.backend(), CpuRtBackend::BuiltinBvh);

    let _ = fs::remove_dir_all(&corrupt_dir);
    let _ = fs::remove_dir_all(missing_dir.parent().unwrap());
}

#[test]
fn cpu_rt_backend_cli_parser_covers_variants() {
    assert_eq!(CpuRtBackend::parse("auto").unwrap(), CpuRtBackend::Auto);
    assert_eq!(CpuRtBackend::parse("embree").unwrap(), CpuRtBackend::Embree4);
    assert_eq!(CpuRtBackend::parse("embree4").unwrap(), CpuRtBackend::Embree4);
    assert_eq!(CpuRtBackend::parse("bvh").unwrap(), CpuRtBackend::BuiltinBvh);
    assert_eq!(CpuRtBackend::parse("builtin").unwrap(), CpuRtBackend::BuiltinBvh);
    assert!(CpuRtBackend::parse("cuda-warp").is_err());
}

#[test]
fn embree_validation_nan_rays_instancing_and_bvh_parity() {
    let api = match EmbreeApi::load_default() {
        Ok(api) => api,
        Err(e) => {
            // CI and the native Swarm lane both set FORGE_NATIVE_ROOT.
            for name in ["FORGE_NATIVE_ROOT", "FORGE_EMBREE_DIR", "BROADSWORD_EMBREE_DIR"] {
                assert!(std::env::var_os(name).is_none(), "{name} set but Embree unavailable: {e}");
            }
            eprintln!("optional local Embree checks unavailable: {e}");
            return;
        }
    };
    let device = EmbreeDevice::new(api).expect("rtcNewDevice");
    assert!(device.version() >= 40500, "unexpected Embree version {}", device.version());

    let mut scene = EmbreeScene::new(Arc::clone(&device)).expect("rtcNewScene");

    // 1. Reject out-of-bounds triangle index cleanly without calling into C.
    let verts = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let bad_idx = [[0, 1, 99]];
    assert!(matches!(
        scene.add_triangle_mesh(&verts, &bad_idx),
        Err(EmbreeError::InvalidTriangleIndex {
            tri_index: 0,
            vertex_index: 99,
            vertex_count: 3
        })
    ));

    // 2. Reject NaN/Inf vertices cleanly.
    let nan_verts = [[f32::NAN, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    assert!(matches!(
        scene.add_triangle_mesh(&nan_verts, &[[0, 1, 2]]),
        Err(EmbreeError::NonFiniteData(_))
    ));

    // 3. Shared buffer geometry + instancing validation & intersection.
    let mut proto = EmbreeScene::new(Arc::clone(&device)).expect("proto scene");
    proto
        .add_triangle_mesh_shared(verts.to_vec(), vec![[0, 1, 2]])
        .expect("add_triangle_mesh_shared");
    // Uncommitted prototype must fail cleanly.
    let proto_uncommitted = Arc::new(proto);
    let ident = [
        1.0, 0.0, 0.0, 5.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
    ];
    assert!(matches!(
        scene.add_instance(&proto_uncommitted, &ident, None),
        Err(EmbreeError::InvalidInput(_))
    ));

    let mut proto = Arc::try_unwrap(proto_uncommitted).unwrap_or_else(|_| panic!("sole owner"));
    proto.commit().expect("commit proto");
    let proto = Arc::new(proto);

    let nan_xform = [
        1.0, 0.0, 0.0, f32::INFINITY,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
    ];
    assert!(matches!(
        scene.add_instance(&proto, &nan_xform, None),
        Err(EmbreeError::NonFiniteData(_))
    ));

    scene.add_instance(&proto, &ident, Some(7)).expect("add_instance");
    scene.commit().expect("commit scene");
    assert!(scene.bounds().is_some());

    // 4. Adversarial rays (NaN, Inf, zero dir, invalid t interval) return None / false safely.
    assert!(scene.intersect1([f32::NAN, 0.25, 2.0], [0.0, 0.0, -1.0], 1e-4, 100.0).is_none());
    assert!(scene.intersect1([5.25, 0.25, 2.0], [f32::INFINITY, 0.0, -1.0], 1e-4, 100.0).is_none());
    assert!(scene.intersect1([5.25, 0.25, 2.0], [0.0, 0.0, 0.0], 1e-4, 100.0).is_none());
    assert!(scene.intersect1([5.25, 0.25, 2.0], [0.0, 0.0, -1.0], -1.0, 100.0).is_none());
    assert!(scene.intersect1([5.25, 0.25, 2.0], [0.0, 0.0, -1.0], 5.0, 1.0).is_none());
    assert!(!scene.occluded1([f32::NAN, 0.25, 2.0], [0.0, 0.0, -1.0], 1e-4, 100.0));

    // 5. Valid hit & occlusion through instance transform (+5 X offset).
    let hit = scene
        .intersect1([5.25, 0.25, 2.0], [0.0, 0.0, -1.0], 1e-4, 100.0)
        .expect("instanced hit");
    assert!((hit.t - 2.0).abs() < 1e-4, "expected t=2.0, got {}", hit.t);
    assert_eq!(hit.inst_id, 7);
    assert!(scene.occluded1([5.25, 0.25, 2.0], [0.0, 0.0, -1.0], 1e-4, 100.0));
    assert!(!scene.occluded1([0.25, 0.25, 2.0], [0.0, 0.0, -1.0], 1e-4, 100.0));

    // 6. Embree4Accel vs StudioBvhAccel parity on instanced RtScene.
    let rt_scene = instanced_rt_scene();
    let embree_accel = Embree4Accel::from_rt_scene(&rt_scene, None).expect("Embree4Accel");
    let bvh_accel = StudioBvhAccel::from_rt_scene(&rt_scene).expect("StudioBvhAccel");

    let ro = [2.0, 0.0, -1.0];
    let rd = [0.0, 0.0, -1.0];
    let eh = embree_accel
        .intersect_closest(ro, rd, 1e-4, 100.0)
        .expect("Embree instanced hit");
    let bh = bvh_accel
        .intersect_closest(ro, rd, 1e-4, 100.0)
        .expect("BVH instanced hit");
    assert!((eh.t - 2.0).abs() < 1e-4 && (bh.t - 2.0).abs() < 1e-4);
    assert_eq!(eh.inst_idx, 0);
    let (etri, _) = resolve_hit_triangle(&rt_scene, &embree_accel, eh);
    let (btri, _) = resolve_hit_triangle(&rt_scene, &bvh_accel, bh);
    assert_eq!(etri.material_id, btri.material_id);
}

#[test]
fn fallback_rejects_partial_instance_expansion_before_allocation() {
    let missing = std::env::temp_dir().join("no-embree-for-instance-check");
    for defect in ["unknown", "range", "huge"] {
        let mut scene = instanced_rt_scene();
        scene.prototypes.push(RtMeshPrototype {
            tri_offset: if defect == "huge" { u32::MAX } else { 1 },
            tri_count: 1,
        });
        let mut broken = scene.instances[0];
        broken.prototype_id = if defect == "unknown" { 2 } else { 1 };
        scene.instances.push(broken);
        for backend in [CpuRtBackend::BuiltinBvh, CpuRtBackend::Auto] {
            let result = build_cpu_rt_accel_with_dir(&scene, backend, Some(&missing));
            assert!(
                matches!(result, Err(EmbreeError::InvalidInput(_))),
                "{backend:?} accepted malformed {defect} scene"
            );
        }
    }
}

#[test]
fn forced_fallback_preserves_instanced_grid_hits_and_materials() {
    const SIDE: usize = 128;
    let mut scene = instanced_rt_scene();
    scene.materials.push(GpuRtMaterial::default());
    let mut inst = scene.instances[0];
    scene.instances.clear();
    for i in 0..SIDE * SIDE {
        inst.transform[3] = (i % SIDE) as f32;
        inst.transform[7] = (i / SIDE) as f32;
        inst.transform[11] = -((i % 7) as f32);
        inst.material_id = (i % 2) as u32;
        scene.instances.push(inst);
    }
    let missing = std::env::temp_dir().join("no-embree-for-grid-check");
    let begin = std::time::Instant::now();
    let accel = build_cpu_rt_accel_with_dir(&scene, CpuRtBackend::Auto, Some(&missing)).unwrap();
    let elapsed = begin.elapsed();
    assert_eq!(accel.backend(), CpuRtBackend::BuiltinBvh);
    assert_eq!(accel.triangle_count(), SIDE * SIDE);
    let dir = [0.0, 0.0, -1.0];
    for i in 0..SIDE * SIDE {
        let origin = [(i % SIDE) as f32, (i / SIDE) as f32, 1.0];
        let distance = 1.0 + (i % 7) as f32;
        let hit = accel.intersect_closest(origin, dir, 0.001, 10.0).expect("grid cell");
        assert!((hit.t - distance).abs() < 1e-5);
        assert_eq!(hit.tri_idx, i as u32);
        let (tri, _) = resolve_hit_triangle(&scene, accel.as_ref(), hit);
        assert_eq!(tri.material_id, (i % 2) as u32);
        assert!(!accel.occluded(origin, dir, 0.001, distance - 0.01));
    }
    assert!(!accel.occluded([-1.0, 0.0, 1.0], dir, 0.001, 10.0));
    println!("backend={} triangles={} grid_build={elapsed:?}", accel.backend_label(), accel.triangle_count());
}
