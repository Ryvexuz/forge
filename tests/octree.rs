use foundation::aabb::Aabb3;
use foundation::octree::Octree;
use foundation::rng::Rng;
use foundation::vec::Vec3;

#[test]
fn octree_matches_brute_force() {
    let mut rng = Rng::from_seed(0x0302);
    let mut tree = Octree::new(Aabb3::new(Vec3::splat(-50.0), Vec3::splat(50.0)));
    let mut boxes = Vec::new();
    for i in 0..600 {
        let p = Vec3::new(rng.range_f32(-55.0, 55.0), rng.range_f32(-55.0, 55.0), rng.range_f32(-55.0, 55.0));
        let ext = Vec3::new(rng.range_f32(0.1, 2.0), rng.range_f32(0.1, 2.0), rng.range_f32(0.1, 2.0));
        let b = Aabb3::new(p - ext, p + ext);
        tree.insert(b, i);
        boxes.push(b);
    }

    let mut out = Vec::new();
    for _ in 0..50 {
        let q_c = Vec3::new(rng.range_f32(-50.0, 50.0), rng.range_f32(-50.0, 50.0), rng.range_f32(-50.0, 50.0));
        let q_e = Vec3::new(rng.range_f32(0.5, 5.0), rng.range_f32(0.5, 5.0), rng.range_f32(0.5, 5.0));
        let q = Aabb3::new(q_c - q_e, q_c + q_e);

        tree.query_aabb(q, &mut out);
        out.sort_unstable();

        let expected: Vec<usize> = boxes
            .iter()
            .enumerate()
            .filter_map(|(idx, b)| if b.intersects(q) { Some(idx) } else { None })
            .collect();
        assert_eq!(out, expected);
    }
}
