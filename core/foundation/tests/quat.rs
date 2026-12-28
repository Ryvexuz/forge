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

/// Around y by a right angle or almost, x and z are hard to tell apart, but the turn has to stay.
#[test]
fn euler_angles_are_the_same_turn_again_wherever_y_stands() {
    let (wide, narrow) = (DVec3::new(1.0, -2.0, 3.0), Vec3::new(1.0, -2.0, 3.0));
    for side in [-90.0_f64, 90.0] {
        for off in [0.0, 1e-9, 1e-6, 1e-4, 1e-3, 0.01, 0.1, 0.3, 1.0, 30.0] {
            for (x, z) in [(0.0, 0.0), (14.0, 0.0), (0.0, -7.5), (120.0, 35.0), (-179.0, 178.0), (90.0, 90.0)] {
                let [rx, ry, rz] = [x, side - side.signum() * off, z].map(f64::to_radians);
                let turn = DQuat::from_euler_xyz(rx, ry, rz);
                let (a, b, c) = turn.to_euler_xyz();
                assert!([a, b, c].iter().all(|angle| angle.abs() <= core::f64::consts::PI));
                let again = DQuat::from_euler_xyz(a, b, c);
                assert!(
                    turn.rotate_vec(wide).approx_eq(again.rotate_vec(wide), 1e-5),
                    "{x} {side} less {off} {z}: {a} {b} {c}"
                );
                let turn = Quat::from_euler_xyz(rx as f32, ry as f32, rz as f32);
                let (a, b, c) = turn.to_euler_xyz();
                let again = Quat::from_euler_xyz(a, b, c);
                // Where the two ways of working it out meet, 32 bits are good for a fiftieth of a degree.
                assert!(
                    turn.rotate_vec(narrow).approx_eq(again.rotate_vec(narrow), 1e-3),
                    "{x} {side} less {off} {z}: {a} {b} {c}"
                );
            }
        }
    }
    // What tilts something that has turned by a right angle is not lost.
    let (x, y, z) = Quat::from_euler_xyz(0.25, core::f32::consts::FRAC_PI_2, 0.0).to_euler_xyz();
    assert!((x - 0.25).abs() < 1e-5 && (y - core::f32::consts::FRAC_PI_2).abs() < 1e-3 && z == 0.0);
}

#[test]
fn a_quarter_turn_around_y_keeps_the_other_angles() {
    let quarter = core::f64::consts::FRAC_PI_2;
    for x in [-170.0_f64, -90.0, -14.0, 0.0, 0.5, 17.0, 90.0, 179.0] {
        for z in [0.0_f64, 25.0, -60.0] {
            for (y, sign) in [(quarter, 1.0), (-quarter, -1.0)] {
                let q = DQuat::from_euler_xyz(x.to_radians(), y, z.to_radians());
                let (rx, ry, rz) = q.to_euler_xyz();
                assert!(DQuat::from_euler_xyz(rx, ry, rz).approx_eq_rotation(q, 1e-7), "{x} {y} {z}");
                if z == 0.0 {
                    assert!((rx - x.to_radians()).abs() < 1e-7 && rz == 0.0, "{x}: {rx} {rz}");
                }
                assert!((ry - sign * quarter).abs() < 1e-7);

                let [fx, fy, fz] = [x.to_radians(), y, z.to_radians()].map(|angle| angle as f32);
                let small = Quat::from_euler_xyz(fx, fy, fz);
                let (rx, ry, rz) = small.to_euler_xyz();
                assert!(Quat::from_euler_xyz(rx, ry, rz).approx_eq_rotation(small, 1e-3), "{x} {y} {z}");
            }
        }
    }
}

#[test]
fn what_stands_upright_is_turned_around_y_alone() {
    for degrees in -179..=179 {
        let y = f64::from(degrees).to_radians();
        let (rx, ry, rz) = DQuat::from_euler_xyz(0.0, y, 0.0).to_least_euler_xyz();
        assert!(rx.abs() < 1e-7 && (ry - y).abs() < 1e-7 && rz.abs() < 1e-7, "{degrees}: {rx} {ry} {rz}");
    }
    let q = DQuat::from_euler_xyz(0.3, 2.1, -0.4);
    let (rx, ry, rz) = q.to_least_euler_xyz();
    assert!((rx - 0.3).abs() < 1e-9 && (ry - 2.1).abs() < 1e-9 && (rz + 0.4).abs() < 1e-9);
}

#[test]
fn a_quarter_turn_around_y_keeps_the_other_angles() {
    let quarter = core::f64::consts::FRAC_PI_2;
    for x in [-170.0_f64, -90.0, -14.0, 0.0, 0.5, 17.0, 90.0, 179.0] {
        for z in [0.0_f64, 25.0, -60.0] {
            for (y, sign) in [(quarter, 1.0), (-quarter, -1.0)] {
                let q = DQuat::from_euler_xyz(x.to_radians(), y, z.to_radians());
                let (rx, ry, rz) = q.to_euler_xyz();
                assert!(DQuat::from_euler_xyz(rx, ry, rz).approx_eq_rotation(q, 1e-7), "{x} {y} {z}");
                if z == 0.0 {
                    assert!((rx - x.to_radians()).abs() < 1e-7 && rz == 0.0, "{x}: {rx} {rz}");
                }
                assert!((ry - sign * quarter).abs() < 1e-7);

                let [fx, fy, fz] = [x.to_radians(), y, z.to_radians()].map(|angle| angle as f32);
                let small = Quat::from_euler_xyz(fx, fy, fz);
                let (rx, ry, rz) = small.to_euler_xyz();
                assert!(Quat::from_euler_xyz(rx, ry, rz).approx_eq_rotation(small, 1e-3), "{x} {y} {z}");
            }
        }
    }
}

#[test]
fn what_stands_upright_is_turned_around_y_alone() {
    for degrees in -179..=179 {
        let y = f64::from(degrees).to_radians();
        let (rx, ry, rz) = DQuat::from_euler_xyz(0.0, y, 0.0).to_least_euler_xyz();
        assert!(rx.abs() < 1e-7 && (ry - y).abs() < 1e-7 && rz.abs() < 1e-7, "{degrees}: {rx} {ry} {rz}");
    }
    let q = DQuat::from_euler_xyz(0.3, 2.1, -0.4);
    let (rx, ry, rz) = q.to_least_euler_xyz();
    assert!((rx - 0.3).abs() < 1e-9 && (ry - 2.1).abs() < 1e-9 && (rz + 0.4).abs() < 1e-9);
}

#[test]
fn quat_xyzw_f64_norm_axis_angle_and_distance() {
    assert_eq!(Quat::from_xyzw_f64_normalized(0.0, 0.0, 0.0, 0.0), None);
    assert_eq!(Quat::from_xyzw_f64_normalized(f32::NAN, 0.0, 0.0, 1.0), None);
    assert_eq!(Quat::from_xyzw_f64_normalized(0.0, f32::INFINITY, 0.0, 1.0), None);

    // Subnormal f32 values would underflow if squared in f32, but succeed in f64.
    let tiny = Quat::from_xyzw_f64_normalized(0.0, 1e-35_f32, 0.0, 1e-35_f32).unwrap();
    let s = core::f32::consts::FRAC_1_SQRT_2;
    assert!((tiny.norm() - 1.0).abs() < 1e-6);
    assert!((tiny.y - s).abs() < 1e-6);
    assert!((tiny.w - s).abs() < 1e-6);
    assert_eq!(tiny.to_xyzw(), [tiny.x, tiny.y, tiny.z, tiny.w]);
    assert_eq!(Quat::from_xyzw(tiny.to_xyzw()), tiny);

    let tol_sq = (f64::EPSILON * 1024.0).powi(2);
    assert_eq!(DQuat::new(0.0, 0.0, 0.0, 0.0).normalize_or_identity(tol_sq), DQuat::IDENTITY);
    assert_eq!(DQuat::new(f64::NAN, 0.0, 0.0, 0.0).normalize_or_identity(tol_sq), DQuat::IDENTITY);

    let rot = DQuat::from_axis_angle(DVec3::Y, 1.2);
    let (axis, angle) = rot.to_axis_angle(tol_sq);
    assert!(axis.approx_eq(DVec3::Y, 1e-12));
    assert!((angle - 1.2).abs() < 1e-12);
    assert!((DQuat::IDENTITY.angular_distance(rot) - 1.2).abs() < 1e-12);
    assert!(rot.angular_distance(-rot) < 1e-12);
}
