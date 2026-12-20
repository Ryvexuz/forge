//! Integration tests for `adaptive_render::oct_normal`.

use std::collections::HashSet;
use std::error::Error;
use std::f64::consts::PI;
use std::fmt::Debug;
use std::hash::Hash;

use adaptive_render::oct_normal::{
    OctError, OctSnorm16, angular_error_deg, decode, decode_snorm16, encode, encode_snorm16,
};

fn vec_len(v: [f32; 3]) -> f32 {
    (f64::from(v[0]) * f64::from(v[0])
        + f64::from(v[1]) * f64::from(v[1])
        + f64::from(v[2]) * f64::from(v[2]))
    .sqrt() as f32
}

fn normalize_ref(v: [f32; 3]) -> [f32; 3] {
    let x = f64::from(v[0]);
    let y = f64::from(v[1]);
    let z = f64::from(v[2]);
    let len = (x * x + y * y + z * z).sqrt();
    [(x / len) as f32, (y / len) as f32, (z / len) as f32]
}

fn max_component_diff(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0])
        .abs()
        .max((a[1] - b[1]).abs())
        .max((a[2] - b[2]).abs())
}

fn fibonacci_sphere_normal(index: usize, count: usize) -> [f32; 3] {
    let golden_angle = PI * (3.0 - 5.0_f64.sqrt());
    let y = 1.0 - (2.0 * (index as f64) + 1.0) / (count as f64);
    let r = (1.0 - y * y).max(0.0).sqrt();
    let theta = golden_angle * (index as f64);
    let x = theta.cos() * r;
    let z = theta.sin() * r;
    [x as f32, y as f32, z as f32]
}

#[test]
fn axis_vectors_exact_round_trip_f32() {
    let cases: [([f32; 3], [f32; 2]); 6] = [
        ([1.0, 0.0, 0.0], [1.0, 0.0]),
        ([-1.0, 0.0, 0.0], [-1.0, 0.0]),
        ([0.0, 1.0, 0.0], [0.0, 1.0]),
        ([0.0, -1.0, 0.0], [0.0, -1.0]),
        ([0.0, 0.0, 1.0], [0.0, 0.0]),
        ([0.0, 0.0, -1.0], [1.0, 1.0]),
    ];

    for (axis, expected_enc) in cases {
        let enc = encode(axis).expect("axis normal must encode");
        assert_eq!(enc, expected_enc, "encoding mismatch for axis {axis:?}");
        let dec = decode(enc);
        assert_eq!(dec, axis, "exact f32 round-trip failed for axis {axis:?}");
        assert_eq!(angular_error_deg(axis, dec), 0.0);
    }
}

#[test]
fn axis_vectors_exact_round_trip_snorm16() {
    let cases: [([f32; 3], OctSnorm16); 6] = [
        ([1.0, 0.0, 0.0], OctSnorm16 { x: 32_767, y: 0 }),
        ([-1.0, 0.0, 0.0], OctSnorm16 { x: -32_767, y: 0 }),
        ([0.0, 1.0, 0.0], OctSnorm16 { x: 0, y: 32_767 }),
        ([0.0, -1.0, 0.0], OctSnorm16 { x: 0, y: -32_767 }),
        ([0.0, 0.0, 1.0], OctSnorm16 { x: 0, y: 0 }),
        (
            [0.0, 0.0, -1.0],
            OctSnorm16 {
                x: 32_767,
                y: 32_767,
            },
        ),
    ];

    for (axis, expected_enc) in cases {
        let enc = encode_snorm16(axis).expect("axis normal must encode");
        assert_eq!(enc, expected_enc, "snorm16 mismatch for axis {axis:?}");
        let dec = decode_snorm16(enc);
        assert_eq!(
            dec, axis,
            "exact snorm16 round-trip failed for axis {axis:?}"
        );
        assert_eq!(angular_error_deg(axis, dec), 0.0);
    }
}

#[test]
fn upper_hemisphere_diagonals_round_trip() {
    let diagonals = [
        [1.0, 1.0, 1.0],
        [-1.0, 1.0, 1.0],
        [1.0, -1.0, 1.0],
        [-1.0, -1.0, 1.0],
        [1.0, 0.0, 1.0],
        [-1.0, 0.0, 1.0],
        [0.0, 1.0, 1.0],
        [0.0, -1.0, 1.0],
        [2.0, -3.0, 5.0],
    ];

    for raw in diagonals {
        let unit = normalize_ref(raw);

        let e32 = encode(raw).unwrap();
        assert!(e32[0].abs() <= 1.0 && e32[1].abs() <= 1.0);
        assert!(e32[0].abs() + e32[1].abs() <= 1.0 + 1e-6);
        let d32 = decode(e32);
        assert!(
            max_component_diff(unit, d32) < 1e-5,
            "f32 upper diagonal error too large for {raw:?}: {unit:?} vs {d32:?}"
        );

        let e16 = encode_snorm16(raw).unwrap();
        let d16 = decode_snorm16(e16);
        assert!(
            angular_error_deg(unit, d16) < 0.01,
            "snorm16 upper diagonal error too large for {raw:?}"
        );
    }
}

#[test]
fn lower_hemisphere_diagonals_round_trip() {
    let diagonals = [
        [1.0, 1.0, -1.0],
        [-1.0, 1.0, -1.0],
        [1.0, -1.0, -1.0],
        [-1.0, -1.0, -1.0],
        [1.0, 0.0, -1.0],
        [-1.0, 0.0, -1.0],
        [0.0, 1.0, -1.0],
        [0.0, -1.0, -1.0],
        [-4.0, 2.0, -0.5],
        [0.2, -0.7, -3.5],
    ];

    for raw in diagonals {
        let unit = normalize_ref(raw);

        let e32 = encode(raw).unwrap();
        assert!(e32[0].abs() <= 1.0 && e32[1].abs() <= 1.0);
        assert!(e32[0].abs() + e32[1].abs() >= 1.0 - 1e-6);
        let d32 = decode(e32);
        assert!(
            max_component_diff(unit, d32) < 1e-5,
            "f32 lower diagonal error too large for {raw:?}: {unit:?} vs {d32:?}"
        );

        let e16 = encode_snorm16(raw).unwrap();
        let d16 = decode_snorm16(e16);
        assert!(
            angular_error_deg(unit, d16) < 0.01,
            "snorm16 lower diagonal error too large for {raw:?}"
        );
    }
}

#[test]
fn equator_diagonals_round_trip() {
    for step in 0..32 {
        let angle = (step as f64) * 2.0 * PI / 32.0;
        let raw = [angle.cos() as f32, angle.sin() as f32, 0.0];
        let unit = normalize_ref(raw);

        let e32 = encode(raw).unwrap();
        let l1 = e32[0].abs() + e32[1].abs();
        assert!(
            (l1 - 1.0).abs() < 1e-5,
            "equator point {raw:?} should lie on diamond |x|+|y|=1, got {e32:?}"
        );
        let d32 = decode(e32);
        assert!(max_component_diff(unit, d32) < 1e-5);

        let d16 = decode_snorm16(encode_snorm16(raw).unwrap());
        assert!(angular_error_deg(unit, d16) < 0.01);
    }
}

#[test]
fn non_unit_input_normalization() {
    let base = [0.3_f32, -0.4, 0.866_025_4];
    let unit = normalize_ref(base);
    let expected = encode(unit).unwrap();
    let expected_16 = encode_snorm16(unit).unwrap();

    for scale in [1e-19_f32, 1e-10, 1e-4, 0.25, 1.0, 13.7, 1e12, 1e30] {
        let scaled = [base[0] * scale, base[1] * scale, base[2] * scale];
        let enc = encode(scaled).unwrap();
        assert!(
            (enc[0] - expected[0]).abs() < 1e-6 && (enc[1] - expected[1]).abs() < 1e-6,
            "scale {scale:e} shifted encoding: {enc:?} vs {expected:?}"
        );
        let dec = decode(enc);
        assert!(max_component_diff(unit, dec) < 1e-5);

        let enc16 = encode_snorm16(scaled).unwrap();
        assert!(
            (i32::from(enc16.x) - i32::from(expected_16.x)).abs() <= 1
                && (i32::from(enc16.y) - i32::from(expected_16.y)).abs() <= 1,
            "scale {scale:e} shifted snorm16 encoding: {enc16:?} vs {expected_16:?}"
        );
    }

    // Extreme finite magnitude near f32::MAX must not overflow during normalization.
    let huge = [f32::MAX, f32::MAX, f32::MAX];
    let huge_dec = decode(encode(huge).unwrap());
    let diag = normalize_ref([1.0, 1.0, 1.0]);
    assert!(max_component_diff(diag, huge_dec) < 1e-5);
}

#[test]
fn fibonacci_sphere_10k_sweep_f32() {
    const N: usize = 10_000;
    let mut max_comp_err = 0.0_f32;
    let mut max_len_err = 0.0_f32;

    for i in 0..N {
        let n = fibonacci_sphere_normal(i, N);
        let unit = normalize_ref(n);
        let e = encode(n).expect("unit sphere normal must encode");
        assert!(
            e[0].is_finite() && e[1].is_finite() && e[0].abs() <= 1.0 && e[1].abs() <= 1.0,
            "encoding out of [-1, 1]^2 at sample {i}: {e:?}"
        );
        let d = decode(e);
        max_comp_err = max_comp_err.max(max_component_diff(unit, d));
        max_len_err = max_len_err.max((vec_len(d) - 1.0).abs());
    }

    assert!(
        max_comp_err < 1e-5,
        "f32 10k Fibonacci max component error {max_comp_err:e} >= 1e-5"
    );
    assert!(
        max_len_err <= 1e-6,
        "f32 10k Fibonacci max length error {max_len_err:e} > 1e-6"
    );
}

#[test]
fn fibonacci_sphere_10k_sweep_snorm16() {
    const N: usize = 10_000;
    let mut max_ang_err = 0.0_f32;
    let mut max_len_err = 0.0_f32;

    for i in 0..N {
        let n = fibonacci_sphere_normal(i, N);
        let e = encode_snorm16(n).expect("unit sphere normal must encode");
        assert!(
            e.x >= -32_767 && e.y >= -32_767,
            "snorm16 emitted i16::MIN at sample {i}: {e:?}"
        );
        let d = decode_snorm16(e);
        max_ang_err = max_ang_err.max(angular_error_deg(n, d));
        max_len_err = max_len_err.max((vec_len(d) - 1.0).abs());
    }

    assert!(
        max_ang_err < 0.01,
        "snorm16 10k Fibonacci max angular error {max_ang_err:.6} deg >= 0.01 deg"
    );
    assert!(
        max_len_err <= 1e-6,
        "snorm16 10k Fibonacci max length error {max_len_err:e} > 1e-6"
    );
}

#[test]
fn decode_unit_length_over_64x64_grid() {
    const GRID: usize = 64;
    let mut max_len_err = 0.0_f32;

    for iy in 0..GRID {
        let y = -1.0 + 2.0 * (iy as f32) / ((GRID - 1) as f32);
        for ix in 0..GRID {
            let x = -1.0 + 2.0 * (ix as f32) / ((GRID - 1) as f32);
            let n = decode([x, y]);
            assert!(
                n.iter().all(|c| c.is_finite()),
                "non-finite decode at ({x}, {y}): {n:?}"
            );
            let err = (vec_len(n) - 1.0).abs();
            max_len_err = max_len_err.max(err);
            assert!(
                err <= 1e-6,
                "decode length error {err:e} at ({x}, {y}) -> {n:?}"
            );
        }
    }

    assert!(max_len_err <= 1e-6);
}

#[test]
fn decode_clamps_out_of_range_inputs() {
    let cases = [
        ([2.5_f32, 0.0], [1.0_f32, 0.0]),
        ([-4.0, 0.25], [-1.0, 0.25]),
        ([0.5, 99.0], [0.5, 1.0]),
        ([-0.5, -1000.0], [-0.5, -1.0]),
        ([1e20, -1e20], [1.0, -1.0]),
        ([f32::INFINITY, 0.0], [1.0, 0.0]),
        ([f32::NEG_INFINITY, f32::INFINITY], [-1.0, 1.0]),
        ([0.0, f32::NEG_INFINITY], [0.0, -1.0]),
    ];

    for (raw, clamped) in cases {
        let dec_raw = decode(raw);
        let dec_clamped = decode(clamped);
        assert_eq!(
            dec_raw.map(f32::to_bits),
            dec_clamped.map(f32::to_bits),
            "out-of-range {raw:?} did not clamp identically to {clamped:?}"
        );
        assert!((vec_len(dec_raw) - 1.0).abs() <= 1e-6);
    }
}

#[test]
fn decode_snorm16_treats_i16_min_as_neg_32767() {
    let partners = [i16::MIN, -32_767, -16_384, -1, 0, 1, 16_384, 32_767];
    for p in partners {
        let clamped_p = p.max(-32_767);

        let a = decode_snorm16(OctSnorm16 { x: i16::MIN, y: p });
        let b = decode_snorm16(OctSnorm16 {
            x: -32_767,
            y: clamped_p,
        });
        assert_eq!(
            a.map(f32::to_bits),
            b.map(f32::to_bits),
            "x=i16::MIN differed from x=-32767 for y={p}"
        );
        assert!((vec_len(a) - 1.0).abs() <= 1e-6);

        let c = decode_snorm16(OctSnorm16 { x: p, y: i16::MIN });
        let d = decode_snorm16(OctSnorm16 {
            x: clamped_p,
            y: -32_767,
        });
        assert_eq!(
            c.map(f32::to_bits),
            d.map(f32::to_bits),
            "y=i16::MIN differed from y=-32767 for x={p}"
        );
        assert!((vec_len(c) - 1.0).abs() <= 1e-6);
    }

    // Both i16::MIN maps to (-1, -1) -> south pole -Z.
    assert_eq!(
        decode_snorm16(OctSnorm16 {
            x: i16::MIN,
            y: i16::MIN,
        }),
        [0.0, 0.0, -1.0]
    );
}

#[test]
fn sign_zero_convention_at_equator_and_meridians() {
    // South pole: both x=0 and y=0 get sign(0) = +1 -> (+1, +1).
    assert_eq!(encode([0.0, 0.0, -1.0]).unwrap(), [1.0, 1.0]);
    assert_eq!(encode([-0.0, -0.0, -1.0]).unwrap(), [1.0, 1.0]);

    // Lower hemisphere with y = 0: oy = 0 -> wy = (1 - |ox|) * sign(0) = +(1 - |ox|).
    let e_pos_x = encode([1.0, 0.0, -1.0]).unwrap();
    assert!((e_pos_x[0] - 1.0).abs() < 1e-6 && (e_pos_x[1] - 0.5).abs() < 1e-6);
    let e_neg_x = encode([-1.0, -0.0, -1.0]).unwrap();
    assert!((e_neg_x[0] + 1.0).abs() < 1e-6 && (e_neg_x[1] - 0.5).abs() < 1e-6);

    // Lower hemisphere with x = 0: ox = 0 -> wx = (1 - |oy|) * sign(0) = +(1 - |oy|).
    let e_pos_y = encode([0.0, 1.0, -1.0]).unwrap();
    assert!((e_pos_y[0] - 0.5).abs() < 1e-6 && (e_pos_y[1] - 1.0).abs() < 1e-6);
    let e_neg_y = encode([-0.0, -1.0, -1.0]).unwrap();
    assert!((e_neg_y[0] - 0.5).abs() < 1e-6 && (e_neg_y[1] + 1.0).abs() < 1e-6);

    // Just below the equator with one zero axis: stays close to the equator point on decode.
    for n in [
        [1.0_f32, 0.0, -1e-6],
        [-1.0, 0.0, -1e-6],
        [0.0, 1.0, -1e-6],
        [0.0, -1.0, -1e-6],
    ] {
        let e = encode(n).unwrap();
        let d = decode(e);
        assert!(max_component_diff(normalize_ref(n), d) < 1e-5);
    }

    // Exactly on the equator with negative zero z: -0.0 is not < 0.0, so no fold occurs.
    assert_eq!(encode([1.0, 0.0, -0.0]).unwrap(), [1.0, 0.0]);
    assert_eq!(encode([-1.0, 0.0, -0.0]).unwrap(), [-1.0, 0.0]);
    assert_eq!(encode([0.0, 1.0, -0.0]).unwrap(), [0.0, 1.0]);
    assert_eq!(encode([0.0, -1.0, -0.0]).unwrap(), [0.0, -1.0]);
}

#[test]
fn lower_hemisphere_seam_symmetry() {
    // All four corners of [-1, 1]^2 decode to -Z.
    for corner in [[-1.0, -1.0], [-1.0, 1.0], [1.0, -1.0], [1.0, 1.0]] {
        assert_eq!(decode(corner), [0.0, 0.0, -1.0]);
    }

    // Opposite signs on the outer square boundary represent the same lower-hemisphere seam.
    for &t in &[0.1_f32, 0.25, 0.5, 0.75, 0.9] {
        assert_eq!(decode([1.0, t]), decode([1.0, -t]));
        assert_eq!(decode([-1.0, t]), decode([-1.0, -t]));
        assert_eq!(decode([t, 1.0]), decode([-t, 1.0]));
        assert_eq!(decode([t, -1.0]), decode([-t, -1.0]));
    }
}

#[test]
fn encode_rejects_nan_and_inf() {
    let bad_inputs = [
        [f32::NAN, 0.0, 1.0],
        [0.0, f32::NAN, 1.0],
        [0.0, 1.0, f32::NAN],
        [f32::NAN, f32::NAN, f32::NAN],
        [f32::INFINITY, 0.0, 0.0],
        [0.0, f32::INFINITY, 0.0],
        [0.0, 0.0, f32::INFINITY],
        [f32::NEG_INFINITY, 0.0, 0.0],
        [0.0, f32::NEG_INFINITY, 0.0],
        [0.0, 0.0, f32::NEG_INFINITY],
        [f32::INFINITY, f32::NAN, 0.0],
    ];

    for bad in bad_inputs {
        assert_eq!(encode(bad), Err(OctError::NonFinite), "input: {bad:?}");
        assert_eq!(
            encode_snorm16(bad),
            Err(OctError::NonFinite),
            "snorm16 input: {bad:?}"
        );
    }
}

#[test]
fn encode_rejects_zero_and_sub_threshold_length() {
    let tiny_inputs = [
        [0.0_f32, 0.0, 0.0],
        [-0.0, -0.0, -0.0],
        [1e-21, 0.0, 0.0],
        [0.0, -1e-21, 0.0],
        [0.0, 0.0, 5e-21],
        [5e-21, 5e-21, 5e-21],
        [f32::MIN_POSITIVE, 0.0, 0.0],
        [f32::from_bits(1), 0.0, 0.0], // smallest positive subnormal
    ];

    for tiny in tiny_inputs {
        assert_eq!(encode(tiny), Err(OctError::ZeroLength), "input: {tiny:?}");
        assert_eq!(
            encode_snorm16(tiny),
            Err(OctError::ZeroLength),
            "snorm16 input: {tiny:?}"
        );
    }
}

#[test]
fn length_threshold_boundary_1e_20() {
    assert_eq!(encode([0.5e-20, 0.0, 0.0]), Err(OctError::ZeroLength));
    assert_eq!(encode([0.99e-20, 0.0, 0.0]), Err(OctError::ZeroLength));
    assert_eq!(encode([1.01e-20, 0.0, 0.0]), Ok([1.0, 0.0]));
    assert_eq!(
        encode_snorm16([1.01e-20, 0.0, 0.0]),
        Ok(OctSnorm16 { x: 32_767, y: 0 })
    );
}

#[test]
fn decode_nan_never_panics_and_returns_plus_z() {
    let nan_inputs = [
        [f32::NAN, 0.0],
        [0.0, f32::NAN],
        [f32::NAN, f32::NAN],
        [f32::NAN, f32::INFINITY],
        [f32::NEG_INFINITY, f32::NAN],
        [-f32::NAN, 0.5],
    ];

    for e in nan_inputs {
        assert_eq!(decode(e), [0.0, 0.0, 1.0], "NaN input {e:?} must yield +Z");
    }
}

#[test]
fn encode_snorm16_rounding_and_range_bounds() {
    // [1, 1, 1] encodes to [1/3, 1/3]; 32767 / 3 = 10922.333... -> rounds to 10922.
    assert_eq!(
        encode_snorm16([1.0, 1.0, 1.0]).unwrap(),
        OctSnorm16 {
            x: 10_922,
            y: 10_922,
        }
    );
    // [2, 1, 0] encodes to [2/3, 1/3]; 2*32767/3 = 21844.666... -> rounds to 21845.
    assert_eq!(
        encode_snorm16([2.0, 1.0, 0.0]).unwrap(),
        OctSnorm16 {
            x: 21_845,
            y: 10_922,
        }
    );
    // Negative counterpart rounds symmetrically to [-21845, -10922].
    assert_eq!(
        encode_snorm16([-2.0, -1.0, 0.0]).unwrap(),
        OctSnorm16 {
            x: -21_845,
            y: -10_922,
        }
    );
    // Near -1 must never dip to i16::MIN.
    let e = encode_snorm16([-1.0, -1e-9, -1e-9]).unwrap();
    assert!(e.x >= -32_767 && e.y >= -32_767);
}

#[test]
fn angular_error_deg_known_angles_and_small_angles() {
    assert_eq!(angular_error_deg([1.0, 0.0, 0.0], [1.0, 0.0, 0.0]), 0.0);
    assert!(
        (angular_error_deg([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]) - 90.0).abs() < 1e-5,
        "orthogonal vectors should be 90 deg"
    );
    assert!(
        (angular_error_deg([1.0, 0.0, 0.0], [-1.0, 0.0, 0.0]) - 180.0).abs() < 1e-5,
        "opposite vectors should be 180 deg"
    );
    assert!(
        (angular_error_deg([1.0, 0.0, 0.0], [1.0, 1.0, 0.0]) - 45.0).abs() < 1e-5,
        "45-degree angle mismatch"
    );

    // Non-unit vectors produce the same angle as unit vectors.
    assert!(
        (angular_error_deg([5.0, 0.0, 0.0], [0.0, 0.002, 0.0]) - 90.0).abs() < 1e-5,
        "non-unit scaling should not affect angle"
    );

    // Small angle where naive f32 acos(dot) would collapse to 0.0.
    let theta_rad = 1e-4_f64.to_radians();
    let a = [1.0_f32, 0.0, 0.0];
    let b = [theta_rad.cos() as f32, theta_rad.sin() as f32, 0.0];
    let err = angular_error_deg(a, b);
    assert!(
        (err - 1e-4).abs() < 1e-6,
        "small angle precision lost: expected ~1e-4 deg, got {err:e}"
    );

    // Symmetry: angular_error_deg(a, b) == angular_error_deg(b, a).
    let u = [0.27_f32, -0.61, 0.74];
    let v = [-0.52_f32, 0.13, -0.84];
    assert_eq!(angular_error_deg(u, v), angular_error_deg(v, u));
}

#[test]
fn angular_error_deg_fail_closed_on_invalid_inputs() {
    let valid = [0.0_f32, 0.0, 1.0];
    let invalid_cases = [
        [0.0_f32, 0.0, 0.0],
        [1e-25, 0.0, 0.0],
        [f32::NAN, 0.0, 1.0],
        [f32::INFINITY, 0.0, 0.0],
        [0.0, f32::NEG_INFINITY, 0.0],
    ];

    for bad in invalid_cases {
        assert_eq!(angular_error_deg(bad, valid), 180.0);
        assert_eq!(angular_error_deg(valid, bad), 180.0);
        assert_eq!(angular_error_deg(bad, bad), 180.0);
    }
}

#[test]
fn determinism_bitwise_equal_repeats() {
    for i in 0..256 {
        let n = fibonacci_sphere_normal(i, 256);
        let e1 = encode(n).unwrap();
        let e2 = encode(n).unwrap();
        assert_eq!(e1.map(f32::to_bits), e2.map(f32::to_bits));

        let d1 = decode(e1);
        let d2 = decode(e2);
        assert_eq!(d1.map(f32::to_bits), d2.map(f32::to_bits));

        let s1 = encode_snorm16(n).unwrap();
        let s2 = encode_snorm16(n).unwrap();
        assert_eq!(s1, s2);

        let ds1 = decode_snorm16(s1);
        let ds2 = decode_snorm16(s2);
        assert_eq!(ds1.map(f32::to_bits), ds2.map(f32::to_bits));

        let a1 = angular_error_deg(n, ds1);
        let a2 = angular_error_deg(n, ds2);
        assert_eq!(a1.to_bits(), a2.to_bits());
    }
}

#[test]
fn decode_encode_interior_idempotency() {
    // Interior points (strictly away from the outer fold seam |x|=1 or |y|=1 and diagonals
    // where sign(0) breaks ties) should survive decode -> encode cleanly.
    for iy in 1..15 {
        let y = -0.9 + 1.8 * (iy as f32) / 15.0;
        if y.abs() < 1e-4 {
            continue;
        }
        for ix in 1..15 {
            let x = -0.9 + 1.8 * (ix as f32) / 15.0;
            if x.abs() < 1e-4 {
                continue;
            }
            let e = [x, y];
            let re = encode(decode(e)).unwrap();
            assert!(
                (e[0] - re[0]).abs() < 1e-5 && (e[1] - re[1]).abs() < 1e-5,
                "interior idempotency drift: {e:?} -> {re:?}"
            );
        }
    }
}

#[test]
fn public_types_traits_and_error_display() {
    fn assert_traits<T: Copy + Clone + PartialEq + Eq + Hash + Debug>() {}
    assert_traits::<OctError>();
    assert_traits::<OctSnorm16>();

    let e_nf = OctError::NonFinite;
    let e_zl = OctError::ZeroLength;
    assert_eq!(e_nf, OctError::NonFinite);
    assert_eq!(e_zl, OctError::ZeroLength);
    assert_ne!(e_nf, e_zl);
    let copied: OctError = e_nf;
    assert_eq!(copied, OctError::NonFinite);
    assert!(!format!("{e_nf:?}").is_empty());
    assert!(!e_nf.to_string().is_empty());
    assert!(!e_zl.to_string().is_empty());
    let _: &dyn Error = &e_nf;
    let _: &dyn Error = &e_zl;

    let mut err_set = HashSet::new();
    assert!(err_set.insert(e_nf));
    assert!(!err_set.insert(copied));
    assert!(err_set.insert(e_zl));
    assert_eq!(err_set.len(), 2);

    let s = OctSnorm16 { x: -123, y: 456 };
    let s_copy: OctSnorm16 = s;
    assert_eq!(s, s_copy);
    assert_eq!(s_copy, OctSnorm16 { x: -123, y: 456 });
    assert_ne!(s, OctSnorm16 { x: 123, y: 456 });
    assert!(!format!("{s:?}").is_empty());

    let mut snorm_set = HashSet::new();
    assert!(snorm_set.insert(s));
    assert!(!snorm_set.insert(s_copy));
    assert!(snorm_set.insert(OctSnorm16 { x: 123, y: 456 }));
    assert_eq!(snorm_set.len(), 2);
}
