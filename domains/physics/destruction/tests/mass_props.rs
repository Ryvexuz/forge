use std::collections::BTreeMap;
use std::f64::consts::PI;

use destruction::mass_props::{
    MAX_DEGENERATE_TRIANGLE_FRACTION, MassError, MassProps, TriMesh, compute, is_closed, merge,
};

// ---------------------------------------------------------------------------
// Deterministic geometry & linear-algebra test helpers
// ---------------------------------------------------------------------------

fn make_box(min: [f64; 3], max: [f64; 3]) -> TriMesh {
    let [x0, y0, z0] = min;
    let [x1, y1, z1] = max;
    let vertices = vec![
        [x0, y0, z0], // 0
        [x1, y0, z0], // 1
        [x1, y1, z0], // 2
        [x0, y1, z0], // 3
        [x0, y0, z1], // 4
        [x1, y0, z1], // 5
        [x1, y1, z1], // 6
        [x0, y1, z1], // 7
    ];
    // Outward-facing CCW triangles (verified via right-hand rule).
    let indices = vec![
        // -Z face (normal 0, 0, -1)
        [0, 3, 2],
        [0, 2, 1],
        // +Z face (normal 0, 0, +1)
        [4, 5, 6],
        [4, 6, 7],
        // -X face (normal -1, 0, 0)
        [0, 4, 7],
        [0, 7, 3],
        // +X face (normal +1, 0, 0)
        [1, 2, 6],
        [1, 6, 5],
        // -Y face (normal 0, -1, 0)
        [0, 1, 5],
        [0, 5, 4],
        // +Y face (normal 0, +1, 0)
        [3, 7, 6],
        [3, 6, 2],
    ];
    TriMesh { vertices, indices }
}

fn make_unit_cube() -> TriMesh {
    make_box([0.0, 0.0, 0.0], [1.0, 1.0, 1.0])
}

fn make_tetrahedron(v0: [f64; 3], v1: [f64; 3], v2: [f64; 3], v3: [f64; 3]) -> TriMesh {
    // Orient outward so det(v1 - v0, v2 - v0, v3 - v0) > 0.
    let e1 = sub3(v1, v0);
    let e2 = sub3(v2, v0);
    let e3 = sub3(v3, v0);
    let det = dot3(e1, cross3(e2, e3));
    let (a, b, c, d) = if det >= 0.0 {
        (v0, v1, v2, v3)
    } else {
        (v0, v2, v1, v3)
    };
    TriMesh {
        vertices: vec![a, b, c, d],
        indices: vec![
            [0, 2, 1], // opposite vertex 3
            [0, 1, 3], // opposite vertex 2
            [1, 2, 3], // opposite vertex 0
            [2, 0, 3], // opposite vertex 1
        ],
    }
}

fn make_icosphere(radius: f64, subdivisions: usize) -> TriMesh {
    let phi = 0.5 * (1.0 + 5.0_f64.sqrt());
    let mut vertices = vec![
        [-1.0, phi, 0.0],
        [1.0, phi, 0.0],
        [-1.0, -phi, 0.0],
        [1.0, -phi, 0.0],
        [0.0, -1.0, phi],
        [0.0, 1.0, phi],
        [0.0, -1.0, -phi],
        [0.0, 1.0, -phi],
        [phi, 0.0, -1.0],
        [phi, 0.0, 1.0],
        [-phi, 0.0, -1.0],
        [-phi, 0.0, 1.0],
    ];
    for v in &mut vertices {
        *v = scale3(normalize3(*v), radius);
    }

    let mut indices: Vec<[u32; 3]> = vec![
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

    for _ in 0..subdivisions {
        let mut midpoints: BTreeMap<(u32, u32), u32> = BTreeMap::new();
        let mut next_indices = Vec::with_capacity(indices.len() * 4);
        let mut midpoint = |u: u32, v: u32, verts: &mut Vec<[f64; 3]>| -> u32 {
            let key = if u < v { (u, v) } else { (v, u) };
            if let Some(&idx) = midpoints.get(&key) {
                return idx;
            }
            let a = verts[u as usize];
            let b = verts[v as usize];
            let mid = scale3(normalize3(add3(a, b)), radius);
            let idx = verts.len() as u32;
            verts.push(mid);
            midpoints.insert(key, idx);
            idx
        };

        for &[a, b, c] in &indices {
            let ab = midpoint(a, b, &mut vertices);
            let bc = midpoint(b, c, &mut vertices);
            let ca = midpoint(c, a, &mut vertices);
            next_indices.push([a, ab, ca]);
            next_indices.push([b, bc, ab]);
            next_indices.push([c, ca, bc]);
            next_indices.push([ab, bc, ca]);
        }
        indices = next_indices;
    }

    TriMesh { vertices, indices }
}

/// Builds a closed non-convex L-shaped prism in the XY plane extruded over `z in [0, 1]`:
/// union of `[0, 2] x [0, 1] x [0, 1]` and `[0, 1] x [1, 2] x [0, 1]` (total volume = 3).
fn make_l_shape() -> TriMesh {
    // 6-vertex L-polygon CCW in XY:
    // 0:(0,0), 1:(2,0), 2:(2,1), 3:(1,1), 4:(1,2), 5:(0,2)
    let poly = [
        [0.0, 0.0],
        [2.0, 0.0],
        [2.0, 1.0],
        [1.0, 1.0],
        [1.0, 2.0],
        [0.0, 2.0],
    ];
    let mut vertices = Vec::with_capacity(12);
    for &[x, y] in &poly {
        vertices.push([x, y, 0.0]);
    }
    for &[x, y] in &poly {
        vertices.push([x, y, 1.0]);
    }

    // Bottom (z=0, normal -Z -> CW in XY): fan from corner 0 using reflex corner 3 carefully:
    // Decompose L into 3 unit squares:
    //   [0,1,3,5]? No: triangles (0,1,2), (0,2,3), (0,3,4), (0,4,5) are all strictly inside the L!
    let mut indices = vec![
        // Bottom cap (z = 0, reversed for -Z outward normal)
        [0, 2, 1],
        [0, 3, 2],
        [0, 4, 3],
        [0, 5, 4],
        // Top cap (z = 1, CCW for +Z outward normal)
        [6, 7, 8],
        [6, 8, 9],
        [6, 9, 10],
        [6, 10, 11],
    ];

    // 6 side quads around the L perimeter (outward normals)
    for i in 0..6u32 {
        let j = (i + 1) % 6;
        let b0 = i;
        let b1 = j;
        let t0 = i + 6;
        let t1 = j + 6;
        indices.push([b0, b1, t1]);
        indices.push([b0, t1, t0]);
    }

    TriMesh { vertices, indices }
}

fn invert_mesh(mesh: &TriMesh) -> TriMesh {
    TriMesh {
        vertices: mesh.vertices.clone(),
        indices: mesh.indices.iter().map(|&[a, b, c]| [a, c, b]).collect(),
    }
}

fn translate_mesh(mesh: &TriMesh, offset: [f64; 3]) -> TriMesh {
    TriMesh {
        vertices: mesh.vertices.iter().map(|&v| add3(v, offset)).collect(),
        indices: mesh.indices.clone(),
    }
}

fn rotate_mesh(mesh: &TriMesh, rot: [[f64; 3]; 3]) -> TriMesh {
    TriMesh {
        vertices: mesh.vertices.iter().map(|&v| mat_vec(rot, v)).collect(),
        indices: mesh.indices.clone(),
    }
}

fn combine_meshes(a: &TriMesh, b: &TriMesh) -> TriMesh {
    let offset = a.vertices.len() as u32;
    let mut vertices = a.vertices.clone();
    vertices.extend_from_slice(&b.vertices);
    let mut indices = a.indices.clone();
    indices.extend(
        b.indices
            .iter()
            .map(|&[i0, i1, i2]| [i0 + offset, i1 + offset, i2 + offset]),
    );
    TriMesh { vertices, indices }
}

fn rotation_zyx(yaw: f64, pitch: f64, roll: f64) -> [[f64; 3]; 3] {
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    let (sr, cr) = roll.sin_cos();
    let rz = [[cy, -sy, 0.0], [sy, cy, 0.0], [0.0, 0.0, 1.0]];
    let ry = [[cp, 0.0, sp], [0.0, 1.0, 0.0], [-sp, 0.0, cp]];
    let rx = [[1.0, 0.0, 0.0], [0.0, cr, -sr], [0.0, sr, cr]];
    mat_mul(mat_mul(rz, ry), rx)
}

fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale3(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize3(a: [f64; 3]) -> [f64; 3] {
    let n = dot3(a, a).sqrt();
    scale3(a, 1.0 / n)
}

fn mat_vec(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [dot3(m[0], v), dot3(m[1], v), dot3(m[2], v)]
}

fn transpose(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    [
        [m[0][0], m[1][0], m[2][0]],
        [m[0][1], m[1][1], m[2][1]],
        [m[0][2], m[1][2], m[2][2]],
    ]
}

fn mat_mul(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    out
}

fn det3(m: [[f64; 3]; 3]) -> f64 {
    let c0 = [m[0][0], m[1][0], m[2][0]];
    let c1 = [m[0][1], m[1][1], m[2][1]];
    let c2 = [m[0][2], m[1][2], m[2][2]];
    dot3(c0, cross3(c1, c2))
}

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "{label}: expected {expected:.15e}, got {actual:.15e} (diff {diff:.3e} > tol {tol:.3e})"
    );
}

fn assert_vec3_close(actual: [f64; 3], expected: [f64; 3], tol: f64, label: &str) {
    for i in 0..3 {
        assert_close(actual[i], expected[i], tol, &format!("{label}[{i}]"));
    }
}

fn assert_mat3_close(actual: [[f64; 3]; 3], expected: [[f64; 3]; 3], tol: f64, label: &str) {
    for i in 0..3 {
        for j in 0..3 {
            assert_close(
                actual[i][j],
                expected[i][j],
                tol,
                &format!("{label}[{i}][{j}]"),
            );
        }
    }
}

fn assert_mass_props_invariants(props: &MassProps, tol: f64) {
    assert!(props.volume > 0.0 && props.volume.is_finite());
    assert!(props.mass > 0.0 && props.mass.is_finite());

    // Exact symmetry of inertia tensor
    let i_mat = props.inertia_about_centroid;
    assert_close(i_mat[0][1], i_mat[1][0], 0.0, "I symmetry (0,1)");
    assert_close(i_mat[0][2], i_mat[2][0], 0.0, "I symmetry (0,2)");
    assert_close(i_mat[1][2], i_mat[2][1], 0.0, "I symmetry (1,2)");

    // Positive definite & sorted ascending
    let pm = props.principal_moments;
    assert!(pm[0] > 0.0, "I_0 must be strictly positive: {pm:?}");
    assert!(pm[0] <= pm[1] && pm[1] <= pm[2], "not sorted: {pm:?}");

    // Triangle inequality: I_0 + I_1 >= I_2
    assert!(
        pm[0] + pm[1] >= pm[2] * (1.0 - 1e-12),
        "triangle inequality violated: {pm:?}"
    );

    // Orthonormality & right-handedness of principal_axes: R^T * R = I, det(R) = +1
    let r = props.principal_axes;
    let rtr = mat_mul(transpose(r), r);
    assert_mat3_close(
        rtr,
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        1e-12,
        "R^T R",
    );
    assert_close(det3(r), 1.0, 1e-12, "det(R)");

    // Spectral reconstruction: R * diag(principal_moments) * R^T == I
    let diag = [[pm[0], 0.0, 0.0], [0.0, pm[1], 0.0], [0.0, 0.0, pm[2]]];
    let reconstructed = mat_mul(mat_mul(r, diag), transpose(r));
    let scale = pm[2].max(1.0);
    assert_mat3_close(reconstructed, i_mat, tol * scale, "R diag(pm) R^T");
}

// ---------------------------------------------------------------------------
// 1..7: Analytic geometry benchmarks
// ---------------------------------------------------------------------------

#[test]
fn unit_cube_analytic() {
    let cube = make_unit_cube();
    assert!(is_closed(&cube));

    for &density in &[1.0, 2.5, 7850.0] {
        let props = compute(&cube, density).expect("unit cube should succeed");
        let expected_i = density / 6.0;
        assert_close(props.volume, 1.0, 1e-14, "volume");
        assert_close(props.mass, density, 1e-14 * density, "mass");
        assert_vec3_close(props.centroid, [0.5, 0.5, 0.5], 1e-14, "centroid");
        assert_mat3_close(
            props.inertia_about_centroid,
            [
                [expected_i, 0.0, 0.0],
                [0.0, expected_i, 0.0],
                [0.0, 0.0, expected_i],
            ],
            1e-13 * density,
            "inertia",
        );
        assert_vec3_close(
            props.principal_moments,
            [expected_i, expected_i, expected_i],
            1e-13 * density,
            "principal_moments",
        );
        assert_mass_props_invariants(&props, 1e-12);
    }
}

#[test]
fn rectangular_prism_analytic() {
    let (a, b, c) = (2.0, 3.0, 5.0);
    let density = 7.8;
    let prism = make_box([0.0, 0.0, 0.0], [a, b, c]);
    let props = compute(&prism, density).expect("rectangular prism should succeed");

    let vol = a * b * c;
    let mass = vol * density;
    let i_xx = mass * (b * b + c * c) / 12.0;
    let i_yy = mass * (a * a + c * c) / 12.0;
    let i_zz = mass * (a * a + b * b) / 12.0;

    assert_close(props.volume, vol, 1e-12, "volume");
    assert_close(props.mass, mass, 1e-11, "mass");
    assert_vec3_close(props.centroid, [1.0, 1.5, 2.5], 1e-13, "centroid");
    assert_mat3_close(
        props.inertia_about_centroid,
        [[i_xx, 0.0, 0.0], [0.0, i_yy, 0.0], [0.0, 0.0, i_zz]],
        1e-11,
        "inertia",
    );
    // Sorted ascending: I_zz < I_yy < I_xx
    assert_vec3_close(
        props.principal_moments,
        [i_zz, i_yy, i_xx],
        1e-11,
        "principal_moments",
    );
    assert_mass_props_invariants(&props, 1e-12);
}

#[test]
fn unit_right_tetrahedron_analytic() {
    let tet = make_tetrahedron(
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    );
    assert!(is_closed(&tet));

    let density = 6.0; // mass = 1.0 exactly
    let props = compute(&tet, density).expect("unit tetrahedron should succeed");

    assert_close(props.volume, 1.0 / 6.0, 1e-15, "volume");
    assert_close(props.mass, 1.0, 1e-14, "mass");
    assert_vec3_close(props.centroid, [0.25, 0.25, 0.25], 1e-15, "centroid");

    // Exact analytic inertia tensor for unit right tetrahedron of mass m = 1:
    // I_ii = 3/40 * m = 0.075, I_ij = +1/80 * m = 0.0125 (i != j).
    let d = 3.0 / 40.0;
    let o = 1.0 / 80.0;
    assert_mat3_close(
        props.inertia_about_centroid,
        [[d, o, o], [o, d, o], [o, o, d]],
        1e-14,
        "tet inertia",
    );

    // Eigenvalues: 1/16 * m (multiplicity 2), 1/10 * m (axis along (1,1,1)/sqrt(3)).
    assert_vec3_close(
        props.principal_moments,
        [1.0 / 16.0, 1.0 / 16.0, 1.0 / 10.0],
        1e-14,
        "tet principal moments",
    );
    let major_axis = [
        props.principal_axes[0][2],
        props.principal_axes[1][2],
        props.principal_axes[2][2],
    ];
    let inv_sqrt3 = 1.0 / 3.0_f64.sqrt();
    let alignment = dot3(major_axis, [inv_sqrt3, inv_sqrt3, inv_sqrt3]).abs();
    assert_close(alignment, 1.0, 1e-13, "tet major axis along (1,1,1)");
    assert_mass_props_invariants(&props, 1e-12);
}

#[test]
fn general_asymmetric_tetrahedron_analytic() {
    let v0 = [1.0, -2.0, 0.5];
    let v1 = [4.0, -1.0, 2.0];
    let v2 = [0.5, 3.0, 1.5];
    let v3 = [2.0, 0.5, 5.5];
    let tet = make_tetrahedron(v0, v1, v2, v3);
    let density = 3.25;
    let props = compute(&tet, density).expect("general tetrahedron should succeed");

    let expected_vol = dot3(sub3(v1, v0), cross3(sub3(v2, v0), sub3(v3, v0))).abs() / 6.0;
    let expected_com = [
        0.25 * (v0[0] + v1[0] + v2[0] + v3[0]),
        0.25 * (v0[1] + v1[1] + v2[1] + v3[1]),
        0.25 * (v0[2] + v1[2] + v2[2] + v3[2]),
    ];

    // Exact analytic covariance of any simplex around its centroid:
    // C_com = (V / 20) * sum_{k=0..4} (v_k - com)(v_k - com)^T
    let corners = [v0, v1, v2, v3];
    let mut cov = [[0.0; 3]; 3];
    for &p in &corners {
        let r = sub3(p, expected_com);
        for i in 0..3 {
            for j in 0..3 {
                cov[i][j] += r[i] * r[j] * (expected_vol / 20.0);
            }
        }
    }
    let tr = cov[0][0] + cov[1][1] + cov[2][2];
    let mut expected_i = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            let delta = if i == j { tr } else { 0.0 };
            expected_i[i][j] = density * (delta - cov[i][j]);
        }
    }

    assert_close(props.volume, expected_vol, 1e-13, "volume");
    assert_close(props.mass, expected_vol * density, 1e-12, "mass");
    assert_vec3_close(props.centroid, expected_com, 1e-13, "centroid");
    assert_mat3_close(
        props.inertia_about_centroid,
        expected_i,
        1e-12,
        "general tet inertia",
    );
    assert_mass_props_invariants(&props, 1e-12);
}

#[test]
fn sphere_approximation_converges() {
    let radius = 2.0_f64;
    let density = 1.5;
    let exact_vol = (4.0 / 3.0) * PI * radius.powi(3);
    let exact_mass = exact_vol * density;
    let exact_i = 0.4 * exact_mass * radius * radius;

    let mut prev_vol_err = f64::INFINITY;
    let mut prev_i_err = f64::INFINITY;

    for subdiv in 1..=4 {
        let sphere = make_icosphere(radius, subdiv);
        assert!(is_closed(&sphere));
        let props = compute(&sphere, density).expect("icosphere should succeed");
        assert_mass_props_invariants(&props, 1e-12);

        let vol_err = ((props.volume - exact_vol) / exact_vol).abs();
        let i_err = ((props.principal_moments[0] - exact_i) / exact_i).abs();

        if subdiv > 1 {
            // Halving edge length reduces inscribed polyhedral discretization error by ~4x (O(h^2)).
            assert!(
                vol_err < prev_vol_err / 3.5,
                "subdiv {subdiv}: volume error did not converge at O(h^2) ({vol_err} vs {prev_vol_err})"
            );
            assert!(
                i_err < prev_i_err / 3.5,
                "subdiv {subdiv}: inertia error did not converge at O(h^2) ({i_err} vs {prev_i_err})"
            );
        }
        assert_vec3_close(props.centroid, [0.0, 0.0, 0.0], 1e-12, "sphere centroid");

        prev_vol_err = vol_err;
        prev_i_err = i_err;
    }

    // At subdivision level 4 (5,120 triangles), inscribed-polyhedron errors are ~0.22% (V ~ R^3)
    // and ~0.36% (I ~ R^5 = 5/3 * V error).
    assert!(
        prev_vol_err < 2.5e-3,
        "level-4 sphere volume error too large: {prev_vol_err}"
    );
    assert!(
        prev_i_err < 4.0e-3,
        "level-4 sphere inertia error too large: {prev_i_err}"
    );
}

#[test]
fn nonconvex_l_shape_matches_cube_decomposition() {
    let l_mesh = make_l_shape();
    assert!(is_closed(&l_mesh));
    let density = 2.0;
    let l_props = compute(&l_mesh, density).expect("L-shape should succeed");

    // Decompose into 3 unit cubes: [0,1]x[0,1]x[0,1], [1,2]x[0,1]x[0,1], [0,1]x[1,2]x[0,1]
    let c0 = compute(&make_box([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]), density).unwrap();
    let c1 = compute(&make_box([1.0, 0.0, 0.0], [2.0, 1.0, 1.0]), density).unwrap();
    let c2 = compute(&make_box([0.0, 1.0, 0.0], [1.0, 2.0, 1.0]), density).unwrap();
    let merged = merge(&merge(&c0, &c1), &c2);

    assert_close(l_props.volume, 3.0, 1e-13, "L volume");
    assert_close(l_props.mass, 6.0, 1e-13, "L mass");
    assert_vec3_close(l_props.centroid, merged.centroid, 1e-13, "L centroid");
    assert_mat3_close(
        l_props.inertia_about_centroid,
        merged.inertia_about_centroid,
        1e-12,
        "L inertia",
    );
    assert_vec3_close(
        l_props.principal_moments,
        merged.principal_moments,
        1e-12,
        "L principal moments",
    );
    assert_mass_props_invariants(&l_props, 1e-12);
}

#[test]
fn hollow_shell_cavity_analytic() {
    let outer = make_box([-2.0, -2.0, -2.0], [2.0, 2.0, 2.0]);
    let inner = invert_mesh(&make_box([-1.0, -1.0, -1.0], [1.0, 1.0, 1.0]));
    let hollow = combine_meshes(&outer, &inner);
    assert!(is_closed(&hollow));

    let density = 1.25;
    let props = compute(&hollow, density).expect("hollow cube should succeed");

    // Outer cube side 4 (V=64, I = m*16/6), inner cube side 2 (V=8, I = m*4/6).
    let expected_vol = 64.0 - 8.0;
    let expected_i = density * (64.0 * 16.0 / 6.0 - 8.0 * 4.0 / 6.0);

    assert_close(props.volume, expected_vol, 1e-12, "hollow volume");
    assert_close(props.mass, expected_vol * density, 1e-11, "hollow mass");
    assert_vec3_close(props.centroid, [0.0, 0.0, 0.0], 1e-13, "hollow centroid");
    assert_vec3_close(
        props.principal_moments,
        [expected_i, expected_i, expected_i],
        1e-11,
        "hollow inertia",
    );
    assert_mass_props_invariants(&props, 1e-12);
}

// ---------------------------------------------------------------------------
// 8..10: Invariance, equivariance & mathematical invariants
// ---------------------------------------------------------------------------

#[test]
fn translation_invariance_small_and_large_offset() {
    let base_mesh = make_box([0.0, 0.0, 0.0], [1.5, 2.5, 4.0]);
    let density = 4.2;
    let base = compute(&base_mesh, density).unwrap();

    for &offset in &[
        [10.0, -25.0, 42.0],
        [1.0e6, -2.5e6, 3.75e6],
        [-5.0e7, 8.0e7, -1.2e7],
    ] {
        let shifted_mesh = translate_mesh(&base_mesh, offset);
        let shifted = compute(&shifted_mesh, density).unwrap();

        assert_close(shifted.volume, base.volume, 1e-8, "shifted volume");
        assert_close(shifted.mass, base.mass, 1e-8, "shifted mass");
        assert_vec3_close(
            shifted.centroid,
            add3(base.centroid, offset),
            1e-7,
            "shifted centroid",
        );
        assert_mat3_close(
            shifted.inertia_about_centroid,
            base.inertia_about_centroid,
            1e-6,
            "shifted inertia",
        );
        assert_vec3_close(
            shifted.principal_moments,
            base.principal_moments,
            1e-6,
            "shifted principal moments",
        );
        assert_mass_props_invariants(&shifted, 1e-11);
    }
}

#[test]
fn rotation_equivariance_general_3d() {
    // Asymmetric prism with three strictly distinct principal moments.
    let base_mesh = make_box([-1.0, 0.5, 2.0], [1.0, 3.5, 7.0]);
    let density = 2.7;
    let base = compute(&base_mesh, density).unwrap();

    let q = rotation_zyx(0.73, -0.41, 1.19);
    let rot_mesh = rotate_mesh(&base_mesh, q);
    let rotated = compute(&rot_mesh, density).unwrap();

    assert_close(rotated.volume, base.volume, 1e-11, "rotated volume");
    assert_close(rotated.mass, base.mass, 1e-10, "rotated mass");
    assert_vec3_close(
        rotated.centroid,
        mat_vec(q, base.centroid),
        1e-11,
        "rotated centroid",
    );

    // Equivariance: I' = Q * I * Q^T
    let expected_i = mat_mul(mat_mul(q, base.inertia_about_centroid), transpose(q));
    assert_mat3_close(
        rotated.inertia_about_centroid,
        expected_i,
        1e-10,
        "rotated inertia tensor",
    );

    // Principal moments are strictly rotation-invariant
    assert_vec3_close(
        rotated.principal_moments,
        base.principal_moments,
        1e-10,
        "rotated principal moments",
    );

    // Since eigenvalues are distinct, each principal axis rotates as e'_k = +- Q * e_k
    for k in 0..3 {
        let base_axis = [
            base.principal_axes[0][k],
            base.principal_axes[1][k],
            base.principal_axes[2][k],
        ];
        let rot_axis = [
            rotated.principal_axes[0][k],
            rotated.principal_axes[1][k],
            rotated.principal_axes[2][k],
        ];
        let expected_axis = mat_vec(q, base_axis);
        let cos_angle = dot3(rot_axis, expected_axis).abs();
        assert_close(cos_angle, 1.0, 1e-11, &format!("principal axis {k}"));
    }
    assert_mass_props_invariants(&rotated, 1e-12);
}

#[test]
fn inertia_invariants_across_diverse_shapes() {
    let q = rotation_zyx(1.1, 0.6, -0.8);
    let shapes = [
        make_unit_cube(),
        rotate_mesh(&make_box([0.0, 0.0, 0.0], [10.0, 0.1, 0.1]), q), // slender rod
        rotate_mesh(&make_box([0.0, 0.0, 0.0], [8.0, 6.0, 0.05]), q), // thin plate
        rotate_mesh(&make_l_shape(), q),
        make_icosphere(1.5, 2),
        make_tetrahedron(
            [0.0, 0.0, 0.0],
            [3.0, 1.0, 0.0],
            [0.5, 4.0, 1.0],
            [1.0, 0.5, 5.0],
        ),
    ];

    for mesh in &shapes {
        let props = compute(mesh, 1.8).expect("valid shape should succeed");
        assert_mass_props_invariants(&props, 1e-11);
    }
}

// ---------------------------------------------------------------------------
// 11..13: Fragment merging
// ---------------------------------------------------------------------------

#[test]
fn merge_equals_combined_mesh_disjoint() {
    let q1 = rotation_zyx(0.4, -0.3, 0.9);
    let q2 = rotation_zyx(-0.7, 0.8, -0.2);
    let mesh_a = translate_mesh(
        &rotate_mesh(&make_box([0.0, 0.0, 0.0], [1.2, 2.0, 0.8]), q1),
        [-3.0, 1.5, 0.5],
    );
    let mesh_b = translate_mesh(
        &rotate_mesh(&make_box([0.0, 0.0, 0.0], [0.9, 1.5, 2.4]), q2),
        [4.0, -2.0, 3.0],
    );
    let combined = combine_meshes(&mesh_a, &mesh_b);
    let density = 3.5;

    let props_a = compute(&mesh_a, density).unwrap();
    let props_b = compute(&mesh_b, density).unwrap();
    let merged = merge(&props_a, &props_b);
    let direct = compute(&combined, density).unwrap();

    assert_close(merged.volume, direct.volume, 1e-12, "merged volume");
    assert_close(merged.mass, direct.mass, 1e-11, "merged mass");
    assert_vec3_close(merged.centroid, direct.centroid, 1e-12, "merged centroid");
    assert_mat3_close(
        merged.inertia_about_centroid,
        direct.inertia_about_centroid,
        1e-10,
        "merged inertia",
    );
    assert_vec3_close(
        merged.principal_moments,
        direct.principal_moments,
        1e-10,
        "merged principal moments",
    );
    assert_mass_props_invariants(&merged, 1e-12);
}

#[test]
fn merge_partition_commutativity_and_associativity() {
    let density = 2.0;
    let b0 = compute(&make_box([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]), density).unwrap();
    let b1 = compute(&make_box([1.0, 0.0, 0.0], [2.5, 1.0, 1.0]), density).unwrap();
    let b2 = compute(&make_box([2.5, 0.0, 0.0], [4.0, 1.0, 1.0]), density).unwrap();
    let whole = compute(&make_box([0.0, 0.0, 0.0], [4.0, 1.0, 1.0]), density).unwrap();

    // Commutativity
    let ab = merge(&b0, &b1);
    let ba = merge(&b1, &b0);
    assert_close(ab.volume, ba.volume, 0.0, "commutative volume");
    assert_close(ab.mass, ba.mass, 0.0, "commutative mass");
    assert_vec3_close(ab.centroid, ba.centroid, 1e-15, "commutative centroid");
    assert_mat3_close(
        ab.inertia_about_centroid,
        ba.inertia_about_centroid,
        1e-14,
        "commutative inertia",
    );

    // Associativity & equivalence to whole mesh
    let left_assoc = merge(&merge(&b0, &b1), &b2);
    let right_assoc = merge(&b0, &merge(&b1, &b2));

    assert_close(left_assoc.volume, whole.volume, 1e-13, "whole volume");
    assert_close(left_assoc.mass, whole.mass, 1e-13, "whole mass");
    assert_vec3_close(left_assoc.centroid, whole.centroid, 1e-13, "whole centroid");
    assert_mat3_close(
        left_assoc.inertia_about_centroid,
        whole.inertia_about_centroid,
        1e-12,
        "whole inertia",
    );
    assert_mat3_close(
        left_assoc.inertia_about_centroid,
        right_assoc.inertia_about_centroid,
        1e-12,
        "associative inertia",
    );
}

#[test]
fn merge_heterogeneous_densities() {
    // Two unit cubes at x in [0,1] (density 1) and x in [2,3] (density 3).
    let a = compute(&make_box([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]), 1.0).unwrap();
    let b = compute(&make_box([2.0, 0.0, 0.0], [3.0, 1.0, 1.0]), 3.0).unwrap();
    let m = merge(&a, &b);

    // m_a = 1 at x=0.5, m_b = 3 at x=2.5 -> M = 4, x_com = (0.5 + 7.5)/4 = 2.0.
    assert_close(m.volume, 2.0, 1e-14, "hetero volume");
    assert_close(m.mass, 4.0, 1e-14, "hetero mass");
    assert_vec3_close(m.centroid, [2.0, 0.5, 0.5], 1e-14, "hetero centroid");

    // I_xx = 1/6 + 3/6 = 2/3.
    // Reduced mass mu = (1 * 3) / 4 = 0.75, separation delta = (2, 0, 0), d^2 = 4 -> mu * d^2 = 3.0.
    // I_yy = I_zz = 2/3 + 3.0 = 11/3.
    assert_mat3_close(
        m.inertia_about_centroid,
        [
            [2.0 / 3.0, 0.0, 0.0],
            [0.0, 11.0 / 3.0, 0.0],
            [0.0, 0.0, 11.0 / 3.0],
        ],
        1e-13,
        "hetero inertia",
    );
    assert_mass_props_invariants(&m, 1e-12);
}

// ---------------------------------------------------------------------------
// 14..23: Validation & fail-closed error handling
// ---------------------------------------------------------------------------

#[test]
fn open_mesh_and_non_manifold_rejection() {
    // 1. Single triangle
    let single_tri = TriMesh {
        vertices: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![[0, 1, 2]],
    };
    assert!(!is_closed(&single_tri));
    assert_eq!(compute(&single_tri, 1.0), Err(MassError::NotClosed));

    // 2. Cube missing one triangle
    let mut missing_tri = make_unit_cube();
    missing_tri.indices.pop();
    assert!(!is_closed(&missing_tri));
    assert_eq!(compute(&missing_tri, 1.0), Err(MassError::NotClosed));

    // 3. Cube missing one whole face (2 triangles)
    let mut missing_face = make_unit_cube();
    missing_face.indices.truncate(10);
    assert!(!is_closed(&missing_face));
    assert_eq!(compute(&missing_face, 1.0), Err(MassError::NotClosed));

    // 4. Non-manifold: valid cube plus an extra interior fin sharing edge (0, 1)
    let mut non_manifold = make_unit_cube();
    non_manifold.indices.push([0, 1, 6]);
    assert!(!is_closed(&non_manifold));
    assert_eq!(compute(&non_manifold, 1.0), Err(MassError::NotClosed));

    // 5. Duplicate face on a closed cube
    let mut dup_face = make_unit_cube();
    dup_face.indices.push(dup_face.indices[0]);
    assert!(!is_closed(&dup_face));
    assert_eq!(compute(&dup_face, 1.0), Err(MassError::NotClosed));
}

#[test]
fn inconsistent_winding_single_flipped_face_rejected() {
    let mut cube = make_unit_cube();
    // Flip just one triangle so its edges duplicate neighbors instead of opposing them.
    let [a, b, c] = cube.indices[0];
    cube.indices[0] = [a, c, b];
    assert!(!is_closed(&cube));
    assert_eq!(compute(&cube, 1.0), Err(MassError::NotClosed));
}

#[test]
fn inverted_winding_detection() {
    let inv_cube = invert_mesh(&make_unit_cube());
    assert!(is_closed(&inv_cube));
    assert_eq!(compute(&inv_cube, 1.0), Err(MassError::InvertedWinding));

    let inv_tet = invert_mesh(&make_tetrahedron(
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ));
    assert!(is_closed(&inv_tet));
    assert_eq!(compute(&inv_tet, 2.5), Err(MassError::InvertedWinding));
}

#[test]
fn empty_mesh_rejection() {
    let empty_both = TriMesh {
        vertices: Vec::new(),
        indices: Vec::new(),
    };
    assert!(!is_closed(&empty_both));
    assert_eq!(compute(&empty_both, 1.0), Err(MassError::EmptyMesh));

    let no_tris = TriMesh {
        vertices: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: Vec::new(),
    };
    assert!(!is_closed(&no_tris));
    assert_eq!(compute(&no_tris, 1.0), Err(MassError::EmptyMesh));

    let no_verts = TriMesh {
        vertices: Vec::new(),
        indices: vec![[0, 1, 2]],
    };
    assert!(!is_closed(&no_verts));
    assert_eq!(compute(&no_verts, 1.0), Err(MassError::EmptyMesh));
}

#[test]
fn out_of_range_index_rejection() {
    let mut cube = make_unit_cube();
    let vcount = cube.vertices.len();
    cube.indices[3][2] = vcount as u32;
    assert!(!is_closed(&cube));
    assert_eq!(
        compute(&cube, 1.0),
        Err(MassError::IndexOutOfRange {
            triangle: 3,
            index: vcount as u32,
            vertex_count: vcount,
        })
    );

    let mut cube_max = make_unit_cube();
    cube_max.indices[0][1] = u32::MAX;
    assert!(!is_closed(&cube_max));
    assert_eq!(
        compute(&cube_max, 1.0),
        Err(MassError::IndexOutOfRange {
            triangle: 0,
            index: u32::MAX,
            vertex_count: vcount,
        })
    );
}

#[test]
fn nan_and_inf_coordinate_rejection() {
    for &bad in &[f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut cube = make_unit_cube();
        cube.vertices[5][1] = bad;
        assert_eq!(
            compute(&cube, 1.0),
            Err(MassError::NonFiniteCoordinate { vertex: 5 })
        );
    }
}

#[test]
fn invalid_density_rejection() {
    let cube = make_unit_cube();
    for &bad_density in &[
        0.0,
        -0.0,
        -1.0,
        -1e-12,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert_eq!(
            compute(&cube, bad_density),
            Err(MassError::InvalidDensity),
            "density {bad_density} should be rejected"
        );
    }
}

#[test]
fn degenerate_triangles_threshold_rejection_and_tolerance() {
    // 1. All vertices collapsed onto a single line (100% degenerate triangles > threshold).
    let mut collapsed = make_unit_cube();
    for v in &mut collapsed.vertices {
        v[1] = 0.0;
        v[2] = 0.0;
    }
    assert!(matches!(
        compute(&collapsed, 1.0),
        Err(MassError::TooManyDegenerateTriangles {
            degenerate_count: 12,
            triangle_count: 12
        })
    ));

    // 2. Closed icosphere (80 triangles) with 2 zero-area stitched triangles along a split edge
    //    (2 / 82 ~= 2.44% <= MAX_DEGENERATE_TRIANGLE_FRACTION = 5%): should succeed cleanly.
    let mut sphere = make_icosphere(1.0, 1);
    let baseline = compute(&sphere, 1.0).unwrap();
    // Pick triangle 0: [a, b, c]. Find its neighbor sharing directed edge (b, a), say [b, a, d].
    let [a, b, c] = sphere.indices[0];
    let neighbor_idx = sphere
        .indices
        .iter()
        .position(|&[x, y, z]| (x == b && y == a) || (y == b && z == a) || (z == b && x == a))
        .expect("closed mesh must have opposite edge");
    let n_tri = sphere.indices[neighbor_idx];
    let d = if n_tri[0] == b && n_tri[1] == a {
        n_tri[2]
    } else if n_tri[1] == b && n_tri[2] == a {
        n_tri[0]
    } else {
        n_tri[1]
    };
    // Insert a vertex `m` strictly coincident with vertex `a` on edge (a, b):
    // replacing [a, b, c] with [a, m, c] (zero area!) + [m, b, c] and
    // replacing [b, a, d] with [b, m, d] + [m, a, d] (zero area!) preserves edge-manifoldness!
    let m = sphere.vertices.len() as u32;
    sphere.vertices.push(sphere.vertices[a as usize]);
    sphere.indices[0] = [a, m, c];
    sphere.indices[neighbor_idx] = [b, m, d];
    sphere.indices.push([m, b, c]);
    sphere.indices.push([m, a, d]);

    let frac = 2.0 / (sphere.indices.len() as f64);
    assert!(frac <= MAX_DEGENERATE_TRIANGLE_FRACTION);
    assert!(is_closed(&sphere));
    let with_slivers =
        compute(&sphere, 1.0).expect("small degenerate fraction should be tolerated");
    assert_close(with_slivers.volume, baseline.volume, 1e-13, "sliver volume");
    assert_mat3_close(
        with_slivers.inertia_about_centroid,
        baseline.inertia_about_centroid,
        1e-13,
        "sliver inertia",
    );

    // 3. Same construction on a 12-triangle cube yields 2/14 ~= 14.3% > 5%, which must be rejected.
    let mut cube = make_unit_cube();
    // Edge (0, 2) shared by [0, 2, 1] (idx 1) and [0, 3, 2] -> [3, 2, 0] (idx 0)
    let m_cube = cube.vertices.len() as u32;
    cube.vertices.push(cube.vertices[0]);
    cube.indices[0] = [3, 2, m_cube];
    cube.indices[1] = [0, m_cube, 1];
    cube.indices.push([3, m_cube, 0]);
    cube.indices.push([m_cube, 2, 1]);
    assert!(is_closed(&cube));
    assert!(matches!(
        compute(&cube, 1.0),
        Err(MassError::TooManyDegenerateTriangles {
            degenerate_count: 2,
            triangle_count: 14
        })
    ));
}

#[test]
fn zero_volume_collapsed_mesh_rejection() {
    // Two coincident opposite closed shells: every triangle has non-zero area,
    // topology is closed, yet enclosed signed volume cancels to 0.
    let outer = make_unit_cube();
    let inner = invert_mesh(&make_unit_cube());
    let zero_vol = combine_meshes(&outer, &inner);
    assert!(is_closed(&zero_vol));
    assert_eq!(compute(&zero_vol, 1.0), Err(MassError::DegenerateVolume));
}

#[test]
fn overflow_coordinates_fail_closed() {
    let huge = make_box([0.0, 0.0, 0.0], [1e150, 1e150, 1e150]);
    assert_eq!(compute(&huge, 1.0), Err(MassError::NonFiniteResult));
}

// ---------------------------------------------------------------------------
// 24..25: Determinism & scale invariance
// ---------------------------------------------------------------------------

#[test]
fn determinism_bit_exact() {
    let q = rotation_zyx(0.55, -0.92, 1.37);
    let mesh = translate_mesh(&rotate_mesh(&make_l_shape(), q), [12.5, -7.25, 3.125]);
    let density = 2.75;

    let first = compute(&mesh, density).unwrap();
    for _ in 0..16 {
        let again = compute(&mesh, density).unwrap();
        assert_eq!(first.volume.to_bits(), again.volume.to_bits());
        assert_eq!(first.mass.to_bits(), again.mass.to_bits());
        for i in 0..3 {
            assert_eq!(first.centroid[i].to_bits(), again.centroid[i].to_bits());
            assert_eq!(
                first.principal_moments[i].to_bits(),
                again.principal_moments[i].to_bits()
            );
            for j in 0..3 {
                assert_eq!(
                    first.inertia_about_centroid[i][j].to_bits(),
                    again.inertia_about_centroid[i][j].to_bits()
                );
                assert_eq!(
                    first.principal_axes[i][j].to_bits(),
                    again.principal_axes[i][j].to_bits()
                );
            }
        }
    }

    // Reversing triangle order preserves physical results to machine precision.
    let mut reversed = mesh.clone();
    reversed.indices.reverse();
    let rev_props = compute(&reversed, density).unwrap();
    assert_close(rev_props.volume, first.volume, 1e-13, "reordered volume");
    assert_vec3_close(
        rev_props.centroid,
        first.centroid,
        1e-13,
        "reordered centroid",
    );
    assert_mat3_close(
        rev_props.inertia_about_centroid,
        first.inertia_about_centroid,
        1e-12,
        "reordered inertia",
    );
}

#[test]
fn scale_invariance_tiny_and_large_meshes() {
    let density = 1.5;
    for &side in &[1.0e-4_f64, 1.0, 1.0e4] {
        let cube = make_box([0.0, 0.0, 0.0], [side, side, side]);
        let props = compute(&cube, density).expect("scaled cube should succeed");
        let expected_v = side.powi(3);
        let expected_m = expected_v * density;
        let expected_i = expected_m * side * side / 6.0;

        assert_close(
            props.volume,
            expected_v,
            1e-12 * expected_v,
            "scaled volume",
        );
        assert_close(props.mass, expected_m, 1e-12 * expected_m, "scaled mass");
        assert_vec3_close(
            props.centroid,
            [0.5 * side, 0.5 * side, 0.5 * side],
            1e-12 * side,
            "scaled centroid",
        );
        assert_vec3_close(
            props.principal_moments,
            [expected_i, expected_i, expected_i],
            1e-11 * expected_i,
            "scaled principal moments",
        );
        assert_mass_props_invariants(&props, 1e-11);
    }
}
