//! Unstructured tet import (Gmsh .msh), mesh validation and 3D solid modal analysis.

use fem::{
    FemConfig, MeshError, MshError, MshImportOptions, SolidMaterial, TetMesh, Vec3,
    modal_3d_lowest_modes, read_msh_file, read_msh_str, read_msh_str_with, tet_det6,
};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn config() -> FemConfig {
    FemConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/l_bracket.msh")
}

// L-bracket: an extruded L cross-section, the union of a horizontal leg
// [0, LX] x [0, T1] and a vertical leg [0, T2] x [0, LY], for z in [0, W].
const LX: f64 = 0.100;
const LY: f64 = 0.080;
const T1: f64 = 0.020;
const T2: f64 = 0.020;
const W: f64 = 0.040;
// Non-uniform grid lines; T2 and T1 are grid lines so the re-entrant corner is exact.
const XS: [f64; 8] = [0.0, 0.008, 0.020, 0.032, 0.046, 0.062, 0.080, 0.100];
const YS: [f64; 7] = [0.0, 0.009, 0.020, 0.031, 0.044, 0.060, 0.080];
const ZS: [f64; 4] = [0.0, 0.011, 0.025, 0.040];

fn analytic_l_bracket_volume() -> f64 {
    W * (LX * T1 + T2 * (LY - T1))
}

struct Lcg(u64);

impl Lcg {
    /// Uniform in [-1, 1), Knuth MMIX constants.
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }
}

/// Deterministic generator for `tests/fixtures/l_bracket.msh` (see the README there).
///
/// Hex cells of the graded grid inside the L are split into six tets along the
/// min-to-max diagonal (a conforming Kuhn split). Interior nodes are then jittered by up
/// to 15% of the neighbouring spacing, so no two tets are congruent while every boundary
/// node stays on its plane and the total volume is exact. Node tags are shuffled and
/// sparse, tets are emitted in shuffled order, and point and triangle elements on the
/// x = 0 face are included so the importer has to skip them.
fn generate_l_bracket_msh() -> String {
    let (nx, ny, nz) = (XS.len(), YS.len(), ZS.len());
    let inside_cell = |i: usize, j: usize| XS[i + 1] <= T2 || YS[j + 1] <= T1;
    let grid = |i: usize, j: usize, k: usize| (k * ny + j) * nx + i;
    let mut grid_to_node = vec![usize::MAX; nx * ny * nz];
    let mut nodes = Vec::new();
    let mut rng = Lcg(0x5EED_1B2A_C4E7_0001);
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                let used = (i.saturating_sub(1)..=i.min(nx - 2))
                    .any(|ci| (j.saturating_sub(1)..=j.min(ny - 2)).any(|cj| inside_cell(ci, cj)));
                if !used {
                    continue;
                }
                let (x, y, z) = (XS[i], YS[j], ZS[k]);
                let in_open_l = (x > 0.0 && x < T2 && y > 0.0 && y < LY)
                    || (x > 0.0 && x < LX && y > 0.0 && y < T1);
                let mut p = Vec3::new(x, y, z);
                if in_open_l && k > 0 && k + 1 < nz {
                    let h = |a: &[f64], n: usize| 0.15 * (a[n] - a[n - 1]).min(a[n + 1] - a[n]);
                    p.x += h(&XS, i) * rng.next();
                    p.y += h(&YS, j) * rng.next();
                    p.z += h(&ZS, k) * rng.next();
                }
                grid_to_node[grid(i, j, k)] = nodes.len();
                nodes.push(p);
            }
        }
    }
    let mut tets = Vec::new();
    for k in 0..nz - 1 {
        for j in 0..ny - 1 {
            for i in 0..nx - 1 {
                if !inside_cell(i, j) {
                    continue;
                }
                let corner =
                    |di: usize, dj: usize, dk: usize| grid_to_node[grid(i + di, j + dj, k + dk)];
                let steps = [(1, 0, 0), (0, 1, 0), (0, 0, 1)];
                for perm in [
                    [0, 1, 2],
                    [0, 2, 1],
                    [1, 0, 2],
                    [1, 2, 0],
                    [2, 0, 1],
                    [2, 1, 0],
                ] {
                    let mut at = (0, 0, 0);
                    let mut tet = [corner(0, 0, 0); 4];
                    for (slot, &axis) in tet[1..].iter_mut().zip(&perm) {
                        let s = steps[axis];
                        at = (at.0 + s.0, at.1 + s.1, at.2 + s.2);
                        *slot = corner(at.0, at.1, at.2);
                    }
                    if tet_det6(&nodes, tet) < 0.0 {
                        tet.swap(2, 3);
                    }
                    assert!(
                        tet_det6(&nodes, tet) > 0.0,
                        "generator produced an inverted tet"
                    );
                    tets.push(tet);
                }
            }
        }
    }
    // Deterministic Fisher-Yates shuffles of node tags and tet order.
    let mut shuffle = |v: &mut Vec<usize>| {
        for i in (1..v.len()).rev() {
            let r = ((rng.next() + 1.0) * 0.5 * (i + 1) as f64) as usize;
            v.swap(i, r.min(i));
        }
    };
    let mut tag_order: Vec<usize> = (0..nodes.len()).collect();
    shuffle(&mut tag_order);
    let tags: Vec<usize> = tag_order.iter().map(|&s| 101 + 3 * s).collect();
    let mut tet_order: Vec<usize> = (0..tets.len()).collect();
    shuffle(&mut tet_order);

    // Boundary triangles on the clamped face x = 0 (outward normal -x).
    let mut clamp_tris = Vec::new();
    for &[a, b, c, d] in &tets {
        for face in [[a, c, b], [a, b, d], [a, d, c], [b, c, d]] {
            if face.iter().all(|&n| nodes[n].x == 0.0) {
                clamp_tris.push(face);
            }
        }
    }

    let mut s = String::new();
    s.push_str("$MeshFormat\n4.1 0 8\n$EndMeshFormat\n");
    s.push_str("$PhysicalNames\n2\n2 1 \"clamp\"\n3 2 \"bracket\"\n$EndPhysicalNames\n");
    let (min_tag, max_tag) = (tags.iter().min().unwrap(), tags.iter().max().unwrap());
    writeln!(s, "$Nodes\n1 {} {min_tag} {max_tag}", nodes.len()).unwrap();
    writeln!(s, "3 1 0 {}", nodes.len()).unwrap();
    for t in &tags {
        writeln!(s, "{t}").unwrap();
    }
    for p in &nodes {
        writeln!(s, "{:?} {:?} {:?}", p.x, p.y, p.z).unwrap();
    }
    s.push_str("$EndNodes\n");
    let n_elems = 1 + clamp_tris.len() + tets.len();
    writeln!(s, "$Elements\n3 {n_elems} 1 {n_elems}").unwrap();
    let mut elem = 1;
    writeln!(s, "0 1 15 1\n{elem} {}", tags[grid_to_node[grid(0, 0, 0)]]).unwrap();
    elem += 1;
    writeln!(s, "2 1 2 {}", clamp_tris.len()).unwrap();
    for f in &clamp_tris {
        writeln!(s, "{elem} {} {} {}", tags[f[0]], tags[f[1]], tags[f[2]]).unwrap();
        elem += 1;
    }
    writeln!(s, "3 1 4 {}", tets.len()).unwrap();
    for &t in &tet_order {
        let [a, b, c, d] = tets[t].map(|n| tags[n]);
        writeln!(s, "{elem} {a} {b} {c} {d}").unwrap();
        elem += 1;
    }
    s.push_str("$EndElements\n");
    s
}

/// Writes a mesh in Gmsh 2.2 ASCII, with 1-based tags and one surface element to skip.
fn to_msh22(mesh: &TetMesh) -> String {
    let mut s = String::from("$MeshFormat\n2.2 0 8\n$EndMeshFormat\n");
    writeln!(s, "$Nodes\n{}", mesh.nodes.len()).unwrap();
    for (i, p) in mesh.nodes.iter().enumerate() {
        writeln!(s, "{} {:?} {:?} {:?}", i + 1, p.x, p.y, p.z).unwrap();
    }
    writeln!(s, "$EndNodes\n$Elements\n{}", mesh.tets.len() + 1).unwrap();
    let [a, b, c, _] = mesh.tets[0];
    writeln!(s, "1 2 2 7 7 {} {} {}", a + 1, b + 1, c + 1).unwrap();
    for (e, t) in mesh.tets.iter().enumerate() {
        let [a, b, c, d] = t.map(|n| n + 1);
        writeln!(s, "{} 4 2 1 1 {a} {b} {c} {d}", e + 2).unwrap();
    }
    s.push_str("$EndElements\n");
    s
}

#[test]
fn l_bracket_fixture_matches_its_deterministic_generator() {
    let generated = generate_l_bracket_msh();
    if std::env::var_os("FEM_REGENERATE_FIXTURES").is_some() {
        std::fs::write(fixture_path(), &generated).unwrap();
    }
    let committed = std::fs::read_to_string(fixture_path()).unwrap();
    assert!(
        committed == generated,
        "l_bracket.msh differs from generate_l_bracket_msh()"
    );
    assert!(
        committed.len() < 50_000,
        "fixture is {} bytes",
        committed.len()
    );
}

#[test]
fn imports_the_unstructured_l_bracket() {
    let mesh = read_msh_file(&fixture_path()).unwrap();
    // 22 L cells per layer x 3 layers x 6 tets. Node count: grid nodes inside the L.
    assert_eq!(mesh.tets.len(), 22 * 3 * 6);
    let per_layer = XS.len() * 3 + 3 * (YS.len() - 3); // y <= T1 rows + x <= T2 columns above
    assert_eq!(mesh.nodes.len(), per_layer * ZS.len());
    let mut min_volume = f64::INFINITY;
    for &t in &mesh.tets {
        let v = tet_det6(&mesh.nodes, t) / 6.0;
        assert!(v > 0.0, "non-positive tet volume {v}");
        min_volume = min_volume.min(v);
    }
    let exact = analytic_l_bracket_volume();
    let rel = (mesh.volume() - exact).abs() / exact;
    assert!(
        rel < 1e-9,
        "volume {} vs {exact} (rel {rel:e})",
        mesh.volume()
    );
    // Interior nodes were jittered: tets are not all congruent copies.
    let mut vols: Vec<f64> = mesh
        .tets
        .iter()
        .map(|&t| tet_det6(&mesh.nodes, t))
        .collect();
    vols.sort_by(f64::total_cmp);
    vols.dedup_by(|a, b| (*a - *b).abs() <= 1e-12 * b.abs());
    assert!(vols.len() > 100, "only {} distinct tet volumes", vols.len());
    // Every bounding plane of the L is populated by nodes, nothing lies outside.
    for p in &mesh.nodes {
        let in_l = (p.x <= T2 && p.y <= LY) || (p.x <= LX && p.y <= T1);
        assert!(in_l && p.x >= 0.0 && p.y >= 0.0 && (0.0..=W).contains(&p.z));
    }
    assert!(min_volume > 0.0);
}

#[test]
fn format_22_and_41_give_the_same_mesh() {
    let v41 = read_msh_file(&fixture_path()).unwrap();
    let v22 = read_msh_str(&to_msh22(&v41)).unwrap();
    assert_eq!(v22, v41);
}

/// Swaps the last two node tags of the first tet line in the 4.1 fixture text.
fn invert_first_tet(src: &str) -> String {
    let mut out = String::new();
    let mut in_tet_block = false;
    let mut done = false;
    for line in src.lines() {
        if !done && in_tet_block {
            let mut words: Vec<&str> = line.split_whitespace().collect();
            assert_eq!(words.len(), 5);
            words.swap(3, 4);
            out.push_str(&words.join(" "));
            done = true;
        } else {
            out.push_str(line);
        }
        out.push('\n');
        if line.starts_with("3 1 4 ") {
            in_tet_block = true;
        }
    }
    assert!(done);
    out
}

#[test]
fn rejects_an_inverted_tet_in_msh_text() {
    let src = std::fs::read_to_string(fixture_path()).unwrap();
    let inverted = invert_first_tet(&src);
    match read_msh_str(&inverted) {
        Err(MshError::Mesh(MeshError::InvertedTet { det6, .. })) => assert!(det6 < 0.0),
        other => panic!("expected an inverted-tet error, got {other:?}"),
    }
    // Explicit opt-in reorientation restores the original mesh volume.
    let fixed = read_msh_str_with(
        &inverted,
        MshImportOptions {
            reorient_inverted: true,
        },
    )
    .unwrap();
    let exact = analytic_l_bracket_volume();
    assert!((fixed.volume() - exact).abs() / exact < 1e-9);
}

fn unit_tet() -> (Vec<Vec3>, Vec<[usize; 4]>) {
    let nodes = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 0.0, 1.0),
    ];
    (nodes, vec![[0, 1, 2, 3]])
}

#[test]
fn from_validated_rejects_inverted_degenerate_and_malformed_tets() {
    let (nodes, tets) = unit_tet();
    let mesh = TetMesh::from_validated(nodes.clone(), tets).unwrap();
    assert!((mesh.volume() - 1.0 / 6.0).abs() < 1e-15);

    let r = TetMesh::from_validated(nodes.clone(), vec![[0, 2, 1, 3]]);
    assert!(matches!(r, Err(MeshError::InvertedTet { tet: 0, det6 }) if det6 == -1.0));
    let r = TetMesh::from_validated(nodes.clone(), vec![[0, 1, 2, 4]]);
    assert_eq!(r, Err(MeshError::IndexOutOfRange { tet: 0, node: 4 }));
    let r = TetMesh::from_validated(nodes.clone(), vec![[0, 1, 1, 3]]);
    assert_eq!(r, Err(MeshError::DegenerateTet { tet: 0 }));
    let mut flat = nodes.clone();
    flat[3] = Vec3::new(0.3, 0.3, 0.0);
    let r = TetMesh::from_validated(flat, vec![[0, 1, 2, 3]]);
    assert_eq!(r, Err(MeshError::DegenerateTet { tet: 0 }));
    let mut nan = nodes.clone();
    nan[2].y = f64::NAN;
    let r = TetMesh::from_validated(nan, vec![[0, 1, 2, 3]]);
    assert_eq!(r, Err(MeshError::NonFiniteNode { node: 2 }));
    let mut extra = nodes.clone();
    extra.push(Vec3::new(5.0, 5.0, 5.0));
    let r = TetMesh::from_validated(extra, vec![[0, 1, 2, 3]]);
    assert_eq!(r, Err(MeshError::UnreferencedNode { node: 4 }));
    let r = TetMesh::from_validated(nodes.clone(), vec![[0, 1, 2, 3], [1, 2, 0, 3]]);
    assert_eq!(r, Err(MeshError::DuplicateTet { tet: 1, first: 0 }));
    assert_eq!(
        TetMesh::from_validated(vec![], vec![]),
        Err(MeshError::Empty)
    );
}

#[test]
fn from_validated_rejects_non_manifold_meshes() {
    // Three tets on the same base triangle (0, 1, 2): the face is shared three times.
    let nodes = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.2, 0.2, 1.0),
        Vec3::new(0.2, 0.2, -1.0),
        Vec3::new(0.3, 0.3, 2.0),
    ];
    let r = TetMesh::from_validated(
        nodes.clone(),
        vec![[0, 1, 2, 3], [0, 2, 1, 4], [0, 1, 2, 5]],
    );
    assert_eq!(r, Err(MeshError::NonManifoldFace { face: [0, 1, 2] }));
    // The two tets on opposite sides are a valid manifold bipyramid.
    let ok = TetMesh::from_validated(nodes[..5].to_vec(), vec![[0, 1, 2, 3], [0, 2, 1, 4]]);
    assert!(ok.is_ok(), "{ok:?}");

    // Two tets touching only along edge (0, 1).
    let nodes = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 0.0, 1.0),
        Vec3::new(0.0, -1.0, 0.0),
        Vec3::new(0.0, 0.0, -1.0),
    ];
    let mut tets = vec![[0, 1, 2, 3], [0, 1, 4, 5]];
    for t in &mut tets {
        if tet_det6(&nodes, *t) < 0.0 {
            t.swap(2, 3);
        }
    }
    let r = TetMesh::from_validated(nodes, tets);
    assert_eq!(r, Err(MeshError::NonManifoldEdge { edge: [0, 1] }));

    // Two tets touching only at node 0.
    let nodes = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 0.0, 1.0),
        Vec3::new(-1.0, 0.0, 0.0),
        Vec3::new(0.0, -1.0, 0.0),
        Vec3::new(0.0, 0.0, -1.0),
    ];
    let mut tets = vec![[0, 1, 2, 3], [0, 4, 5, 6]];
    for t in &mut tets {
        if tet_det6(&nodes, *t) < 0.0 {
            t.swap(2, 3);
        }
    }
    let r = TetMesh::from_validated(nodes, tets);
    assert_eq!(r, Err(MeshError::NonManifoldVertex { node: 0 }));
}

#[test]
fn malformed_msh_is_rejected_with_clear_errors() {
    let src = std::fs::read_to_string(fixture_path()).unwrap();
    assert_eq!(
        read_msh_str(&src.replace("4.1 0 8", "4.1 1 8")),
        Err(MshError::Binary)
    );
    assert_eq!(
        read_msh_str(&src.replace("4.1 0 8", "3.0 0 8")),
        Err(MshError::UnsupportedVersion("3.0".into()))
    );
    assert_eq!(
        read_msh_str(&src.replace("$EndElements\n", "")),
        Err(MshError::UnterminatedSection("Elements".into()))
    );
    let no_nodes =
        src.split("$Nodes").next().unwrap().to_owned() + src.split("$EndNodes\n").nth(1).unwrap();
    assert_eq!(
        read_msh_str(&no_nodes),
        Err(MshError::MissingSection("Nodes"))
    );
    // A hexahedron block (type 5) cannot be dropped silently.
    let hex = src.replace("3 1 4 ", "3 1 5 ");
    assert_eq!(
        read_msh_str(&hex),
        Err(MshError::UnsupportedVolumeElement { element_type: 5 })
    );
    // A tet that references a node tag that does not exist.
    let unknown = invert_first_tet(&src);
    let line = unknown
        .lines()
        .skip_while(|l| !l.starts_with("3 1 4 "))
        .nth(1)
        .unwrap()
        .to_owned();
    let mut words: Vec<&str> = line.split_whitespace().collect();
    words[1] = "999999";
    let unknown = unknown.replacen(&line, &words.join(" "), 1);
    assert!(matches!(
        read_msh_str(&unknown),
        Err(MshError::UnknownNodeTag { node: 999_999, .. })
    ));
    // Non-numeric coordinate.
    let first_coord = src
        .lines()
        .skip_while(|l| *l != "$Nodes")
        .find(|l| l.split_whitespace().count() == 3 && l.contains('.'));
    let bad = src.replacen(first_coord.unwrap(), "0.0 abc 0.0", 1);
    assert!(matches!(read_msh_str(&bad), Err(MshError::Syntax { .. })));
    let err = read_msh_str(&bad).unwrap_err().to_string();
    assert!(err.contains("invalid node y coordinate"), "{err}");
}

#[test]
fn cantilever_fundamental_bending_matches_euler_bernoulli() {
    let cfg = config();
    let (l, h, b) = (1.0, 0.1, 0.1); // L/h = 10
    let material = SolidMaterial {
        youngs: 200e9,
        nu: 0.3,
        density: 7850.0,
    };
    let mesh = TetMesh::structured_box(l, h, b, 20, 2, 2);
    let modes = modal_3d_lowest_modes(&mesh, material, |p| p.x == 0.0, 3, &cfg).unwrap();
    let inertia = b * h * h * h / 12.0;
    let area = b * h;
    let reference = 1.875_104_068_7_f64.powi(2)
        * (material.youngs * inertia / (material.density * area * l.powi(4))).sqrt();
    let err = (modes[0].omega_rad_s - reference).abs() / reference;
    println!(
        "cantilever omega1 = {:.3} rad/s, Euler-Bernoulli {reference:.3} rad/s, error {:.3}%",
        modes[0].omega_rad_s,
        100.0 * err
    );
    assert!(err < 0.05, "omega1 error {:.3}%", 100.0 * err);
    // Square section: the two bending planes give (nearly) the same frequency.
    let split = (modes[1].omega_rad_s - modes[0].omega_rad_s) / modes[0].omega_rad_s;
    assert!(split.abs() < 0.02, "bending pair split {split}");
    // The first mode is bending: lateral tip motion dominates the axial motion.
    let tip = modes[0]
        .shape
        .iter()
        .zip(&mesh.nodes)
        .filter(|(_, p)| p.x == l)
        .map(|(u, _)| *u)
        .fold(Vec3::ZERO, |acc, u| acc + u);
    assert!(
        tip.y.hypot(tip.z) > 10.0 * tip.x.abs(),
        "tip motion {tip:?}"
    );
    for (i, m) in modes.iter().enumerate() {
        assert!(m.omega_rad_s.is_finite() && m.omega_rad_s > 0.0);
        if i > 0 {
            assert!(m.omega_rad_s >= modes[i - 1].omega_rad_s);
        }
        let expected_hz = m.omega_rad_s / (2.0 * std::f64::consts::PI);
        assert!((m.frequency_hz - expected_hz).abs() <= 1e-12 * expected_hz);
    }
}

#[test]
fn modal_runs_on_the_imported_l_bracket() {
    let cfg = config();
    let mesh = read_msh_file(&fixture_path()).unwrap();
    let material = SolidMaterial {
        youngs: 70e9,
        nu: 0.33,
        density: 2700.0,
    };
    let modes = modal_3d_lowest_modes(&mesh, material, |p| p.x == 0.0, 4, &cfg).unwrap();
    assert_eq!(modes.len(), 4);
    let hz: Vec<f64> = modes.iter().map(|m| m.frequency_hz).collect();
    println!("L-bracket lowest frequencies (Hz): {hz:?}");
    for (i, m) in modes.iter().enumerate() {
        assert!(m.frequency_hz.is_finite() && m.frequency_hz > 0.0);
        if i > 0 {
            assert!(m.frequency_hz >= modes[i - 1].frequency_hz);
        }
        assert_eq!(m.shape.len(), mesh.nodes.len());
        assert!(m.shape.iter().all(|u| u.is_finite()));
        for (u, p) in m.shape.iter().zip(&mesh.nodes) {
            if p.x == 0.0 {
                assert_eq!(*u, Vec3::ZERO);
            }
        }
    }
}

#[test]
fn modal_rejects_bad_input() {
    let cfg = config();
    let mesh = TetMesh::structured_box(1.0, 0.1, 0.1, 4, 1, 1);
    let steel = SolidMaterial {
        youngs: 200e9,
        nu: 0.3,
        density: 7850.0,
    };
    let bad_nu = SolidMaterial { nu: 0.5, ..steel };
    assert!(modal_3d_lowest_modes(&mesh, bad_nu, |p| p.x == 0.0, 1, &cfg).is_err());
    assert!(modal_3d_lowest_modes(&mesh, steel, |p| p.x == 0.0, 0, &cfg).is_err());
    // Unclamped: rigid-body modes make the stiffness singular.
    assert!(modal_3d_lowest_modes(&mesh, steel, |_| false, 1, &cfg).is_err());
    let mut inverted = mesh.clone();
    inverted.tets[0].swap(2, 3);
    assert!(modal_3d_lowest_modes(&inverted, steel, |p| p.x == 0.0, 1, &cfg).is_err());
}

#[test]
fn rectangular_cantilever_bends_first_about_its_weak_axis() {
    let cfg = config();
    let (l, h, b) = (1.0, 0.05, 0.1); // thin in y, L/h = 20
    let material = SolidMaterial {
        youngs: 70e9,
        nu: 0.33,
        density: 2700.0,
    };
    let mesh = TetMesh::structured_box(l, h, b, 20, 1, 2);
    let modes = modal_3d_lowest_modes(&mesh, material, |p| p.x == 0.0, 2, &cfg).unwrap();
    let omega_eb = |depth: f64, width: f64| {
        let inertia = width * depth.powi(3) / 12.0;
        1.875_104_068_7_f64.powi(2)
            * (material.youngs * inertia / (material.density * depth * width * l.powi(4))).sqrt()
    };
    let (weak, strong) = (omega_eb(h, b), omega_eb(b, h));
    let err_weak = (modes[0].omega_rad_s - weak).abs() / weak;
    let err_strong = (modes[1].omega_rad_s - strong).abs() / strong;
    println!(
        "rectangular cantilever: weak-axis error {:.3}%, strong-axis error {:.3}%",
        100.0 * err_weak,
        100.0 * err_strong
    );
    assert!(
        err_weak < 0.05,
        "weak-axis omega1 error {:.3}%",
        100.0 * err_weak
    );
    assert!(
        err_strong < 0.05,
        "strong-axis omega error {:.3}%",
        100.0 * err_strong
    );
    let tip = |k: usize| {
        modes[k]
            .shape
            .iter()
            .zip(&mesh.nodes)
            .filter(|(_, p)| p.x == l)
            .fold(Vec3::ZERO, |acc, (u, _)| acc + *u)
    };
    assert!(
        tip(0).y.abs() > 10.0 * tip(0).z.abs(),
        "mode 1 tip {:?}",
        tip(0)
    );
    assert!(
        tip(1).z.abs() > 10.0 * tip(1).y.abs(),
        "mode 2 tip {:?}",
        tip(1)
    );
}
