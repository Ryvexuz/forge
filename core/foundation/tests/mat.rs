use foundation::mat::{DMat3, DMat4, DRowMat3, Mat3, Mat4, RowMat4};
use foundation::quat::Quat;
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

#[test]
fn row_mat3_row_mat4_trs_and_col_conversions() {
    let r3 = DRowMat3::from_axis_angle(DVec3::Z, core::f64::consts::FRAC_PI_2);
    assert!((r3.determinant() - 1.0).abs() < 1e-12);
    assert!(r3.mul_vec(DVec3::X).approx_eq(DVec3::Y, 1e-12));
    assert!(r3.mul(&r3.transpose()).to_col_major().approx_eq(DMat3::IDENTITY, 1e-12));

    let skewed = DRowMat3::from_rows([[2.0, 0.3, 0.0], [0.0, 3.0, 0.1], [0.0, 0.0, 1.0]]);
    let ortho = skewed.orthonormalize(1e-12).unwrap();
    assert!((ortho.determinant() - 1.0).abs() < 1e-12);
    assert_eq!(DRowMat3::ZERO.orthonormalize(1e-12), None);

    let t = Vec3::new(3.0, -2.0, 5.0);
    let q = Quat::from_xyzw_f64_normalized(0.0, 0.0, 1.0, 1.0).unwrap();
    let s = Vec3::new(2.0, 0.5, 4.0);
    let trs = RowMat4::from_trs(t, q, s).unwrap();
    let inv = RowMat4::inverse_trs(t, q, s).unwrap();
    let prod = trs.mul(&inv);
    for (r, row) in prod.m.iter().enumerate() {
        for (c, &val) in row.iter().enumerate() {
            let expected = if r == c { 1.0 } else { 0.0 };
            assert!((val - expected).abs() < 1e-5);
        }
    }
    let pt = Vec3::new(1.0, -3.0, 2.0);
    assert!(inv.transform_point3(trs.transform_point3(pt)).approx_eq(pt, 1e-4));

    // Singular scale and non-finite inputs return None.
    assert_eq!(RowMat4::inverse_trs(t, q, Vec3::new(1.0, 0.0, 1.0)), None);
    assert_eq!(RowMat4::from_trs(Vec3::new(f32::NAN, 0.0, 0.0), q, s), None);

    // RowMat4 <-> Mat4 transpose round-trip and look_at / perspective_rh_no consistency.
    let col = trs.to_col_major();
    assert_eq!(RowMat4::from_col_major(col), trs);

    let view = RowMat4::look_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y);
    assert!(view.transform_point3(Vec3::ZERO).approx_eq(Vec3::new(0.0, 0.0, -5.0), 1e-5));
    let proj_gl = RowMat4::perspective(core::f32::consts::FRAC_PI_2, 1.0, 1.0, 100.0);
    assert_eq!(
        proj_gl.to_col_major(),
        Mat4::perspective_rh_no(core::f32::consts::FRAC_PI_2, 1.0, 1.0, 100.0)
    );
    let rot_y = RowMat4::rotation_y(0.5);
    assert_eq!(rot_y.to_col_major(), Mat4::rotation_y(0.5));
}
