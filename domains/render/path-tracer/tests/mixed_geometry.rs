//! Direct triangles and shared prototypes must survive either insertion order,
//! repeated expansion, BVH sorting and subsequent edits.
use gpu::compute_rt::{GpuRtMaterial, MAT_EMISSIVE, RtInstance, RtScene};
use path_tracer::embree_rt::{
    CpuRtAccel, CpuRtBackend, EmbreeError, build_cpu_rt_accel_with_dir, resolve_hit_triangle,
};

fn direct(s: &mut RtScene, x: f32, mat: u32) {
    s.add_triangle(
        [x - 0.4, -0.5, 0.0],
        [x + 0.4, -0.5, 0.0],
        [x, 0.5, 0.0],
        mat,
    );
}

fn scene() -> RtScene {
    let mut s = RtScene::new();
    for _ in 0..2 {
        s.add_material(GpuRtMaterial::default());
    }
    let mut local = RtScene::new();
    direct(&mut local, 0.0, 0);
    s.add_prototype(&local.triangles);
    s
}

fn instance(s: &mut RtScene, x: f32) {
    let mut i = RtInstance::identity(0);
    i.transform[3] = x;
    i.material_id = 1;
    s.add_instance(i);
}

fn check_accels(s: &RtScene, check: impl Fn(CpuRtBackend, &dyn CpuRtAccel)) {
    let missing = std::env::temp_dir().join("mixed-scene-no-embree");
    assert!(!missing.exists());
    let mut automatic = CpuRtBackend::Embree4;
    for (backend, dir) in [
        (CpuRtBackend::BuiltinBvh, None),
        (CpuRtBackend::Auto, Some(missing.as_path())),
        (CpuRtBackend::Embree4, None),
        (CpuRtBackend::Auto, None),
    ] {
        let accel = match build_cpu_rt_accel_with_dir(s, backend, dir) {
            Err(e @ EmbreeError::MissingDirectory { .. }) if backend == CpuRtBackend::Embree4 => {
                for var in [
                    "FORGE_NATIVE_ROOT",
                    "FORGE_EMBREE_DIR",
                    "BROADSWORD_EMBREE_DIR",
                ] {
                    assert!(
                        std::env::var_os(var).is_none(),
                        "{var} set but Embree unavailable: {e}"
                    );
                }
                eprintln!("SKIP explicit Embree4 coverage: {e}");
                automatic = CpuRtBackend::BuiltinBvh;
                continue;
            }
            result => result.unwrap(),
        };
        let required = match (backend, dir) {
            (CpuRtBackend::Auto, Some(_)) => CpuRtBackend::BuiltinBvh,
            (CpuRtBackend::Auto, None) => automatic,
            _ => backend,
        };
        assert_eq!(accel.backend(), required);
        check(backend, accel.as_ref());
    }
}

// Geometry is analytically disjoint, even for hits sharing a material.
fn verify(s: &RtScene, expected: &[(f32, u32)]) {
    check_accels(s, |backend, accel| {
        let dir = [0.0, 0.0, -1.0];
        for &(x, material) in expected {
            let eye = [x, 0.0, 2.0];
            assert!(!accel.occluded(eye, dir, 0.01, 1.99));
            let hit = accel
                .intersect_closest(eye, dir, 0.01, 2.01)
                .unwrap_or_else(|| panic!("{} lost x={x}", accel.backend_label()));
            assert!((hit.t - 2.0).abs() < 1e-5);
            let (tri, _) = resolve_hit_triangle(s, accel, hit);
            assert_eq!(tri.p0, [x - 0.4, -0.5, 0.0], "{backend:?} x={x}");
            assert_eq!(tri.material_id, material);
        }
        assert!(!accel.occluded([0.0, 0.0, 2.0], dir, 0.01, 5.0));
        assert_eq!(accel.triangle_count(), expected.len());
        println!(
            "{backend:?} -> {} hits={} logical={}",
            accel.backend_label(),
            expected.len(),
            s.logical_triangle_count()
        );
    });
    assert_eq!(s.logical_triangle_count(), expected.len());
}

fn exercise(flat_first: bool) {
    let mut s = scene();
    if flat_first {
        direct(&mut s, 2.0, 0);
    }
    instance(&mut s, -2.0);
    if !flat_first {
        direct(&mut s, 2.0, 0);
    }
    let mut expected = vec![(-2.0, 1), (2.0, 0)];
    verify(&s, &expected);
    for _ in 0..2 {
        s.materialize_world_triangles().unwrap();
        assert_eq!(s.triangles.len(), expected.len());
        verify(&s, &expected);
    }
    for i in 3..10 {
        direct(&mut s, i as f32, 0);
        expected.push((i as f32, 0));
    }
    s.build_bvh().unwrap();
    verify(&s, &expected);
    instance(&mut s, -4.0);
    expected.push((-4.0, 1));
    s.build_bvh().unwrap();
    assert_eq!(s.triangles.len(), expected.len());
    verify(&s, &expected);
    direct(&mut s, 10.0, 0);
    expected.push((10.0, 0));
    s.build_bvh().unwrap();
    verify(&s, &expected);
}

#[test]
fn direct_then_instance() {
    exercise(true);
}

#[test]
fn instance_then_direct() {
    exercise(false);
}

#[test]
fn sorted_direct_hits_with_the_same_material_keep_their_identity() {
    let mut s = scene();
    let mut expected = Vec::new();
    for i in (1..=8).rev() {
        direct(&mut s, i as f32, 0);
        expected.push((i as f32, 0));
    }
    instance(&mut s, 10.0);
    expected.push((10.0, 1));
    s.build_bvh().unwrap();
    verify(&s, &expected);
}

#[test]
fn flat_oracle_and_pure_instance_counts() {
    let mut flat = scene();
    direct(&mut flat, -2.0, 1);
    direct(&mut flat, 2.0, 0);
    verify(&flat, &[(-2.0, 1), (2.0, 0)]);
    let mut s = scene();
    instance(&mut s, -2.0);
    s.materialize_world_triangles().unwrap();
    verify(&s, &[(-2.0, 1)]);
}

#[test]
fn mixed_emitters_are_extracted_once() {
    let mut s = scene();
    for mat in &mut s.materials {
        mat.material_type = MAT_EMISSIVE;
        mat.emission = [1.0; 3];
    }
    instance(&mut s, -2.0);
    direct(&mut s, 2.0, 0);
    s.materialize_world_triangles().unwrap();
    for _ in 0..2 {
        s.build_bvh().unwrap();
        assert_eq!(s.lights.len(), 2);
        assert_eq!(s.triangles.len(), 2);
        for (i, t) in s.triangles.iter().enumerate() {
            let light = &s.lights[t.light_id as usize];
            assert_eq!(light.tri_index, i as u32);
            assert_eq!(light.p0, t.p0);
        }
    }
}

#[test]
fn shared_emitter_has_a_distinct_light_for_each_instance() {
    let mut s = scene();
    s.materials[1].material_type = MAT_EMISSIVE;
    s.materials[1].emission = [1.0; 3];
    instance(&mut s, 4.0);
    instance(&mut s, -4.0);
    for x in 1..4 {
        direct(&mut s, x as f32, 0);
    }
    s.ensure_lights_ready().unwrap();
    check_accels(&s, |backend, accel| {
        for (id, x) in [4.0, -4.0].into_iter().enumerate() {
            let hit = accel
                .intersect_closest([x, 0., 2.], [0., 0., -1.], 0.01, 2.01)
                .unwrap();
            let (tri, _) = resolve_hit_triangle(&s, accel, hit);
            assert_eq!(tri.light_id, id as u32);
            assert_eq!(tri.p0, s.lights[id].p0);
        }
        println!("{backend:?} -> {} emitter hits=2", accel.backend_label());
    });
    let check_lights = |s: &RtScene| {
        assert_eq!(s.lights.len(), 2);
        for (id, x) in [4.0, -4.0].into_iter().enumerate() {
            let p0 = [x - 0.4, -0.5, 0.0];
            let index = s.triangles.iter().position(|t| t.p0 == p0).unwrap();
            assert_eq!(s.triangles[index].light_id, id as u32);
            assert_eq!(s.lights[id].tri_index, index as u32);
            assert_eq!(s.lights[id].p0, p0);
        }
    };
    s.materialize_world_triangles().unwrap();
    check_lights(&s);
    s.build_bvh().unwrap();
    check_lights(&s);
    direct(&mut s, 5.0, 0); // Force fresh extraction and another BVH sort.
    s.build_bvh().unwrap();
    check_lights(&s);
}

#[test]
fn cached_geometry_cannot_hide_invalid_instance() {
    let mut s = scene();
    instance(&mut s, -2.0);
    direct(&mut s, 2.0, 0);
    s.materialize_world_triangles().unwrap();
    s.instances[0].prototype_id = 5;
    assert!(s.materialize_world_triangles().is_err());
    assert!(s.build_bvh().is_err());
    assert!(matches!(
        build_cpu_rt_accel_with_dir(&s, CpuRtBackend::BuiltinBvh, None),
        Err(EmbreeError::InvalidInput(_))
    ));
}
