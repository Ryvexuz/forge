//! What our tree says to scenes that are none, to rays that are none, and to many copies.

use gpu::compute_rt::{
    GpuRtMaterial, GpuRtTriangle, INVALID_ID, MAT_DIFFUSE, RtInstance, RtMeshPrototype, RtScene,
};
use path_tracer::accel::{AccelError, CpuRtAccel, resolve_hit_triangle};
use path_tracer::bvh::{Bvh, Triangle};
use path_tracer::math::{Ray, Vec3};
use path_tracer::tree::Use;
use path_tracer::tree_accel::TreeAccel;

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
        transform: [1.0, 0.0, 0.0, 2.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, -3.0],
    });
    scene
}

fn grid_rt_scene() -> RtScene {
    let mut scene = instanced_rt_scene();
    scene.materials.push(GpuRtMaterial {
        base_color: [0.9, 0.9, 0.1],
        material_type: MAT_DIFFUSE,
        ..GpuRtMaterial::default()
    });
    // A 6x6 floor of flat triangles at z = -6 behind the instanced triangle (material 1).
    for iy in 0..6 {
        for ix in 0..6 {
            let x0 = -3.0 + ix as f32;
            let y0 = -3.0 + iy as f32;
            scene.triangles.push(make_tri(
                [x0, y0, -6.0],
                [x0 + 1.0, y0, -6.0],
                [x0, y0 + 1.0, -6.0],
                1,
            ));
            scene.triangles.push(make_tri(
                [x0 + 1.0, y0, -6.0],
                [x0 + 1.0, y0 + 1.0, -6.0],
                [x0, y0 + 1.0, -6.0],
                1,
            ));
        }
    }
    scene
}

/// Made with care and made quickly.
const BOTH: [Use; 2] = [Use::MANY_RAYS, Use::Rays(0)];

#[test]
fn a_scene_without_numbers_is_refused() {
    for to in BOTH {
        let empty = TreeAccel::for_use(&RtScene::default(), to);
        assert!(matches!(empty, Err(AccelError::InvalidInput(_))));
        for bad in [f32::NAN, f32::INFINITY] {
            let mut scene = single_tri_rt_scene();
            scene.triangles[0].e1[1] = bad;
            let flat = TreeAccel::for_use(&scene, to);
            assert!(matches!(flat, Err(AccelError::NonFiniteData(_))));

            let mut scene = instanced_rt_scene();
            scene.proto_triangles[0].p0[2] = bad;
            let part = TreeAccel::for_use(&scene, to);
            assert!(matches!(part, Err(AccelError::NonFiniteData(_))));

            let mut scene = instanced_rt_scene();
            scene.instances[0].transform[3] = bad;
            let copy = TreeAccel::for_use(&scene, to);
            assert!(matches!(copy, Err(AccelError::NonFiniteData(_))));
        }
    }
}

#[test]
fn rays_that_are_none_hit_nothing() {
    let mut scene = instanced_rt_scene();
    scene.instances[0].transform[3] = 5.0;
    scene.instances[0].transform[11] = 0.0;
    for to in BOTH {
        let accel = TreeAccel::for_use(&scene, to).expect("our tree");
        let (from, down) = ([5.0, 0.0, 2.0], [0.0, 0.0, -1.0]);
        for (from, dir, near, far) in [
            ([f32::NAN, 0.0, 2.0], down, 1e-4, 100.0),
            (from, [f32::INFINITY, 0.0, -1.0], 1e-4, 100.0),
            (from, [0.0; 3], 1e-4, 100.0),
            (from, down, -1.0, 100.0),
            (from, down, 5.0, 1.0),
            (from, down, f32::NAN, 100.0),
        ] {
            let hit = accel.intersect_closest(from, dir, near, far);
            assert!(hit.is_none(), "{from:?} {dir:?} {near} {far}: {hit:?}");
            assert!(!accel.occluded(from, dir, near, far));
        }
        let hit = accel
            .intersect_closest(from, down, 1e-4, 100.0)
            .expect("the copy");
        assert!((hit.t - 2.0).abs() < 1e-4, "expected t=2.0, got {}", hit.t);
        assert_eq!(hit.inst_idx, 0);
        assert!(accel.occluded(from, down, 1e-4, 100.0));
        assert!(!accel.occluded([0.0, 0.0, 2.0], down, 1e-4, 100.0));
    }
}

#[test]
fn copies_of_parts_that_are_not_there_are_refused() {
    for defect in ["unknown", "range", "huge"] {
        let mut scene = instanced_rt_scene();
        scene.prototypes.push(RtMeshPrototype {
            tri_offset: if defect == "huge" { u32::MAX } else { 1 },
            tri_count: 1,
        });
        let mut broken = scene.instances[0];
        broken.prototype_id = if defect == "unknown" { 2 } else { 1 };
        scene.instances.push(broken);
        for to in BOTH {
            let result = TreeAccel::for_use(&scene, to);
            assert!(
                matches!(result, Err(AccelError::InvalidInput(_))),
                "accepted malformed {defect} scene"
            );
        }
    }
}

#[test]
fn a_grid_of_copies_keeps_its_hits_and_materials() {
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
    let begin = std::time::Instant::now();
    let accel = TreeAccel::from_rt_scene(&scene).unwrap();
    let elapsed = begin.elapsed();
    assert_eq!(accel.triangle_count(), SIDE * SIDE);
    let dir = [0.0, 0.0, -1.0];
    for i in 0..SIDE * SIDE {
        let origin = [(i % SIDE) as f32, (i / SIDE) as f32, 1.0];
        let distance = 1.0 + (i % 7) as f32;
        let hit = accel
            .intersect_closest(origin, dir, 0.001, 10.0)
            .expect("grid cell");
        assert!((hit.t - distance).abs() < 1e-5);
        // Which copy, and which triangle of its mesh.
        assert_eq!((hit.inst_idx, hit.tri_idx), (i as u32, 0));
        let (tri, _) = resolve_hit_triangle(&scene, hit);
        assert_eq!(tri.material_id, (i % 2) as u32);
        assert!(!accel.occluded(origin, dir, 0.001, distance - 0.01));
    }
    assert!(!accel.occluded([-1.0, 0.0, 1.0], dir, 0.001, 10.0));
    println!(
        "backend={} triangles={} grid_build={elapsed:?}",
        accel.backend_label(),
        accel.triangle_count()
    );
}

/// Hits on the copy and on the floor behind it, and misses beside both, as the slow tree has them.
#[test]
fn a_copy_before_a_floor_is_hit_like_in_the_slow_tree() {
    let scene = grid_rt_scene();
    // The copy stands 2 to the right and 3 back.
    let mut part = scene.proto_triangles[0];
    part.p0 = [part.p0[0] + 2.0, part.p0[1], part.p0[2] - 3.0];
    let corners: Vec<Triangle> = scene
        .direct_triangles()
        .iter()
        .chain([&part])
        .map(|t| {
            let at = |e: [f32; 3]| -> Vec3 {
                let p: [f64; 3] = std::array::from_fn(|i| f64::from(t.p0[i] + e[i]));
                Vec3::new(p[0], p[1], p[2])
            };
            Triangle::from_vertices_flat(at([0.0; 3]), at(t.e1), at(t.e2), t.material_id, 1e4)
                .expect("a triangle")
        })
        .collect();
    let slow = Bvh::build(corners, 1000, 1e4).expect("the slow tree");
    for to in BOTH {
        let accel = TreeAccel::for_use(&scene, to).expect("our tree");
        let (mut hits, mut misses) = (0, 0);
        for i in 0..41 * 41 {
            let from = [
                -4.0 + 0.2 * (i % 41) as f32 + 0.013,
                -4.0 + 0.2 * (i / 41) as f32 + 0.007,
                2.0,
            ];
            let ray = Ray::new(
                Vec3::new(from[0].into(), from[1].into(), from[2].into()),
                Vec3::new(0.0, 0.0, -1.0),
                1e-4,
                100.0,
            )
            .expect("a ray");
            let ours = accel.intersect_closest(from, [0.0, 0.0, -1.0], 1e-4, 100.0);
            match (ours, slow.intersect(&ray)) {
                (Some(ours), Some(slow)) => {
                    hits += 1;
                    assert!((f64::from(ours.t) - slow.t).abs() < 1e-4, "{from:?}");
                    let (tri, _) = resolve_hit_triangle(&scene, ours);
                    assert_eq!(tri.material_id, slow.material_id, "{from:?}");
                }
                (None, None) => misses += 1,
                (ours, slow) => panic!("{from:?}: ours {ours:?}, slow {slow:?}"),
            }
        }
        assert!(hits > 400 && misses > 100, "{hits} hits, {misses} misses");
    }
}
