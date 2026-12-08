use foundation::mat::{DMat3, DMat4, Mat3, Mat4};
use foundation::vec::{DVec3, Vec3};

#[test]
fn mat3_and_mat4_reference() {
    let m3 = Mat3::from_cols(
        Vec3::new(2.0, 0.0, 0.0),
        Vec3::new(0.0, 4.0, 0.0),
        Vec3::new(0.0, 0.0, 0.5),
    );
    assert!((m3.determinant() - 4.0).abs() < 1e-6);
    let inv3 = m3.inverse().unwrap();
    assert!((m3 * inv3).approx_eq(Mat3::IDENTITY, 1e-6));

    let singular = Mat3::from_cols(Vec3::X, Vec3::X * 2.0, Vec3::Y);
    assert_eq!(singular.inverse(), None);

    let t = Mat4::from_translation(Vec3::new(10.0, -3.0, 5.0));
    let s = Mat4::from_scale(Vec3::new(2.0, 3.0, 4.0));
    let m = t * s;
    assert!(m.transform_point(Vec3::new(1.0, 1.0, 1.0)).approx_eq(Vec3::new(12.0, 0.0, 9.0), 1e-5));
    let inv4 = m.inverse().unwrap();
    assert!((m * inv4).approx_eq(Mat4::IDENTITY, 1e-5));
}

#[test]
fn dmat4_look_at_and_perspective() {
    let view = DMat4::look_at_rh(
        DVec3::new(0.0, 0.0, 5.0),
        DVec3::ZERO,
        DVec3::Y,
    );
    let p_view = view.transform_point(DVec3::ZERO);
    assert!(p_view.approx_eq(DVec3::new(0.0, 0.0, -5.0), 1e-12));

    let proj = DMat4::perspective_rh(core::f64::consts::FRAC_PI_2, 1.0, 1.0, 100.0);
    let near_pt = proj.transform_point(DVec3::new(0.0, 0.0, -1.0));
    let far_pt = proj.transform_point(DVec3::new(0.0, 0.0, -100.0));
    assert!((near_pt.z - 0.0).abs() < 1e-12);
    assert!((far_pt.z - 1.0).abs() < 1e-12);
    assert!((DMat3::IDENTITY * DVec3::new(1.0, 2.0, 3.0)).approx_eq(DVec3::new(1.0, 2.0, 3.0), 1e-12));
}
