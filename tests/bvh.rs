use foundation::bvh::Bvh;
use foundation::intersect::{ray_triangle, Ray, Triangle};
use foundation::rng::Rng;
use foundation::vec::Vec3;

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
            if let Some((t, _, _)) = ray_triangle(ray, *tri) {
                if t <= t_max && brute_best.map_or(true, |(_, bt)| t < bt) {
                    brute_best = Some((idx, t));
                }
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
