use foundation::aabb::{Aabb3, DAabb3};
use foundation::mat::DMat4;
use foundation::vec::{DVec3, Vec3};

#[test]
fn aabb_reference() {
    let b = Aabb3::from_points(&[
        Vec3::new(-1.0, 2.0, 0.0),
        Vec3::new(3.0, -4.0, 5.0),
    ]);
    assert_eq!(b.min, Vec3::new(-1.0, -4.0, 0.0));
    assert_eq!(b.max, Vec3::new(3.0, 2.0, 5.0));
    assert_eq!(b.center(), Vec3::new(1.0, -1.0, 2.5));
    assert_eq!(b.extents(), Vec3::new(2.0, 3.0, 2.5));
    assert!((b.surface_area() - 2.0 * (4.0 * 6.0 + 6.0 * 5.0 + 5.0 * 4.0)).abs() < 1e-5);
    assert!(b.contains_point(Vec3::new(0.0, 0.0, 2.0)));
    assert!(!b.contains_point(Vec3::new(3.1, 0.0, 2.0)));

    let other = Aabb3::new(Vec3::new(2.0, 1.0, 4.0), Vec3::new(10.0, 10.0, 10.0));
    assert!(b.intersects(other));

    let db = DAabb3::new(DVec3::new(-1.0, -1.0, -1.0), DVec3::new(1.0, 1.0, 1.0));
    let shifted = db.transform(DMat4::from_translation(DVec3::new(5.0, 0.0, 0.0)));
    assert!(shifted.min.approx_eq(DVec3::new(4.0, -1.0, -1.0), 1e-12));
    assert!(shifted.max.approx_eq(DVec3::new(6.0, 1.0, 1.0), 1e-12));

    let box_c = DAabb3::from_center_half_extents(DVec3::new(1.0, 2.0, 3.0), DVec3::splat(0.5));
    assert!(box_c.is_valid());
    assert!(box_c.is_finite());
    let expanded = box_c.expand(0.25);
    assert!(expanded.min.approx_eq(DVec3::new(0.25, 1.25, 2.25), 1e-12));
    assert!(expanded.max.approx_eq(DVec3::new(1.75, 2.75, 3.75), 1e-12));
    assert!(box_c.overlaps(expanded));
    assert!(!DAabb3::EMPTY.is_valid());
    assert_eq!(box_c.merge(expanded), expanded);
}
