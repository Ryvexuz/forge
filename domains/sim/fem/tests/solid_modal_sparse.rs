//! Shifted sparse Lanczos modal analysis of Tet10 solids (clamped and free-free).

use fem::{
    CsrMatrix, FemConfig, SolidMaterial, SolidModalOptions, SolidModalResult, SolidModalSystem,
    SolverError, TetMesh, Vec3, assemble_solid_tet10, modal_3d_lowest_modes,
    modal_3d_lowest_modes_sparse, solve_solid_modal_system,
};
use std::collections::HashMap;
use std::path::Path;

fn config() -> FemConfig {
    FemConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()
}

const STEEL: SolidMaterial = SolidMaterial {
    youngs: 200e9,
    nu: 0.3,
    density: 7850.0,
};

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn m_dot(m: &CsrMatrix, a: &[f64], b: &[f64]) -> f64 {
    dot(a, &m.mul_vec(b))
}

/// Asserts `Phi^T M Phi = I` entrywise.
fn assert_m_orthonormal(system: &SolidModalSystem, result: &SolidModalResult, tol: f64) {
    let phi = &result.vectors;
    for i in 0..phi.len() {
        for j in 0..=i {
            let g = m_dot(&system.mass, &phi[i], &phi[j]);
            let expected = if i == j { 1.0 } else { 0.0 };
            assert!(
                (g - expected).abs() < tol,
                "(Phi^T M Phi)[{i}][{j}] = {g:e}"
            );
        }
    }
}

/// Asserts `|K x - lambda M x| <= tol * (|K x| + |lambda| |M x|)` for elastic modes and at
/// roundoff level relative to `|K| ~ lambda_ref |M|` for rigid-body modes.
fn assert_true_residuals(system: &SolidModalSystem, result: &SolidModalResult, lambda_ref: f64) {
    for (i, (x, &lambda)) in result.vectors.iter().zip(&result.eigenvalues).enumerate() {
        let kx = system.stiffness.mul_vec(x);
        let mx = system.mass.mul_vec(x);
        let r: Vec<f64> = kx.iter().zip(&mx).map(|(a, b)| a - lambda * b).collect();
        let scale = dot(&kx, &kx).sqrt() + lambda.abs() * dot(&mx, &mx).sqrt();
        let floor = 1e-9 * lambda_ref * dot(&mx, &mx).sqrt();
        let res = dot(&r, &r).sqrt();
        assert!(
            res <= 1e-8 * scale + floor,
            "mode {i}: |r| = {res:e}, scale {scale:e}"
        );
    }
}

#[test]
fn clamped_cantilever_matches_subspace_iteration() {
    let cfg = config();
    // Rectangular section so all compared eigenvalues are well separated.
    let mesh = TetMesh::structured_box(1.0, 0.05, 0.1, 12, 1, 2);
    let clamp = |p: Vec3| p.x == 0.0;
    let n_modes = 5;
    let reference = modal_3d_lowest_modes(&mesh, STEEL, clamp, n_modes, &cfg).unwrap();
    let opts = SolidModalOptions::default();
    let sparse = modal_3d_lowest_modes_sparse(&mesh, STEEL, clamp, n_modes, &cfg, &opts).unwrap();
    assert_eq!(sparse.modes.len(), n_modes);
    assert_eq!(sparse.residuals.len(), n_modes);
    assert!(sparse.iterations >= 1);
    for (i, (a, b)) in reference.iter().zip(&sparse.modes).enumerate() {
        let rel = (a.omega_rad_s - b.omega_rad_s).abs() / a.omega_rad_s;
        assert!(
            rel < 1e-8,
            "mode {i}: {} vs {}",
            a.omega_rad_s,
            b.omega_rad_s
        );
        let lambda = sparse.eigenvalues[i];
        assert!((lambda.sqrt() - b.omega_rad_s).abs() <= 1e-12 * b.omega_rad_s);
        // At most `tol`, or accepted at the roundoff level of forming `K x - lambda M x`.
        assert!(
            sparse.residuals[i] <= 1e-8,
            "residual {}",
            sparse.residuals[i]
        );
        // Both are mass-normalized, so shapes agree up to sign.
        assert_eq!(a.shape.len(), b.shape.len());
        let sign = a
            .shape
            .iter()
            .zip(&b.shape)
            .map(|(u, v)| u.dot(*v))
            .sum::<f64>()
            .signum();
        let peak = a.shape.iter().map(|u| u.length()).fold(0.0, f64::max);
        for (u, v) in a.shape.iter().zip(&b.shape) {
            assert!(
                (*u - *v * sign).length() <= 1e-5 * peak,
                "mode {i} shape mismatch"
            );
        }
        for (u, p) in b.shape.iter().zip(&mesh.nodes) {
            if p.x == 0.0 {
                assert_eq!(*u, Vec3::ZERO);
            }
        }
    }
    // A negative shift on the clamped solve gives the same spectrum.
    let shifted = SolidModalOptions {
        shift: -1e3,
        ..SolidModalOptions::default()
    };
    let again = modal_3d_lowest_modes_sparse(&mesh, STEEL, clamp, n_modes, &cfg, &shifted).unwrap();
    for (a, b) in sparse.eigenvalues.iter().zip(&again.eigenvalues) {
        assert!((a - b).abs() <= 1e-8 * a, "{a} vs {b}");
    }
    let system = assemble_solid_tet10(&mesh, STEEL, clamp, &cfg).unwrap();
    assert_m_orthonormal(&system, &sparse, 1e-10);
    assert_true_residuals(&system, &sparse, sparse.eigenvalues[0]);
}

#[test]
fn free_free_brick_recovers_rigid_body_and_bending_modes() {
    let cfg = config();
    let (l, h, b) = (1.0, 0.1, 0.1);
    let mesh = TetMesh::structured_box(l, h, b, 16, 2, 2);
    let system = assemble_solid_tet10(&mesh, STEEL, |_| false, &cfg).unwrap();
    assert!(system.free_index.iter().all(Option::is_some));

    let inertia = b * h.powi(3) / 12.0;
    let area = b * h;
    let beam = (STEEL.youngs * inertia / (STEEL.density * area * l.powi(4))).sqrt();
    // Euler-Bernoulli free-free beam: beta_1 L = 4.730040745.
    let omega_free = 4.730_040_745_f64.powi(2) * beam;
    let omega_clamped = 1.875_104_068_7_f64.powi(2) * beam;

    let opts = SolidModalOptions::free_free(-1e-3 * omega_free.powi(2));
    let n_modes = 16;
    let result = solve_solid_modal_system(&system, n_modes, &opts).unwrap();
    println!("free-free eigenvalues: {:?}", result.eigenvalues);
    println!(
        "free-free omegas: {:?}",
        result
            .modes
            .iter()
            .map(|m| m.omega_rad_s)
            .collect::<Vec<_>>()
    );
    println!(
        "iterations {} residuals {:?}",
        result.iterations, result.residuals
    );
    let lambda_elastic = result.eigenvalues[6];

    // Six rigid-body modes at |lambda| ~ 0, well separated from the first elastic mode.
    for (i, &lambda) in result.eigenvalues[..6].iter().enumerate() {
        assert!(
            lambda.abs() <= 1e-6 * lambda_elastic,
            "rigid mode {i}: lambda = {lambda:e}"
        );
        assert!(result.modes[i].omega_rad_s <= 1e-3 * lambda_elastic.sqrt());
    }
    // The rigid-body subspace contains all three translations and three rotations: every
    // rigid motion is M-orthogonally reproduced by the six vectors.
    let centroid =
        system.nodes.iter().fold(Vec3::ZERO, |acc, &p| acc + p) * (1.0 / system.nodes.len() as f64);
    let rigid_motions: Vec<Box<dyn Fn(Vec3) -> Vec3>> = vec![
        Box::new(|_| Vec3::new(1.0, 0.0, 0.0)),
        Box::new(|_| Vec3::new(0.0, 1.0, 0.0)),
        Box::new(|_| Vec3::new(0.0, 0.0, 1.0)),
        Box::new(move |p| Vec3::new(1.0, 0.0, 0.0).cross(p - centroid)),
        Box::new(move |p| Vec3::new(0.0, 1.0, 0.0).cross(p - centroid)),
        Box::new(move |p| Vec3::new(0.0, 0.0, 1.0).cross(p - centroid)),
    ];
    for (r, motion) in rigid_motions.iter().enumerate() {
        let mut u = vec![0.0; system.n_free()];
        for (i, &p) in system.nodes.iter().enumerate() {
            let v = motion(p).to_array();
            for d in 0..3 {
                u[system.free_index[3 * i + d].unwrap()] = v[d];
            }
        }
        let norm2 = m_dot(&system.mass, &u, &u);
        let captured: f64 = result.vectors[..6]
            .iter()
            .map(|phi| m_dot(&system.mass, phi, &u).powi(2))
            .sum();
        assert!(
            (captured / norm2 - 1.0).abs() < 1e-8,
            "rigid motion {r} captured fraction {}",
            captured / norm2
        );
    }

    // First elastic modes: the square-section bending pair, close to the Euler-Bernoulli
    // free-free reference (shear/rotary inertia lower it slightly at L/h = 10) and far
    // above the clamped fundamental.
    let w7 = result.modes[6].omega_rad_s;
    let w8 = result.modes[7].omega_rad_s;
    let err = (w7 - omega_free).abs() / omega_free;
    println!(
        "free-free omega_1 = {w7:.3}, Euler-Bernoulli {omega_free:.3}, error {:.3}%",
        100.0 * err
    );
    assert!(err < 0.05, "free-free bending error {:.3}%", 100.0 * err);
    assert!((w8 - w7).abs() / w7 < 0.02, "bending pair split {w7} {w8}");
    assert!(w7 > 5.0 * omega_clamped);
    let clamped = modal_3d_lowest_modes(&mesh, STEEL, |p| p.x == 0.0, 1, &cfg).unwrap();
    assert!(w7 > 5.0 * clamped[0].omega_rad_s);
    // Bending is lateral: the end faces move mostly in y/z.
    let lateral: f64 = result.modes[6].shape.iter().map(|u| u.y.hypot(u.z)).sum();
    let axial: f64 = result.modes[6].shape.iter().map(|u| u.x.abs()).sum();
    assert!(lateral > 2.0 * axial, "lateral {lateral} axial {axial}");

    // Torsion and axial modes, identified by shape, against the Saint-Venant and
    // rod references.
    let axis = Vec3::new(0.0, 0.5 * h, 0.5 * b);
    let classify = |shape: &[Vec3]| {
        let (mut axial, mut twist, mut total) = (0.0, 0.0, 0.0);
        for (u, p) in shape.iter().zip(&mesh.nodes) {
            let r = Vec3::new(0.0, p.y - axis.y, p.z - axis.z);
            let tangent = Vec3::new(0.0, -r.z, r.y);
            let t = tangent.length();
            if t > 0.0 {
                twist += u.dot(tangent).abs() / t;
            }
            axial += u.x.abs();
            total += u.length();
        }
        (axial / total, twist / total)
    };
    let shear = STEEL.youngs / (2.0 * (1.0 + STEEL.nu));
    // Square section: J = 0.1406 a^4 (Saint-Venant), polar Ip = a^4 / 6.
    let omega_torsion = std::f64::consts::PI / l * (shear * 0.140_577 * 6.0 / STEEL.density).sqrt();
    let omega_axial = std::f64::consts::PI / l * (STEEL.youngs / STEEL.density).sqrt();
    let torsion = (6..n_modes)
        .find(|&i| classify(&result.modes[i].shape).1 > 0.8)
        .expect("no torsion mode");
    let axial = (6..n_modes)
        .find(|&i| classify(&result.modes[i].shape).0 > 0.8)
        .expect("no axial mode");
    let w_t = result.modes[torsion].omega_rad_s;
    let w_a = result.modes[axial].omega_rad_s;
    println!(
        "torsion mode {torsion}: {w_t:.1} vs {omega_torsion:.1}; axial mode {axial}: {w_a:.1} vs {omega_axial:.1}"
    );
    assert!(
        (w_t - omega_torsion).abs() / omega_torsion < 0.03,
        "torsion {w_t}"
    );
    assert!(
        (w_a - omega_axial).abs() / omega_axial < 0.02,
        "axial {w_a}"
    );
    assert!(w_t > w7 && w_a > w_t);

    for w in result.eigenvalues.windows(2) {
        assert!(w[1] >= w[0]);
    }
    for (i, &r) in result.residuals.iter().enumerate().skip(6) {
        assert!(r <= 1e-7, "elastic residual {i}: {r:e}");
    }
    assert_m_orthonormal(&system, &result, 1e-10);
    assert_true_residuals(&system, &result, lambda_elastic);
}

/// Index map of the cyclic axis permutation `(x, y, z) -> (z, x, y)` about the cube centre.
fn cyclic_node_map(nodes: &[Vec3], centre: Vec3) -> Vec<usize> {
    let key = |p: Vec3| {
        let q = (p * 1e9).to_array().map(|c| c.round() as i64);
        (q[0], q[1], q[2])
    };
    let index: HashMap<_, _> = nodes
        .iter()
        .enumerate()
        .map(|(i, &p)| (key(p), i))
        .collect();
    nodes
        .iter()
        .map(|&p| {
            let d = p - centre;
            index[&key(centre + Vec3::new(d.z, d.x, d.y))]
        })
        .collect()
}

#[test]
fn free_free_cube_repeated_eigenvalues_span_symmetric_subspaces() {
    let cfg = config();
    let mesh = TetMesh::structured_box(1.0, 1.0, 1.0, 2, 2, 2);
    let system = assemble_solid_tet10(&mesh, STEEL, |_| false, &cfg).unwrap();
    let map = cyclic_node_map(&system.nodes, Vec3::splat(0.5));

    let n_modes = 18;
    let opts = SolidModalOptions {
        subspace_size: 48,
        ..SolidModalOptions::free_free(-1e3)
    };
    let result = solve_solid_modal_system(&system, n_modes, &opts).unwrap();
    println!("cube eigenvalues: {:?}", result.eigenvalues);
    let lambda_ref = result.eigenvalues[6];
    assert!(
        result.eigenvalues[..6]
            .iter()
            .all(|l| l.abs() <= 1e-6 * lambda_ref)
    );
    assert_m_orthonormal(&system, &result, 1e-10);
    assert_true_residuals(&system, &result, lambda_ref);

    // Group eigenvalues into clusters (rigid block first); drop the last cluster, which
    // may be cut off by n_modes.
    let mut clusters: Vec<(usize, usize)> = vec![(0, 6)];
    let mut start = 6;
    for i in 7..=n_modes {
        let lambda = &result.eigenvalues;
        if i == n_modes || (lambda[i] - lambda[i - 1]).abs() > 1e-6 * lambda[i] {
            clusters.push((start, i));
            start = i;
        }
    }
    clusters.pop();
    let mut repeated = 0;
    for &(a, b) in &clusters {
        let lambda = &result.eigenvalues;
        if b - a > 1 {
            repeated += 1;
            let spread = (lambda[b - 1] - lambda[a]) / lambda[a].abs().max(lambda_ref);
            assert!(spread < 1e-8, "cluster {a}..{b} spread {spread:e}");
        }
        // The rotated copy of each mode lies in its cluster's span.
        for phi in &result.vectors[a..b] {
            let mut rotated = vec![0.0; system.n_free()];
            for (i, &j) in map.iter().enumerate() {
                let u = [phi[3 * i], phi[3 * i + 1], phi[3 * i + 2]];
                let v = [u[2], u[0], u[1]];
                rotated[3 * j..3 * j + 3].copy_from_slice(&v);
            }
            let norm2 = m_dot(&system.mass, &rotated, &rotated);
            let captured: f64 = result.vectors[a..b]
                .iter()
                .map(|psi| m_dot(&system.mass, psi, &rotated).powi(2))
                .sum();
            assert!(
                (captured / norm2 - 1.0).abs() < 1e-7,
                "cluster {a}..{b} not invariant: {}",
                captured / norm2
            );
        }
    }
    assert!(
        repeated >= 2,
        "expected degenerate elastic multiplets, clusters {clusters:?}"
    );
}

#[test]
fn sparse_modal_rejects_bad_input_and_bad_shifts() {
    let cfg = config();
    let mesh = TetMesh::structured_box(1.0, 0.1, 0.1, 4, 1, 1);
    let clamp = |p: Vec3| p.x == 0.0;
    let ok = SolidModalOptions::default();
    let run = |material, fixed: &dyn Fn(Vec3) -> bool, n, opts: &SolidModalOptions| {
        modal_3d_lowest_modes_sparse(&mesh, material, fixed, n, &cfg, opts)
    };
    assert!(run(STEEL, &clamp, 2, &ok).is_ok());

    let invalid =
        |r: Result<SolidModalResult, SolverError>| matches!(r, Err(SolverError::InvalidInput(_)));
    // Material and mode count.
    assert!(invalid(run(
        SolidMaterial { nu: 0.5, ..STEEL },
        &clamp,
        1,
        &ok
    )));
    assert!(invalid(run(
        SolidMaterial {
            youngs: f64::NAN,
            ..STEEL
        },
        &clamp,
        1,
        &ok
    )));
    assert!(invalid(run(
        SolidMaterial {
            density: f64::INFINITY,
            ..STEEL
        },
        &clamp,
        1,
        &ok
    )));
    assert!(invalid(run(STEEL, &clamp, 0, &ok)));
    assert!(invalid(run(STEEL, &clamp, 1_000_000, &ok)));
    // Options.
    for opts in [
        SolidModalOptions {
            shift: f64::NAN,
            ..ok.clone()
        },
        SolidModalOptions {
            shift: f64::NEG_INFINITY,
            ..ok.clone()
        },
        SolidModalOptions {
            tol: 0.0,
            ..ok.clone()
        },
        SolidModalOptions {
            tol: f64::NAN,
            ..ok.clone()
        },
        SolidModalOptions {
            subspace_size: 0,
            ..ok.clone()
        },
    ] {
        assert!(invalid(run(STEEL, &clamp, 1, &opts)), "{opts:?}");
    }
    // Mesh.
    let mut inverted = mesh.clone();
    inverted.tets[0].swap(2, 3);
    assert!(invalid(modal_3d_lowest_modes_sparse(
        &inverted, STEEL, clamp, 1, &cfg, &ok
    )));
    assert!(invalid(run(STEEL, &|_| true, 1, &ok)));

    // Free-free needs the opt-in and a negative shift.
    assert!(invalid(run(STEEL, &|_| false, 1, &ok)));
    let zero_shift = SolidModalOptions {
        shift: 0.0,
        ..SolidModalOptions::free_free(-1.0)
    };
    assert!(invalid(run(STEEL, &|_| false, 1, &zero_shift)));
    let positive = SolidModalOptions::free_free(1.0);
    assert!(invalid(run(STEEL, &|_| false, 1, &positive)));
    assert!(run(STEEL, &|_| false, 7, &SolidModalOptions::free_free(-1e3)).is_ok());

    // A clamp along one edge line leaves a rigid rotation: K is singular at shift 0.
    let hinge = |p: Vec3| p.x == 0.0 && p.y == 0.0;
    assert_eq!(
        run(STEEL, &hinge, 1, &ok).unwrap_err(),
        SolverError::SingularSystem
    );
    // A shift above the lowest clamped eigenvalue breaks positive definiteness.
    let lowest = run(STEEL, &clamp, 1, &ok).unwrap().eigenvalues[0];
    let above = SolidModalOptions {
        shift: 2.0 * lowest,
        ..ok.clone()
    };
    assert_eq!(
        run(STEEL, &clamp, 1, &above).unwrap_err(),
        SolverError::SingularSystem
    );
}
