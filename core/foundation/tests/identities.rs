use foundation::mat::{DMat3, DMat4, Mat3, Mat4};
use foundation::quat::{DQuat, Quat};
use foundation::rng::Rng;
use foundation::transform::{DTransform, Transform};
use foundation::vec::{DVec3, Vec3};

#[test]
fn fuzz_identities_100k_f32() {
    let mut rng = Rng::from_seed(0x0000_2000_1f32);
    for _ in 0..100_000 {
        let axis = Vec3::new(
            rng.range_f32(-1.0, 1.0),
            rng.range_f32(-1.0, 1.0),
            rng.range_f32(-1.0, 1.0),
        );
        if axis.length_sq() < 1e-4 {
            continue;
        }
        let q = Quat::from_axis_angle(axis, rng.range_f32(-core::f32::consts::PI, core::f32::consts::PI));
        let v = Vec3::new(rng.range_f32(-10.0, 10.0), rng.range_f32(-10.0, 10.0), rng.range_f32(-10.0, 10.0));
        let r = q.rotate_vec(v);
        assert!(q.inverse().rotate_vec(r).approx_eq(v, 5e-4));
        assert!(r.approx_eq(q.to_mat3() * v, 5e-4));

        let m3 = q.to_mat3() * Mat3::from_diagonal(Vec3::new(
            rng.range_f32(0.5, 3.0),
            rng.range_f32(0.5, 3.0),
            rng.range_f32(0.5, 3.0),
        ));
        let inv3 = m3.inverse().unwrap();
        assert!((m3 * inv3).approx_eq(Mat3::IDENTITY, 1e-4));

        let t1 = Transform::new(
            Vec3::new(rng.range_f32(-20.0, 20.0), rng.range_f32(-20.0, 20.0), rng.range_f32(-20.0, 20.0)),
            q,
            Vec3::splat(rng.range_f32(0.25, 4.0)),
        );
        let inv_t = t1.try_inverse().unwrap();
        let prod = t1.try_compose(inv_t).unwrap();
        assert!(prod.approx_eq(Transform::IDENTITY, 2e-4));

        let m4 = t1.to_mat4();
        let inv4 = m4.inverse().unwrap();
        assert!((m4 * inv4).approx_eq(Mat4::IDENTITY, 2e-4));
    }
}

#[test]
fn fuzz_identities_100k_f64() {
    let mut rng = Rng::from_seed(0x0000_2000_2f64);
    for _ in 0..100_000 {
        let axis = DVec3::new(
            rng.range_f64(-1.0, 1.0),
            rng.range_f64(-1.0, 1.0),
            rng.range_f64(-1.0, 1.0),
        );
        if axis.length_sq() < 1e-6 {
            continue;
        }
        let q = DQuat::from_axis_angle(axis, rng.range_f64(-core::f64::consts::PI, core::f64::consts::PI));
        let v = DVec3::new(rng.range_f64(-10.0, 10.0), rng.range_f64(-10.0, 10.0), rng.range_f64(-10.0, 10.0));
        let r = q.rotate_vec(v);
        assert!(q.inverse().rotate_vec(r).approx_eq(v, 1e-11));
        assert!(r.approx_eq(q.to_mat3() * v, 1e-11));

        let m3 = q.to_mat3() * DMat3::from_diagonal(DVec3::new(
            rng.range_f64(0.5, 3.0),
            rng.range_f64(0.5, 3.0),
            rng.range_f64(0.5, 3.0),
        ));
        let inv3 = m3.inverse().unwrap();
        assert!((m3 * inv3).approx_eq(DMat3::IDENTITY, 1e-11));

        let t1 = DTransform::new(
            DVec3::new(rng.range_f64(-20.0, 20.0), rng.range_f64(-20.0, 20.0), rng.range_f64(-20.0, 20.0)),
            q,
            DVec3::splat(rng.range_f64(0.25, 4.0)),
        );
        let inv_t = t1.try_inverse().unwrap();
        let prod = t1.try_compose(inv_t).unwrap();
        assert!(prod.approx_eq(DTransform::IDENTITY, 1e-10));

        let m4 = t1.to_mat4();
        let inv4 = m4.inverse().unwrap();
        assert!((m4 * inv4).approx_eq(DMat4::IDENTITY, 1e-10));
    }
}
