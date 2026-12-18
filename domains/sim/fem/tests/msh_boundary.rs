//! Opt-in Gmsh 4.1 boundary import (`read_msh_str_with_boundary`): surface triangles
//! grouped by entity tag, validated against the tet mesh, and used directly as
//! supports and `TractionFace` loads in `solve_tet3d_elasticity_general`.

use fem::{
    ElasticMaterial, FemConfig, MshBoundaryImport, MshError, MshImportOptions, TetElasticProblem,
    TetMesh, TractionFace, Vec3, read_msh_file, read_msh_file_with_boundary, read_msh_str_with,
    read_msh_str_with_boundary, solve_tet3d_elasticity_general, tet_det6,
};
use fem::{PressureLoadError, pressure_traction_faces};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn config() -> FemConfig {
    FemConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/l_bracket.msh")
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

fn rel(a: f64, b: f64) -> f64 {
    (a - b).abs() / b.abs()
}

fn tri_area(mesh: &TetMesh, t: [usize; 3]) -> f64 {
    let [p0, p1, p2] = t.map(|n| mesh.nodes[n]);
    0.5 * (p1 - p0).cross(p2 - p0).length()
}

/// Number of tets having the triangle's node set as a face.
fn owning_tets(mesh: &TetMesh, t: [usize; 3]) -> usize {
    let mut key = t;
    key.sort_unstable();
    mesh.tets
        .iter()
        .filter(|tet| {
            [
                [tet[0], tet[1], tet[2]],
                [tet[0], tet[1], tet[3]],
                [tet[0], tet[2], tet[3]],
                [tet[1], tet[2], tet[3]],
            ]
            .into_iter()
            .any(|mut f| {
                f.sort_unstable();
                f == key
            })
        })
        .count()
}

/// Boundary triangles whose three nodes all satisfy `keep` (used only for the tip load,
/// which the fixture does not tag).
fn boundary_faces_where(mesh: &TetMesh, keep: impl Fn(Vec3) -> bool) -> Vec<[usize; 3]> {
    let mut faces: HashMap<[usize; 3], u32> = HashMap::new();
    for &[a, b, c, d] in &mesh.tets {
        for mut f in [[a, b, c], [a, b, d], [a, c, d], [b, c, d]] {
            f.sort_unstable();
            *faces.entry(f).or_insert(0) += 1;
        }
    }
    let mut out: Vec<[usize; 3]> = faces
        .into_iter()
        .filter(|&(f, n)| n == 1 && f.iter().all(|&i| keep(mesh.nodes[i])))
        .map(|(f, _)| f)
        .collect();
    out.sort_unstable();
    out
}

fn bracket() -> MshBoundaryImport {
    read_msh_file_with_boundary(&fixture_path(), MshImportOptions::default()).unwrap()
}

#[test]
fn l_bracket_clamp_surface_is_imported_with_the_same_mesh() {
    let imported = bracket();
    let old = read_msh_file(&fixture_path()).unwrap();
    // Identical nodes and tet connectivity to the mesh-only reader.
    assert_eq!(imported.mesh, old);
    assert_eq!(imported.mesh.tets.len(), 396);

    assert_eq!(imported.surfaces.len(), 1);
    let clamp = imported.surface(1).unwrap();
    assert_eq!(clamp.entity_tag, 1);
    assert_eq!(clamp.triangles.len(), 36);
    assert_eq!(clamp.nodes.len(), 28);
    let mut from_tris: Vec<usize> = clamp.triangles.iter().flatten().copied().collect();
    from_tris.sort_unstable();
    from_tris.dedup();
    assert_eq!(clamp.nodes, from_tris);

    let area: f64 = clamp.triangles.iter().map(|&t| tri_area(&old, t)).sum();
    assert!(rel(area, 0.08 * 0.04) < 1e-12, "clamp area {area}");
    for &t in &clamp.triangles {
        assert_eq!(owning_tets(&old, t), 1, "triangle {t:?}");
    }
    // The tagged entity is the x = 0 back face: its nodes are exactly the x = 0 nodes.
    let x0: Vec<usize> = (0..old.nodes.len())
        .filter(|&i| old.nodes[i].x.abs() < 1e-12)
        .collect();
    assert_eq!(clamp.nodes, x0);
}

#[test]
fn imported_clamp_carries_the_tip_shear_in_equilibrium() {
    let imported = bracket();
    let mesh = &imported.mesh;
    let clamp = imported.surface(1).unwrap();
    let q = -4e6;
    let materials = [STEEL, ALUMINIUM];
    let element_material: Vec<usize> = mesh
        .tets
        .iter()
        .map(|t| {
            let cx = t.iter().map(|&n| mesh.nodes[n].x).sum::<f64>() / 4.0;
            usize::from(cx > T2)
        })
        .collect();
    let dirichlet: Vec<(usize, f64)> = clamp
        .nodes
        .iter()
        .flat_map(|&n| (0..3).map(move |axis| (3 * n + axis, 0.0)))
        .collect();
    let tractions: Vec<TractionFace> = boundary_faces_where(mesh, |p| (p.x - LX).abs() < 1e-12)
        .into_iter()
        .map(|nodes| TractionFace {
            nodes,
            traction_pa: Vec3::new(0.0, q, 0.0),
        })
        .collect();
    let problem = TetElasticProblem {
        mesh,
        materials: &materials,
        element_material: &element_material,
        dirichlet: &dirichlet,
        nodal_forces: &[],
        tractions: &tractions,
        thermal: None,
    };
    let sol = solve_tet3d_elasticity_general(&problem, &config()).unwrap();

    let load = q * T1 * W;
    assert!(rel(load, -3200.0) < 1e-12);
    assert!(
        rel(sol.applied_force.y, -3200.0) < 1e-12,
        "{:?}",
        sol.applied_force
    );
    assert!(
        rel(sol.reaction_force.y, 3200.0) < 1e-9,
        "{:?}",
        sol.reaction_force
    );
    let support_mz: f64 = dirichlet
        .iter()
        .zip(&sol.reactions)
        .map(|(&(dof, _), &r)| {
            let p = mesh.nodes[dof / 3];
            match dof % 3 {
                0 => -p.y * r,
                1 => p.x * r,
                _ => 0.0,
            }
        })
        .sum();
    assert!(rel(support_mz, 320.0) < 1e-9, "support M_z {support_mz}");
    assert!(
        sol.relative_force_residual < 1e-9,
        "{:e}",
        sol.relative_force_residual
    );
    assert!(
        sol.relative_moment_residual < 1e-9,
        "{:e}",
        sol.relative_moment_residual
    );
    let tip_deflects_down = (0..mesh.nodes.len())
        .filter(|&n| (mesh.nodes[n].x - LX).abs() < 1e-12)
        .all(|n| sol.displacement(n).y < 0.0);
    assert!(tip_deflects_down);
}

// Small hand-written mesh: the box [0, 2] x [0, 1] x [0, 0.5] split into six Kuhn tets
// along the (0,0,0)-(2,1,0.5) diagonal. Corner `i + 2j + 4k` sits at (2i, j, 0.5k).
const BOX: [f64; 3] = [2.0, 1.0, 0.5];
/// Bottom (z = 0, entity 7) and top (z = 0.5, entity 5) triangles; the split puts the
/// bottom diagonal on corners 0-3 and the top one on 4-7.
const BOTTOM: [[usize; 3]; 2] = [[0, 1, 3], [0, 3, 2]];
const TOP: [[usize; 3]; 2] = [[4, 7, 5], [4, 6, 7]];
/// Sparse, non-monotonic node tags.
const TAGS: [u64; 8] = [71, 13, 52, 34, 95, 16, 87, 48];
const UNUSED_TAG: u64 = 999;

fn corner(c: usize) -> Vec3 {
    Vec3::new(
        BOX[0] * (c & 1) as f64,
        BOX[1] * ((c >> 1) & 1) as f64,
        BOX[2] * ((c >> 2) & 1) as f64,
    )
}

fn kuhn_tets() -> Vec<[usize; 4]> {
    let corners: Vec<Vec3> = (0..8).map(corner).collect();
    let axes = [1, 2, 4];
    let mut tets = Vec::new();
    for (a, b) in [(0, 1), (0, 2), (1, 0), (1, 2), (2, 0), (2, 1)] {
        let mut t = [0, axes[a], axes[a] + axes[b], 7];
        if tet_det6(&corners, t) < 0.0 {
            t.swap(2, 3);
        }
        tets.push(t);
    }
    tets
}

/// Extra element block text: `(entity dim, entity tag, type, element lines)`.
type Block = (u32, i64, u32, Vec<String>);

fn tri_lines(first: u64, tris: &[[usize; 3]]) -> Vec<String> {
    tris.iter()
        .zip(first..)
        .map(|(t, e)| format!("{e} {} {} {}", TAGS[t[0]], TAGS[t[1]], TAGS[t[2]]))
        .collect()
}

/// Gmsh 4.1 text of the box with its tagged faces, a skipped point and line, an unused
/// node, and `extra` blocks appended after the standard ones.
fn box_msh(extra: &[Block]) -> String {
    let mut blocks: Vec<Block> = vec![
        (0, 3, 15, vec![format!("1 {}", TAGS[0])]),
        (1, 2, 1, vec![format!("2 {} {}", TAGS[0], TAGS[1])]),
        (2, 7, 2, tri_lines(10, &BOTTOM)),
        (2, 5, 2, tri_lines(20, &TOP)),
        (
            3,
            1,
            4,
            kuhn_tets()
                .iter()
                .zip(30..)
                .map(|(t, e)| {
                    format!(
                        "{e} {} {} {} {}",
                        TAGS[t[0]], TAGS[t[1]], TAGS[t[2]], TAGS[t[3]]
                    )
                })
                .collect(),
        ),
    ];
    blocks.extend_from_slice(extra);
    let mut s = String::from("$MeshFormat\n4.1 0 8\n$EndMeshFormat\n");
    // One block, file order reversed relative to corner order, plus an unused node.
    s.push_str("$Nodes\n1 9 13 999\n3 1 0 9\n");
    for c in (0..8).rev() {
        writeln!(s, "{}", TAGS[c]).unwrap();
    }
    writeln!(s, "{UNUSED_TAG}").unwrap();
    for c in (0..8).rev() {
        let p = corner(c);
        writeln!(s, "{:?} {:?} {:?}", p.x, p.y, p.z).unwrap();
    }
    s.push_str("5.0 5.0 5.0\n$EndNodes\n");
    let total: usize = blocks.iter().map(|b| b.3.len()).sum();
    writeln!(s, "$Elements\n{} {total} 1 99", blocks.len()).unwrap();
    for (dim, entity, ty, lines) in &blocks {
        writeln!(s, "{dim} {entity} {ty} {}", lines.len()).unwrap();
        for l in lines {
            writeln!(s, "{l}").unwrap();
        }
    }
    s.push_str("$EndElements\n");
    s
}

/// Mesh node index of corner `c` (the importer keeps file order, which is reversed).
fn node_of(mesh: &TetMesh, c: usize) -> usize {
    let p = corner(c);
    let hits: Vec<usize> = (0..mesh.nodes.len())
        .filter(|&i| (mesh.nodes[i] - p).length() < 1e-12)
        .collect();
    assert_eq!(hits.len(), 1);
    hits[0]
}

#[test]
fn small_mesh_groups_sparse_tags_and_drops_unused_nodes() {
    let src = box_msh(&[]);
    let opts = MshImportOptions::default();
    let imported = read_msh_str_with_boundary(&src, opts).unwrap();
    assert_eq!(imported.mesh, read_msh_str_with(&src, opts).unwrap());
    assert_eq!(imported.mesh.nodes.len(), 8, "unused node 999 is dropped");
    assert_eq!(imported.mesh.tets.len(), 6);
    assert!(rel(imported.mesh.volume(), 1.0) < 1e-12);

    let tags: Vec<i64> = imported.surfaces.iter().map(|g| g.entity_tag).collect();
    assert_eq!(tags, [5, 7], "groups sorted by entity tag");
    let mesh = &imported.mesh;
    for (tag, corners) in [(5, TOP), (7, BOTTOM)] {
        let g = imported.surface(tag).unwrap();
        let expected: Vec<[usize; 3]> = corners
            .iter()
            .map(|t| t.map(|c| node_of(mesh, c)))
            .collect();
        assert_eq!(g.triangles, expected, "entity {tag} keeps file node order");
        let mut nodes: Vec<usize> = expected.iter().flatten().copied().collect();
        nodes.sort_unstable();
        nodes.dedup();
        assert_eq!(g.nodes, nodes);
        assert_eq!(g.nodes.len(), 4);
        let area: f64 = g.triangles.iter().map(|&t| tri_area(mesh, t)).sum();
        assert!(rel(area, 2.0) < 1e-12);
    }

    // Inverted tets: rejected by default, reoriented with the existing option, and the
    // boundary reader matches the mesh-only reader either way.
    let first_tet = kuhn_tets()[0];
    let line = format!(
        "30 {} {} {} {}",
        TAGS[first_tet[0]], TAGS[first_tet[1]], TAGS[first_tet[2]], TAGS[first_tet[3]]
    );
    let swapped = format!(
        "30 {} {} {} {}",
        TAGS[first_tet[0]], TAGS[first_tet[1]], TAGS[first_tet[3]], TAGS[first_tet[2]]
    );
    let inverted = src.replacen(&line, &swapped, 1);
    assert_ne!(inverted, src);
    assert!(matches!(
        read_msh_str_with_boundary(&inverted, opts),
        Err(MshError::Mesh(_))
    ));
    let reorient = MshImportOptions {
        reorient_inverted: true,
    };
    let fixed = read_msh_str_with_boundary(&inverted, reorient).unwrap();
    assert_eq!(fixed.mesh, read_msh_str_with(&inverted, reorient).unwrap());
    assert_eq!(fixed.surfaces, imported.surfaces);
}

#[test]
fn traction_on_an_imported_group_applies_traction_times_area() {
    let imported = read_msh_str_with_boundary(&box_msh(&[]), MshImportOptions::default()).unwrap();
    let mesh = &imported.mesh;
    let top = imported.surface(5).unwrap();
    let bottom = imported.surface(7).unwrap();
    let t = Vec3::new(1.5e5, -2.0e5, -3.0e5);
    let tractions: Vec<TractionFace> = top
        .triangles
        .iter()
        .map(|&nodes| TractionFace {
            nodes,
            traction_pa: t,
        })
        .collect();
    let area: f64 = top.triangles.iter().map(|&f| tri_area(mesh, f)).sum();
    assert!(rel(area, BOX[0] * BOX[1]) < 1e-12);
    let dirichlet: Vec<(usize, f64)> = bottom
        .nodes
        .iter()
        .flat_map(|&n| (0..3).map(move |axis| (3 * n + axis, 0.0)))
        .collect();
    let problem = TetElasticProblem {
        mesh,
        materials: &[STEEL],
        element_material: &[0; 6],
        dirichlet: &dirichlet,
        nodal_forces: &[],
        tractions: &tractions,
        thermal: None,
    };
    let sol = solve_tet3d_elasticity_general(&problem, &config()).unwrap();
    let expected = t * area;
    assert!(
        (sol.applied_force - expected).length() < 1e-12 * expected.length(),
        "{:?} vs {expected:?}",
        sol.applied_force
    );
    assert!(
        (sol.reaction_force + expected).length() < 1e-9 * expected.length(),
        "{:?}",
        sol.reaction_force
    );
    assert!(sol.relative_force_residual < 1e-9);
    assert!(sol.relative_moment_residual < 1e-9);
}

#[test]
fn invalid_surface_triangles_are_rejected_but_still_skipped_by_mesh_readers() {
    let opts = MshImportOptions::default();
    let baseline = read_msh_str_with(&box_msh(&[]), opts).unwrap();
    let corner_tags = |t: [usize; 3]| t.map(|c| TAGS[c]);
    let tri_block = |entity: i64, tags: [u64; 3]| -> Block {
        (
            2,
            entity,
            2,
            vec![format!("50 {} {} {}", tags[0], tags[1], tags[2])],
        )
    };
    let [a, b, c] = corner_tags(TOP[0]);
    let cases: [(&str, Block, MshError); 5] = [
        (
            "reversed duplicate in another entity",
            tri_block(9, [c, b, a]),
            MshError::RepeatedBoundaryFace {
                element: 50,
                first: 20,
            },
        ),
        (
            // Shared by the two tets whose paths start along x and along y.
            "interior face",
            tri_block(9, corner_tags([0, 3, 7])),
            MshError::BoundaryFaceNotExterior { element: 50 },
        ),
        (
            "not a tet face",
            tri_block(9, corner_tags([1, 2, 4])),
            MshError::BoundaryFaceNotExterior { element: 50 },
        ),
        (
            "node used by no tet",
            tri_block(9, [TAGS[0], TAGS[1], UNUSED_TAG]),
            MshError::BoundaryFaceNotExterior { element: 50 },
        ),
        (
            "unknown node",
            tri_block(9, [TAGS[0], TAGS[1], 12_345]),
            MshError::UnknownNodeTag {
                element: 50,
                node: 12_345,
            },
        ),
    ];
    for (name, block, err) in cases {
        let src = box_msh(&[block]);
        assert_eq!(read_msh_str_with_boundary(&src, opts), Err(err), "{name}");
        // The mesh-only reader keeps skipping surface elements.
        assert_eq!(
            read_msh_str_with(&src, opts).as_ref(),
            Ok(&baseline),
            "{name}"
        );
    }

    // A duplicate within the same entity is caught as well.
    let same = box_msh(&[tri_block(5, corner_tags(TOP[1]))]);
    assert_eq!(
        read_msh_str_with_boundary(&same, opts),
        Err(MshError::RepeatedBoundaryFace {
            element: 50,
            first: 21
        })
    );

    // Quadrangles cannot be linear tet faces: rejected here, skipped by the mesh reader.
    let quad = box_msh(&[(
        2,
        9,
        3,
        vec![format!(
            "50 {} {} {} {}",
            TAGS[0], TAGS[1], TAGS[3], TAGS[2]
        )],
    )]);
    assert_eq!(
        read_msh_str_with_boundary(&quad, opts),
        Err(MshError::UnsupportedBoundaryElement { element_type: 3 })
    );
    assert_eq!(read_msh_str_with(&quad, opts).as_ref(), Ok(&baseline));

    // A truncated triangle block (header says 2, one element follows) is a syntax error.
    let full = box_msh(&[tri_block(9, corner_tags([1, 3, 7]))]);
    let truncated = full.replacen("2 9 2 1\n", "2 9 2 2\n", 1);
    assert_ne!(truncated, full);
    assert!(matches!(
        read_msh_str_with_boundary(&truncated, opts),
        Err(MshError::Syntax { .. })
    ));
    assert!(matches!(
        read_msh_str_with(&truncated, opts),
        Err(MshError::Syntax { .. })
    ));

    // Format 2.2 carries no entity blocks: the boundary reader needs 4.1.
    let v22 = "$MeshFormat\n2.2 0 8\n$EndMeshFormat\n";
    let src = box_msh(&[]);
    let v22_src = src.replacen("$MeshFormat\n4.1 0 8\n$EndMeshFormat\n", v22, 1);
    assert_eq!(
        read_msh_str_with_boundary(&v22_src, opts),
        Err(MshError::BoundaryRequiresV41("2.2".into()))
    );
}

/// 1-based number of the first line of `src` that equals `line`.
fn line_no(src: &str, line: &str) -> usize {
    src.lines().position(|l| l == line).unwrap() + 1
}

fn syntax(line: usize, message: &'static str) -> MshError {
    MshError::Syntax { line, message }
}

#[test]
fn repeated_sections_are_rejected_instead_of_dropping_their_elements() {
    let opts = MshImportOptions::default();
    let src = box_msh(&[]);
    let baseline = read_msh_str_with(&src, opts).unwrap();
    let [d, e, f] = TOP[1].map(|c| TAGS[c]);
    let moved_line = format!("21 {d} {e} {f}");

    // Triangle 21 moved out of the first section into a second $Elements section. The
    // file still describes all four tagged triangles, so reading only the first section
    // would silently return three.
    let header = "$Elements\n5 12 1 99\n";
    assert!(src.contains(header));
    let mut moved = src
        .replacen(header, "$Elements\n5 11 1 99\n", 1)
        .replacen("2 5 2 2\n", "2 5 2 1\n", 1)
        .replacen(&format!("{moved_line}\n"), "", 1);
    moved.push_str(&format!(
        "$Elements\n1 1 21 21\n2 5 2 1\n{moved_line}\n$EndElements\n"
    ));
    let second = moved.rfind("$Elements").unwrap();
    let second_line = moved[..second].lines().count() + 1;
    assert_eq!(
        read_msh_str_with_boundary(&moved, opts),
        Err(syntax(
            second_line,
            "repeated $Elements section (boundary import reads one)"
        ))
    );
    // The mesh-only readers keep reading the first section; the tets are all there.
    assert_eq!(read_msh_str_with(&moved, opts).as_ref(), Ok(&baseline));
    // Without the second section the same first section imports one top triangle short,
    // which is what the boundary reader must not return.
    let first_only = &moved[..second];
    let short = read_msh_str_with_boundary(first_only, opts).unwrap();
    assert_eq!(short.surface(5).unwrap().triangles.len(), 1);

    // A reversed duplicate of triangle 20 placed in a second section is not skipped either.
    let [a, b, c] = TOP[0].map(|c| TAGS[c]);
    let dup = format!("{src}$Elements\n1 1 50 50\n2 9 2 1\n50 {c} {b} {a}\n$EndElements\n");
    assert_eq!(
        read_msh_str_with_boundary(&dup, opts),
        Err(syntax(
            src.lines().count() + 1,
            "repeated $Elements section (boundary import reads one)"
        ))
    );
    assert_eq!(read_msh_str_with(&dup, opts).as_ref(), Ok(&baseline));

    // A second $Nodes section (here moving nothing) is rejected the same way.
    let nodes = format!("{src}$Nodes\n0 0 0 0\n$EndNodes\n");
    assert_eq!(
        read_msh_str_with_boundary(&nodes, opts),
        Err(syntax(
            src.lines().count() + 1,
            "repeated $Nodes section (boundary import reads one)"
        ))
    );
}

#[test]
fn block_dimension_must_match_element_type_in_boundary_mode() {
    let opts = MshImportOptions::default();
    let src = box_msh(&[]);
    let baseline = read_msh_str_with(&src, opts).unwrap();
    let mismatch = "element block dimension does not match its element type";
    for (name, block, relabelled) in [
        // Without the check this block of two top triangles was skipped as a "line" block.
        ("triangles labelled 1D", "2 5 2 2", "1 5 2 2"),
        ("triangles labelled 0D", "2 5 2 2", "0 5 2 2"),
        ("tets labelled 2D", "3 1 4 6", "2 1 4 6"),
        ("point labelled 1D", "0 3 15 1", "1 3 15 1"),
        ("line labelled 2D", "1 2 1 1", "2 2 1 1"),
        ("triangles labelled 4D", "2 5 2 2", "4 5 2 2"),
    ] {
        let bad = src.replacen(&format!("{block}\n"), &format!("{relabelled}\n"), 1);
        assert_ne!(bad, src, "{name}");
        assert_eq!(
            read_msh_str_with_boundary(&bad, opts),
            Err(syntax(line_no(&bad, relabelled), mismatch)),
            "{name}"
        );
        // Mesh-only behavior is unchanged.
        assert_eq!(
            read_msh_str_with(&bad, opts).as_ref(),
            Ok(&baseline),
            "{name}"
        );
    }
}

#[test]
fn surface_entity_tags_must_be_positive_in_boundary_mode() {
    let opts = MshImportOptions::default();
    let src = box_msh(&[]);
    let baseline = read_msh_str_with(&src, opts).unwrap();
    for relabelled in ["2 0 2 2", "2 -5 2 2"] {
        let bad = src.replacen("2 5 2 2\n", &format!("{relabelled}\n"), 1);
        assert_eq!(
            read_msh_str_with_boundary(&bad, opts),
            Err(syntax(
                line_no(&bad, relabelled),
                "surface entity tag must be positive"
            )),
            "{relabelled}"
        );
        assert_eq!(read_msh_str_with(&bad, opts).as_ref(), Ok(&baseline));
    }
}

#[test]
fn huge_counts_fail_as_syntax_errors_without_large_allocations() {
    let opts = MshImportOptions::default();
    let src = box_msh(&[]);
    let huge = u64::MAX.to_string();
    let end_elements = line_no(&src, "$EndElements");
    let end_nodes = line_no(&src, "$EndNodes");
    let cases = [
        (
            "element block count",
            "5 12 1 99".to_owned(),
            format!("{huge} 12 1 99"),
            syntax(end_elements - 1, "invalid element entity dimension"),
        ),
        (
            "element total",
            "5 12 1 99".to_owned(),
            format!("5 {huge} 1 99"),
            syntax(end_elements - 1, "element count does not match header"),
        ),
        (
            "triangle block size",
            "2 5 2 2".to_owned(),
            format!("2 5 2 {huge}"),
            syntax(end_elements - 1, "invalid element node tag"),
        ),
        (
            "element block size beyond u64",
            "2 5 2 2".to_owned(),
            format!("2 5 2 {huge}0"),
            syntax(line_no(&src, "2 5 2 2"), "invalid element block size"),
        ),
        (
            "node total",
            "1 9 13 999".to_owned(),
            format!("1 {huge} 13 999"),
            syntax(end_nodes - 1, "node count does not match header"),
        ),
        (
            "node block size",
            "3 1 0 9".to_owned(),
            format!("3 1 0 {huge}"),
            syntax(line_no(&src, "3 1 0 9") + 10, "invalid node tag"),
        ),
    ];
    for (name, line, replacement, err) in cases {
        let bad = src.replacen(&format!("\n{line}\n"), &format!("\n{replacement}\n"), 1);
        assert_ne!(bad, src, "{name}");
        assert_eq!(
            read_msh_str_with_boundary(&bad, opts),
            Err(err.clone()),
            "{name}"
        );
        assert_eq!(read_msh_str_with(&bad, opts), Err(err), "{name}");
    }
}

// Uniform pressure (`pressure_traction_faces`) on the imported box: normals come from the
// owning tet, so the load does not depend on the file winding of the surface triangles.
const PRESSURE: f64 = 3.0e5;

/// The box text with the listed top triangles (indices into `TOP`) written in reverse order.
fn box_msh_with_reversed_top(reversed: &[usize]) -> String {
    let mut src = box_msh(&[]);
    for &i in reversed {
        let [a, b, c] = TOP[i].map(|n| TAGS[n]);
        let e = 20 + i;
        let line = format!("\n{e} {a} {b} {c}\n");
        assert_eq!(src.matches(&line).count(), 1);
        src = src.replacen(&line, &format!("\n{e} {c} {b} {a}\n"), 1);
    }
    src
}

/// Clamps entity 7 and solves with `tractions`.
fn solve_box(imported: &MshBoundaryImport, tractions: &[TractionFace]) -> fem::TetElasticSolution {
    let dirichlet: Vec<(usize, f64)> = imported
        .surface(7)
        .unwrap()
        .nodes
        .iter()
        .flat_map(|&n| (0..3).map(move |axis| (3 * n + axis, 0.0)))
        .collect();
    let problem = TetElasticProblem {
        mesh: &imported.mesh,
        materials: &[STEEL],
        element_material: &[0; 6],
        dirichlet: &dirichlet,
        nodal_forces: &[],
        tractions,
        thermal: None,
    };
    solve_tet3d_elasticity_general(&problem, &config()).unwrap()
}

fn max_abs_diff(a: &[f64], b: &[f64]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f64::max)
}

#[test]
fn pressure_on_imported_top_pushes_down_with_exact_resultant() {
    let imported = read_msh_str_with_boundary(&box_msh(&[]), MshImportOptions::default()).unwrap();
    let mesh = &imported.mesh;
    let top = imported.surface(5).unwrap();
    let tractions = pressure_traction_faces(mesh, &top.triangles, PRESSURE).unwrap();
    assert_eq!(tractions.len(), 2);
    for (tf, &nodes) in tractions.iter().zip(&top.triangles) {
        assert_eq!(tf.nodes, nodes, "caller node order is kept");
        assert_eq!(tf.traction_pa, Vec3::new(0.0, 0.0, -PRESSURE));
    }
    let sol = solve_box(&imported, &tractions);
    let total = PRESSURE * BOX[0] * BOX[1];
    assert_eq!(total, 600_000.0);
    assert!(
        rel(sol.applied_force.z, -total) < 1e-12,
        "{:?}",
        sol.applied_force
    );
    assert!(sol.applied_force.x.abs() < 1e-12 * total);
    assert!(sol.applied_force.y.abs() < 1e-12 * total);
    assert!(
        rel(sol.reaction_force.z, total) < 1e-9,
        "{:?}",
        sol.reaction_force
    );
    assert!(
        sol.relative_force_residual < 1e-9,
        "{:e}",
        sol.relative_force_residual
    );
    assert!(
        sol.relative_moment_residual < 1e-9,
        "{:e}",
        sol.relative_moment_residual
    );
    for c in 4..8 {
        let n = node_of(mesh, c);
        assert!(
            sol.displacement(n).z < 0.0,
            "top corner {c}: {:?}",
            sol.displacement(n)
        );
    }
}

#[test]
fn pressure_ignores_file_winding_and_matches_explicit_downward_traction() {
    let baseline = read_msh_str_with_boundary(&box_msh(&[]), MshImportOptions::default()).unwrap();
    let explicit: Vec<TractionFace> = baseline
        .surface(5)
        .unwrap()
        .triangles
        .iter()
        .map(|&nodes| TractionFace {
            nodes,
            traction_pa: Vec3::new(0.0, 0.0, -PRESSURE),
        })
        .collect();
    let reference = solve_box(&baseline, &explicit);
    let u_scale = reference
        .displacements
        .iter()
        .fold(0.0_f64, |m, u| m.max(u.abs()));
    let s_scale = reference
        .element_stress_pa
        .iter()
        .flatten()
        .fold(0.0_f64, |m, s| m.max(s.abs()));
    assert!(u_scale > 0.0 && s_scale > 0.0);

    for reversed in [&[0][..], &[1][..], &[0, 1][..]] {
        let imported = read_msh_str_with_boundary(
            &box_msh_with_reversed_top(reversed),
            MshImportOptions::default(),
        )
        .unwrap();
        assert_eq!(imported.mesh, baseline.mesh);
        let mesh = &imported.mesh;
        let top = imported.surface(5).unwrap();
        for (i, (&t, &b)) in top
            .triangles
            .iter()
            .zip(&baseline.surface(5).unwrap().triangles)
            .enumerate()
        {
            if reversed.contains(&i) {
                assert_eq!(t, [b[2], b[1], b[0]], "{reversed:?}: file winding reversed");
                // A normal from file node order now points out of the body (+Z), which a
                // naive `p * normal` would turn into tension on this triangle.
                let [p0, p1, p2] = t.map(|n| mesh.nodes[n]);
                assert!((p1 - p0).cross(p2 - p0).z > 0.0);
            } else {
                assert_eq!(t, b);
            }
        }
        let tractions = pressure_traction_faces(mesh, &top.triangles, PRESSURE).unwrap();
        for tf in &tractions {
            assert_eq!(
                tf.traction_pa,
                Vec3::new(0.0, 0.0, -PRESSURE),
                "{reversed:?}"
            );
        }
        let sol = solve_box(&imported, &tractions);
        let du = max_abs_diff(&sol.displacements, &reference.displacements);
        assert!(
            du <= 1e-12 * u_scale,
            "{reversed:?}: displacement diff {du:e}"
        );
        assert_eq!(
            sol.element_stress_pa.len(),
            reference.element_stress_pa.len()
        );
        for (s, r) in sol
            .element_stress_pa
            .iter()
            .zip(&reference.element_stress_pa)
        {
            let ds = max_abs_diff(s, r);
            assert!(ds <= 1e-12 * s_scale, "{reversed:?}: stress diff {ds:e}");
        }
        assert!(rel(sol.applied_force.z, -PRESSURE * BOX[0] * BOX[1]) < 1e-12);
        assert!(rel(sol.reaction_force.z, PRESSURE * BOX[0] * BOX[1]) < 1e-9);
        assert!(sol.relative_force_residual < 1e-9);
        assert!(sol.relative_moment_residual < 1e-9);
    }
}

fn unit_tet() -> TetMesh {
    TetMesh::from_validated(
        vec![
            Vec3::ZERO,
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ],
        vec![[0, 1, 2, 3]],
    )
    .unwrap()
}

#[test]
fn pressure_on_unit_tet_sloped_face_has_resultant_minus_half_p_ones() {
    let mesh = unit_tet();
    let p = 1.0e6;
    let expected = Vec3::new(1.0, 1.0, 1.0) * (-p / 2.0);
    for sloped in [[1, 2, 3], [3, 2, 1], [2, 1, 3]] {
        let tf = pressure_traction_faces(&mesh, &[sloped], p).unwrap();
        let resultant = tf[0].traction_pa * tri_area(&mesh, sloped);
        assert!(
            (resultant - expected).length() < 1e-12 * expected.length(),
            "{sloped:?}: {resultant:?}"
        );
    }
    // Axis-aligned faces push along +axis (into the body), and the closed surface carries
    // no net force.
    let faces = [[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]];
    let tfs = pressure_traction_faces(&mesh, &faces, p).unwrap();
    assert_eq!(tfs[0].traction_pa, Vec3::new(0.0, 0.0, p));
    assert_eq!(tfs[1].traction_pa, Vec3::new(0.0, p, 0.0));
    assert_eq!(tfs[2].traction_pa, Vec3::new(p, 0.0, 0.0));
    let net: Vec3 = tfs
        .iter()
        .map(|tf| tf.traction_pa * tri_area(&mesh, tf.nodes))
        .fold(Vec3::ZERO, |a, b| a + b);
    assert!(net.length() < 1e-12 * p, "{net:?}");
    // Through the solver: the sloped face's consistent loads sum to the same resultant.
    let tf = pressure_traction_faces(&mesh, &[[1, 2, 3]], p).unwrap();
    // Statically determinate 3-2-1 support: node 0 in x, y, z; node 1 in y, z; node 2 in z.
    let dirichlet: Vec<(usize, f64)> = [0, 1, 2, 4, 5, 8].map(|dof| (dof, 0.0)).to_vec();
    let problem = TetElasticProblem {
        mesh: &mesh,
        materials: &[STEEL],
        element_material: &[0],
        dirichlet: &dirichlet,
        nodal_forces: &[],
        tractions: &tf,
        thermal: None,
    };
    let sol = solve_tet3d_elasticity_general(&problem, &config()).unwrap();
    assert!((sol.applied_force - expected).length() < 1e-12 * expected.length());
    assert!(sol.relative_force_residual < 1e-9);
}

#[test]
fn pressure_rejects_invalid_faces_and_loads() {
    let imported = read_msh_str_with_boundary(&box_msh(&[]), MshImportOptions::default()).unwrap();
    let mesh = &imported.mesh;
    let tri = |t: [usize; 3]| t.map(|c| node_of(mesh, c));
    let top0 = tri(TOP[0]);
    let top1 = tri(TOP[1]);
    let [a, b, c] = top0;

    let cases: Vec<(&str, Vec<[usize; 3]>, f64, PressureLoadError)> = vec![
        (
            "interior face",
            vec![top0, tri([0, 3, 7])],
            PRESSURE,
            PressureLoadError::InvalidOwnership { face: 1, owners: 2 },
        ),
        (
            "not a tet face",
            vec![tri([1, 2, 4])],
            PRESSURE,
            PressureLoadError::InvalidOwnership { face: 0, owners: 0 },
        ),
        (
            "duplicate with reversed winding",
            vec![top0, top1, [c, b, a]],
            PRESSURE,
            PressureLoadError::DuplicateFace { face: 2, first: 0 },
        ),
        (
            "duplicate rotated",
            vec![top0, [b, c, a]],
            PRESSURE,
            PressureLoadError::DuplicateFace { face: 1, first: 0 },
        ),
        (
            "invalid index",
            vec![top0, [a, b, mesh.nodes.len()]],
            PRESSURE,
            PressureLoadError::IndexOutOfRange {
                face: 1,
                node: mesh.nodes.len(),
            },
        ),
        (
            "repeated node",
            vec![[a, a, b]],
            PRESSURE,
            PressureLoadError::DegenerateFace { face: 0 },
        ),
        (
            "NaN pressure",
            vec![top0],
            f64::NAN,
            PressureLoadError::NonFinitePressure,
        ),
        (
            "+inf pressure",
            vec![top0],
            f64::INFINITY,
            PressureLoadError::NonFinitePressure,
        ),
        (
            "-inf pressure",
            vec![top0],
            f64::NEG_INFINITY,
            PressureLoadError::NonFinitePressure,
        ),
    ];
    for (name, faces, p, err) in cases {
        assert_eq!(pressure_traction_faces(mesh, &faces, p), Err(err), "{name}");
    }

    // Finite coordinates and pressure, but the area or the resultant (pressure times area)
    // is not representable.
    let scaled = |k: f64| {
        TetMesh::from_validated(
            unit_tet().nodes.iter().map(|&p| p * k).collect(),
            vec![[0, 1, 2, 3]],
        )
        .unwrap()
    };
    let huge = scaled(1e78);
    assert_eq!(
        pressure_traction_faces(&huge, &[[1, 2, 3]], 1.0),
        Err(PressureLoadError::DegenerateFace { face: 0 }),
        "area overflows"
    );
    let big = scaled(1e70);
    assert_eq!(
        pressure_traction_faces(&big, &[[1, 2, 3]], 1e200),
        Err(PressureLoadError::NonFiniteLoad { face: 0 }),
        "resultant overflows"
    );
    let ok = pressure_traction_faces(&big, &[[1, 2, 3]], 1e100).unwrap();
    assert!((ok[0].traction_pa.length() - 1e100).abs() < 1e-12 * 1e100);

    // An unvalidated mesh with an inverted tet is reported, not loaded.
    let mut inverted = mesh.clone();
    inverted.tets[0].swap(2, 3);
    assert!(matches!(
        pressure_traction_faces(&inverted, &[top0], PRESSURE),
        Err(PressureLoadError::Mesh(fem::MeshError::InvertedTet {
            tet: 0,
            ..
        }))
    ));

    // No faces: no loads; suction is a negative pressure and pulls outward.
    assert_eq!(pressure_traction_faces(mesh, &[], PRESSURE), Ok(vec![]));
    let suction = pressure_traction_faces(mesh, &[top0], -PRESSURE).unwrap();
    assert_eq!(suction[0].traction_pa, Vec3::new(0.0, 0.0, PRESSURE));
}
