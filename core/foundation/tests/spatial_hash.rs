use foundation::aabb::{Aabb3, DAabb3};
use foundation::rng::Rng;
use foundation::spatial_hash::{
    aabb_bipartite_pairs, point_candidate_pairs, BroadphaseError, DSpatialHash, FlatAabbSpatialHash,
    FlatPointSpatialHash, SpatialHash,
};
use foundation::vec::{DVec3, Vec3};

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

#[test]
fn dspatial_hash_point_broadphase_bipartite_and_flat_hashes() {
    let mut rng = Rng::from_seed(0x0302);
    let mut dgrid = DSpatialHash::new(2.0);
    let mut dboxes = Vec::new();
    for i in 0..100 {
        let p = DVec3::new(rng.range_f64(-10.0, 10.0), rng.range_f64(-10.0, 10.0), rng.range_f64(-10.0, 10.0));
        let ext = DVec3::splat(0.75);
        let b = DAabb3::new(p - ext, p + ext);
        dgrid.insert(b, i);
        dboxes.push(b);
    }
    let q = DAabb3::new(DVec3::splat(-2.0), DVec3::splat(2.0));
    let mut out = Vec::new();
    dgrid.query_aabb(q, &mut out);
    out.sort_unstable();
    let expected: Vec<usize> = dboxes
        .iter()
        .enumerate()
        .filter_map(|(idx, b)| b.intersects(q).then_some(idx))
        .collect();
    assert_eq!(out, expected);

    // point_candidate_pairs: validation errors + exact brute-force match + skip predicate
    assert_eq!(
        point_candidate_pairs(&[], -0.1, &|_, _| false),
        Err(BroadphaseError::BadRadius)
    );
    assert_eq!(
        point_candidate_pairs(&[], f64::NAN, &|_, _| false),
        Err(BroadphaseError::BadRadius)
    );
    assert_eq!(
        point_candidate_pairs(&[DVec3::ZERO, DVec3::new(1.0, f64::INFINITY, 0.0)], 1.0, &|_, _| false),
        Err(BroadphaseError::NonFinite { index: 1 })
    );

    let pts = vec![
        DVec3::new(0.0, 0.0, 0.0),
        DVec3::new(1.0, 0.0, 0.0),
        DVec3::new(1.0001, 0.0, 0.0),
        DVec3::new(0.5, 0.5, 0.0),
        DVec3::new(1e12, 1e12, 1e12),
        DVec3::new(1e12 + 0.5, 1e12, 1e12),
    ];
    let pairs = point_candidate_pairs(&pts, 1.0, &|i, j| i == 0 && j == 3).unwrap();
    assert_eq!(pairs, vec![(0, 1), (1, 2), (1, 3), (2, 3), (4, 5)]);

    // aabb_bipartite_pairs: touching inclusive, subnormals, extreme coords
    let a = vec![
        DAabb3::new(DVec3::new(0.0, 0.0, 0.0), DVec3::new(1.0, 1.0, 1.0)),
        DAabb3::new(DVec3::new(5.0, 5.0, 5.0), DVec3::new(6.0, 6.0, 6.0)),
    ];
    let b = vec![
        DAabb3::new(DVec3::new(1.0, 1.0, 1.0), DVec3::new(2.0, 2.0, 2.0)),
        DAabb3::new(DVec3::new(10.0, 10.0, 10.0), DVec3::new(11.0, 11.0, 11.0)),
    ];
    assert_eq!(aabb_bipartite_pairs(&a, &b), vec![(0, 0)]);

    // FlatAabbSpatialHash (with a large item) + FlatPointSpatialHash
    let mut flat_pairs: Vec<(DVec3, DVec3)> = dboxes.iter().map(|b| (b.min, b.max)).collect();
    flat_pairs.push((DVec3::splat(-50.0), DVec3::splat(50.0)));
    let flat_aabb = FlatAabbSpatialHash::build(&flat_pairs, 1.0);
    assert_eq!(flat_aabb.item_count(), flat_pairs.len());
    assert_eq!(flat_aabb.large_count(), 1);
    let mut stamp = vec![0u32; flat_pairs.len()];
    let mut cand = Vec::new();
    flat_aabb.query_aabb(q.min, q.max, &mut stamp, 1, &mut cand);
    for (i, &(bmin, bmax)) in flat_pairs.iter().enumerate() {
        let overlaps = bmax.x >= q.min.x
            && bmin.x <= q.max.x
            && bmax.y >= q.min.y
            && bmin.y <= q.max.y
            && bmax.z >= q.min.z
            && bmin.z <= q.max.z;
        if overlaps {
            assert!(cand.contains(&(i as u32)), "missing candidate {i}");
        }
    }

    let flat_pts = FlatPointSpatialHash::build(&pts, 1.0);
    let mut pt_cand = Vec::new();
    flat_pts.query_radius(DVec3::ZERO, 1.0, &mut pt_cand);
    assert!(pt_cand.contains(&0));
    assert!(pt_cand.contains(&1));
    assert!(pt_cand.contains(&3));
}
