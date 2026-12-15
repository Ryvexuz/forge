//! Reproduce the fixed Studio models independently of the host's node indexing.
//! Displacements and loads are SI f64. A beam comparison is not a stress validation.
use fem::{FemConfig, Tet10Mesh, TetMesh, Vec3, solve_cantilever_beam};

const L: f64 = 2.;
const H: f64 = 0.14;
const B: f64 = 0.10;
const E: f64 = 200e9;
const NU: f64 = 0.3;
const P: f64 = 12_000.;

// Closed forms for these dimensions. PL^3/(3EI), PL^3/(48EI), and the
// midspan influence integral for a centered uniform strip of width L/4.
const TIP: f64 = 12. / 1715.;
const MID: f64 = 3. / 6860.;
const STRIP: f64 = 213. / 501760.;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    Clamp,
    Legacy,
    Pin,
    Strip,
}

struct Observation {
    mean: f64,
    peak_stress: f64,
    rms_stress: f64,
}

fn study(case: Case, n: usize) -> Observation {
    let cfg =
        FemConfig::load_from_crate_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let base = TetMesh::structured_box(L, H, B, 8 * n, n, n);
    assert_eq!(base.tets.len(), 40 * n.pow(3));
    let mesh = Tet10Mesh::from_linear(&base, &cfg).unwrap();
    let nodes = mesh.nodes();
    if n == 2 {
        assert_eq!(3 * nodes.len(), 2283);
    }
    let mut fixed = Vec::new();
    for (i, p) in nodes.iter().enumerate() {
        if case == Case::Clamp {
            if p.x == 0. {
                fixed.extend((0..3).map(|a| (3 * i + a, 0.)));
            }
        } else if p.y == 0. && (p.x == 0. || p.x == L) {
            fixed.push((3 * i + 1, 0.));
            // Historical left edge locked all translations. The current
            // model leaves the roller free to travel along the span.
            if (case == Case::Legacy && p.x == 0.) || (case != Case::Legacy && p.z == B / 2.) {
                fixed.push((3 * i + 2, 0.));
                if p.x == 0. {
                    fixed.push((3 * i, 0.));
                }
            }
        }
    }
    let (reference, expected_fixed, prior_mean) = match case {
        Case::Clamp => (TIP, 3 * (2 * n + 1).pow(2), None),
        // Same-family 48x6x6 loaded means from the earlier reference run.
        // These are discretization checks only, separate from beam agreement.
        Case::Legacy => (MID, 4 * (2 * n + 1), Some(4.446_998_271_288_448e-4)),
        Case::Pin => (MID, 4 * n + 5, Some(4.447_153_696_244_827e-4)),
        Case::Strip => (STRIP, 4 * n + 5, Some(4.184_037_595_337_320_5e-4)),
    };
    assert_eq!(fixed.len(), expected_fixed);
    let forces = match case {
        Case::Clamp => mesh
            .face_load(|p| (p.x == L).then_some(Vec3::Y * (-P / (B * H))))
            .unwrap(),
        Case::Strip => mesh
            .face_load(|p| {
                (p.y == H && (0.75..=1.25).contains(&p.x)).then_some(Vec3::Y * (-P / (0.5 * B)))
            })
            .unwrap(),
        Case::Legacy | Case::Pin => {
            // Integrate a constant line traction using composite Simpson weights.
            let mut ids: Vec<_> = (0..nodes.len())
                .filter(|&i| nodes[i].x == L / 2. && nodes[i].y == H)
                .collect();
            ids.sort_by(|&i, &j| nodes[i].z.total_cmp(&nodes[j].z));
            assert_eq!(ids.len(), 2 * n + 1);
            ids.into_iter()
                .enumerate()
                .map(|(j, i)| {
                    let w = if j == 0 || j == 2 * n {
                        1.
                    } else if j % 2 == 0 {
                        2.
                    } else {
                        4.
                    };
                    (i, Vec3::Y * (-P * w / (6 * n) as f64))
                })
                .collect()
        }
    };
    let force = forces.iter().map(|(_, f)| f.y).sum::<f64>();
    let moment = forces.iter().map(|&(i, f)| nodes[i].x * f.y).sum::<f64>();
    let arm = if case == Case::Clamp { L } else { L / 2. };
    assert!((force + P).abs() < 1e-8);
    assert!((moment + P * arm).abs() < 1e-8);

    let result = mesh.solve(E, NU, &fixed, &forces, &cfg).unwrap();
    let mut reaction = [0.; 2];
    let mut total = Vec3::ZERO;
    let mut torque = Vec3::ZERO;
    assert_eq!(fixed.len(), result.reactions_n.len());
    for (&(dof, _), &load) in fixed.iter().zip(&result.reactions_n) {
        let force = [Vec3::X, Vec3::Y, Vec3::Z][dof % 3] * load;
        total += force;
        torque += nodes[dof / 3].cross(force);
        if dof % 3 == 1 {
            reaction[usize::from(nodes[dof / 3].x == L)] += load;
        }
    }
    let right = if case == Case::Clamp { 0. } else { P / 2. };
    assert!((reaction[0] - (P - right)).abs() < 1e-4);
    assert!((reaction[1] - right).abs() < 1e-4);
    assert!((total - Vec3::Y * P).length_hypot() < 1e-4, "{total:?}");
    let expected_torque = Vec3::new(-P * B / 2., 0., P * arm);
    assert!(
        (torque - expected_torque).length_hypot() < 1e-4,
        "{torque:?}"
    );
    let mean = forces
        .iter()
        .map(|&(i, f)| result.displacements[3 * i + 1] * f.y / P)
        .sum::<f64>();
    let peak = result
        .displacements
        .as_chunks::<3>()
        .0
        .iter()
        .map(|v| v[1].abs())
        .fold(0., f64::max);
    let error = peak / reference - 1.;
    println!(
        "case={case:?} fixed={} reference_m={reference:.15e} peak_m={peak:.15e} mean_m={mean:.15e} signed_pct={:.10} peak_pa={:.12e} rms_pa={:.12e} left_n={:.7} right_n={:.7} across={n} reaction_nm={torque:?}",
        fixed.len(),
        100. * error,
        result.max_von_mises_pa,
        result.rms_von_mises_pa,
        reaction[0],
        reaction[1]
    );
    assert!(peak >= mean && mean > 0.);
    if let Some(prior) = prior_mean {
        assert!((mean / prior - 1.).abs() < 0.01);
    } else {
        let inertia = B * H.powi(3) / 12.;
        let beam = solve_cantilever_beam(L, E, inertia, -P, 16, &cfg).unwrap();
        assert!((beam[32] / TIP + 1.).abs() < 1e-9);
        assert!(error.abs() < 0.01 && (mean / TIP - 1.).abs() < 0.01);
    }
    Observation {
        mean,
        peak_stress: result.max_von_mises_pa,
        rms_stress: result.rms_von_mises_pa,
    }
}

#[test]
fn cantilever_peak_and_loaded_mean_meet_one_percent_beam_target() {
    study(Case::Clamp, 2);
}

#[test]
fn supported_displacements_track_refined_means_and_report_beam_differences() {
    for case in [Case::Legacy, Case::Pin, Case::Strip] {
        study(case, 2);
    }
}

#[test]
fn stress_and_loaded_displacement_respond_differently_to_refinement() {
    for case in [Case::Clamp, Case::Pin, Case::Strip] {
        let [base, mid, fine] = [2, 3, 4].map(|n| study(case, n));
        // These are comparisons on this mesh family. None estimates a limiting stress.
        for sample in [&mid, &fine] {
            assert!((sample.mean / base.mean - 1.).abs() < 0.01);
            assert!((sample.rms_stress / base.rms_stress - 1.).abs() < 0.01);
        }
        let change = fine.peak_stress / base.peak_stress - 1.;
        match case {
            Case::Pin => assert!(change > 0.05),
            Case::Clamp => assert!(change > 0.03),
            Case::Strip => assert!(change.abs() < 0.001),
            Case::Legacy => unreachable!(),
        }
    }
}
