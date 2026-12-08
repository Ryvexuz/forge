use foundation::aabb::Aabb3;
use foundation::intersect::{
    closest_point_on_aabb, closest_point_on_segment, closest_point_on_triangle,
    dclosest_point_triangle_with_feature, dclosest_points_segment_segment, dray_triangle, ray_aabb,
    ray_plane, ray_sphere, ray_triangle, DRay, DTriangle, Plane, Ray, Sphere, TriFeature,
    Triangle,
};
use foundation::vec::{DVec3, Vec3};

#[test]
fn ray_and_closest_point_reference() {
    let ray = Ray::new(Vec3::new(0.0, 0.0, 5.0), Vec3::new(0.0, 0.0, -1.0));
    let plane = Plane::from_point_normal(Vec3::ZERO, Vec3::Z);
    assert!((ray_plane(ray, plane).unwrap() - 5.0).abs() < 1e-6);

    let sphere = Sphere {
        center: Vec3::ZERO,
        radius: 2.0,
    };
    assert!((ray_sphere(ray, sphere).unwrap() - 3.0).abs() < 1e-6);

    let box3 = Aabb3::new(Vec3::splat(-1.0), Vec3::splat(1.0));
    assert!((ray_aabb(ray, box3, 100.0).unwrap() - 4.0).abs() < 1e-6);

    let tri = Triangle {
        a: Vec3::new(-1.0, -1.0, 0.0),
        b: Vec3::new(1.0, -1.0, 0.0),
        c: Vec3::new(0.0, 2.0, 0.0),
    };
    let (t, u, v) = ray_triangle(ray, tri).unwrap();
    assert!((t - 5.0).abs() < 1e-6);
    assert!(u >= 0.0 && v >= 0.0 && u + v <= 1.0);

    let miss = Ray::new(Vec3::new(10.0, 10.0, 5.0), Vec3::new(0.0, 0.0, -1.0));
    assert_eq!(ray_triangle(miss, tri), None);

    assert_eq!(
        closest_point_on_segment(Vec3::new(0.5, 3.0, 0.0), Vec3::ZERO, Vec3::X),
        Vec3::new(0.5, 0.0, 0.0)
    );
    assert_eq!(
        closest_point_on_aabb(Vec3::new(2.0, 0.0, -3.0), box3),
        Vec3::new(1.0, 0.0, -1.0)
    );
    assert!(closest_point_on_triangle(Vec3::new(0.0, 0.0, 4.0), tri).approx_eq(Vec3::ZERO, 1e-6));

    let dray = DRay::new(DVec3::new(0.0, 0.0, 3.0), DVec3::new(0.0, 0.0, -1.0));
    let dtri = DTriangle {
        a: DVec3::new(-1.0, -1.0, 0.0),
        b: DVec3::new(1.0, -1.0, 0.0),
        c: DVec3::new(0.0, 1.0, 0.0),
    };
    assert!((dray_triangle(dray, dtri).unwrap().0 - 3.0).abs() < 1e-12);
}

#[test]
fn triangle_voronoi_features_and_segment_segment_closest_points() {
    let a = DVec3::new(0.0, 0.0, 0.0);
    let b = DVec3::new(2.0, 0.0, 0.0);
    let c = DVec3::new(0.0, 2.0, 0.0);

    let (cp_va, bary_va, feat_va) = dclosest_point_triangle_with_feature(DVec3::new(-1.0, -1.0, 1.0), a, b, c);
    assert_eq!(cp_va, a);
    assert_eq!(bary_va, [1.0, 0.0, 0.0]);
    assert_eq!(feat_va, TriFeature::Vertex(0));

    let (cp_vb, bary_vb, feat_vb) = dclosest_point_triangle_with_feature(DVec3::new(3.0, -1.0, 0.0), a, b, c);
    assert_eq!(cp_vb, b);
    assert_eq!(bary_vb, [0.0, 1.0, 0.0]);
    assert_eq!(feat_vb, TriFeature::Vertex(1));

    let (cp_vc, bary_vc, feat_vc) = dclosest_point_triangle_with_feature(DVec3::new(-1.0, 3.0, 0.0), a, b, c);
    assert_eq!(cp_vc, c);
    assert_eq!(bary_vc, [0.0, 0.0, 1.0]);
    assert_eq!(feat_vc, TriFeature::Vertex(2));

    let (cp_e0, bary_e0, feat_e0) = dclosest_point_triangle_with_feature(DVec3::new(1.0, -1.0, 0.0), a, b, c);
    assert!(cp_e0.approx_eq(DVec3::new(1.0, 0.0, 0.0), 1e-12));
    assert!((bary_e0[0] - 0.5).abs() < 1e-12 && (bary_e0[1] - 0.5).abs() < 1e-12);
    assert_eq!(feat_e0, TriFeature::Edge(0));

    let (cp_e1, _, feat_e1) = dclosest_point_triangle_with_feature(DVec3::new(2.0, 2.0, 0.0), a, b, c);
    assert!(cp_e1.approx_eq(DVec3::new(1.0, 1.0, 0.0), 1e-12));
    assert_eq!(feat_e1, TriFeature::Edge(1));

    let (cp_e2, _, feat_e2) = dclosest_point_triangle_with_feature(DVec3::new(-1.0, 1.0, 0.0), a, b, c);
    assert!(cp_e2.approx_eq(DVec3::new(0.0, 1.0, 0.0), 1e-12));
    assert_eq!(feat_e2, TriFeature::Edge(2));

    let (cp_f, bary_f, feat_f) = dclosest_point_triangle_with_feature(DVec3::new(0.5, 0.5, 4.0), a, b, c);
    assert!(cp_f.approx_eq(DVec3::new(0.5, 0.5, 0.0), 1e-12));
    assert!((bary_f[0] + bary_f[1] + bary_f[2] - 1.0).abs() < 1e-12);
    assert_eq!(feat_f, TriFeature::Face);

    // Skew segments in 3D: (t,0,0) and (0,s,1) => closest at (0,0,0) and (0,0,1).
    let (s, t, c1, c2) = dclosest_points_segment_segment(
        DVec3::new(-1.0, 0.0, 0.0),
        DVec3::new(1.0, 0.0, 0.0),
        DVec3::new(0.0, -1.0, 1.0),
        DVec3::new(0.0, 1.0, 1.0),
    );
    assert!((s - 0.5).abs() < 1e-12);
    assert!((t - 0.5).abs() < 1e-12);
    assert!(c1.approx_eq(DVec3::new(0.0, 0.0, 0.0), 1e-12));
    assert!(c2.approx_eq(DVec3::new(0.0, 0.0, 1.0), 1e-12));
}
