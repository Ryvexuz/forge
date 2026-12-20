use fluids::levelset::{LevelSet3, LevelSetError};

const N: usize = 33;
const DX: f64 = 1.0 / 32.0;
const ORIGIN: [f64; 3] = [0.0, 0.0, 0.0];
const CENTER: [f64; 3] = [0.5, 0.5, 0.5];
const R: f64 = 0.3;

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
}

fn sphere() -> LevelSet3 {
    LevelSet3::sphere(N, N, N, DX, ORIGIN, CENTER, R).expect("sphere")
}

fn squared_sphere() -> LevelSet3 {
    LevelSet3::from_fn(N, N, N, DX, ORIGIN, |p| {
        let d = dist(p, CENTER);
        d * d - R * R
    })
    .expect("squared sphere")
}

/// Iterate every node as `(i, j, k, linear index)`.
fn nodes(ls: &LevelSet3) -> Vec<(usize, usize, usize, usize)> {
    let mut out = Vec::new();
    for k in 0..ls.nz() {
        for j in 0..ls.ny() {
            for i in 0..ls.nx() {
                out.push((i, j, k, ls.index(i, j, k).unwrap()));
            }
        }
    }
    out
}

fn max_abs_diff(a: &[f64], b: &[f64]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f64::max)
}

/// Centroid of the inside region using the smeared indicator.
fn inside_centroid(ls: &LevelSet3) -> [f64; 3] {
    let mut acc = [0.0; 3];
    let mut w_sum = 0.0;
    for (i, j, k, idx) in nodes(ls) {
        let w = if ls.phi()[idx] < 0.0 { 1.0 } else { 0.0 };
        let p = ls.node_position(i, j, k).unwrap();
        for a in 0..3 {
            acc[a] += w * p[a];
        }
        w_sum += w;
    }
    [acc[0] / w_sum, acc[1] / w_sum, acc[2] / w_sum]
}

#[test]
fn layout_is_x_fastest() {
    let ls = LevelSet3::new(3, 4, 5, 1.0, ORIGIN, 1.0).unwrap();
    assert_eq!(ls.len(), 60);
    assert_eq!(ls.index(0, 0, 0), Some(0));
    assert_eq!(ls.index(1, 0, 0), Some(1));
    assert_eq!(ls.index(0, 1, 0), Some(3));
    assert_eq!(ls.index(0, 0, 1), Some(12));
    assert_eq!(ls.index(2, 3, 4), Some(59));
    assert_eq!(ls.index(3, 0, 0), None);
    assert_eq!(ls.index(0, 4, 0), None);
    assert_eq!(ls.index(0, 0, 5), None);
}

#[test]
fn get_set_roundtrip_and_errors() {
    let mut ls = LevelSet3::new(2, 2, 2, 0.5, ORIGIN, 0.0).unwrap();
    ls.set(1, 0, 1, -2.5).unwrap();
    assert_eq!(ls.get(1, 0, 1), Ok(-2.5));
    assert_eq!(ls.phi()[ls.index(1, 0, 1).unwrap()], -2.5);
    assert_eq!(ls.get(2, 0, 0), Err(LevelSetError::OutOfBounds));
    assert_eq!(ls.set(0, 2, 0, 1.0), Err(LevelSetError::OutOfBounds));
    assert_eq!(ls.set(0, 0, 0, f64::NAN), Err(LevelSetError::NonFinite));
    assert_eq!(
        ls.set(0, 0, 0, f64::INFINITY),
        Err(LevelSetError::NonFinite)
    );
    assert_eq!(ls.get(0, 0, 0), Ok(0.0), "failed set must not write");
}

#[test]
fn zero_dims_are_rejected() {
    for (nx, ny, nz) in [(0, 1, 1), (1, 0, 1), (1, 1, 0)] {
        assert_eq!(
            LevelSet3::new(nx, ny, nz, 1.0, ORIGIN, 0.0),
            Err(LevelSetError::ZeroDim)
        );
        assert_eq!(
            LevelSet3::from_fn(nx, ny, nz, 1.0, ORIGIN, |_| 0.0),
            Err(LevelSetError::ZeroDim)
        );
        assert_eq!(
            LevelSet3::sphere(nx, ny, nz, 1.0, ORIGIN, CENTER, R),
            Err(LevelSetError::ZeroDim)
        );
    }
}

#[test]
fn bad_spacing_is_rejected() {
    for dx in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(
            LevelSet3::new(2, 2, 2, dx, ORIGIN, 0.0),
            Err(LevelSetError::NonFiniteSpacing),
            "dx = {dx}"
        );
    }
}

#[test]
fn spacing_with_overflowing_extent_is_rejected() {
    // dx is finite but dx * sqrt(nx^2 + ny^2 + nz^2) overflows to infinity,
    // which redistance would otherwise write into phi.
    assert_eq!(
        LevelSet3::new(2, 2, 2, 1e308, ORIGIN, 1.0),
        Err(LevelSetError::NonFiniteSpacing)
    );
    assert_eq!(
        LevelSet3::from_values(2, 1, 1, 1e308, ORIGIN, vec![-1.0, 1.0]),
        Err(LevelSetError::NonFiniteSpacing)
    );
    assert_eq!(
        LevelSet3::from_fn(2, 2, 2, 1e308, ORIGIN, |_| 1.0),
        Err(LevelSetError::NonFiniteSpacing)
    );
}

#[test]
fn huge_spacing_with_finite_extent_stays_finite() {
    let mut ls = LevelSet3::from_values(2, 1, 1, 1e300, ORIGIN, vec![-1.0, 1.0]).unwrap();
    assert!(ls.max_extent().is_finite());
    ls.redistance(2);
    assert_eq!(ls.phi(), &[-0.5e300, 0.5e300]);
    let s = ls.sample([0.25e300, 0.0, 0.0]).unwrap();
    assert!(s.is_finite());
    assert!(
        ls.gradient([0.25e300, 0.0, 0.0])
            .unwrap()
            .iter()
            .all(|g| g.is_finite())
    );

    let mut out = LevelSet3::new(2, 2, 2, 1e300, ORIGIN, 1.0).unwrap();
    out.redistance(2);
    assert!(out.phi().iter().all(|v| v.is_finite()));
}

#[test]
fn size_mismatch_is_rejected() {
    assert_eq!(
        LevelSet3::from_values(2, 2, 2, 1.0, ORIGIN, vec![0.0; 7]),
        Err(LevelSetError::SizeMismatch)
    );
    assert_eq!(
        LevelSet3::new(usize::MAX, 2, 1, 1.0, ORIGIN, 0.0),
        Err(LevelSetError::SizeMismatch)
    );
    let a = LevelSet3::new(2, 2, 2, 1.0, ORIGIN, 0.0).unwrap();
    let b = LevelSet3::new(2, 2, 3, 1.0, ORIGIN, 0.0).unwrap();
    let c = LevelSet3::new(2, 2, 2, 0.5, ORIGIN, 0.0).unwrap();
    let d = LevelSet3::new(2, 2, 2, 1.0, [0.0, 0.0, 1.0], 0.0).unwrap();
    for other in [&b, &c, &d] {
        assert_eq!(a.union(other), Err(LevelSetError::SizeMismatch));
        assert_eq!(a.intersect(other), Err(LevelSetError::SizeMismatch));
        assert_eq!(a.subtract(other), Err(LevelSetError::SizeMismatch));
    }
}

#[test]
fn nan_inputs_are_rejected() {
    let nan = f64::NAN;
    assert_eq!(
        LevelSet3::new(2, 2, 2, 1.0, ORIGIN, nan),
        Err(LevelSetError::NonFinite)
    );
    assert_eq!(
        LevelSet3::new(2, 2, 2, 1.0, [nan, 0.0, 0.0], 0.0),
        Err(LevelSetError::NonFinite)
    );
    assert_eq!(
        LevelSet3::from_values(2, 1, 1, 1.0, ORIGIN, vec![0.0, nan]),
        Err(LevelSetError::NonFinite)
    );
    assert_eq!(
        LevelSet3::from_fn(2, 2, 2, 1.0, ORIGIN, |p| if p[0] > 0.5 { nan } else { 0.0 }),
        Err(LevelSetError::NonFinite)
    );
    assert_eq!(
        LevelSet3::sphere(2, 2, 2, 1.0, ORIGIN, [0.0, nan, 0.0], 1.0),
        Err(LevelSetError::NonFinite)
    );
    assert_eq!(
        LevelSet3::sphere(2, 2, 2, 1.0, ORIGIN, CENTER, nan),
        Err(LevelSetError::NonFinite)
    );
    assert_eq!(
        LevelSet3::plane(2, 2, 2, 1.0, ORIGIN, [1.0, nan, 0.0], 0.0),
        Err(LevelSetError::NonFinite)
    );
    assert_eq!(
        LevelSet3::plane(2, 2, 2, 1.0, ORIGIN, [1.0, 0.0, 0.0], nan),
        Err(LevelSetError::NonFinite)
    );

    let mut ls = sphere();
    let before = ls.clone();
    let p = [nan, 0.5, 0.5];
    assert_eq!(ls.sample(p), Err(LevelSetError::NonFinite));
    assert_eq!(ls.gradient(p), Err(LevelSetError::NonFinite));
    assert_eq!(ls.normal(p), Err(LevelSetError::NonFinite));
    assert_eq!(ls.is_inside(p), Err(LevelSetError::NonFinite));
    assert_eq!(
        ls.sample([f64::INFINITY, 0.0, 0.0]),
        Err(LevelSetError::NonFinite)
    );
    assert_eq!(
        ls.advect_semi_lagrangian(|_| [0.0; 3], nan),
        Err(LevelSetError::NonFinite)
    );
    assert_eq!(
        ls.advect_semi_lagrangian(
            |p| if p[0] > 0.9 {
                [nan, 0.0, 0.0]
            } else {
                [0.1, 0.0, 0.0]
            },
            0.1
        ),
        Err(LevelSetError::NonFinite)
    );
    assert_eq!(ls, before, "failed advection must leave the grid unchanged");
}

#[test]
fn degenerate_geometry_is_rejected() {
    assert_eq!(
        LevelSet3::plane(2, 2, 2, 1.0, ORIGIN, [0.0; 3], 0.0),
        Err(LevelSetError::Degenerate)
    );
    assert_eq!(
        LevelSet3::sphere(2, 2, 2, 1.0, ORIGIN, CENTER, -0.1),
        Err(LevelSetError::Degenerate)
    );
}

#[test]
fn trilinear_sampling_is_exact_at_nodes() {
    // Irregular spacing/origin so node positions carry round-off.
    let ls = LevelSet3::from_fn(5, 4, 3, 0.1, [0.3, -0.7, 1.1], |p| {
        p[0] * p[0] - 3.0 * p[1] * p[2] + (p[2] * 7.0).floor()
    })
    .unwrap();
    for (i, j, k, idx) in nodes(&ls) {
        let p = ls.node_position(i, j, k).unwrap();
        assert_eq!(
            ls.sample(p).unwrap().to_bits(),
            ls.phi()[idx].to_bits(),
            "node {i},{j},{k}"
        );
    }
}

#[test]
fn trilinear_sampling_interpolates_and_clamps() {
    // A trilinear function is reproduced exactly between nodes.
    let f = |p: [f64; 3]| 1.0 + 2.0 * p[0] - 3.0 * p[1] + 0.5 * p[2] + p[0] * p[1] * p[2];
    let ls = LevelSet3::from_fn(4, 4, 4, 0.5, ORIGIN, f).unwrap();
    for p in [[0.25, 0.75, 1.25], [1.1, 0.3, 0.9], [0.01, 1.49, 0.6]] {
        assert!((ls.sample(p).unwrap() - f(p)).abs() < 1e-12, "{p:?}");
    }
    // Outside the grid the query point is clamped onto the boundary.
    let clamped = ls.sample([-10.0, 0.75, 99.0]).unwrap();
    assert!((clamped - f([0.0, 0.75, 1.5])).abs() < 1e-12);
}

#[test]
fn normal_points_outward_on_sphere() {
    let ls = sphere();
    let dirs = [
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, -1.0],
        [0.577_350_269, 0.577_350_269, 0.577_350_269],
        [0.6, -0.8, 0.0],
    ];
    for d in dirs {
        let p = [
            CENTER[0] + R * d[0],
            CENTER[1] + R * d[1],
            CENTER[2] + R * d[2],
        ];
        let n = ls.normal(p).unwrap();
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        assert!((len - 1.0).abs() < 1e-12);
        let dot = n[0] * d[0] + n[1] * d[1] + n[2] * d[2];
        assert!(dot > 0.99, "direction {d:?}: normal {n:?}, dot {dot}");
        assert!(
            ls.is_inside([
                CENTER[0] + 0.9 * R * d[0],
                CENTER[1] + 0.9 * R * d[1],
                CENTER[2] + 0.9 * R * d[2]
            ])
            .unwrap()
        );
        assert!(
            !ls.is_inside([
                CENTER[0] + 1.1 * R * d[0],
                CENTER[1] + 1.1 * R * d[1],
                CENTER[2] + 1.1 * R * d[2]
            ])
            .unwrap()
        );
    }
}

#[test]
fn gradient_uses_one_sided_differences_at_borders_and_degenerate_normal_is_zero() {
    // phi = x^2: central difference at interior node x=1 is exact (2), the
    // one-sided difference at x=0 is (1 - 0)/1 = 1.
    let ls = LevelSet3::from_fn(3, 1, 1, 1.0, ORIGIN, |p| p[0] * p[0]).unwrap();
    assert_eq!(ls.gradient([1.0, 0.0, 0.0]).unwrap(), [2.0, 0.0, 0.0]);
    assert_eq!(ls.gradient([0.0, 0.0, 0.0]).unwrap(), [1.0, 0.0, 0.0]);
    assert_eq!(ls.gradient([2.0, 0.0, 0.0]).unwrap(), [3.0, 0.0, 0.0]);
    let flat = LevelSet3::new(3, 3, 3, 1.0, ORIGIN, 4.0).unwrap();
    assert_eq!(flat.normal([1.0, 1.0, 1.0]).unwrap(), [0.0; 3]);
}

#[test]
fn sphere_redistanced_from_squared_init_matches_sdf() {
    let mut ls = squared_sphere();
    ls.redistance(2);
    let mut worst: f64 = 0.0;
    for (i, j, k, idx) in nodes(&ls) {
        let exact = dist(ls.node_position(i, j, k).unwrap(), CENTER) - R;
        worst = worst.max((ls.phi()[idx] - exact).abs());
    }
    assert!(
        worst <= 1.5 * DX,
        "max error {worst} vs 1.5 dx = {}",
        1.5 * DX
    );
}

#[test]
fn plane_sdf_is_unchanged_by_redistancing() {
    // Plane at 0.40625 + dx/3 along each axis lies between nodes; the field
    // is an exact SDF already.
    for axis in 0..3 {
        let mut n = [0.0; 3];
        n[axis] = if axis == 1 { -1.0 } else { 1.0 };
        let d = 0.406_25 + DX / 3.0;
        let mut dims = [9, 7, 5];
        dims[axis] = N;
        let ls = LevelSet3::plane(dims[0], dims[1], dims[2], DX, ORIGIN, n, d * n[axis]).unwrap();
        assert!(!ls.interface_cells().is_empty());
        let mut re = ls.clone();
        re.redistance(2);
        let err = max_abs_diff(ls.phi(), re.phi());
        assert!(err <= 1e-9, "axis {axis}: max change {err}");
    }
}

#[test]
fn redistancing_preserves_every_sign() {
    let mut ls = squared_sphere();
    // Make the field bumpy so redistancing changes magnitudes a lot.
    for (i, j, k, idx) in nodes(&ls) {
        let v = ls.phi()[idx];
        let bump = 1.0 + 0.5 * ((i * 7 + j * 3 + k) % 5) as f64;
        ls.set(i, j, k, v * bump).unwrap();
    }
    let before: Vec<bool> = ls.phi().iter().map(|&v| v < 0.0).collect();
    ls.redistance(2);
    let after: Vec<bool> = ls.phi().iter().map(|&v| v < 0.0).collect();
    assert_eq!(before, after);
    assert!(before.iter().any(|&b| b) && before.iter().any(|&b| !b));
}

#[test]
fn gradient_magnitude_is_one_away_from_interface() {
    let mut ls = squared_sphere();
    ls.redistance(2);
    let mut checked = 0;
    let mut worst: f64 = 0.0;
    let mut sum = 0.0;
    for (i, j, k, idx) in nodes(&ls) {
        let interior = [i, j, k].iter().all(|&c| c >= 2 && c + 2 < N);
        let p = ls.node_position(i, j, k).unwrap();
        let r = dist(p, CENTER);
        // Away from the interface and away from the kink at the centre.
        if !interior || ls.phi()[idx].abs() < 2.0 * DX || r < 3.0 * DX {
            continue;
        }
        let g = ls.gradient(p).unwrap();
        let mag = (g[0] * g[0] + g[1] * g[1] + g[2] * g[2]).sqrt();
        worst = worst.max((mag - 1.0).abs());
        sum += (mag - 1.0).abs();
        checked += 1;
    }
    assert!(checked > 1000, "only {checked} nodes checked");
    let mean = sum / checked as f64;
    assert!(mean < 0.05, "mean | |grad phi| - 1 | = {mean}");
    // The first-order Godunov scheme smears the converging characteristics
    // inside the sphere, so the slope deficit peaks a few cells from the centre.
    assert!(worst < 0.15, "max | |grad phi| - 1 | = {worst}");
}

#[test]
fn frozen_band_depends_only_on_local_interface_data() {
    let base = squared_sphere();
    let band = base.interface_cells();
    assert!(!band.is_empty());
    let mut a = base.clone();
    a.redistance(2);

    // Scramble magnitudes far from the interface but keep every sign.
    let mut b = base.clone();
    for (i, j, k, idx) in nodes(&b) {
        if band.binary_search(&idx).is_err() {
            let v = b.phi()[idx];
            b.set(i, j, k, v.signum() * (5.0 + (idx % 13) as f64))
                .unwrap();
        }
    }
    b.redistance(2);
    assert_eq!(
        a.interface_cells(),
        band,
        "band membership follows the signs"
    );
    for &idx in &band {
        assert_eq!(
            a.phi()[idx].to_bits(),
            b.phi()[idx].to_bits(),
            "band cell {idx}"
        );
    }
    // Frozen values are the interpolated interface distance, never more than one cell.
    for &idx in &band {
        assert!(
            a.phi()[idx].abs() <= DX,
            "band cell {idx}: {}",
            a.phi()[idx]
        );
    }
}

#[test]
fn frozen_band_uses_linear_interpolation_along_axes() {
    // phi = 3 * (x - 0.3) on dx = 0.25: band nodes x = 0.25 and 0.5 are 0.05
    // and 0.2 from the interface; a scaled field must be rescaled to distance.
    let mut ls = LevelSet3::from_fn(6, 2, 2, 0.25, ORIGIN, |p| 3.0 * (p[0] - 0.3)).unwrap();
    assert_eq!(ls.interface_cells(), vec![1, 2, 7, 8, 13, 14, 19, 20]);
    ls.redistance(1);
    for j in 0..2 {
        for k in 0..2 {
            assert!((ls.get(1, j, k).unwrap() + 0.05).abs() < 1e-12);
            assert!((ls.get(2, j, k).unwrap() - 0.2).abs() < 1e-12);
            assert!((ls.get(0, j, k).unwrap() + 0.3).abs() < 1e-12);
            assert!((ls.get(5, j, k).unwrap() - 0.95).abs() < 1e-12);
        }
    }
}

#[test]
fn interface_distance_does_not_overflow_for_huge_spacing() {
    // best * best would overflow for dx = 1e155, collapsing to max_extent.
    let mut ls = LevelSet3::from_values(2, 1, 1, 1e155, ORIGIN, vec![-1.0, 1.0]).unwrap();
    ls.redistance(1);
    assert_eq!(ls.phi(), &[-0.5e155, 0.5e155]);
}

#[test]
fn interface_distance_does_not_underflow_for_tiny_spacing() {
    // best * best would underflow to zero for dx = 1e-200, collapsing to 0.
    let mut ls = LevelSet3::from_values(2, 1, 1, 1e-200, ORIGIN, vec![-1.0, 1.0]).unwrap();
    ls.redistance(1);
    assert_eq!(ls.phi(), &[-0.5e-200, 0.5e-200]);
}

#[test]
fn interface_distance_combines_axes_at_extreme_spacing() {
    // Node (0, 0) straddles along x and y with theta = 0.5 on each axis, so
    // its distance is 0.5 * dx / sqrt(2) at any scale.
    for dx in [1e200, 1.0, 1e-200] {
        let mut ls =
            LevelSet3::from_values(2, 2, 1, dx, ORIGIN, vec![-1.0, 1.0, 1.0, 3.0]).unwrap();
        ls.redistance(1);
        let want = -0.5 * dx / 2f64.sqrt();
        let got = ls.get(0, 0, 0).unwrap();
        assert!(
            ((got - want) / want).abs() < 1e-15,
            "dx = {dx}: {got} vs {want}"
        );
        assert!(ls.phi().iter().all(|v| v.is_finite() && *v != 0.0));
        // Node (1, 1) is swept from two frozen neighbors at 0.5 * dx each.
        let want = (0.5 + 0.5f64.sqrt()) * dx;
        let got = ls.get(1, 1, 0).unwrap();
        assert!(
            ((got - want) / want).abs() < 1e-15,
            "dx = {dx}: {got} vs {want}"
        );
    }
}

#[test]
fn godunov_sweep_is_scale_invariant_in_3d() {
    // Only (0, 0, 0) is inside: its three neighbors freeze at 0.5 * dx,
    // the face-diagonal nodes take the 2D update 0.5 + 1/sqrt(2), and
    // (1, 1, 1) takes the 3D update from three equal upwind values, adding
    // 1/sqrt(3). Squaring dx = 1e200 or 1e-200 would overflow or underflow.
    let mut values = vec![1.0; 8];
    values[0] = -1.0;
    let face = 0.5 + 0.5f64.sqrt();
    let corner = face + 1.0 / 3f64.sqrt();
    for dx in [1e200, 1.0, 1e-200] {
        let mut ls = LevelSet3::from_values(2, 2, 2, dx, ORIGIN, values.clone()).unwrap();
        ls.redistance(1);
        let cases = [
            ((1, 0, 0), 0.5),
            ((0, 1, 0), 0.5),
            ((0, 0, 1), 0.5),
            ((1, 1, 0), face),
            ((1, 0, 1), face),
            ((0, 1, 1), face),
            ((1, 1, 1), corner),
        ];
        for ((i, j, k), scale) in cases {
            let want = scale * dx;
            let got = ls.get(i, j, k).unwrap();
            assert!(
                ((got - want) / want).abs() < 1e-15,
                "dx = {dx}, node ({i}, {j}, {k}): {got} vs {want}"
            );
        }
    }
}

#[test]
fn interface_distance_handles_extreme_opposite_values() {
    // v - w would overflow to -inf, giving theta = 0 instead of 0.5.
    let mut ls = LevelSet3::from_values(2, 1, 1, 1.0, ORIGIN, vec![-1e308, 1e308]).unwrap();
    ls.redistance(1);
    assert_eq!(ls.phi(), &[-0.5, 0.5]);

    let mut ls =
        LevelSet3::from_values(2, 1, 1, 1.0, ORIGIN, vec![-f64::MAX, f64::MAX / 3.0]).unwrap();
    ls.redistance(1);
    assert!((ls.get(0, 0, 0).unwrap() + 0.75).abs() < 1e-15);
    assert!((ls.get(1, 0, 0).unwrap() - 0.25).abs() < 1e-15);
}

#[test]
fn single_node_grid_has_no_interface() {
    let mut ls = LevelSet3::new(1, 1, 1, 0.5, [1.0, 2.0, 3.0], -0.2).unwrap();
    assert!(ls.interface_cells().is_empty());
    ls.redistance(3);
    let cap = ls.max_extent();
    assert!((cap - 0.5 * 3f64.sqrt()).abs() < 1e-15);
    assert_eq!(ls.phi(), &[-cap]);
    assert_eq!(ls.sample([100.0, -100.0, 0.0]), Ok(-cap));
    assert_eq!(ls.gradient([1.0, 2.0, 3.0]), Ok([0.0; 3]));
    assert_eq!(ls.normal([1.0, 2.0, 3.0]), Ok([0.0; 3]));
    assert!(ls.is_inside([1.0, 2.0, 3.0]).unwrap());
}

#[test]
fn grid_without_interface_clamps_to_max_extent() {
    let mut out = LevelSet3::new(4, 3, 2, 0.25, ORIGIN, 0.01).unwrap();
    out.redistance(2);
    let cap = out.max_extent();
    assert!(out.phi().iter().all(|&v| v == cap));
    let mut inn = LevelSet3::new(4, 3, 2, 0.25, ORIGIN, -7.0).unwrap();
    inn.redistance(2);
    assert!(inn.phi().iter().all(|&v| v == -cap));
}

#[test]
fn zero_sweeps_keeps_band_and_clamps_the_rest() {
    let mut ls = squared_sphere();
    let band = ls.interface_cells();
    let signs: Vec<bool> = ls.phi().iter().map(|&v| v < 0.0).collect();
    ls.redistance(0);
    let cap = ls.max_extent();
    for (idx, &v) in ls.phi().iter().enumerate() {
        assert_eq!(v < 0.0, signs[idx]);
        if band.binary_search(&idx).is_err() {
            assert_eq!(v.abs(), cap);
        } else {
            assert!(v.abs() <= DX);
        }
    }
}

#[test]
fn boolean_truth_table() {
    // Two half-spaces x < 0.5 and y < 0.5 on a 2x2x1 grid with nodes at 0 and 1:
    // node (0,0) inside both, (1,0) only B, (0,1) only A, (1,1) neither.
    let a = LevelSet3::plane(2, 2, 1, 1.0, ORIGIN, [1.0, 0.0, 0.0], 0.5).unwrap();
    let b = LevelSet3::plane(2, 2, 1, 1.0, ORIGIN, [0.0, 1.0, 0.0], 0.5).unwrap();
    let u = a.union(&b).unwrap();
    let n = a.intersect(&b).unwrap();
    let s = a.subtract(&b).unwrap();
    // (in A, in B) -> (union, intersect, A \ B)
    let table = [
        ((0, 0), (true, true), (true, true, false)),
        ((1, 0), (false, true), (true, false, false)),
        ((0, 1), (true, false), (true, false, true)),
        ((1, 1), (false, false), (false, false, false)),
    ];
    for ((i, j), (ia, ib), (eu, en, es)) in table {
        assert_eq!(a.get(i, j, 0).unwrap() < 0.0, ia);
        assert_eq!(b.get(i, j, 0).unwrap() < 0.0, ib);
        assert_eq!(u.get(i, j, 0).unwrap() < 0.0, eu, "union at {i},{j}");
        assert_eq!(n.get(i, j, 0).unwrap() < 0.0, en, "intersect at {i},{j}");
        assert_eq!(s.get(i, j, 0).unwrap() < 0.0, es, "subtract at {i},{j}");
    }
    // Exact min / max semantics.
    for idx in 0..4 {
        let (x, y) = (a.phi()[idx], b.phi()[idx]);
        assert_eq!(u.phi()[idx], x.min(y));
        assert_eq!(n.phi()[idx], x.max(y));
        assert_eq!(s.phi()[idx], x.max(-y));
    }
}

#[test]
fn sphere_volume_within_three_percent() {
    let ls = sphere();
    let exact = 4.0 / 3.0 * std::f64::consts::PI * R * R * R;
    let v = ls.volume_inside();
    let rel = (v - exact).abs() / exact;
    assert!(rel < 0.03, "volume {v} vs {exact} ({rel})");

    let mut re = squared_sphere();
    re.redistance(2);
    let rel = (re.volume_inside() - exact).abs() / exact;
    assert!(rel < 0.03, "redistanced volume rel error {rel}");
}

#[test]
fn zero_velocity_advection_is_identity() {
    let mut ls =
        LevelSet3::sphere(17, 13, 9, 0.07, [0.13, -0.29, 0.41], [0.7, 0.1, 0.7], 0.25).unwrap();
    let before = ls.clone();
    ls.advect_semi_lagrangian(|_| [0.0; 3], 0.37).unwrap();
    assert_eq!(ls, before);
    ls.advect_semi_lagrangian(|_| [1.0, -2.0, 0.5], 0.0)
        .unwrap();
    assert_eq!(ls, before);
}

#[test]
fn constant_velocity_translates_sphere() {
    let r = 0.2;
    let c0 = [0.35, 0.5, 0.45];
    let mut ls = LevelSet3::sphere(N, N, N, DX, ORIGIN, c0, r).unwrap();
    let v = [0.3, -0.1, 0.2];
    let (dt, steps) = (0.05, 6);
    for _ in 0..steps {
        ls.advect_semi_lagrangian(|_| v, dt).unwrap();
    }
    let t = dt * steps as f64;
    let expected = [c0[0] + v[0] * t, c0[1] + v[1] * t, c0[2] + v[2] * t];
    let got = inside_centroid(&ls);
    assert!(dist(got, expected) < DX, "centre {got:?} vs {expected:?}");
    // The deepest point also moved with the flow.
    let (imin, _) =
        ls.phi().iter().enumerate().fold(
            (0, f64::INFINITY),
            |acc, (i, &p)| if p < acc.1 { (i, p) } else { acc },
        );
    let (i, j, k) = (imin % N, (imin / N) % N, imin / (N * N));
    assert!(dist(ls.node_position(i, j, k).unwrap(), expected) < 2.0 * DX);
}

#[test]
fn redistancing_is_idempotent_on_signed_distance_fields() {
    // Axis-aligned slab |z - 0.5| - 0.2 (an exact SDF with two interfaces).
    let slab =
        LevelSet3::from_fn(9, 9, N, DX, ORIGIN, |p| (p[2] - 0.5).abs() - 0.2 - DX / 4.0).unwrap();
    let mut once = slab.clone();
    once.redistance(2);
    let mut twice = once.clone();
    twice.redistance(2);
    assert!(max_abs_diff(once.phi(), twice.phi()) <= 1e-6);
    assert!(max_abs_diff(slab.phi(), once.phi()) <= 1e-9);

    let mut plane = LevelSet3::plane(N, 5, 5, DX, ORIGIN, [0.0, 0.0, 2.0], 0.37).unwrap();
    plane.redistance(1);
    let mut again = plane.clone();
    again.redistance(1);
    assert!(max_abs_diff(plane.phi(), again.phi()) <= 1e-6);
}

#[test]
fn repeated_sphere_redistancing_settles() {
    let mut once = squared_sphere();
    once.redistance(2);
    let mut twice = once.clone();
    twice.redistance(2);
    let mut thrice = twice.clone();
    thrice.redistance(2);
    // The first pass converts the squared field; later passes only adjust the
    // sub-cell band estimate, so changes stay far below a cell and shrink.
    let d12 = max_abs_diff(once.phi(), twice.phi());
    let d23 = max_abs_diff(twice.phi(), thrice.phi());
    assert!(d12 < 0.1 * DX, "second pass moved {d12}");
    assert!(d23 <= d12, "third pass moved {d23} > {d12}");
    assert_eq!(once.interface_cells(), thrice.interface_cells());
}

#[test]
fn more_sweeps_converge_and_results_are_deterministic() {
    let mut a = squared_sphere();
    let mut b = squared_sphere();
    a.redistance(4);
    b.redistance(4);
    let bits = |ls: &LevelSet3| ls.phi().iter().map(|v| v.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&a), bits(&b));
    let mut c = squared_sphere();
    c.redistance(2);
    // Two sweeps of all 8 orderings already converge for a convex interface.
    assert!(max_abs_diff(a.phi(), c.phi()) < 1e-12);
    assert_eq!(a.volume_inside().to_bits(), b.volume_inside().to_bits());
}

#[test]
fn interface_cells_are_sorted_and_contain_sign_changes() {
    let ls = sphere();
    let cells = ls.interface_cells();
    assert!(cells.windows(2).all(|w| w[0] < w[1]));
    for (i, j, k, idx) in nodes(&ls) {
        let s = ls.phi()[idx] < 0.0;
        let mut neighbours = Vec::new();
        if i > 0 {
            neighbours.push(ls.index(i - 1, j, k));
        }
        neighbours.push(ls.index(i + 1, j, k));
        if j > 0 {
            neighbours.push(ls.index(i, j - 1, k));
        }
        neighbours.push(ls.index(i, j + 1, k));
        if k > 0 {
            neighbours.push(ls.index(i, j, k - 1));
        }
        neighbours.push(ls.index(i, j, k + 1));
        let crosses = neighbours
            .into_iter()
            .flatten()
            .any(|n| (ls.phi()[n] < 0.0) != s);
        assert_eq!(cells.binary_search(&idx).is_ok(), crosses, "node {idx}");
    }
    assert!(
        LevelSet3::new(3, 3, 3, 1.0, ORIGIN, 1.0)
            .unwrap()
            .interface_cells()
            .is_empty()
    );
}
