use foundation::quat::{DQuat, Quat};
use foundation::vec::{DVec3, Vec3};

#[test]
fn quat_hamilton_and_slerp_reference() {
    let qz = Quat::from_axis_angle(Vec3::Z, core::f32::consts::FRAC_PI_2);
    let rotated = qz.rotate_vec(Vec3::X);
    assert!(rotated.approx_eq(Vec3::Y, 1e-6));

    // Hamilton ij = k
    let i = Quat::new(0.0, 1.0, 0.0, 0.0);
    let j = Quat::new(0.0, 0.0, 1.0, 0.0);
    let k = Quat::new(0.0, 0.0, 0.0, 1.0);
    assert!((i * j).approx_eq_rotation(k, 1e-6));

    let mid = Quat::IDENTITY.slerp(qz, 0.5);
    let mid_rot = mid.rotate_vec(Vec3::X);
    let s = core::f32::consts::FRAC_1_SQRT_2;
    assert!(mid_rot.approx_eq(Vec3::new(s, s, 0.0), 1e-6));
}

#[test]
fn dquat_euler_and_mat3_round_trip() {
    let q = DQuat::from_euler_xyz(0.3, -0.4, 0.9);
    let (rx, ry, rz) = q.to_euler_xyz();
    let q2 = DQuat::from_euler_xyz(rx, ry, rz);
    assert!(q.approx_eq_rotation(q2, 1e-12));

    let m = q.to_mat3();
    let q3 = DQuat::from_mat3(m);
    assert!(q.approx_eq_rotation(q3, 1e-12));
    assert!(q.rotate_vec(DVec3::new(1.0, -2.0, 3.0)).approx_eq(m * DVec3::new(1.0, -2.0, 3.0), 1e-12));
}
