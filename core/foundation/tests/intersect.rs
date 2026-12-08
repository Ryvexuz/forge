use foundation::aabb::Aabb3;
use foundation::intersect::{
    closest_point_on_aabb, closest_point_on_segment, closest_point_on_triangle, dray_triangle,
    ray_aabb, ray_plane, ray_sphere, ray_triangle, DRay, DTriangle, Plane, Ray, Sphere, Triangle,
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
