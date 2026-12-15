//! Manufactured one-way thermoelastic patches. These are analytic references,
//! independent of the load quadrature, and do not qualify any vendor model.
use fem::{FemConfig, SolverError, Vec3};
use multiphysics::{
    AxialRestraint::{BothEnds, Free},
    MultiPhysicsConfig, ThermalBox, ThermalStudy,
};
use std::path::Path;

const L: f64 = 0.4;
const A: f64 = 0.12 * 0.08;
const K: f64 = 45.;
const E: f64 = 200e9;
const NU: f64 = 0.3;
const ALPHA: f64 = 12e-6;
const REF: f64 = 300.;

fn configs() -> (FemConfig, MultiPhysicsConfig) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"));
    (
        FemConfig::load_from_crate_dir(&path.join("../fem")).unwrap(),
        MultiPhysicsConfig::load_from_crate_dir(path).unwrap(),
    )
}

fn input(n: usize) -> ThermalBox {
    ThermalBox {
        size_m: [L, 0.12, 0.08],
        cells: [4 * n, n, n],
        conductivity_w_m_k: K,
        heat_source_w_m3: 0.,
        end_k: [315., 375.],
        reference_k: REF,
        young_pa: E,
        poisson: NU,
        alpha_per_k: ALPHA,
        restraint: Free,
    }
}

fn near(actual: f64, expected: f64, atol: f64) {
    assert!(
        (actual - expected).abs() <= atol,
        "actual {actual:e}, expected {expected:e}, atol {atol:e}"
    );
}

fn peak(v: Vec3) -> f64 {
    v.to_array().into_iter().map(f64::abs).fold(0., f64::max)
}

fn study(b: &ThermalBox) -> ThermalStudy {
    let (f, m) = configs();
    let s = b.solve(&f, &m).unwrap();
    let [nx, ny, nz] = b.cells;
    assert_eq!(s.temperatures_k.len(), (nx + 1) * (ny + 1) * (nz + 1));
    assert_eq!(
        s.nodes_m.len(),
        (2 * nx + 1) * (2 * ny + 1) * (2 * nz + 1) - nx * ny * nz
    );
    assert_eq!(s.mechanics.displacements.len(), s.nodes_m.len() * 3);
    assert_eq!(s.support_dofs.len(), s.mechanics.reactions_n.len());
    let delta = b.end_k[1] - b.end_k[0];
    let conduct = K * A * delta / L;
    let power = b.heat_source_w_m3 * L * A;
    near(s.heat_in_w[0], -conduct - power / 2., 1e-8);
    near(s.heat_in_w[1], conduct - power / 2., 1e-8);
    near(s.generated_w, power, 1e-10);
    assert!(peak(s.net_force_n) < 1e-4);
    assert!(peak(s.net_moment_nm) < 1e-4);
    s
}

fn max_temp_error(b: &ThermalBox, s: &ThermalStudy) -> f64 {
    let mut err = 0_f64;
    for (p, &t) in s.nodes_m.iter().zip(&s.temperatures_k) {
        let expected = b.end_k[0]
            + (b.end_k[1] - b.end_k[0]) * p.x / L
            + b.heat_source_w_m3 * p.x * (L - p.x) / (2. * K);
        assert!(t.is_finite());
        err = err.max((t - expected).abs());
    }
    err
}

fn displacement_error(s: &ThermalStudy, expected: impl Fn(Vec3) -> Vec3) -> f64 {
    let mut err = 0_f64;
    for (p, v) in s
        .nodes_m
        .iter()
        .zip(s.mechanics.displacements.as_chunks::<3>().0)
    {
        let u = Vec3::new(v[0], v[1], v[2]);
        assert!(u.is_finite());
        err = err.max(peak(u - expected(*p)));
    }
    err
}

#[test]
fn affine_heat_field_drives_all_three_quadratic_translations() {
    for n in 1..=3 {
        for pair in [[315., 375.], [375., 315.]] {
            let mut b = input(n);
            b.end_k = pair;
            let s = study(&b);
            let g = (pair[1] - pair[0]) / L;
            let d = pair[0] - REF;
            // Integrate du_i/dx_i=alpha*(d+g*x) with all shear strains zero.
            // Nonzero transverse terms distinguish the field from its mean.
            let dx = displacement_error(&s, |p| {
                Vec3::new(
                    d * p.x + 0.5 * g * (p.x * p.x - p.y * p.y - p.z * p.z),
                    (d + g * p.x) * p.y,
                    (d + g * p.x) * p.z,
                ) * ALPHA
            });
            let dt = max_temp_error(&b, &s);
            let vm = s.mechanics.max_von_mises_pa;
            println!(
                "free n={n} pair={pair:?} dt={dt:e} dx={dx:e} vm={vm:e} heat={:?}",
                s.heat_in_w
            );
            assert!(dt < 1e-8 && dx < 1e-11 && vm < 0.1);
            for a in s.axial_reactions_n {
                near(a, 0., 1e-4)
            }
        }
    }
}

#[test]
fn both_end_reactions_include_transverse_poisson_expansion_and_reverse_on_cooling() {
    for delta in [60., -60.] {
        let mut b = input(2);
        b.restraint = BothEnds;
        b.end_k = [REF + delta; 2];
        let s = study(&b);
        let stress = -E * ALPHA * delta;
        let dx = displacement_error(&s, |p| {
            Vec3::new(0., p.y, p.z) * ((1. + NU) * ALPHA * delta)
        });
        println!(
            "restrained delta={delta} dx={dx:e} vm={:e} rms={:e} reactions={:?}",
            s.mechanics.max_von_mises_pa, s.mechanics.rms_von_mises_pa, s.axial_reactions_n
        );
        assert!(dx < 1e-11 && max_temp_error(&b, &s) < 1e-8);
        near(s.axial_reactions_n[0], -A * stress, 1e-4);
        near(s.axial_reactions_n[1], A * stress, 1e-4);
        near(s.mechanics.max_von_mises_pa, stress.abs(), 0.1);
        near(s.mechanics.rms_von_mises_pa, stress.abs(), 0.1);
    }
}

#[test]
fn internal_generation_refines_toward_parabolic_temperature_and_mean_axial_reaction() {
    let mut errors = Vec::new();
    for n in 1..=3 {
        let mut b = input(n);
        b.restraint = BothEnds;
        b.end_k = [REF, REF];
        b.heat_source_w_m3 = 72_000.;
        let s = study(&b);
        // Average axial strain is zero. Average transverse stresses are zero
        // by equilibrium, leaving mean sigma_xx=-E*alpha*mean(delta T).
        let mean = b.heat_source_w_m3 * L * L / (12. * K);
        let expected = E * ALPHA * mean * A;
        let df = (s.axial_reactions_n[0] / expected - 1.).abs();
        let dt = max_temp_error(&b, &s);
        println!(
            "source n={n} dt={dt:e} mean_reaction_rel={df:e} reactions={:?} heat={:?}",
            s.axial_reactions_n, s.heat_in_w
        );
        near(s.axial_reactions_n[0], -s.axial_reactions_n[1], 1e-4);
        errors.push((dt, df));
    }
    assert!(errors[2].0 < errors[0].0 && errors[2].0 < 2.);
    assert!(errors[2].1 < errors[0].1 && errors[2].1 < 0.05);
}

#[test]
fn field_reference_and_expansion_coefficient_are_independent() {
    let mut b = input(1);
    let axial = |s: &ThermalStudy| s.mechanics.displacements[4 * 3];
    let exact = ALPHA * 45. * L;
    near(axial(&study(&b)), exact, 1e-11);
    b.reference_k += 50.;
    b.end_k = b.end_k.map(|v| v + 50.);
    near(axial(&study(&b)), exact, 1e-11);
    b.alpha_per_k = 0.;
    near(axial(&study(&b)), 0., 1e-14);
    b.alpha_per_k = 2. * ALPHA;
    let wrong = axial(&study(&b));
    near(wrong, 2. * exact, 1e-11);
    assert!((wrong - exact).abs() > 0.99 * exact);
}

#[test]
fn invalid_inputs_fail_before_allocating_or_publishing() {
    let (f, m) = configs();
    let b = input(1);
    for bad in [
        ThermalBox {
            cells: [usize::MAX; 3],
            ..b
        },
        ThermalBox {
            cells: [0, 1, 2],
            ..b
        },
        ThermalBox {
            size_m: [0., 1., 1.],
            ..b
        },
        ThermalBox {
            alpha_per_k: f64::NAN,
            ..b
        },
        ThermalBox {
            end_k: [-1., 2.],
            ..b
        },
        ThermalBox {
            conductivity_w_m_k: 0.,
            ..b
        },
        ThermalBox {
            reference_k: f64::INFINITY,
            ..b
        },
        ThermalBox {
            heat_source_w_m3: -1e10,
            ..b
        },
        ThermalBox { young_pa: -1., ..b },
        ThermalBox { poisson: 0.5, ..b },
    ] {
        assert!(bad.solve(&f, &m).is_err())
    }
    let tiny = FemConfig { max_dofs: 30, ..f };
    assert!(matches!(
        b.solve(&tiny, &m),
        Err(SolverError::DofLimitExceeded)
    ));
    let tiny = MultiPhysicsConfig { max_elems: 5, ..m };
    assert!(b.solve(&configs().0, &tiny).is_err());
}

#[test]
fn thermal_reactions_use_original_rows_and_validate_the_mesh_and_field() {
    use fem::thermal::solve_tet3d_thermal_with_reactions;
    use fem::{Tet10Mesh, TetMesh};
    let (f, _) = configs();
    let mut mesh = TetMesh::structured_box(1., 1., 1., 1, 1, 1);
    let all: Vec<_> = (0..8).map(|i| (i, 300.)).collect();
    let (_, heat) = solve_tet3d_thermal_with_reactions(&mesh, 1., 6., &all, &f).unwrap();
    near(heat.iter().sum(), -6., 1e-10);
    let fixed = [(0, 300.), (0, 301.)];
    assert!(solve_tet3d_thermal_with_reactions(&mesh, 1., 0., &fixed, &f).is_err());
    let enriched = Tet10Mesh::from_linear(&mesh, &f).unwrap();
    assert!(
        enriched
            .thermal_loads(E, NU, ALPHA, REF, &[300.; 7])
            .is_err()
    );
    assert!(
        enriched
            .thermal_loads(E, NU, ALPHA, REF, &[f64::NAN; 8])
            .is_err()
    );
    mesh.tets[0][0] = mesh.nodes.len();
    assert!(solve_tet3d_thermal_with_reactions(&mesh, 1., 0., &fixed[..1], &f).is_err());
}
