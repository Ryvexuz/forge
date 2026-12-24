use foundation::aabb::DAabb3;
use foundation::bvh::{Bvh, DBvh};
use foundation::intersect::{dray_triangle, ray_triangle, DRay, DTriangle, Ray, Triangle};
use foundation::rng::Rng;
use foundation::vec::{DVec3, Vec3};

#[test]
fn bvh_closest_and_any_hit_match_brute_force() {
    let mut rng = Rng::from_seed(0x0303);
    let mut tris = Vec::new();
    for _ in 0..400 {
        let base = Vec3::new(rng.range_f32(-20.0, 20.0), rng.range_f32(-20.0, 20.0), rng.range_f32(-20.0, 20.0));
        let a = base + Vec3::new(rng.range_f32(-1.0, 1.0), rng.range_f32(-1.0, 1.0), rng.range_f32(-1.0, 1.0));
        let b = base + Vec3::new(rng.range_f32(-1.0, 1.0), rng.range_f32(-1.0, 1.0), rng.range_f32(-1.0, 1.0));
        let c = base + Vec3::new(rng.range_f32(-1.0, 1.0), rng.range_f32(-1.0, 1.0), rng.range_f32(-1.0, 1.0));
        tris.push(Triangle { a, b, c });
    }
    let bvh = Bvh::build(tris.clone());

    for _ in 0..100 {
        let origin = Vec3::new(rng.range_f32(-25.0, 25.0), rng.range_f32(-25.0, 25.0), rng.range_f32(-25.0, 25.0));
        let dir = Vec3::new(rng.range_f32(-1.0, 1.0), rng.range_f32(-1.0, 1.0), rng.range_f32(-1.0, 1.0)).normalize();
        if dir.length_sq() == 0.0 {
            continue;
        }
        let ray = Ray::new(origin, dir);
        let t_max = 100.0;

        let mut brute_best: Option<(usize, f32)> = None;
        for (idx, tri) in tris.iter().enumerate() {
            if let Some((t, _, _)) = ray_triangle(ray, *tri)
                && t <= t_max
                && brute_best.is_none_or(|(_, bt)| t < bt)
            {
                brute_best = Some((idx, t));
            }
        }

        let got_closest = bvh.closest_hit(ray, t_max);
        let got_any = bvh.any_hit(ray, t_max);
        assert_eq!(got_any, brute_best.is_some());
        match (got_closest, brute_best) {
            (Some(hit), Some((bidx, bt))) => {
                assert_eq!(hit.tri_index, bidx);
                assert!((hit.t - bt).abs() < 1e-5);
            }
            (None, None) => {}
            _ => panic!("BVH vs brute force mismatch"),
        }
    }
}

#[test]
fn dbvh_closest_any_hit_and_query_aabb_match_brute_force() {
    let mut rng = Rng::from_seed(0x0404);
    let mut tris = Vec::new();
    for _ in 0..200 {
        let base = DVec3::new(
            rng.range_f64(-15.0, 15.0),
            rng.range_f64(-15.0, 15.0),
            rng.range_f64(-15.0, 15.0),
        );
        let a = base + DVec3::new(rng.range_f64(-1.0, 1.0), rng.range_f64(-1.0, 1.0), rng.range_f64(-1.0, 1.0));
        let b = base + DVec3::new(rng.range_f64(-1.0, 1.0), rng.range_f64(-1.0, 1.0), rng.range_f64(-1.0, 1.0));
        let c = base + DVec3::new(rng.range_f64(-1.0, 1.0), rng.range_f64(-1.0, 1.0), rng.range_f64(-1.0, 1.0));
        tris.push(DTriangle { a, b, c });
    }
    let dbvh = DBvh::build(tris.clone());
    assert_eq!(dbvh.len(), 200);
    assert!(!dbvh.is_empty());
    assert!(dbvh.bounds().is_some());

    let q = DAabb3::new(DVec3::splat(-3.0), DVec3::splat(3.0));
    let mut hits = Vec::new();
    dbvh.query_aabb(q, &mut hits);
    hits.sort_unstable();
    let expected_hits: Vec<usize> = tris
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let tb = DAabb3::EMPTY.expand_point(t.a).expand_point(t.b).expand_point(t.c);
            tb.intersects(q).then_some(i)
        })
        .collect();
    assert_eq!(hits, expected_hits);

    for _ in 0..40 {
        let origin = DVec3::new(
            rng.range_f64(-20.0, 20.0),
            rng.range_f64(-20.0, 20.0),
            rng.range_f64(-20.0, 20.0),
        );
        let dir = DVec3::new(
            rng.range_f64(-1.0, 1.0),
            rng.range_f64(-1.0, 1.0),
            rng.range_f64(-1.0, 1.0),
        )
        .normalize();
        if dir.length_sq() == 0.0 {
            continue;
        }
        let ray = DRay::new(origin, dir);
        let mut brute_best: Option<(usize, f64)> = None;
        for (idx, tri) in tris.iter().enumerate() {
            if let Some((t, _, _)) = dray_triangle(ray, *tri)
                && t <= 100.0
                && brute_best.is_none_or(|(_, bt)| t < bt)
            {
                brute_best = Some((idx, t));
            }
        }
        let got = dbvh.closest_hit(ray, 100.0);
        assert_eq!(dbvh.any_hit(ray, 100.0), brute_best.is_some());
        match (got, brute_best) {
            (Some(h), Some((idx, bt))) => {
                assert_eq!(h.tri_index, idx);
                assert!((h.t - bt).abs() < 1e-10);
            }
            (None, None) => {}
            _ => panic!("DBvh vs brute force mismatch"),
        }
    }
}

#[test]
fn triangles_that_shrink_toward_a_point_do_not_overflow_the_search() {
    let mut size = 1e30_f64;
    let tris: Vec<DTriangle> = (0..200)
        .map(|_| {
            size *= 0.5;
            DTriangle {
                a: DVec3::new(size, size, 0.0),
                b: DVec3::new(size * 1.01, size, 0.0),
                c: DVec3::new(size, size * 1.01, size * 0.01),
            }
        })
        .collect();
    let bvh = DBvh::build(tris.clone());
    // Through every box, so that the search has to look into every level.
    let along = DVec3::new(1.0, 1.0, 0.005);
    let ray = DRay::new(-along, along);
    let (mut brute, mut found) = (false, Vec::new());
    for tri in &tris {
        brute |= dray_triangle(ray, *tri).is_some();
    }
    assert_eq!(bvh.closest_hit(ray, f64::INFINITY).is_some(), brute);
    assert_eq!(bvh.any_hit(ray, f64::INFINITY), brute);
    bvh.query_aabb(bvh.bounds().unwrap(), &mut found);
    found.sort_unstable();
    assert_eq!(found, (0..200).collect::<Vec<_>>());
}
