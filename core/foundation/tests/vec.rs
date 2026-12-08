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

#[test]
fn vec_scaled_hypot_recip_and_basis_helpers() {
    let subnormal = DVec3::new(3e-320, 4e-320, 0.0);
    let n_hypot = subnormal.normalize_scaled_hypot();
    assert!((n_hypot.length_hypot() - 1.0).abs() < 1e-12);
    assert!((n_hypot.x - 0.6).abs() < 1e-12);
    assert!((n_hypot.y - 0.8).abs() < 1e-12);
    assert_eq!(DVec3::ZERO.normalize_scaled_hypot(), DVec3::ZERO);

    let huge = DVec3::new(3e300, 4e300, 0.0);
    let n_scaled = huge.try_normalize_scaled().unwrap();
    assert!((n_scaled.length() - 1.0).abs() < 1e-12);
    assert_eq!(DVec3::ZERO.try_normalize_scaled(), None);
    assert_eq!(DVec3::new(f64::NAN, 1.0, 0.0).try_normalize_scaled(), None);
    assert_eq!(DVec3::new(f64::INFINITY, 1.0, 0.0).try_normalize_scaled(), None);

    let recip = Vec3::new(3.0, 4.0, 0.0).normalize_recip();
    assert!(recip.approx_eq(Vec3::new(0.6, 0.8, 0.0), 1e-6));
    assert_eq!(Vec3::ZERO.normalize_recip(), Vec3::ZERO);

    let (u, v) = DVec3::Z.orthonormal_perp_pair(0.7);
    assert!(u.dot(DVec3::Z).abs() < 1e-12);
    assert!(v.dot(DVec3::Z).abs() < 1e-12);
    assert!(u.dot(v).abs() < 1e-12);
    assert!((u.length() - 1.0).abs() < 1e-12);
    assert!((v.length() - 1.0).abs() < 1e-12);

    let rot = DVec3::X.rodrigues_rotate(DVec3::Z, core::f64::consts::FRAC_PI_2);
    assert!(rot.approx_eq(DVec3::Y, 1e-12));

    let f32_arr = DVec3::new(1.5, -2.25, 3.75).to_f32_array();
    assert_eq!(f32_arr, [1.5_f32, -2.25_f32, 3.75_f32]);
    assert_eq!(DVec3::from_f32_array(f32_arr), DVec3::new(1.5, -2.25, 3.75));
}
