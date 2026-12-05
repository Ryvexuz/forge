use foundation::aabb::Aabb3;
use foundation::rng::Rng;
use foundation::spatial_hash::SpatialHash;
use foundation::vec::Vec3;

#[test]
fn spatial_hash_matches_brute_force() {
    let mut rng = Rng::from_seed(0x0301);
    let mut grid = SpatialHash::new(2.0);
    let mut boxes = Vec::new();
    for i in 0..500 {
        let p = Vec3::new(rng.range_f32(-20.0, 20.0), rng.range_f32(-20.0, 20.0), rng.range_f32(-20.0, 20.0));
        let ext = Vec3::new(rng.range_f32(0.1, 2.5), rng.range_f32(0.1, 2.5), rng.range_f32(0.1, 2.5));
        let b = Aabb3::new(p - ext, p + ext);
        grid.insert(b, i);
        boxes.push(b);
    }

    let mut out = Vec::new();
    for _ in 0..50 {
        let q_c = Vec3::new(rng.range_f32(-20.0, 20.0), rng.range_f32(-20.0, 20.0), rng.range_f32(-20.0, 20.0));
        let q_e = Vec3::new(rng.range_f32(0.5, 4.0), rng.range_f32(0.5, 4.0), rng.range_f32(0.5, 4.0));
        let q = Aabb3::new(q_c - q_e, q_c + q_e);

        grid.query_aabb(q, &mut out);
        out.sort_unstable();

        let expected: Vec<usize> = boxes
            .iter()
            .enumerate()
            .filter_map(|(idx, b)| if b.intersects(q) { Some(idx) } else { None })
            .collect();
        assert_eq!(out, expected);
    }
}
