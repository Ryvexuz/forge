use std::f64::consts::{FRAC_PI_2, PI};

use animation_core::squad::{QuatSpline, Quatd, SquadError, slerp, squad, squad_control};

const TOL: f64 = 1e-12;

fn qa(axis: [f64; 3], angle: f64) -> Quatd {
    Quatd::from_axis_angle(axis, angle).expect("valid axis")
}

/// Same rotation up to sign.
fn assert_rot_close(a: Quatd, b: Quatd, tol: f64) {
    let d = a.dot(b).abs();
    assert!(
        1.0 - d <= tol,
        "rotations differ: {a:?} vs {b:?} (1-|dot| = {})",
        1.0 - d
    );
}

fn assert_quat_close(a: Quatd, b: Quatd, tol: f64) {
    let diff = [a.w - b.w, a.x - b.x, a.y - b.y, a.z - b.z];
    assert!(
        diff.iter().all(|c| c.abs() <= tol),
        "quats differ: {a:?} vs {b:?} (tol {tol})"
    );
}

fn assert_vec_close(a: [f64; 3], b: [f64; 3], tol: f64) {
    for i in 0..3 {
        assert!(
            (a[i] - b[i]).abs() <= tol,
            "component {i}: {a:?} vs {b:?} (tol {tol})"
        );
    }
}

fn assert_unit(q: Quatd) {
    assert!(
        (q.norm() - 1.0).abs() <= 1e-12,
        "not unit: {q:?} (norm {})",
        q.norm()
    );
}

fn generic_keys() -> Vec<Quatd> {
    vec![
        Quatd::IDENTITY,
        qa([1.0, 0.2, 0.0], 0.9),
        qa([0.1, 1.0, 0.3], 1.4) * qa([1.0, 0.0, 0.0], 0.5),
        qa([0.0, 0.3, 1.0], -1.1),
        qa([1.0, 1.0, 1.0], 2.0),
    ]
}

// ---------------------------------------------------------------- log / exp

#[test]
fn log_exp_round_trip_generic() {
    for (axis, angle) in [
        ([1.0, 0.0, 0.0], 0.3),
        ([0.3, -0.7, 0.2], 1.7),
        ([0.0, 0.0, 1.0], 3.0),
        ([1.0, 2.0, 3.0], -2.5),
        ([0.5, 0.5, -0.1], 5.5), // w < 0 hemisphere
    ] {
        let q = qa(axis, angle);
        let back = q.log().exp();
        assert_quat_close(back, q, 1e-12);
    }
}

#[test]
fn log_is_pure_with_half_angle_magnitude() {
    let q = qa([0.0, 1.0, 0.0], 1.2);
    let l = q.log();
    assert_eq!(l.w, 0.0);
    assert_vec_close(l.vector(), [0.0, 0.6, 0.0], TOL);
}

#[test]
fn exp_log_round_trip_on_pure_vectors() {
    for v in [[0.1, -0.2, 0.3], [1.0, 0.5, -0.25], [0.0, 0.0, 1.5]] {
        let back = Quatd::pure(v).exp().log();
        assert_vec_close(back.vector(), v, 1e-12);
    }
}

#[test]
fn log_and_exp_of_identity() {
    let l = Quatd::IDENTITY.log();
    assert_eq!(l.vector(), [0.0, 0.0, 0.0]);
    assert_quat_close(Quatd::pure([0.0; 3]).exp(), Quatd::IDENTITY, 0.0);
    // Tiny vectors use the small-angle branch and stay unit.
    let tiny = Quatd::pure([1e-14, -2e-14, 0.0]).exp();
    assert_unit(tiny);
    assert_vec_close(tiny.log().vector(), [1e-14, -2e-14, 0.0], 1e-20);
}

#[test]
fn log_of_180_degree_rotation() {
    let q = qa([0.0, 0.0, 1.0], PI);
    assert!(q.w.abs() < 1e-15);
    let l = q.log();
    assert_vec_close(l.vector(), [0.0, 0.0, FRAC_PI_2], 1e-12);
    assert_rot_close(l.exp(), q, 1e-14);
}

#[test]
fn log_of_degenerate_input_is_zero() {
    assert_eq!(Quatd::new(0.0, 0.0, 0.0, 0.0).log().vector(), [0.0; 3]);
    assert_eq!(Quatd::new(f64::NAN, 0.0, 0.0, 0.0).log().vector(), [0.0; 3]);
}

#[test]
fn mul_conj_and_rotate_basics() {
    let q = qa([0.0, 0.0, 1.0], FRAC_PI_2);
    assert_quat_close(q * q.conj(), Quatd::IDENTITY, TOL);
    assert_vec_close(q.rotate([1.0, 0.0, 0.0]), [0.0, 1.0, 0.0], TOL);
    let q2 = q * q;
    assert_rot_close(q2, qa([0.0, 0.0, 1.0], PI), TOL);
    assert!(Quatd::new(0.0, 0.0, 0.0, 1e-13).normalize().is_none());
    assert!(Quatd::from_axis_angle([0.0; 3], 1.0).is_none());
}

// ---------------------------------------------------------------- slerp

#[test]
fn slerp_endpoints() {
    let a = qa([1.0, 0.0, 0.0], 0.4);
    let b = qa([0.0, 1.0, 1.0], 1.9);
    assert_quat_close(slerp(a, b, 0.0).unwrap(), a, TOL);
    assert_quat_close(slerp(a, b, 1.0).unwrap(), b, TOL);
}

#[test]
fn slerp_midpoint_angle_is_half() {
    let a = qa([0.2, 0.3, 0.9], 0.3);
    let b = qa([-0.5, 0.1, 0.4], 2.1);
    let total = a.angle_to(b);
    for t in [0.25, 0.5, 0.8] {
        let m = slerp(a, b, t).unwrap();
        assert_unit(m);
        assert!((a.angle_to(m) - t * total).abs() < 1e-12);
        assert!((m.angle_to(b) - (1.0 - t) * total).abs() < 1e-12);
    }
}

#[test]
fn slerp_takes_short_arc_for_negated_target() {
    let a = Quatd::IDENTITY;
    let b = qa([0.0, 1.0, 0.0], 1.0);
    let m = slerp(a, -b, 0.5).unwrap();
    assert_rot_close(m, qa([0.0, 1.0, 0.0], 0.5), 1e-14);
    assert!(m.dot(a) > 0.0, "result must stay in a's hemisphere");
}

#[test]
fn slerp_small_angle_uses_lerp_fallback() {
    let a = qa([1.0, 0.0, 0.0], 0.1);
    let b = qa([1.0, 0.0, 0.0], 0.1 + 1e-7);
    let m = slerp(a, b, 0.5).unwrap();
    assert_unit(m);
    assert_rot_close(m, qa([1.0, 0.0, 0.0], 0.1 + 0.5e-7), 1e-15);
    // Identical inputs.
    assert_quat_close(slerp(a, a, 0.3).unwrap(), a, TOL);
}

#[test]
fn slerp_rejects_invalid_inputs() {
    let a = Quatd::IDENTITY;
    let zero = Quatd::new(0.0, 0.0, 0.0, 0.0);
    assert_eq!(slerp(a, zero, 0.5), Err(SquadError::InvalidQuaternion));
    assert_eq!(
        slerp(Quatd::new(f64::NAN, 0.0, 0.0, 0.0), a, 0.5),
        Err(SquadError::InvalidQuaternion)
    );
    assert_eq!(slerp(a, a, f64::NAN), Err(SquadError::NonFiniteParameter));
    assert_eq!(
        slerp(a, a, f64::INFINITY),
        Err(SquadError::NonFiniteParameter)
    );
}

// ---------------------------------------------------------------- squad

#[test]
fn squad_interpolates_endpoints_exactly() {
    let keys = generic_keys();
    let s1 = squad_control(keys[0], keys[1], keys[2]).unwrap();
    let s2 = squad_control(keys[1], keys[2], keys[3]).unwrap();
    assert_rot_close(
        squad(keys[1], s1, s2, keys[2], 0.0).unwrap(),
        keys[1],
        1e-14,
    );
    assert_rot_close(
        squad(keys[1], s1, s2, keys[2], 1.0).unwrap(),
        keys[2],
        1e-14,
    );
}

#[test]
fn squad_with_key_controls_equals_slerp() {
    let a = qa([1.0, 0.0, 0.0], 0.2);
    let b = qa([0.0, 1.0, 0.0], 1.3);
    for t in [0.0, 0.1, 0.5, 0.77, 1.0] {
        let s = squad(a, a, b, b, t).unwrap();
        assert_quat_close(s, slerp(a, b, t).unwrap(), 1e-12);
    }
}

#[test]
fn squad_control_is_key_for_collinear_uniform_steps() {
    let axis = [0.3, -0.4, 0.8];
    let s = squad_control(qa(axis, 0.0), qa(axis, 0.5), qa(axis, 1.0)).unwrap();
    assert_rot_close(s, qa(axis, 0.5), 1e-14);
}

#[test]
fn squad_control_aligns_neighbour_hemispheres() {
    let prev = qa([1.0, 0.0, 0.0], 0.3);
    let q = qa([0.0, 1.0, 0.0], 0.7);
    let next = qa([0.0, 0.0, 1.0], 0.4);
    let base = squad_control(prev, q, next).unwrap();
    let flipped = squad_control(-prev, q, -next).unwrap();
    assert_quat_close(base, flipped, 1e-14);
}

// ---------------------------------------------------------------- spline

#[test]
fn spline_interpolates_keys_exactly() {
    let keys = generic_keys();
    let times = [0.0, 0.5, 1.25, 2.0, 3.5];
    let spline = QuatSpline::new(&times, &keys).unwrap();
    for (t, k) in times.iter().zip(&keys) {
        assert_rot_close(spline.sample(*t).unwrap(), *k, 1e-14);
    }
}

#[test]
fn two_key_spline_equals_slerp() {
    let a = qa([0.1, 0.9, -0.2], 0.4);
    let b = qa([0.7, -0.1, 0.5], 2.2);
    let spline = QuatSpline::new(&[1.0, 3.0], &[a, b]).unwrap();
    assert_eq!(spline.controls(), &[a, b]);
    for i in 0..=20 {
        let u = f64::from(i) / 20.0;
        let q = spline.sample(1.0 + 2.0 * u).unwrap();
        assert_quat_close(q, slerp(a, b, u).unwrap(), 1e-12);
    }
}

#[test]
fn constant_axis_uniform_keys_give_linear_angle() {
    let axis = [1.0, 2.0, -2.0];
    let unit = [1.0 / 3.0, 2.0 / 3.0, -2.0 / 3.0];
    let rate = 0.6;
    let times = [0.0, 1.0, 2.0, 3.0, 4.0];
    let keys: Vec<Quatd> = times.iter().map(|t| qa(axis, rate * t)).collect();
    let spline = QuatSpline::new(&times, &keys).unwrap();
    for i in 0..=80 {
        let t = f64::from(i) * 0.05;
        let q = spline.sample(t).unwrap();
        assert_rot_close(q, qa(axis, rate * t), 1e-13);
        let omega = spline.angular_velocity(t).unwrap();
        assert_vec_close(omega, unit.map(|c| c * rate), 1e-6);
    }
}

#[test]
fn constant_axis_nonuniform_angles_stay_on_axis() {
    let axis = [0.0, 0.0, 1.0];
    let times = [0.0, 1.0, 2.0, 3.0];
    let keys = [qa(axis, 0.0), qa(axis, 0.2), qa(axis, 1.5), qa(axis, 1.7)];
    let spline = QuatSpline::new(&times, &keys).unwrap();
    let mut prev_angle = -1.0;
    for i in 0..=60 {
        let q = spline.sample(f64::from(i) * 0.05).unwrap();
        assert!(q.x.abs() < 1e-14 && q.y.abs() < 1e-14, "left axis: {q:?}");
        let angle = 2.0 * q.z.atan2(q.w);
        assert!(angle >= prev_angle - 1e-12, "angle not monotone");
        prev_angle = angle;
    }
}

#[test]
fn angular_velocity_is_c1_across_keys() {
    let keys = generic_keys();
    let times = [0.0, 1.0, 2.0, 3.0, 4.0];
    let spline = QuatSpline::new(&times, &keys).unwrap();
    // Gap shrinks linearly with `delta` (no jump); FD step is 4e-7 here.
    let delta = 1e-6;
    for &tk in &times[1..times.len() - 1] {
        let before = spline.angular_velocity(tk - delta).unwrap();
        let after = spline.angular_velocity(tk + delta).unwrap();
        let mag = before.iter().map(|c| c * c).sum::<f64>().sqrt();
        assert!(mag > 0.1, "test needs non-trivial motion at {tk}");
        assert_vec_close(before, after, 1e-4);
    }
}

#[test]
fn angular_velocity_matches_sample_difference() {
    let keys = generic_keys();
    let spline = QuatSpline::new(&[0.0, 1.0, 2.0, 3.0, 4.0], &keys).unwrap();
    let t = 1.37;
    let h = 1e-4;
    let a = spline.sample(t - h).unwrap();
    let b = spline.sample(t + h).unwrap().aligned_to(a);
    let approx = (b * a.conj()).log().vector().map(|c| c / h);
    assert_vec_close(spline.angular_velocity(t).unwrap(), approx, 1e-5);
}

#[test]
fn samples_are_unit_and_sign_continuous() {
    let keys = generic_keys();
    let spline = QuatSpline::new(&[0.0, 0.7, 1.1, 2.6, 3.0], &keys).unwrap();
    let ts: Vec<f64> = (0..=300).map(|i| -0.5 + f64::from(i) * 0.0133).collect();
    let qs = spline.sample_many(&ts).unwrap();
    for w in qs.windows(2) {
        assert_unit(w[0]);
        assert!(w[0].dot(w[1]) > 0.99, "jump between samples");
    }
    // Raw samples are continuous too: no mid-segment hemisphere flip, even on
    // the large-rotation segments of this curve.
    let mut prev = spline.sample(ts[0]).unwrap();
    for &t in &ts[1..] {
        let q = spline.sample(t).unwrap();
        assert_unit(q);
        assert!(prev.dot(q) > 0.99, "raw sample jump at t = {t}");
        prev = q;
    }
}

#[test]
fn sample_clamps_outside_range() {
    let keys = generic_keys();
    let spline = QuatSpline::new(&[0.0, 1.0, 2.0, 3.0, 4.0], &keys).unwrap();
    assert_eq!(spline.sample(-10.0).unwrap(), spline.sample(0.0).unwrap());
    assert_eq!(spline.sample(1e9).unwrap(), spline.sample(4.0).unwrap());
    assert_rot_close(spline.sample(-1.0).unwrap(), keys[0], 1e-14);
    assert_rot_close(spline.sample(99.0).unwrap(), keys[4], 1e-14);
    assert!(
        spline
            .angular_velocity(-5.0)
            .unwrap()
            .iter()
            .all(|c| c.is_finite())
    );
}

#[test]
fn antipodal_keys_take_short_path() {
    let a = Quatd::IDENTITY;
    let b = qa([0.0, 1.0, 0.0], 1.0);
    let c = qa([0.0, 1.0, 0.0], 2.0);
    let plain = QuatSpline::new(&[0.0, 1.0, 2.0], &[a, b, c]).unwrap();
    let flipped = QuatSpline::new(&[0.0, 1.0, 2.0], &[a, -b, c]).unwrap();
    for i in 0..=40 {
        let t = f64::from(i) * 0.05;
        let p = plain.sample(t).unwrap();
        let f = flipped.sample(t).unwrap();
        assert_quat_close(p, f, 1e-14);
        assert_rot_close(f, qa([0.0, 1.0, 0.0], t), 1e-13);
    }
    // Stored keys are hemisphere-aligned.
    assert!(flipped.keys()[1].dot(flipped.keys()[0]) > 0.0);
}

#[test]
fn spline_is_deterministic() {
    let keys = generic_keys();
    let times = [0.0, 0.3, 1.0, 1.9, 2.0];
    let s1 = QuatSpline::new(&times, &keys).unwrap();
    let s2 = QuatSpline::new(&times, &keys).unwrap();
    assert_eq!(s1, s2);
    for i in 0..50 {
        let t = f64::from(i) * 0.041;
        assert_eq!(s1.sample(t).unwrap(), s2.sample(t).unwrap());
        assert_eq!(
            s1.angular_velocity(t).unwrap(),
            s2.angular_velocity(t).unwrap()
        );
    }
}

#[test]
fn non_unit_keys_are_normalized() {
    let a = qa([1.0, 0.0, 0.0], 0.5);
    let b = qa([0.0, 0.0, 1.0], 1.0);
    let s = QuatSpline::new(&[0.0, 1.0], &[a.scale(3.0), b.scale(0.01)]).unwrap();
    assert_quat_close(s.keys()[0], a, 1e-15);
    assert_quat_close(s.sample(0.5).unwrap(), slerp(a, b, 0.5).unwrap(), 1e-14);
}

// ---------------------------------------------------------------- validation

#[test]
fn rejects_too_few_keys_and_length_mismatch() {
    assert_eq!(QuatSpline::new(&[], &[]), Err(SquadError::TooFewKeys(0)));
    assert_eq!(
        QuatSpline::new(&[0.0], &[Quatd::IDENTITY]),
        Err(SquadError::TooFewKeys(1))
    );
    assert_eq!(
        QuatSpline::new(&[0.0, 1.0], &[Quatd::IDENTITY]),
        Err(SquadError::LengthMismatch { times: 2, keys: 1 })
    );
}

#[test]
fn rejects_invalid_times() {
    let k = [Quatd::IDENTITY; 3];
    assert_eq!(
        QuatSpline::new(&[0.0, f64::NAN, 2.0], &k),
        Err(SquadError::NonFiniteTime(1))
    );
    assert_eq!(
        QuatSpline::new(&[f64::NEG_INFINITY, 1.0, 2.0], &k),
        Err(SquadError::NonFiniteTime(0))
    );
    assert_eq!(
        QuatSpline::new(&[0.0, 1.0, 1.0], &k),
        Err(SquadError::NonIncreasingTime(2))
    );
    assert_eq!(
        QuatSpline::new(&[0.0, 2.0, 1.0], &k),
        Err(SquadError::NonIncreasingTime(2))
    );
    assert_eq!(
        QuatSpline::new(&[-f64::MAX, 0.0, f64::MAX], &k),
        Err(SquadError::NonFiniteTime(2))
    );
}

#[test]
fn rejects_zero_and_nan_keys() {
    let t = [0.0, 1.0, 2.0];
    let id = Quatd::IDENTITY;
    assert_eq!(
        QuatSpline::new(&t, &[id, Quatd::new(0.0, 0.0, 0.0, 0.0), id]),
        Err(SquadError::InvalidKey(1))
    );
    assert_eq!(
        QuatSpline::new(&t, &[id, id, Quatd::new(1e-13, 0.0, 0.0, 0.0)]),
        Err(SquadError::InvalidKey(2))
    );
    assert_eq!(
        QuatSpline::new(&t, &[Quatd::new(1.0, f64::NAN, 0.0, 0.0), id, id]),
        Err(SquadError::InvalidKey(0))
    );
    assert_eq!(
        QuatSpline::new(&t, &[id, Quatd::new(f64::INFINITY, 0.0, 0.0, 0.0), id]),
        Err(SquadError::InvalidKey(1))
    );
}

#[test]
fn rejects_non_finite_sample_time() {
    let s = QuatSpline::new(&[0.0, 1.0], &[Quatd::IDENTITY, qa([1.0, 0.0, 0.0], 1.0)]).unwrap();
    assert_eq!(s.sample(f64::NAN), Err(SquadError::NonFiniteParameter));
    assert_eq!(
        s.angular_velocity(f64::INFINITY),
        Err(SquadError::NonFiniteParameter)
    );
    assert_eq!(
        s.sample_many(&[0.0, f64::NAN]),
        Err(SquadError::NonFiniteParameter)
    );
    assert!(!SquadError::InvalidKey(3).to_string().is_empty());
}

// ------------------------------------------------- HR-G2405 regressions

#[test]
fn log_of_negative_identity_round_trips() {
    let q = Quatd::new(-1.0, 0.0, 0.0, 0.0);
    let l = q.log();
    assert_eq!(l.w, 0.0);
    let mag = l.vector().iter().map(|c| c * c).sum::<f64>().sqrt();
    assert!((mag - PI).abs() <= 1e-15, "|log(-1)| = {mag}");
    assert_quat_close(l.exp(), q, 1e-15);
}

#[test]
fn log_near_negative_identity_round_trips_and_is_continuous() {
    // Below, at and just above the small-vector threshold (1e-12), plus a
    // subnormal vector part that must not overflow during axis rescaling.
    for v in [1e-13, 1e-12, 2e-12, 1e-310] {
        let q = Quatd::new(-1.0, v, 0.0, 0.0);
        let l = q.log();
        assert!(l.vector().iter().all(|c| c.is_finite()), "{l:?}");
        // Half-angle is pi - atan(v) along +x.
        assert_vec_close(l.vector(), [PI - v, 0.0, 0.0], 1e-15);
        let r = l.exp();
        assert!(r.dot(q) > 1.0 - 1e-15, "exp(log(q)) = {r:?} for q = {q:?}");
        assert_quat_close(r, q, 1e-15);
    }
    // Off-axis small vector keeps its direction.
    let q = Quatd::new(-1.0, 3e-13, -4e-13, 0.0);
    let l = q.log();
    assert_vec_close(l.vector(), [PI * 0.6, -PI * 0.8, 0.0], 1e-12);
    assert_quat_close(l.exp(), q, 1e-15);
}

#[test]
fn angular_velocity_on_tiny_constant_span_is_zero_not_nan() {
    let spline = QuatSpline::new(&[0.0, 1e-302], &[Quatd::IDENTITY, Quatd::IDENTITY]).unwrap();
    for t in [0.0, 0.25e-302, 0.5e-302, 1e-302] {
        assert_eq!(spline.angular_velocity(t).unwrap(), [0.0; 3], "t = {t}");
    }
}

#[test]
fn angular_velocity_on_tiny_rotating_span_is_finite_or_errors() {
    let spline =
        QuatSpline::new(&[0.0, 1e-302], &[Quatd::IDENTITY, qa([0.0, 0.0, 1.0], 1.0)]).unwrap();
    for t in [0.0, 0.5e-302, 1e-302] {
        match spline.angular_velocity(t) {
            Ok(w) => assert!(w.iter().all(|c| c.is_finite()), "t = {t}: {w:?}"),
            Err(e) => assert_eq!(e, SquadError::NonFiniteVelocity),
        }
    }
}
