//! Multi-material 3D tet elasticity with distributed surface tractions, thermal
//! strain, support reactions and global equilibrium
//! (`solve_tet3d_elasticity_general`), on structured boxes and the unstructured
//! L-bracket fixture.

use fem::{
    ElasticMaterial, FemConfig, SolverError, TetElasticProblem, TetElasticSolution, TetMesh,
    ThermalStrainLoad, TractionFace, Vec3, read_msh_file, solve_tet3d_elasticity,
    solve_tet3d_elasticity_general,
};
use std::collections::HashMap;
use std::path::Path;

fn config() -> FemConfig {
    FemConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn l_bracket() -> TetMesh {
    read_msh_file(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/l_bracket.msh"))
        .unwrap()
}

// L-bracket fixture dimensions (see tests/fixtures/README.md).
const LX: f64 = 0.100;
const T1: f64 = 0.020;
const T2: f64 = 0.020;
const W: f64 = 0.040;

const STEEL: ElasticMaterial = ElasticMaterial {
    youngs_pa: 200e9,
    poisson: 0.3,
    alpha_per_k: 12e-6,
};
const ALUMINIUM: ElasticMaterial = ElasticMaterial {
    youngs_pa: 70e9,
    poisson: 0.33,
    alpha_per_k: 23e-6,
};

/// Outward boundary triangles whose three nodes all satisfy `keep`.
fn boundary_faces_where(mesh: &TetMesh, keep: impl Fn(Vec3) -> bool) -> Vec<[usize; 3]> {
    let mut faces: HashMap<[usize; 3], ([usize; 3], u32)> = HashMap::new();
    for &[a, b, c, d] in &mesh.tets {
        for f in [[a, c, b], [a, b, d], [a, d, c], [b, c, d]] {
            let mut key = f;
            key.sort_unstable();
            faces.entry(key).or_insert((f, 0)).1 += 1;
        }
    }
    let mut out: Vec<[usize; 3]> = faces
        .into_values()
        .filter(|&(f, n)| n == 1 && f.iter().all(|&i| keep(mesh.nodes[i])))
        .map(|(f, _)| f)
        .collect();
    out.sort_unstable();
    out
}

fn nodes_where(mesh: &TetMesh, keep: impl Fn(Vec3) -> bool) -> Vec<usize> {
    (0..mesh.nodes.len())
        .filter(|&i| keep(mesh.nodes[i]))
        .collect()
}

fn node_at(mesh: &TetMesh, p: Vec3) -> usize {
    nodes_where(mesh, |q| (q - p).length() < 1e-12)[0]
}

fn centroid(mesh: &TetMesh, e: usize) -> Vec3 {
    mesh.tets[e]
        .iter()
        .fold(Vec3::ZERO, |acc, &n| acc + mesh.nodes[n])
        * 0.25
}

fn rel(a: f64, b: f64) -> f64 {
    (a - b).abs() / b.abs()
}

struct Case {
    mesh: TetMesh,
    materials: Vec<ElasticMaterial>,
    element_material: Vec<usize>,
    dirichlet: Vec<(usize, f64)>,
    nodal_forces: Vec<(usize, Vec3)>,
    tractions: Vec<TractionFace>,
    temperatures: Option<(Vec<f64>, f64)>,
}

impl Case {
    fn new(mesh: TetMesh, material: ElasticMaterial) -> Self {
        let n = mesh.tets.len();
        Self {
            mesh,
            materials: vec![material],
            element_material: vec![0; n],
            dirichlet: Vec::new(),
            nodal_forces: Vec::new(),
            tractions: Vec::new(),
            temperatures: None,
        }
    }

    fn fix(&mut self, node: usize, axis: usize) {
        self.dirichlet.push((3 * node + axis, 0.0));
    }

    fn solve(&self) -> Result<TetElasticSolution, SolverError> {
        let problem = TetElasticProblem {
            mesh: &self.mesh,
            materials: &self.materials,
            element_material: &self.element_material,
            dirichlet: &self.dirichlet,
            nodal_forces: &self.nodal_forces,
            tractions: &self.tractions,
            thermal: self.temperatures.as_ref().map(|(t, r)| ThermalStrainLoad {
                temperatures_k: t,
                reference_k: *r,
            }),
        };
        solve_tet3d_elasticity_general(&problem, &config())
    }
}

/// Statically determinate 3-2-1 supports on a box `[0, lx] x [0, ly] x [0, lz]`:
/// `u_x = 0` on `x = 0`, `u_y = u_z = 0` at the origin, `u_z = 0` at `(0, ly, 0)`.
fn box_tension_supports(case: &mut Case, ly: f64) {
    for n in nodes_where(&case.mesh, |p| p.x.abs() < 1e-12) {
        case.fix(n, 0);
    }
    let o = node_at(&case.mesh, Vec3::ZERO);
    case.fix(o, 1);
    case.fix(o, 2);
    let a = node_at(&case.mesh, Vec3::new(0.0, ly, 0.0));
    case.fix(a, 2);
}

fn assert_equilibrium(sol: &TetElasticSolution) {
    assert!(
        sol.relative_force_residual < 1e-9,
        "force residual {:?} (rel {:e})",
        sol.force_residual,
        sol.relative_force_residual
    );
    assert!(
        sol.relative_moment_residual < 1e-9,
        "moment residual {:?} (rel {:e})",
        sol.moment_residual,
        sol.relative_moment_residual
    );
}

#[test]
fn uniaxial_tension_under_distributed_traction_is_exact() {
    let (lx, ly, lz) = (0.5, 0.1, 0.08);
    let p = 25e6;
    let mut case = Case::new(TetMesh::structured_box(lx, ly, lz, 10, 3, 2), STEEL);
    box_tension_supports(&mut case, ly);
    let end = boundary_faces_where(&case.mesh, |q| (q.x - lx).abs() < 1e-12);
    assert_eq!(end.len(), 2 * 3 * 2);
    case.tractions = end
        .iter()
        .map(|&nodes| TractionFace {
            nodes,
            traction_pa: Vec3::new(p, 0.0, 0.0),
        })
        .collect();
    let sol = case.solve().unwrap();

    for (e, s) in sol.element_stress_pa.iter().enumerate() {
        assert!(rel(s[0], p) < 1e-9, "tet {e}: sigma_xx {} != {p}", s[0]);
        for (k, &c) in s.iter().enumerate().skip(1) {
            assert!(c.abs() < 1e-9 * p, "tet {e}: stress component {k} = {c}");
        }
        assert!(rel(sol.element_von_mises_pa[e], p) < 1e-9);
    }
    let area = ly * lz;
    assert!(
        rel(sol.applied_force.x, p * area) < 1e-12,
        "consistent traction load"
    );
    assert!(rel(-sol.reaction_force.x, p * area) < 1e-9);
    assert!(sol.reaction_force.y.abs() < 1e-9 * p * area);
    assert!(sol.reaction_force.z.abs() < 1e-9 * p * area);
    assert_equilibrium(&sol);

    let eps = p / STEEL.youngs_pa;
    for (n, &x) in case.mesh.nodes.iter().enumerate() {
        let u = sol.displacement(n);
        assert!((u.x - eps * x.x).abs() < 1e-9 * eps * lx);
        assert!((u.y + STEEL.poisson * eps * x.y).abs() < 1e-9 * eps * lx);
        assert!((u.z + STEEL.poisson * eps * x.z).abs() < 1e-9 * eps * lx);
    }
}

#[test]
fn two_material_bar_in_series_matches_spring_formula() {
    // With nu = 0 the lateral strains are zero in both materials, so the uniaxial
    // state is exact: uniform sigma_xx = p and u(L) = p (L0 / E0 + L1 / E1).
    let (lx, ly, lz, split) = (0.4, 0.05, 0.05, 0.15);
    let p = 10e6;
    let a = ElasticMaterial {
        youngs_pa: 210e9,
        poisson: 0.0,
        alpha_per_k: 0.0,
    };
    let b = ElasticMaterial {
        youngs_pa: 69e9,
        poisson: 0.0,
        alpha_per_k: 0.0,
    };
    let mut case = Case::new(TetMesh::structured_box(lx, ly, lz, 16, 2, 2), a);
    case.materials = vec![a, b];
    case.element_material = (0..case.mesh.tets.len())
        .map(|e| usize::from(centroid(&case.mesh, e).x > split))
        .collect();
    assert!(case.element_material.contains(&0) && case.element_material.contains(&1));
    box_tension_supports(&mut case, ly);
    case.tractions = boundary_faces_where(&case.mesh, |q| (q.x - lx).abs() < 1e-12)
        .into_iter()
        .map(|nodes| TractionFace {
            nodes,
            traction_pa: Vec3::new(p, 0.0, 0.0),
        })
        .collect();
    let sol = case.solve().unwrap();
    for s in &sol.element_stress_pa {
        assert!(rel(s[0], p) < 1e-9);
    }
    let expected = p * (split / a.youngs_pa + (lx - split) / b.youngs_pa);
    for n in nodes_where(&case.mesh, |q| (q.x - lx).abs() < 1e-12) {
        assert!(rel(sol.displacement(n).x, expected) < 1e-9);
    }
    // A single-material bar of the stiff material stretches less.
    assert!(expected > 1.5 * p * lx / a.youngs_pa);
    assert_equilibrium(&sol);
}

#[test]
fn single_material_point_loads_match_the_legacy_solver() {
    let mesh = TetMesh::structured_box(0.3, 0.06, 0.04, 8, 3, 2);
    let mut case = Case::new(mesh, ALUMINIUM);
    for n in nodes_where(&case.mesh, |p| p.x.abs() < 1e-12) {
        for axis in 0..3 {
            case.fix(n, axis);
        }
    }
    let tip = nodes_where(&case.mesh, |p| (p.x - 0.3).abs() < 1e-12);
    case.nodal_forces = tip
        .iter()
        .map(|&n| (n, Vec3::new(30.0, -200.0, 45.0)))
        .collect();
    let general = case.solve().unwrap();
    let legacy = solve_tet3d_elasticity(
        &case.mesh,
        ALUMINIUM.youngs_pa,
        ALUMINIUM.poisson,
        &case.dirichlet,
        &case.nodal_forces,
        &config(),
    )
    .unwrap();
    let scale = legacy.iter().fold(0.0_f64, |m, u| m.max(u.abs()));
    assert!(scale > 0.0);
    for (g, l) in general.displacements.iter().zip(&legacy) {
        assert!((g - l).abs() < 1e-10 * scale, "general {g} vs legacy {l}");
    }
    let total = Vec3::new(30.0, -200.0, 45.0) * tip.len() as f64;
    assert!((general.applied_force - total).length() < 1e-12 * total.length());
    assert!((general.reaction_force + total).length() < 1e-9 * total.length());
    assert_equilibrium(&general);
}

#[test]
fn l_bracket_uniform_tension_patch_test_is_exact_on_the_unstructured_mesh() {
    // Uniform sigma_zz = p through the extruded L: z = 0 and z = W are the full
    // cross-section, every other face is traction free. Jittered unstructured
    // linear tets must reproduce it exactly.
    let mesh = l_bracket();
    let p = -8e6;
    let mut case = Case::new(mesh, STEEL);
    for n in nodes_where(&case.mesh, |q| q.z.abs() < 1e-12) {
        case.fix(n, 2);
    }
    let o = node_at(&case.mesh, Vec3::ZERO);
    case.fix(o, 0);
    case.fix(o, 1);
    case.fix(node_at(&case.mesh, Vec3::new(LX, 0.0, 0.0)), 1);
    case.tractions = boundary_faces_where(&case.mesh, |q| (q.z - W).abs() < 1e-12)
        .into_iter()
        .map(|nodes| TractionFace {
            nodes,
            traction_pa: Vec3::new(0.0, 0.0, p),
        })
        .collect();
    let sol = case.solve().unwrap();
    for (e, s) in sol.element_stress_pa.iter().enumerate() {
        assert!(rel(s[2], p) < 1e-9, "tet {e}: sigma_zz {}", s[2]);
        for k in [0, 1, 3, 4, 5] {
            assert!(
                s[k].abs() < 1e-9 * p.abs(),
                "tet {e}: component {k} = {}",
                s[k]
            );
        }
    }
    let area = LX * T1 + T2 * (0.080 - T1);
    assert!(rel(sol.applied_force.z, p * area) < 1e-12);
    assert_equilibrium(&sol);
}

#[test]
fn l_bracket_two_material_bending_is_in_equilibrium_and_scales_linearly() {
    // Steel vertical leg (x < T2), aluminium horizontal arm; back face x = 0 is
    // clamped; a downward shear traction loads the arm's tip face x = LX.
    let mesh = l_bracket();
    let q = -4e6;
    let mut case = Case::new(mesh, STEEL);
    case.materials = vec![STEEL, ALUMINIUM];
    case.element_material = (0..case.mesh.tets.len())
        .map(|e| usize::from(centroid(&case.mesh, e).x > T2))
        .collect();
    assert!(case.element_material.contains(&0) && case.element_material.contains(&1));
    for n in nodes_where(&case.mesh, |p| p.x.abs() < 1e-12) {
        for axis in 0..3 {
            case.fix(n, axis);
        }
    }
    case.tractions = boundary_faces_where(&case.mesh, |p| (p.x - LX).abs() < 1e-12)
        .into_iter()
        .map(|nodes| TractionFace {
            nodes,
            traction_pa: Vec3::new(0.0, q, 0.0),
        })
        .collect();
    let sol = case.solve().unwrap();
    let load = q * T1 * W;
    assert!(rel(sol.applied_force.y, load) < 1e-12);
    assert!(rel(sol.reaction_force.y, -load) < 1e-9);
    assert_equilibrium(&sol);
    // The reaction moment about the clamp balances the tip shear: M_z = -x_load * F.
    let m_reaction: f64 = case
        .dirichlet
        .iter()
        .zip(&sol.reactions)
        .filter(|((dof, _), _)| dof % 3 == 0)
        .map(|(&(dof, _), &r)| -case.mesh.nodes[dof / 3].y * r)
        .sum::<f64>()
        + case
            .dirichlet
            .iter()
            .zip(&sol.reactions)
            .filter(|((dof, _), _)| dof % 3 == 1)
            .map(|(&(dof, _), &r)| case.mesh.nodes[dof / 3].x * r)
            .sum::<f64>();
    // The traction resultant is a pure y-force on the plane x = LX.
    let m_load = LX * load;
    assert!(
        rel(m_reaction, -m_load) < 1e-9,
        "{m_reaction} vs {}",
        -m_load
    );

    // The arm tip deflects downwards and every von Mises stress is finite.
    let tip = nodes_where(&case.mesh, |p| (p.x - LX).abs() < 1e-12);
    assert!(tip.iter().all(|&n| sol.displacement(n).y < 0.0));
    assert!(
        sol.element_von_mises_pa
            .iter()
            .all(|s| s.is_finite() && *s >= 0.0)
    );
    assert!(sol.element_von_mises_pa.iter().any(|&s| s > q.abs()));

    // Linear elasticity: tripling both moduli divides displacements by three and
    // leaves stresses unchanged; the reactions do not depend on stiffness.
    let mut stiff = case_clone(&case);
    for m in &mut stiff.materials {
        m.youngs_pa *= 3.0;
    }
    let s3 = stiff.solve().unwrap();
    let umax = sol
        .displacements
        .iter()
        .fold(0.0_f64, |m, u| m.max(u.abs()));
    for (a, b) in sol.displacements.iter().zip(&s3.displacements) {
        assert!((a - 3.0 * b).abs() < 1e-9 * umax);
    }
    let smax = sol
        .element_von_mises_pa
        .iter()
        .fold(0.0_f64, |m, &s| m.max(s));
    for (a, b) in sol.element_stress_pa.iter().zip(&s3.element_stress_pa) {
        for k in 0..6 {
            assert!((a[k] - b[k]).abs() < 1e-8 * smax);
        }
    }

    // A softer arm material deflects measurably more than all-steel.
    let mut all_steel = case_clone(&case);
    all_steel.materials = vec![STEEL, STEEL];
    let steel = all_steel.solve().unwrap();
    let tip_y = |s: &TetElasticSolution| tip.iter().map(|&n| s.displacement(n).y).sum::<f64>();
    assert!(
        tip_y(&sol) < 1.5 * tip_y(&steel),
        "aluminium arm must deflect more"
    );
}

fn case_clone(c: &Case) -> Case {
    Case {
        mesh: c.mesh.clone(),
        materials: c.materials.clone(),
        element_material: c.element_material.clone(),
        dirichlet: c.dirichlet.clone(),
        nodal_forces: c.nodal_forces.clone(),
        tractions: c.tractions.clone(),
        temperatures: c.temperatures.clone(),
    }
}

#[test]
fn uniform_heating_of_the_unstructured_bracket_is_stress_free() {
    let mesh = l_bracket();
    let n = mesh.nodes.len();
    let mut case = Case::new(mesh, ALUMINIUM);
    let o = node_at(&case.mesh, Vec3::ZERO);
    for axis in 0..3 {
        case.fix(o, axis);
    }
    let a = node_at(&case.mesh, Vec3::new(LX, 0.0, 0.0));
    case.fix(a, 1);
    case.fix(a, 2);
    case.fix(node_at(&case.mesh, Vec3::new(0.0, 0.0, W)), 1);
    let dt = 75.0;
    case.temperatures = Some((vec![293.15 + dt; n], 293.15));
    let sol = case.solve().unwrap();
    let eps = ALUMINIUM.alpha_per_k * dt;
    let sig_scale = ALUMINIUM.youngs_pa * eps;
    for s in &sol.element_stress_pa {
        assert!(s.iter().all(|c| c.abs() < 1e-9 * sig_scale), "{s:?}");
    }
    for (i, &x) in case.mesh.nodes.iter().enumerate() {
        let u = sol.displacement(i);
        assert!((u - x * eps).length() < 1e-9 * eps * LX);
    }
    for &r in &sol.reactions {
        assert!(r.abs() < 1e-9 * sig_scale * T1 * T1);
    }
}

fn simple_case() -> Case {
    let mut case = Case::new(TetMesh::structured_box(1.0, 0.2, 0.2, 4, 1, 1), STEEL);
    box_tension_supports(&mut case, 0.2);
    case
}

#[test]
fn rejects_inverted_and_degenerate_tets() {
    let mut case = simple_case();
    case.mesh.tets[3].swap(0, 1);
    assert_eq!(
        case.solve().unwrap_err(),
        SolverError::InvalidInput("inverted tetrahedron (negative Jacobian)")
    );
    let mut flat = simple_case();
    let t = flat.mesh.tets[0];
    flat.mesh.nodes[t[3]] = flat.mesh.nodes[t[0]];
    assert!(matches!(flat.solve(), Err(SolverError::InvalidInput(_))));
}

#[test]
fn rejects_invalid_materials() {
    for bad in [
        ElasticMaterial {
            youngs_pa: 0.0,
            ..STEEL
        },
        ElasticMaterial {
            youngs_pa: -1e9,
            ..STEEL
        },
        ElasticMaterial {
            youngs_pa: f64::NAN,
            ..STEEL
        },
        ElasticMaterial {
            poisson: 0.5,
            ..STEEL
        },
        ElasticMaterial {
            poisson: -1.0,
            ..STEEL
        },
        ElasticMaterial {
            poisson: f64::INFINITY,
            ..STEEL
        },
        ElasticMaterial {
            alpha_per_k: f64::NAN,
            ..STEEL
        },
    ] {
        let mut case = simple_case();
        case.materials = vec![STEEL, bad];
        assert!(
            matches!(case.solve(), Err(SolverError::InvalidInput(_))),
            "accepted {bad:?}"
        );
    }
    let mut case = simple_case();
    case.element_material[0] = 1;
    assert!(matches!(case.solve(), Err(SolverError::InvalidInput(_))));
    let mut case = simple_case();
    case.element_material.pop();
    assert!(matches!(case.solve(), Err(SolverError::InvalidInput(_))));
}

#[test]
fn rejects_unrestrained_and_under_restrained_meshes() {
    let mut free = simple_case();
    free.dirichlet.clear();
    free.nodal_forces.push((0, Vec3::new(1.0, 0.0, 0.0)));
    assert_eq!(free.solve().unwrap_err(), SolverError::SingularSystem);

    // One fully fixed node stops translation but leaves all three rotations free.
    let mut pinned = simple_case();
    pinned.dirichlet.clear();
    for axis in 0..3 {
        pinned.fix(0, axis);
    }
    assert_eq!(pinned.solve().unwrap_err(), SolverError::SingularSystem);

    // Fixing every node on one line leaves the rotation about that line free.
    let mut hinge = simple_case();
    hinge.dirichlet.clear();
    for n in nodes_where(&hinge.mesh, |p| p.y.abs() < 1e-12 && p.z.abs() < 1e-12) {
        for axis in 0..3 {
            hinge.fix(n, axis);
        }
    }
    assert_eq!(hinge.solve().unwrap_err(), SolverError::SingularSystem);

    // The statically determinate 3-2-1 set is accepted.
    assert!(simple_case().solve().is_ok());
}

#[test]
fn rejects_bad_loads_and_fields() {
    let mut interior = simple_case();
    // Face [0, 1, 2] of the first tet: shared with a neighbour or not, it must be
    // rejected unless it is on the boundary. Pick a face that is interior.
    let t = interior.mesh.tets[4];
    interior.tractions.push(TractionFace {
        nodes: [t[0], t[1], t[2]],
        traction_pa: Vec3::new(1.0, 0.0, 0.0),
    });
    let shared = interior
        .mesh
        .tets
        .iter()
        .filter(|tt| [t[0], t[1], t[2]].iter().all(|n| tt.contains(n)))
        .count();
    assert_eq!(shared, 2, "test face must be interior");
    assert!(matches!(
        interior.solve(),
        Err(SolverError::InvalidInput(_))
    ));

    let mut nan = simple_case();
    nan.nodal_forces.push((1, Vec3::new(f64::NAN, 0.0, 0.0)));
    assert!(matches!(nan.solve(), Err(SolverError::InvalidInput(_))));

    let n = simple_case().mesh.nodes.len();
    for (temps, reference) in [
        (vec![300.0; n - 1], 293.0),
        (vec![300.0; n], -1.0),
        (vec![f64::NAN; n], 293.0),
        (vec![-5.0; n], 293.0),
    ] {
        let mut c = simple_case();
        c.temperatures = Some((temps, reference));
        assert!(matches!(c.solve(), Err(SolverError::InvalidInput(_))));
    }

    let mut repeated = simple_case();
    repeated.dirichlet.push(repeated.dirichlet[0]);
    assert!(matches!(
        repeated.solve(),
        Err(SolverError::InvalidInput(_))
    ));
}
