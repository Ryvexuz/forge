//! Direct triangles and shared prototypes must survive either insertion order,
//! repeated expansion, BVH sorting and subsequent edits.
use gpu::compute_rt::{GpuRtMaterial, MAT_EMISSIVE, RtInstance, RtScene};
use path_tracer::embree_rt::{
    CpuRtBackend, EmbreeError, build_cpu_rt_accel_with_dir, resolve_hit_triangle,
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

// Geometry is analytically disjoint. Every ray must recover the material of
// its own triangle, including after the world-space BVH has reordered items.
fn verify(s: &RtScene, expected: &[(f32, u32)]) {
    let missing = std::env::temp_dir().join("mixed-scene-no-embree");
    assert!(!missing.exists());
    for (backend, dir) in [
        (CpuRtBackend::BuiltinBvh, None),
        (CpuRtBackend::Auto, Some(missing.as_path())),
        (CpuRtBackend::Auto, None),
    ] {
        let accel = build_cpu_rt_accel_with_dir(s, backend, dir).unwrap();
        if dir.is_some() {
            assert_eq!(accel.backend(), CpuRtBackend::BuiltinBvh);
        }
        let dir = [0.0, 0.0, -1.0];
        for &(x, material) in expected {
            let eye = [x, 0.0, 2.0];
            assert!(!accel.occluded(eye, dir, 0.01, 1.99));
            let hit = accel
                .intersect_closest(eye, dir, 0.01, 2.01)
                .unwrap_or_else(|| panic!("{} lost x={x}", accel.backend_label()));
            assert!((hit.t - 2.0).abs() < 1e-5);
            assert_eq!(
                resolve_hit_triangle(s, accel.as_ref(), hit).0.material_id,
                material
            );
        }
        assert!(!accel.occluded([0.0, 0.0, 2.0], dir, 0.01, 5.0));
        assert_eq!(accel.triangle_count(), expected.len());
        println!(
            "{} hits={} logical={}",
            accel.backend_label(),
            expected.len(),
            s.logical_triangle_count()
        );
    }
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
