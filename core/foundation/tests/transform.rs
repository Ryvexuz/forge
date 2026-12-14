use foundation::mat::{DMat4, Mat4};
use foundation::quat::{DQuat, Quat};
use foundation::transform::{DSe3, DTransform, Transform, TransformError};
use foundation::vec::{DVec3, Vec3};

#[test]
fn transform_refuses_shear_and_zero_scale() {
    let mut shear = Mat4::IDENTITY;
    shear.cols[1].x = 0.25;
    assert_eq!(Transform::from_mat4(shear), Err(TransformError::ShearDetected));

    let zero = Transform::new(Vec3::ZERO, Quat::IDENTITY, Vec3::new(1.0, 0.0, 1.0));
    assert_eq!(zero.try_inverse(), Err(TransformError::ZeroScale));

    let mut bad_bottom = DMat4::IDENTITY;
    bad_bottom.cols[2].w = 0.5;
    assert_eq!(DTransform::from_mat4(bad_bottom), Err(TransformError::BottomRowInvalid));
}

#[test]
fn transform_compose_and_inverse_reference() {
    let a = Transform::new(
        Vec3::new(1.0, 2.0, 3.0),
        Quat::from_axis_angle(Vec3::Y, 0.7),
        Vec3::splat(2.0),
    );
    let b = Transform::new(
        Vec3::new(-2.0, 0.5, 4.0),
        Quat::from_axis_angle(Vec3::X, -0.4),
        Vec3::splat(0.5),
    );
    let c = a.try_compose(b).unwrap();
    let p = Vec3::new(3.0, -1.0, 2.0);
    assert!(c.transform_point(p).approx_eq(a.transform_point(b.transform_point(p)), 1e-5));

    let inv_a = a.try_inverse().unwrap();
    assert!(inv_a.transform_point(a.transform_point(p)).approx_eq(p, 1e-5));

    let da = DTransform::new(
        DVec3::new(4.0, -1.0, 2.5),
        DQuat::from_euler_xyz(0.2, 0.5, -0.8),
        DVec3::splat(3.0),
    );
    let dinv = da.try_inverse().unwrap();
    let ident = da.try_compose(dinv).unwrap();
    assert!(ident.approx_eq(DTransform::IDENTITY, 1e-11));

    let row_m = a.to_row_mat4().unwrap();
    assert!(row_m.transform_point3(p).approx_eq(a.transform_point(p), 1e-5));

    // DSe3: small-angle exp, general exp, axis-angle, compose, inverse, validate
    let small = DSe3::exp([1e-6, -2e-6, 3e-6, 0.1, 0.2, 0.3]).unwrap();
    assert!(small.validate(1e-9).is_ok());
    let general = DSe3::exp([0.2, -0.4, 0.7, 1.0, -2.0, 0.5]).unwrap();
    assert!(general.validate(1e-9).is_ok());
    let composed = general.compose(&general.inverse());
    assert!(composed.transform_point(DVec3::new(3.0, -1.0, 2.0)).approx_eq(DVec3::new(3.0, -1.0, 2.0), 1e-11));
    assert!(general.transform_dir(DVec3::X).length().approx_eq_check(1.0, 1e-12) || (general.transform_dir(DVec3::X).length() - 1.0).abs() < 1e-12);

    assert_eq!(DSe3::exp([f64::NAN, 0.0, 0.0, 0.0, 0.0, 0.0]), Err(TransformError::NonFinite));
    assert_eq!(DSe3::from_axis_angle(DVec3::ZERO, 1.0, DVec3::ZERO), Err(TransformError::ZeroScale));
}

trait ApproxCheck {
    fn approx_eq_check(self, other: Self, eps: f64) -> bool;
}
impl ApproxCheck for f64 {
    fn approx_eq_check(self, other: Self, eps: f64) -> bool {
        (self - other).abs() <= eps
    }
}

#[test]
fn tiny_anisotropic_scale_must_not_take_the_uniform_shortcut() {
    let p = Transform::new(Vec3::ZERO, Quat::IDENTITY, Vec3::new(1e-5, 5e-5, 1e-5));
    let q = Transform::new(
        Vec3::ZERO,
        Quat::from_axis_angle(Vec3::Z, core::f32::consts::FRAC_PI_4),
        Vec3::ONE,
    );
    assert_eq!(p.try_compose(q), Err(TransformError::ShearDetected));
    let point = Vec3::X * 100_000.;
    assert!(
        p.try_inverse()
            .unwrap()
            .transform_point(p.transform_point(point))
            .approx_eq(point, 0.02)
    );

    let rotated = DTransform::new(
        DVec3::ZERO,
        DQuat::from_axis_angle(DVec3::Z, core::f64::consts::FRAC_PI_4),
        DVec3::new(1e-10, 5e-10, 1e-10),
    );
    assert_eq!(rotated.try_inverse(), Err(TransformError::ShearDetected));
    // A rotation exchanging the two principal axes still has a TRS inverse.
    let swap = DTransform {
        rotation: DQuat::from_axis_angle(DVec3::Z, core::f64::consts::FRAC_PI_2),
        ..rotated
    };
    let point = DVec3::new(1., 2., -4.);
    let inv = swap.try_inverse().unwrap();
    assert!(
        inv.transform_point(swap.transform_point(point))
            .approx_eq(point, 1e-12)
    );
}

#[test]
fn uniform_paths_reject_invalid_input_and_arithmetic_overflow() {
    let bad = DTransform {
        translation: DVec3::new(f64::INFINITY, 0., 0.),
        ..DTransform::IDENTITY
    };
    assert_eq!(bad.try_inverse(), Err(TransformError::NonFinite));
    let bad = Transform {
        rotation: Quat::new(f32::NAN, 0., 0., 0.),
        ..Transform::IDENTITY
    };
    assert_eq!(
        Transform::IDENTITY.try_compose(bad),
        Err(TransformError::NonFinite)
    );
    let large = Transform {
        scale: Vec3::splat(f32::MAX),
        ..Transform::IDENTITY
    };
    assert_eq!(
        large.try_compose(Transform {
            scale: Vec3::splat(2.),
            ..Transform::IDENTITY
        }),
        Err(TransformError::NonFinite)
    );
    let zero = Transform {
        scale: Vec3::ZERO,
        ..Transform::IDENTITY
    };
    assert_eq!(
        zero.try_compose(Transform::IDENTITY),
        Err(TransformError::ZeroScale)
    );
    assert_eq!(
        Transform::IDENTITY.try_compose(zero),
        Err(TransformError::ZeroScale)
    );
}

#[test]
fn affine_decomposition_distinguishes_large_norm_from_overflow() {
    let mut m = Mat4::IDENTITY;
    m.cols[0].x = 1e30;
    let t = Transform::from_mat4(m).unwrap();
    assert_eq!(t.scale, Vec3::new(1e30, 1., 1.));
    m.cols[0].x = f32::MAX;
    m.cols[0].y = f32::MAX;
    assert_eq!(Transform::from_mat4(m), Err(TransformError::NonFinite));
}

#[test]
fn inverse_returns_only_usable_scales() {
    for value in [1e8_f32, -1e8] {
        let huge = Transform {
            scale: Vec3::splat(value),
            ..Transform::IDENTITY
        };
        assert_eq!(huge.try_inverse(), Err(TransformError::ZeroScale));
        let large = Transform {
            scale: Vec3::splat(value * 0.01),
            ..Transform::IDENTITY
        };
        let inv = large.try_inverse().unwrap();
        assert!(
            large
                .try_compose(inv)
                .unwrap()
                .approx_eq(Transform::IDENTITY, 1e-6)
        );
    }
    let huge = DTransform {
        scale: DVec3::splat(1e13),
        ..DTransform::IDENTITY
    };
    assert_eq!(huge.try_inverse(), Err(TransformError::ZeroScale));
    let good = DTransform {
        scale: DVec3::splat(1e11),
        ..DTransform::IDENTITY
    };
    let inv = good.try_inverse().unwrap();
    assert!(
        inv.try_compose(good)
            .unwrap()
            .approx_eq(DTransform::IDENTITY, 1e-14)
    );
}
