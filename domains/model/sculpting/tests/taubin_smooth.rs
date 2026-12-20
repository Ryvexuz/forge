//! Integration tests for `sculpt::taubin_smooth` (Taubin λ|μ mesh smoothing).

use std::collections::BTreeMap;

use sculpt::taubin_smooth::{
    MAX_ITERATIONS, SmoothError, SmoothParams, boundary_vertices, smooth, vertex_neighbors,
};

/// Deterministic xorshift noise in `[-1, 1)`.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }
}

/// `n x n` vertex grid on z = 0 with spacing 1, two triangles per cell.
fn grid(n: usize) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let mut pos = Vec::new();
    for y in 0..n {
        for x in 0..n {
            pos.push([x as f64, y as f64, 0.0]);
        }
    }
    let mut tris = Vec::new();
    for y in 0..n - 1 {
        for x in 0..n - 1 {
            let i = (y * n + x) as u32;
            let r = i + 1;
            let u = i + n as u32;
            tris.push([i, r, u + 1]);
            tris.push([i, u + 1, u]);
        }
    }
    (pos, tris)
}

fn is_grid_boundary(n: usize, i: usize) -> bool {
    let (x, y) = (i % n, i / n);
    x == 0 || y == 0 || x == n - 1 || y == n - 1
}

fn icosphere(subdiv: u32) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let t = (1.0 + 5.0f64.sqrt()) / 2.0;
    let raw = [
        [-1.0, t, 0.0],
        [1.0, t, 0.0],
        [-1.0, -t, 0.0],
        [1.0, -t, 0.0],
        [0.0, -1.0, t],
        [0.0, 1.0, t],
        [0.0, -1.0, -t],
        [0.0, 1.0, -t],
        [t, 0.0, -1.0],
        [t, 0.0, 1.0],
        [-t, 0.0, -1.0],
        [-t, 0.0, 1.0],
    ];
    let norm = |p: [f64; 3]| {
        let l = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
        [p[0] / l, p[1] / l, p[2] / l]
    };
    let mut pos: Vec<[f64; 3]> = raw.iter().map(|&p| norm(p)).collect();
    let mut tris: Vec<[u32; 3]> = vec![
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];
    for _ in 0..subdiv {
        let mut cache: BTreeMap<(u32, u32), u32> = BTreeMap::new();
        let mut mid = |a: u32, b: u32, pos: &mut Vec<[f64; 3]>| -> u32 {
            let key = (a.min(b), a.max(b));
            *cache.entry(key).or_insert_with(|| {
                let (p, q) = (pos[a as usize], pos[b as usize]);
                pos.push(norm([
                    (p[0] + q[0]) / 2.0,
                    (p[1] + q[1]) / 2.0,
                    (p[2] + q[2]) / 2.0,
                ]));
                (pos.len() - 1) as u32
            })
        };
        let mut next = Vec::with_capacity(tris.len() * 4);
        for &[a, b, c] in &tris {
            let ab = mid(a, b, &mut pos);
            let bc = mid(b, c, &mut pos);
            let ca = mid(c, a, &mut pos);
            next.push([a, ab, ca]);
            next.push([b, bc, ab]);
            next.push([c, ca, bc]);
            next.push([ab, bc, ca]);
        }
        tris = next;
    }
    (pos, tris)
}

fn volume(pos: &[[f64; 3]], tris: &[[u32; 3]]) -> f64 {
    let mut v = 0.0;
    for &[a, b, c] in tris {
        let (p, q, r) = (pos[a as usize], pos[b as usize], pos[c as usize]);
        v += p[0] * (q[1] * r[2] - q[2] * r[1]) - p[1] * (q[0] * r[2] - q[2] * r[0])
            + p[2] * (q[0] * r[1] - q[1] * r[0]);
    }
    v / 6.0
}

fn centroid(pos: &[[f64; 3]]) -> [f64; 3] {
    let mut c = [0.0; 3];
    for p in pos {
        for k in 0..3 {
            c[k] += p[k];
        }
    }
    let n = pos.len() as f64;
    [c[0] / n, c[1] / n, c[2] / n]
}

/// Plain λ-only umbrella Laplacian, the shrinking baseline.
fn plain_laplacian(pos: &mut [[f64; 3]], tris: &[[u32; 3]], lambda: f64, iterations: u32) {
    let adj = vertex_neighbors(pos.len(), tris).unwrap();
    for _ in 0..iterations {
        let src = pos.to_vec();
        for (i, out) in pos.iter_mut().enumerate() {
            let k = adj[i].len() as f64;
            for c in 0..3 {
                let mean = adj[i].iter().map(|&j| src[j as usize][c]).sum::<f64>() / k;
                out[c] = src[i][c] + lambda * (mean - src[i][c]);
            }
        }
    }
}

fn unpinned() -> SmoothParams {
    SmoothParams {
        pin_boundary: false,
        ..SmoothParams::default()
    }
}

fn z_variance(pos: &[[f64; 3]]) -> f64 {
    let mean = pos.iter().map(|p| p[2]).sum::<f64>() / pos.len() as f64;
    pos.iter().map(|p| (p[2] - mean).powi(2)).sum::<f64>() / pos.len() as f64
}

fn max_diff(a: &[[f64; 3]], b: &[[f64; 3]]) -> f64 {
    a.iter()
        .zip(b)
        .flat_map(|(p, q)| (0..3).map(move |k| (p[k] - q[k]).abs()))
        .fold(0.0, f64::max)
}

// ---------------------------------------------------------------- topology

#[test]
fn neighbors_of_quad_pair() {
    let tris = [[0, 1, 2], [0, 2, 3]];
    let adj = vertex_neighbors(4, &tris).unwrap();
    assert_eq!(
        adj,
        vec![vec![1, 2, 3], vec![0, 2], vec![0, 1, 3], vec![0, 2]]
    );
}

#[test]
fn neighbors_are_sorted_and_deduplicated_with_isolated_vertex() {
    let tris = [[3, 1, 0], [0, 1, 2], [2, 1, 3]];
    let adj = vertex_neighbors(5, &tris).unwrap();
    assert_eq!(adj[0], vec![1, 2, 3]);
    assert_eq!(adj[1], vec![0, 2, 3]);
    assert!(adj[4].is_empty());
}

#[test]
fn boundary_of_single_triangle() {
    assert_eq!(
        boundary_vertices(3, &[[0, 1, 2]]).unwrap(),
        vec![true, true, true]
    );
}

#[test]
fn boundary_of_quad_marks_all_corners() {
    let b = boundary_vertices(4, &[[0, 1, 2], [0, 2, 3]]).unwrap();
    assert_eq!(b, vec![true; 4]);
}

#[test]
fn boundary_of_closed_tetrahedron_is_empty() {
    let tris = [[0, 2, 1], [0, 1, 3], [1, 2, 3], [0, 3, 2]];
    assert_eq!(boundary_vertices(4, &tris).unwrap(), vec![false; 4]);
}

#[test]
fn boundary_of_grid_matches_perimeter() {
    let n = 5;
    let (_, tris) = grid(n);
    let b = boundary_vertices(n * n, &tris).unwrap();
    for (i, &flag) in b.iter().enumerate() {
        assert_eq!(flag, is_grid_boundary(n, i), "vertex {i}");
    }
}

#[test]
fn topology_functions_reject_bad_indices() {
    assert_eq!(
        vertex_neighbors(3, &[[0, 1, 2], [0, 1, 3]]),
        Err(SmoothError::IndexOutOfRange { tri: 1 })
    );
    assert_eq!(
        boundary_vertices(3, &[[0, 0, 2]]),
        Err(SmoothError::DegenerateIndex { tri: 0 })
    );
}

// ---------------------------------------------------------------- smoothing behaviour

#[test]
fn flat_grid_stays_flat() {
    let (mut pos, tris) = grid(6);
    smooth(&mut pos, &tris, &unpinned()).unwrap();
    for p in &pos {
        assert!(p[2].abs() < 1e-12, "z drifted to {}", p[2]);
    }
}

#[test]
fn tilted_plane_stays_planar() {
    let (mut pos, tris) = grid(7);
    for p in &mut pos {
        p[2] = 0.3 * p[0] - 0.7 * p[1] + 2.0;
    }
    let mut rng = Rng(7);
    for p in pos.iter_mut() {
        // In-plane jitter: move along the plane only.
        let (dx, dy) = (0.2 * rng.next(), 0.2 * rng.next());
        p[0] += dx;
        p[1] += dy;
        p[2] += 0.3 * dx - 0.7 * dy;
    }
    smooth(&mut pos, &tris, &unpinned()).unwrap();
    for p in &pos {
        let residual = p[2] - (0.3 * p[0] - 0.7 * p[1] + 2.0);
        assert!(residual.abs() < 1e-10, "off-plane residual {residual}");
    }
}

#[test]
fn noisy_grid_z_variance_drops() {
    let n = 12;
    let (mut pos, tris) = grid(n);
    let mut rng = Rng(42);
    for p in pos.iter_mut() {
        p[2] = 0.1 * rng.next();
    }
    let before = z_variance(&pos);
    smooth(&mut pos, &tris, &SmoothParams::default()).unwrap();
    let after = z_variance(&pos);
    assert!(after < 0.5 * before, "variance {before} -> {after}");
}

#[test]
fn pinned_boundary_is_respected() {
    let n = 8;
    let (mut pos, tris) = grid(n);
    let mut rng = Rng(3);
    for p in pos.iter_mut() {
        p[2] = rng.next();
    }
    let orig = pos.clone();
    smooth(&mut pos, &tris, &SmoothParams::default()).unwrap();
    let mut interior_moved = false;
    for i in 0..pos.len() {
        if is_grid_boundary(n, i) {
            assert_eq!(pos[i], orig[i], "boundary vertex {i} moved");
        } else if pos[i] != orig[i] {
            interior_moved = true;
        }
    }
    assert!(interior_moved);
}

#[test]
fn unpinned_boundary_moves() {
    let n = 8;
    let (mut pos, tris) = grid(n);
    let mut rng = Rng(3);
    for p in pos.iter_mut() {
        p[2] = rng.next();
    }
    let orig = pos.clone();
    smooth(&mut pos, &tris, &unpinned()).unwrap();
    let moved = (0..pos.len())
        .filter(|&i| is_grid_boundary(n, i) && pos[i] != orig[i])
        .count();
    assert!(
        moved > 0,
        "no boundary vertex moved with pin_boundary = false"
    );
}

#[test]
fn icosphere_volume_preserved_versus_plain_laplacian() {
    let (orig, tris) = icosphere(3);
    let v0 = volume(&orig, &tris);
    assert!(v0 > 0.0);

    let mut taubin = orig.clone();
    smooth(&mut taubin, &tris, &SmoothParams::default()).unwrap();
    let taubin_change = (volume(&taubin, &tris) - v0).abs() / v0;

    let mut plain = orig.clone();
    plain_laplacian(&mut plain, &tris, 0.5, 10);
    let plain_change = (volume(&plain, &tris) - v0).abs() / v0;

    assert!(taubin_change < 0.02, "Taubin volume change {taubin_change}");
    assert!(plain_change > 0.10, "plain Laplacian change {plain_change}");
}

#[test]
fn noisy_icosphere_volume_preserved() {
    let (mut pos, tris) = icosphere(3);
    let mut rng = Rng(99);
    for p in pos.iter_mut() {
        let s = 1.0 + 0.02 * rng.next();
        for c in p.iter_mut() {
            *c *= s;
        }
    }
    let v0 = volume(&pos, &tris);
    smooth(&mut pos, &tris, &SmoothParams::default()).unwrap();
    let change = (volume(&pos, &tris) - v0).abs() / v0;
    assert!(change < 0.02, "volume change {change}");
}

#[test]
fn centroid_drift_is_bounded() {
    let (mut pos, tris) = icosphere(2);
    let mut rng = Rng(5);
    for p in pos.iter_mut() {
        for c in p.iter_mut() {
            *c += 0.05 * rng.next();
        }
    }
    let c0 = centroid(&pos);
    smooth(&mut pos, &tris, &SmoothParams::default()).unwrap();
    let c1 = centroid(&pos);
    let drift =
        ((c1[0] - c0[0]).powi(2) + (c1[1] - c0[1]).powi(2) + (c1[2] - c0[2]).powi(2)).sqrt();
    assert!(drift < 0.01, "centroid drift {drift}");
}

#[test]
fn zero_iterations_is_identity() {
    let (mut pos, tris) = icosphere(1);
    let mut rng = Rng(11);
    for p in pos.iter_mut() {
        p[0] += 0.1 * rng.next();
    }
    let orig = pos.clone();
    let p = SmoothParams {
        iterations: 0,
        ..SmoothParams::default()
    };
    smooth(&mut pos, &tris, &p).unwrap();
    assert_eq!(pos, orig);
}

#[test]
fn isolated_vertex_stays_fixed() {
    let (mut pos, tris) = icosphere(1);
    let lonely = pos.len() as u32;
    pos.push([5.0, -3.0, 2.5]);
    // No triangle references the new vertex.
    assert!(tris.iter().all(|t| !t.contains(&lonely)));
    smooth(&mut pos, &tris, &unpinned()).unwrap();
    assert_eq!(pos[lonely as usize], [5.0, -3.0, 2.5]);
}

#[test]
fn empty_triangle_list_is_identity() {
    let mut pos = vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]];
    smooth(&mut pos, &[], &SmoothParams::default()).unwrap();
    assert_eq!(pos, vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]);
}

#[test]
fn triangle_order_permutation_invariance() {
    let (mut a, tris) = icosphere(2);
    let mut rng = Rng(17);
    for p in a.iter_mut() {
        for c in p.iter_mut() {
            *c += 0.03 * rng.next();
        }
    }
    let mut b = a.clone();

    // Reverse, interleave, and rotate each triangle's winding start.
    let mut permuted: Vec<[u32; 3]> = tris.iter().rev().copied().collect();
    let half = permuted.len() / 2;
    permuted.rotate_left(half / 3);
    for (k, t) in permuted.iter_mut().enumerate() {
        t.rotate_left(k % 3);
    }

    smooth(&mut a, &tris, &SmoothParams::default()).unwrap();
    smooth(&mut b, &permuted, &SmoothParams::default()).unwrap();
    assert!(max_diff(&a, &b) <= 1e-12);
}

#[test]
fn translation_equivariance() {
    let (mut a, tris) = icosphere(2);
    let mut rng = Rng(23);
    for p in a.iter_mut() {
        for c in p.iter_mut() {
            *c += 0.03 * rng.next();
        }
    }
    let shift = [10.0, -4.0, 2.5];
    let mut b: Vec<[f64; 3]> = a
        .iter()
        .map(|p| [p[0] + shift[0], p[1] + shift[1], p[2] + shift[2]])
        .collect();
    smooth(&mut a, &tris, &SmoothParams::default()).unwrap();
    smooth(&mut b, &tris, &SmoothParams::default()).unwrap();
    let back: Vec<[f64; 3]> = b
        .iter()
        .map(|p| [p[0] - shift[0], p[1] - shift[1], p[2] - shift[2]])
        .collect();
    assert!(max_diff(&a, &back) < 1e-9);
}

#[test]
fn deterministic_across_runs() {
    let (base, tris) = icosphere(2);
    let mut a = base.clone();
    let mut b = base;
    smooth(&mut a, &tris, &SmoothParams::default()).unwrap();
    smooth(&mut b, &tris, &SmoothParams::default()).unwrap();
    assert_eq!(a, b);
}

// ---------------------------------------------------------------- validation

fn assert_bad(params: SmoothParams, expected: SmoothError) {
    let (mut pos, tris) = grid(3);
    let orig = pos.clone();
    assert_eq!(
        smooth(&mut pos, &tris, &params),
        Err(expected),
        "{params:?}"
    );
    assert_eq!(pos, orig);
}

#[test]
fn bad_params_lambda_out_of_range() {
    for lambda in [0.0, -0.1, 1.0, 1.5, f64::NAN, f64::INFINITY] {
        assert_bad(
            SmoothParams {
                lambda,
                mu: -1.0,
                ..SmoothParams::default()
            },
            SmoothError::BadParams,
        );
    }
}

#[test]
fn bad_params_mu_out_of_range() {
    for mu in [0.0, 0.2, -1.01, f64::NAN, f64::NEG_INFINITY] {
        assert_bad(
            SmoothParams {
                mu,
                ..SmoothParams::default()
            },
            SmoothError::BadParams,
        );
    }
}

#[test]
fn bad_params_mu_magnitude_not_above_lambda() {
    for (lambda, mu) in [(0.5, -0.5), (0.6, -0.4)] {
        assert_bad(
            SmoothParams {
                lambda,
                mu,
                ..SmoothParams::default()
            },
            SmoothError::BadParams,
        );
    }
}

#[test]
fn boundary_params_are_accepted() {
    let (mut pos, tris) = grid(3);
    let p = SmoothParams {
        lambda: 0.99,
        mu: -1.0,
        iterations: MAX_ITERATIONS,
        pin_boundary: true,
    };
    // Only one interior vertex on a flat grid: stays finite and flat.
    smooth(&mut pos, &tris, &p).unwrap();
    assert!(pos.iter().all(|q| q[2] == 0.0));
}

#[test]
fn too_many_iterations() {
    assert_bad(
        SmoothParams {
            iterations: MAX_ITERATIONS + 1,
            ..SmoothParams::default()
        },
        SmoothError::TooManyIterations,
    );
}

#[test]
fn nan_position_rejected_and_untouched() {
    let (mut pos, tris) = grid(4);
    pos[6][1] = f64::NAN;
    pos[9][2] = f64::INFINITY;
    let orig = pos.clone();
    assert_eq!(
        smooth(&mut pos, &tris, &SmoothParams::default()),
        Err(SmoothError::NonFinite { vertex: 6 })
    );
    for (p, q) in pos.iter().zip(&orig) {
        for k in 0..3 {
            assert_eq!(p[k].to_bits(), q[k].to_bits());
        }
    }
}

#[test]
fn index_out_of_range_rejected() {
    let (mut pos, mut tris) = grid(4);
    tris.push([0, 1, 16]);
    let orig = pos.clone();
    let tri = tris.len() - 1;
    assert_eq!(
        smooth(&mut pos, &tris, &SmoothParams::default()),
        Err(SmoothError::IndexOutOfRange { tri })
    );
    assert_eq!(pos, orig);
}

#[test]
fn degenerate_triangle_rejected() {
    let (mut pos, mut tris) = grid(4);
    tris.insert(2, [5, 6, 5]);
    let orig = pos.clone();
    assert_eq!(
        smooth(&mut pos, &tris, &SmoothParams::default()),
        Err(SmoothError::DegenerateIndex { tri: 2 })
    );
    assert_eq!(pos, orig);
}

#[test]
fn positions_untouched_on_error_after_partial_validity() {
    // Valid params and positions, but the final triangle is bad: nothing may move.
    let (mut pos, mut tris) = grid(6);
    let mut rng = Rng(31);
    for p in pos.iter_mut() {
        p[2] = rng.next();
    }
    tris.push([u32::MAX, 0, 1]);
    let orig = pos.clone();
    assert!(smooth(&mut pos, &tris, &unpinned()).is_err());
    assert_eq!(pos, orig);
}

#[test]
fn divergent_result_reports_non_finite_without_mutating() {
    // One λ|μ iteration scales a Laplacian eigenmode k by (1 - λk)(1 - μk). The
    // octahedron's adjacency spectrum is {4, 0, -2}, so its top umbrella eigenvalue is
    // k = 1.5; with λ = 0.99, μ = -1 that gain is ≈ -1.21, so noise overflows f64
    // (≈ e^709) well within MAX_ITERATIONS. The error must leave positions unchanged.
    let mut pos = vec![
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
    ];
    let tris = [
        [0, 2, 4],
        [2, 1, 4],
        [1, 3, 4],
        [3, 0, 4],
        [2, 0, 5],
        [1, 2, 5],
        [3, 1, 5],
        [0, 3, 5],
    ];
    assert_eq!(boundary_vertices(6, &tris).unwrap(), vec![false; 6]);
    let mut rng = Rng(77);
    for p in pos.iter_mut() {
        for c in p.iter_mut() {
            *c += 0.1 * rng.next();
        }
    }
    let orig = pos.clone();
    let p = SmoothParams {
        lambda: 0.99,
        mu: -1.0,
        iterations: MAX_ITERATIONS,
        pin_boundary: false,
    };
    assert!(matches!(
        smooth(&mut pos, &tris, &p),
        Err(SmoothError::NonFinite { .. })
    ));
    assert_eq!(pos, orig);
}

#[test]
fn error_display_is_informative() {
    assert!(
        SmoothError::IndexOutOfRange { tri: 4 }
            .to_string()
            .contains('4')
    );
    assert!(SmoothError::TooManyIterations.to_string().contains("10000"));
}
