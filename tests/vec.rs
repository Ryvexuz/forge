use foundation::vec::{DVec2, DVec3, DVec4, Vec2, Vec3, Vec4};

#[test]
fn vec_reference_values() {
    let a = Vec3::new(3.0, 4.0, 0.0);
    assert!((a.length() - 5.0).abs() < 1e-6);
    assert!((a.normalize().x - 0.6).abs() < 1e-6);
    assert!((a.normalize().y - 0.8).abs() < 1e-6);

    assert_eq!(Vec3::X.cross(Vec3::Y), Vec3::Z);
    assert_eq!(Vec3::Y.cross(Vec3::X), -Vec3::Z);
    assert!((Vec3::new(1.0, 2.0, 3.0).dot(Vec3::new(4.0, -5.0, 6.0)) - 12.0).abs() < 1e-6);
    assert_eq!(Vec2::X.perp_dot(Vec2::Y), 1.0);
    assert_eq!(Vec4::new(1.0, 2.0, 3.0, 4.0).truncate(), Vec3::new(1.0, 2.0, 3.0));
}

#[test]
fn dvec_reference_values() {
    let a = DVec3::new(1.0, 2.0, 2.0);
    assert!((a.length() - 3.0).abs() < 1e-12);
    assert!(a.lerp(DVec3::new(4.0, 5.0, 8.0), 0.5).approx_eq(DVec3::new(2.5, 3.5, 5.0), 1e-12));
    assert_eq!(DVec2::new(2.0, 3.0).perp_dot(DVec2::new(5.0, 7.0)), -1.0);
    assert_eq!(DVec3::new(1.0, 2.0, 3.0).extend(1.0), DVec4::new(1.0, 2.0, 3.0, 1.0));
    assert_eq!(DVec3::ZERO.try_normalize(1e-12), None);
}
