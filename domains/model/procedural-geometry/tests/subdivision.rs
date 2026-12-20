use std::collections::BTreeMap;

use procedural_geometry::subdivision::{
    BoundaryRule, MAX_OUTPUT_FACES, PolyMesh, SubdivError, catmull_clark, loop_subdivide,
};

// ---------------------------------------------------------------- fixtures

fn cube() -> PolyMesh {
    let mut positions = Vec::new();
    for i in 0..8u32 {
        let c = |bit: u32| if i & bit != 0 { 1.0 } else { -1.0 };
        positions.push([c(1), c(2), c(4)]);
    }
    let faces = vec![
        vec![0, 2, 3, 1],
        vec![4, 5, 7, 6],
        vec![0, 1, 5, 4],
        vec![2, 6, 7, 3],
        vec![0, 4, 6, 2],
        vec![1, 3, 7, 5],
    ];
    PolyMesh::new(positions, faces)
}

fn torus(m: u32, n: u32) -> PolyMesh {
    let (big_r, small_r) = (3.0f64, 1.0f64);
    let mut positions = Vec::new();
    for i in 0..m {
        let u = f64::from(i) / f64::from(m) * std::f64::consts::TAU;
        for j in 0..n {
            let v = f64::from(j) / f64::from(n) * std::f64::consts::TAU;
            let rad = big_r + small_r * v.cos();
            positions.push([rad * u.cos(), rad * u.sin(), small_r * v.sin()]);
        }
    }
    let id = |i: u32, j: u32| (i % m) * n + (j % n);
    let mut faces = Vec::new();
    for i in 0..m {
        for j in 0..n {
            faces.push(vec![id(i, j), id(i + 1, j), id(i + 1, j + 1), id(i, j + 1)]);
        }
    }
    PolyMesh::new(positions, faces)
}

fn triangulate(mesh: &PolyMesh) -> PolyMesh {
    let mut faces = Vec::new();
    for f in &mesh.faces {
        for i in 1..f.len() - 1 {
            faces.push(vec![f[0], f[i], f[i + 1]]);
        }
    }
    PolyMesh::new(mesh.positions.clone(), faces)
}

/// Grid of `n x n` quads on the tilted plane z = 0.3x + 0.2y.
fn plane_grid(n: u32) -> PolyMesh {
    let mut positions = Vec::new();
    for j in 0..=n {
        for i in 0..=n {
            let (x, y) = (f64::from(i), f64::from(j));
            positions.push([x, y, 0.3 * x + 0.2 * y]);
        }
    }
    let id = |i: u32, j: u32| j * (n + 1) + i;
    let mut faces = Vec::new();
    for j in 0..n {
        for i in 0..n {
            faces.push(vec![id(i, j), id(i + 1, j), id(i + 1, j + 1), id(i, j + 1)]);
        }
    }
    PolyMesh::new(positions, faces)
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

/// Builds a closed convex triangle mesh from points on a sphere: every triple of points at
/// mutual distance `edge` becomes a face, wound so its normal points away from the origin.
fn convex_hull_tris(positions: Vec<[f64; 3]>, edge: f64) -> PolyMesh {
    let n = positions.len() as u32;
    let close = |a: u32, b: u32| {
        (norm(sub(positions[a as usize], positions[b as usize])) - edge).abs() < 1e-9
    };
    let mut faces = Vec::new();
    for a in 0..n {
        for b in a + 1..n {
            for c in b + 1..n {
                if close(a, b) && close(b, c) && close(a, c) {
                    let (pa, pb, pc) = (
                        positions[a as usize],
                        positions[b as usize],
                        positions[c as usize],
                    );
                    let normal = cross(sub(pb, pa), sub(pc, pa));
                    if dot(normal, pa) > 0.0 {
                        faces.push(vec![a, b, c]);
                    } else {
                        faces.push(vec![a, c, b]);
                    }
                }
            }
        }
    }
    PolyMesh::new(positions, faces)
}

fn tetrahedron() -> PolyMesh {
    let p = vec![
        [1.0, 1.0, 1.0],
        [1.0, -1.0, -1.0],
        [-1.0, 1.0, -1.0],
        [-1.0, -1.0, 1.0],
    ];
    convex_hull_tris(p, 8.0f64.sqrt())
}

/// Regular icosahedron with unit circumradius.
fn icosahedron() -> PolyMesh {
    let phi = (1.0 + 5.0f64.sqrt()) / 2.0;
    let mut p = Vec::new();
    for s1 in [-1.0, 1.0] {
        for s2 in [-1.0, 1.0] {
            p.push([0.0, s1, s2 * phi]);
            p.push([s1, s2 * phi, 0.0]);
            p.push([s2 * phi, 0.0, s1]);
        }
    }
    let r = (1.0 + phi * phi).sqrt();
    let p: Vec<[f64; 3]> = p
        .into_iter()
        .map(|v| [v[0] / r, v[1] / r, v[2] / r])
        .collect();
    convex_hull_tris(p, 2.0 / r)
}

fn quad() -> PolyMesh {
    PolyMesh::new(
        vec![
            [0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [2.0, 2.0, 0.0],
            [0.0, 2.0, 0.0],
        ],
        vec![vec![0, 1, 2, 3]],
    )
}

/// Directed edge counts of every face loop.
fn directed_edges(mesh: &PolyMesh) -> BTreeMap<(u32, u32), u32> {
    let mut out = BTreeMap::new();
    for f in &mesh.faces {
        for i in 0..f.len() {
            *out.entry((f[i], f[(i + 1) % f.len()])).or_insert(0) += 1;
        }
    }
    out
}

/// Asserts every directed edge is used once and, for closed meshes, has its reverse.
fn assert_consistent_winding(mesh: &PolyMesh, closed: bool) {
    let edges = directed_edges(mesh);
    for (&(a, b), &count) in &edges {
        assert_eq!(count, 1, "directed edge ({a}, {b}) used {count} times");
        if closed {
            assert!(
                edges.contains_key(&(b, a)),
                "edge ({a}, {b}) has no reverse twin"
            );
        }
    }
}

/// Signed volume of a closed mesh via fan triangulation; positive for outward winding.
fn signed_volume(mesh: &PolyMesh) -> f64 {
    let mut vol = 0.0;
    for f in &mesh.faces {
        let p0 = mesh.positions[f[0] as usize];
        for i in 1..f.len() - 1 {
            let p1 = mesh.positions[f[i] as usize];
            let p2 = mesh.positions[f[i + 1] as usize];
            vol += dot(p0, cross(p1, p2)) / 6.0;
        }
    }
    vol
}

fn bits(mesh: &PolyMesh) -> Vec<u64> {
    mesh.positions
        .iter()
        .flat_map(|p| p.iter().map(|c| c.to_bits()))
        .collect()
}

fn assert_close(a: [f64; 3], b: [f64; 3], tol: f64) {
    assert!(norm(sub(a, b)) <= tol, "{a:?} != {b:?} (tol {tol})");
}

// ---------------------------------------------------------------- Catmull-Clark

#[test]
fn cc_cube_level1_counts_and_all_quads() {
    let out = catmull_clark(&cube(), 1, BoundaryRule::Smooth).unwrap();
    assert_eq!(out.positions.len(), 26);
    assert_eq!(out.faces.len(), 24);
    assert!(out.faces.iter().all(|f| f.len() == 4));
    out.validate().unwrap();
}

#[test]
fn cc_cube_level1_known_positions_and_vertex_order() {
    let out = catmull_clark(&cube(), 1, BoundaryRule::Smooth).unwrap();
    // Original vertex 7 = (1,1,1): (Q + 2R + 0P) / 3 with Q = 1/3, R = 2/3 per axis.
    assert_close(out.positions[7], [5.0 / 9.0; 3], 1e-15);
    // First edge point (index 8) belongs to key (0, 1), adjacent to faces -z and -y.
    assert_close(out.positions[8], [0.0, -0.75, -0.75], 1e-15);
    // Face points follow the 12 edge points in face order: face 0 is -z, face 5 is +x.
    assert_close(out.positions[20], [0.0, 0.0, -1.0], 0.0);
    assert_close(out.positions[25], [1.0, 0.0, 0.0], 0.0);
}

#[test]
fn cc_counts_follow_v_plus_e_plus_f_and_face_valence_sum() {
    // Mixed mesh: a pentagon fan cap closed by triangles (a pentagonal pyramid).
    let mut positions: Vec<[f64; 3]> = (0..5)
        .map(|i| {
            let a = f64::from(i) * std::f64::consts::TAU / 5.0;
            [a.cos(), a.sin(), 0.0]
        })
        .collect();
    positions.push([0.0, 0.0, 1.0]);
    let mut faces = vec![vec![4, 3, 2, 1, 0]];
    for i in 0..5u32 {
        faces.push(vec![i, (i + 1) % 5, 5]);
    }
    let mesh = PolyMesh::new(positions, faces);
    let (v, e, f) = (
        mesh.positions.len(),
        mesh.edge_count().unwrap(),
        mesh.faces.len(),
    );
    let corners: usize = mesh.faces.iter().map(Vec::len).sum();
    let out = catmull_clark(&mesh, 1, BoundaryRule::Smooth).unwrap();
    assert_eq!(out.positions.len(), v + e + f);
    assert_eq!(out.faces.len(), corners);

    let out2 = catmull_clark(&cube(), 2, BoundaryRule::Smooth).unwrap();
    assert_eq!(out2.positions.len(), 26 + 48 + 24);
    assert_eq!(out2.faces.len(), 96);
}

#[test]
fn cc_preserves_euler_characteristic_on_cube() {
    let mut mesh = cube();
    assert_eq!(mesh.euler_characteristic().unwrap(), 2);
    for _ in 0..3 {
        mesh = catmull_clark(&mesh, 1, BoundaryRule::Smooth).unwrap();
        assert_eq!(mesh.euler_characteristic().unwrap(), 2);
    }
    let direct = catmull_clark(&cube(), 3, BoundaryRule::Smooth).unwrap();
    assert_eq!(bits(&direct), bits(&mesh));
}

#[test]
fn cc_preserves_euler_characteristic_on_torus() {
    let mesh = torus(6, 4);
    assert_eq!(mesh.euler_characteristic().unwrap(), 0);
    for levels in 1..=3 {
        let out = catmull_clark(&mesh, levels, BoundaryRule::Smooth).unwrap();
        assert_eq!(out.euler_characteristic().unwrap(), 0, "level {levels}");
    }
}

#[test]
fn cc_cube_converges_toward_sphere() {
    // Control cube radii span [1, sqrt(3)]; the limit surface is sphere-like with all
    // radii in roughly [0.84, 0.87]. Bounds per level, checked after 1..=4 levels.
    let bounds = [(0.96, 1.07), (0.87, 0.92), (0.845, 0.88), (0.84, 0.87)];
    for (levels, (lo, hi)) in (1..=4).zip(bounds) {
        let out = catmull_clark(&cube(), levels, BoundaryRule::Smooth).unwrap();
        let radii: Vec<f64> = out.positions.iter().map(|&p| norm(p)).collect();
        let min = radii.iter().copied().fold(f64::INFINITY, f64::min);
        let max = radii.iter().copied().fold(0.0, f64::max);
        assert!(
            min > lo && max < hi,
            "level {levels}: radii [{min}, {max}] outside [{lo}, {hi}]"
        );
        if levels >= 2 {
            assert!(
                max - min < 0.035,
                "level {levels}: radius spread {}",
                max - min
            );
        }
    }
}

#[test]
fn cc_closed_meshes_keep_consistent_outward_winding() {
    for mesh in [cube(), torus(5, 3)] {
        let out = catmull_clark(&mesh, 2, BoundaryRule::Smooth).unwrap();
        assert_consistent_winding(&out, true);
    }
    let cube_out = catmull_clark(&cube(), 2, BoundaryRule::Smooth).unwrap();
    assert!(signed_volume(&cube_out) > 0.0);
}

#[test]
fn cc_flat_plane_stays_planar() {
    for rule in [BoundaryRule::Smooth, BoundaryRule::Crease] {
        let out = catmull_clark(&plane_grid(3), 3, rule).unwrap();
        for p in &out.positions {
            let residual = p[2] - (0.3 * p[0] + 0.2 * p[1]);
            assert!(
                residual.abs() < 1e-12,
                "{rule:?}: {p:?} off plane by {residual}"
            );
        }
        assert_consistent_winding(&out, false);
    }
}

#[test]
fn cc_crease_keeps_single_quad_corners() {
    let input = quad();
    let out = catmull_clark(&input, 2, BoundaryRule::Crease).unwrap();
    for (i, corner) in input.positions.iter().enumerate() {
        assert_eq!(out.positions[i], *corner, "corner {i} moved");
    }
    // Level 1: edge points are midpoints, then the face centre.
    let one = catmull_clark(&input, 1, BoundaryRule::Crease).unwrap();
    assert_eq!(one.positions.len(), 9);
    assert_eq!(one.positions[8], [1.0, 1.0, 0.0]);
    assert!(one.positions[4..8].contains(&[1.0, 0.0, 0.0]));
}

#[test]
fn cc_smooth_moves_single_quad_corners_by_boundary_rule() {
    let out = catmull_clark(&quad(), 1, BoundaryRule::Smooth).unwrap();
    // Corner (0,0): 6/8 * (0,0) + 1/8 * ((2,0) + (0,2)).
    assert_eq!(out.positions[0], [0.25, 0.25, 0.0]);
    assert_eq!(out.positions[2], [1.75, 1.75, 0.0]);
}

#[test]
fn cc_open_boundary_interior_vertex_uses_standard_rule() {
    // 2x2 grid: the centre vertex (index 4) is interior with valence 4 on a flat plane,
    // so it must stay put; edge vertices follow the 1/8-6/8-1/8 rule along the border.
    let mut mesh = plane_grid(2);
    for p in &mut mesh.positions {
        p[2] = 0.0;
    }
    let out = catmull_clark(&mesh, 1, BoundaryRule::Smooth).unwrap();
    assert_close(out.positions[4], [1.0, 1.0, 0.0], 1e-15);
    // Border vertex 1 = (1,0) with boundary neighbours (0,0) and (2,0).
    assert_close(out.positions[1], [1.0, 0.0, 0.0], 1e-15);
}

#[test]
fn cc_keeps_isolated_vertices() {
    let mut mesh = quad();
    mesh.positions.push([9.0, 9.0, 9.0]);
    let out = catmull_clark(&mesh, 1, BoundaryRule::Smooth).unwrap();
    assert_eq!(out.positions[4], [9.0, 9.0, 9.0]);
    assert_eq!(out.positions.len(), 5 + 4 + 1);
}

// ---------------------------------------------------------------- Loop

#[test]
fn loop_tetrahedron_counts() {
    let tet = tetrahedron();
    assert_eq!(tet.faces.len(), 4);
    let out = loop_subdivide(&tet, 1).unwrap();
    assert_eq!(out.positions.len(), 10);
    assert_eq!(out.faces.len(), 16);
    assert!(out.faces.iter().all(|f| f.len() == 3));
    let out2 = loop_subdivide(&tet, 2).unwrap();
    assert_eq!(out2.positions.len(), 10 + 24);
    assert_eq!(out2.faces.len(), 64);
}

#[test]
fn loop_icosahedron_known_vertex_position() {
    let ico = icosahedron();
    assert_eq!(ico.faces.len(), 20);
    let out = loop_subdivide(&ico, 1).unwrap();
    // Valence 5: beta = 3/40, and the neighbour sum of a unit-circumradius icosahedron
    // vertex is sqrt(5) * v, so v' = (5/8 + 3 sqrt(5) / 40) v.
    let k = 5.0 / 8.0 + 3.0 * 5.0f64.sqrt() / 40.0;
    for (orig, new) in ico.positions.iter().zip(&out.positions) {
        assert_close(*new, [orig[0] * k, orig[1] * k, orig[2] * k], 1e-14);
    }
    assert_eq!(out.euler_characteristic().unwrap(), 2);
}

#[test]
fn loop_interior_edge_point_uses_three_eighths_rule() {
    let tet = tetrahedron();
    let out = loop_subdivide(&tet, 1).unwrap();
    // Edge (0,1) is the first key; opposite vertices are 2 and 3.
    let p = &tet.positions;
    let expected: Vec<f64> = (0..3)
        .map(|i| 0.375 * (p[0][i] + p[1][i]) + 0.125 * (p[2][i] + p[3][i]))
        .collect();
    assert_close(
        out.positions[4],
        [expected[0], expected[1], expected[2]],
        1e-15,
    );
}

#[test]
fn loop_open_triangle_pins_boundary_midpoints() {
    let tri = PolyMesh::new(
        vec![[0.0, 0.0, 0.0], [4.0, 0.0, 0.0], [0.0, 4.0, 2.0]],
        vec![vec![0, 1, 2]],
    );
    let out = loop_subdivide(&tri, 1).unwrap();
    // Edge keys in order: (0,1), (0,2), (1,2).
    assert_eq!(out.positions[3], [2.0, 0.0, 0.0]);
    assert_eq!(out.positions[4], [0.0, 2.0, 1.0]);
    assert_eq!(out.positions[5], [2.0, 2.0, 1.0]);
    // Boundary vertices: 6/8 P + 1/8 (a + b).
    assert_eq!(out.positions[0], [0.5, 0.5, 0.25]);
    assert_eq!(
        out.faces,
        vec![vec![0, 3, 4], vec![3, 1, 5], vec![4, 5, 2], vec![3, 5, 4]],
        "fixed 4-way split winding"
    );
}

#[test]
fn loop_flat_plane_stays_planar() {
    let out = loop_subdivide(&triangulate(&plane_grid(3)), 3).unwrap();
    for p in &out.positions {
        let residual = p[2] - (0.3 * p[0] + 0.2 * p[1]);
        assert!(residual.abs() < 1e-12, "{p:?} off plane by {residual}");
    }
    assert_consistent_winding(&out, false);
}

#[test]
fn loop_preserves_euler_and_winding_on_closed_meshes() {
    for (mesh, chi) in [
        (icosahedron(), 2),
        (triangulate(&torus(6, 4)), 0),
        (tetrahedron(), 2),
    ] {
        assert_eq!(mesh.euler_characteristic().unwrap(), chi);
        let mut cur = mesh.clone();
        for _ in 0..3 {
            cur = loop_subdivide(&cur, 1).unwrap();
            assert_eq!(cur.euler_characteristic().unwrap(), chi);
            assert_consistent_winding(&cur, true);
        }
        assert_eq!(bits(&loop_subdivide(&mesh, 3).unwrap()), bits(&cur));
    }
    assert!(signed_volume(&loop_subdivide(&icosahedron(), 2).unwrap()) > 0.0);
}

#[test]
fn loop_rejects_quads_with_not_triangles() {
    assert_eq!(
        loop_subdivide(&quad(), 1),
        Err(SubdivError::NotTriangles {
            face: 0,
            valence: 4
        })
    );
    assert_eq!(
        loop_subdivide(&cube(), 0),
        Err(SubdivError::NotTriangles {
            face: 0,
            valence: 4
        })
    );
}

// ---------------------------------------------------------------- shared behaviour

#[test]
fn levels_zero_returns_identity() {
    let c = cube();
    assert_eq!(catmull_clark(&c, 0, BoundaryRule::Smooth).unwrap(), c);
    assert_eq!(catmull_clark(&c, 0, BoundaryRule::Crease).unwrap(), c);
    let ico = icosahedron();
    assert_eq!(loop_subdivide(&ico, 0).unwrap(), ico);
}

#[test]
fn levels_zero_still_validates() {
    let bad = PolyMesh::new(vec![[0.0; 3]; 2], vec![vec![0, 1, 5]]);
    assert!(catmull_clark(&bad, 0, BoundaryRule::Smooth).is_err());
    assert!(loop_subdivide(&bad, 0).is_err());
}

#[test]
fn output_is_bit_identical_across_runs() {
    let a = catmull_clark(&torus(5, 4), 3, BoundaryRule::Smooth).unwrap();
    let b = catmull_clark(&torus(5, 4), 3, BoundaryRule::Smooth).unwrap();
    assert_eq!(bits(&a), bits(&b));
    assert_eq!(a.faces, b.faces);
    let c = loop_subdivide(&icosahedron(), 3).unwrap();
    let d = loop_subdivide(&icosahedron(), 3).unwrap();
    assert_eq!(bits(&c), bits(&d));
    assert_eq!(c.faces, d.faces);
}

#[test]
fn rejects_non_manifold_edge() {
    let positions = vec![
        [0.0; 3],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    let mesh = PolyMesh::new(positions, vec![vec![0, 1, 2], vec![1, 0, 3], vec![0, 1, 4]]);
    let err = Err(SubdivError::NonManifoldEdge { a: 0, b: 1 });
    assert_eq!(mesh.validate(), err.clone());
    assert_eq!(
        catmull_clark(&mesh, 1, BoundaryRule::Smooth).map(|_| ()),
        err.clone()
    );
    assert_eq!(loop_subdivide(&mesh, 1).map(|_| ()), err);
}

#[test]
fn rejects_inconsistent_winding_and_bowtie_vertex() {
    let positions = vec![
        [0.0; 3],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [-1.0, 0.0, 0.0],
    ];
    let flipped = PolyMesh::new(positions.clone(), vec![vec![0, 1, 2], vec![0, 1, 3]]);
    assert_eq!(
        flipped.validate(),
        Err(SubdivError::InconsistentWinding { a: 0, b: 1 })
    );
    let bowtie = PolyMesh::new(positions, vec![vec![0, 1, 2], vec![0, 3, 4]]);
    assert_eq!(
        bowtie.validate(),
        Err(SubdivError::NonManifoldVertex { vertex: 0 })
    );
}

#[test]
fn rejects_out_of_range_index() {
    let mesh = PolyMesh::new(
        vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        vec![vec![0, 1, 3]],
    );
    let expected = Err(SubdivError::IndexOutOfRange {
        face: 0,
        index: 3,
        vertex_count: 3,
    });
    assert_eq!(mesh.validate(), expected);
    assert_eq!(
        catmull_clark(&mesh, 1, BoundaryRule::Crease).map(|_| ()),
        expected
    );
}

#[test]
fn rejects_degenerate_faces() {
    let positions = vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let short = PolyMesh::new(positions.clone(), vec![vec![0, 1]]);
    assert_eq!(
        short.validate(),
        Err(SubdivError::DegenerateFace { face: 0 })
    );
    let repeated = PolyMesh::new(positions.clone(), vec![vec![0, 1, 2], vec![0, 2, 2]]);
    assert_eq!(
        repeated.validate(),
        Err(SubdivError::DegenerateFace { face: 1 })
    );
    let empty_face = PolyMesh::new(positions, vec![vec![]]);
    assert_eq!(
        loop_subdivide(&empty_face, 1),
        Err(SubdivError::DegenerateFace { face: 0 })
    );
}

#[test]
fn rejects_empty_mesh_and_non_finite_positions() {
    assert_eq!(PolyMesh::default().validate(), Err(SubdivError::EmptyMesh));
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut mesh = quad();
        mesh.positions[2][1] = bad;
        assert_eq!(
            catmull_clark(&mesh, 1, BoundaryRule::Smooth),
            Err(SubdivError::NonFinitePosition { vertex: 2 })
        );
    }
}

#[test]
fn rejects_overflowing_values_and_oversized_output() {
    let mut huge = quad();
    huge.positions[1] = [f64::MAX, 0.0, 0.0];
    huge.positions[2] = [f64::MAX, f64::MAX, 0.0];
    assert_eq!(
        catmull_clark(&huge, 1, BoundaryRule::Smooth),
        Err(SubdivError::NumericOverflow { level: 1 })
    );
    assert_eq!(
        catmull_clark(&cube(), u32::MAX, BoundaryRule::Smooth),
        Err(SubdivError::OutputTooLarge { levels: u32::MAX })
    );
    assert_eq!(
        loop_subdivide(&icosahedron(), 20),
        Err(SubdivError::OutputTooLarge { levels: 20 })
    );
    assert!(MAX_OUTPUT_FACES >= 24 * 4usize.pow(5));
    assert!(catmull_clark(&cube(), 6, BoundaryRule::Smooth).is_ok());
}

#[test]
fn errors_render_readable_messages() {
    let err = SubdivError::NotTriangles {
        face: 3,
        valence: 4,
    };
    assert_eq!(
        err.to_string(),
        "face 3 has 4 vertices; Loop subdivision needs triangles"
    );
    let boxed: Box<dyn std::error::Error> = Box::new(SubdivError::EmptyMesh);
    assert_eq!(boxed.to_string(), "mesh has no faces");
}
