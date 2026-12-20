use std::f64::consts::PI;

use brep_kernel::tessellated_props::{MeshProps, PropsError};

type Mesh = (Vec<[f64; 3]>, Vec<[u32; 3]>);

// ---------------------------------------------------------------------------
// Mesh builders
// ---------------------------------------------------------------------------

/// Extrudes a counter-clockwise polygon (with a given triangulation of its interior)
/// from `z0` to `z1`, producing an outward-oriented closed prism.
fn prism(polygon: &[[f64; 2]], fan: &[[u32; 3]], z0: f64, z1: f64) -> Mesh {
    let n = polygon.len() as u32;
    let mut positions = Vec::new();
    for p in polygon {
        positions.push([p[0], p[1], z0]);
    }
    for p in polygon {
        positions.push([p[0], p[1], z1]);
    }
    let mut triangles = Vec::new();
    for t in fan {
        triangles.push([t[0], t[2], t[1]]); // bottom faces -z
        triangles.push([t[0] + n, t[1] + n, t[2] + n]); // top faces +z
    }
    for i in 0..n {
        let j = (i + 1) % n;
        triangles.push([i, j, j + n]);
        triangles.push([i, j + n, i + n]);
    }
    (positions, triangles)
}

fn boxed(lo: [f64; 3], hi: [f64; 3]) -> Mesh {
    let rect = [
        [lo[0], lo[1]],
        [hi[0], lo[1]],
        [hi[0], hi[1]],
        [lo[0], hi[1]],
    ];
    prism(&rect, &[[0, 1, 2], [0, 2, 3]], lo[2], hi[2])
}

fn unit_cube() -> Mesh {
    boxed([0.0; 3], [1.0; 3])
}

fn l_prism(h: f64) -> Mesh {
    let poly = [
        [0.0, 0.0],
        [2.0, 0.0],
        [2.0, 1.0],
        [1.0, 1.0],
        [1.0, 2.0],
        [0.0, 2.0],
    ];
    // Fan from the reflex vertex (1, 1).
    let fan = [[3, 4, 5], [3, 5, 0], [3, 0, 1], [3, 1, 2]];
    prism(&poly, &fan, 0.0, h)
}

fn tetra(v: [[f64; 3]; 4]) -> Mesh {
    let mut tris = vec![[0, 2, 1], [0, 1, 3], [1, 2, 3], [0, 3, 2]];
    // Make outward: if (v1-v0)x(v2-v0) points toward v3, the listed winding is outward.
    let e1 = sub(v[1], v[0]);
    let e2 = sub(v[2], v[0]);
    let e3 = sub(v[3], v[0]);
    if dot(cross(e1, e2), e3) < 0.0 {
        for t in &mut tris {
            t.swap(1, 2);
        }
    }
    (v.to_vec(), tris)
}

fn regular_tetra(a: f64) -> Mesh {
    let s = a / (2.0 * 2f64.sqrt());
    tetra([[s, s, s], [s, -s, -s], [-s, s, -s], [-s, -s, s]])
}

fn octahedron(r: f64) -> Mesh {
    let positions = vec![
        [r, 0.0, 0.0],
        [-r, 0.0, 0.0],
        [0.0, r, 0.0],
        [0.0, -r, 0.0],
        [0.0, 0.0, r],
        [0.0, 0.0, -r],
    ];
    let triangles = vec![
        [0, 2, 4],
        [2, 1, 4],
        [1, 3, 4],
        [3, 0, 4],
        [2, 0, 5],
        [1, 2, 5],
        [3, 1, 5],
        [0, 3, 5],
    ];
    (positions, triangles)
}

/// UV sphere with optional radial perturbation `radius(theta, phi)`.
fn uv_sphere(slices: u32, stacks: u32, radius: impl Fn(f64, f64) -> f64) -> Mesh {
    let mut positions = vec![[0.0, 0.0, radius(0.0, 0.0)]];
    for i in 1..stacks {
        let theta = PI * f64::from(i) / f64::from(stacks);
        for j in 0..slices {
            let phi = 2.0 * PI * f64::from(j) / f64::from(slices);
            let r = radius(theta, phi);
            positions.push([
                r * theta.sin() * phi.cos(),
                r * theta.sin() * phi.sin(),
                r * theta.cos(),
            ]);
        }
    }
    positions.push([0.0, 0.0, -radius(PI, 0.0)]);
    let south = positions.len() as u32 - 1;
    let ring = |i: u32, j: u32| 1 + (i - 1) * slices + (j % slices);
    let mut triangles = Vec::new();
    for j in 0..slices {
        triangles.push([0, ring(1, j), ring(1, j + 1)]);
    }
    for i in 1..stacks - 1 {
        for j in 0..slices {
            triangles.push([ring(i, j), ring(i + 1, j), ring(i + 1, j + 1)]);
            triangles.push([ring(i, j), ring(i + 1, j + 1), ring(i, j + 1)]);
        }
    }
    for j in 0..slices {
        triangles.push([ring(stacks - 1, j), south, ring(stacks - 1, j + 1)]);
    }
    (positions, triangles)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn translate(mesh: &Mesh, t: [f64; 3]) -> Mesh {
    let positions = mesh
        .0
        .iter()
        .map(|p| [p[0] + t[0], p[1] + t[1], p[2] + t[2]])
        .collect();
    (positions, mesh.1.clone())
}

fn rotation(axis: [f64; 3], angle: f64) -> [[f64; 3]; 3] {
    let n = dot(axis, axis).sqrt();
    let [x, y, z] = [axis[0] / n, axis[1] / n, axis[2] / n];
    let (s, c) = angle.sin_cos();
    let k = 1.0 - c;
    [
        [c + x * x * k, x * y * k - z * s, x * z * k + y * s],
        [y * x * k + z * s, c + y * y * k, y * z * k - x * s],
        [z * x * k - y * s, z * y * k + x * s, c + z * z * k],
    ]
}

fn apply(r: &[[f64; 3]; 3], p: [f64; 3]) -> [f64; 3] {
    [dot(r[0], p), dot(r[1], p), dot(r[2], p)]
}

fn rotate(mesh: &Mesh, r: &[[f64; 3]; 3]) -> Mesh {
    (
        mesh.0.iter().map(|&p| apply(r, p)).collect(),
        mesh.1.clone(),
    )
}

fn props(mesh: &Mesh, density: f64) -> MeshProps {
    MeshProps::compute(&mesh.0, &mesh.1, density).expect("valid closed mesh")
}

fn rel_err(actual: f64, expected: f64) -> f64 {
    (actual - expected).abs() / expected.abs().max(f64::MIN_POSITIVE)
}

#[track_caller]
fn assert_close(actual: f64, expected: f64, tol: f64) {
    let scale = expected.abs().max(1.0);
    assert!(
        (actual - expected).abs() <= tol * scale,
        "actual {actual} expected {expected} tol {tol}"
    );
}

#[track_caller]
fn assert_mat_close(actual: &[[f64; 3]; 3], expected: &[[f64; 3]; 3], tol: f64) {
    for i in 0..3 {
        for j in 0..3 {
            assert_close(actual[i][j], expected[i][j], tol);
        }
    }
}

fn box_inertia(mass: f64, dims: [f64; 3]) -> [[f64; 3]; 3] {
    let [a, b, c] = dims;
    [
        [mass * (b * b + c * c) / 12.0, 0.0, 0.0],
        [0.0, mass * (a * a + c * c) / 12.0, 0.0],
        [0.0, 0.0, mass * (a * a + b * b) / 12.0],
    ]
}

/// Parallel-axis shift of an inertia tensor about a body's centroid to a point `p`.
fn shifted(inertia: &[[f64; 3]; 3], mass: f64, centroid: [f64; 3], p: [f64; 3]) -> [[f64; 3]; 3] {
    let d = sub(centroid, p);
    let d2 = dot(d, d);
    let mut out = *inertia;
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] += mass * (if i == j { d2 } else { 0.0 } - d[i] * d[j]);
        }
    }
    out
}

fn mat_add(a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = *a;
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] += b[i][j];
        }
    }
    out
}

/// Deterministic LCG Fisher-Yates shuffle plus a cyclic rotation of each triangle.
fn permute(mesh: &Mesh, seed: u64) -> Mesh {
    let mut state = seed;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        state >> 33
    };
    let mut tris = mesh.1.clone();
    for i in (1..tris.len()).rev() {
        let j = (next() % (i as u64 + 1)) as usize;
        tris.swap(i, j);
    }
    for t in &mut tris {
        let k = (next() % 3) as usize;
        t.rotate_left(k);
    }
    (mesh.0.clone(), tris)
}

#[track_caller]
fn assert_frame_valid(p: &MeshProps) {
    let a = p.principal_axes;
    for i in 0..3 {
        assert_close(dot(a[i], a[i]), 1.0, 1e-12);
        for j in (i + 1)..3 {
            assert!(dot(a[i], a[j]).abs() < 1e-12);
        }
    }
    assert_close(dot(cross(a[0], a[1]), a[2]), 1.0, 1e-12);
    assert!(p.principal_moments[0] <= p.principal_moments[1]);
    assert!(p.principal_moments[1] <= p.principal_moments[2]);
    // Eigen residual: I a = lambda a.
    let scale = p.principal_moments[2];
    for (lambda, axis) in p.principal_moments.iter().zip(a.iter()) {
        let ia = apply(&p.inertia_centroid, *axis);
        for k in 0..3 {
            assert!(
                (ia[k] - lambda * axis[k]).abs() <= 1e-11 * scale,
                "eigen residual too large"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Closed-form shapes
// ---------------------------------------------------------------------------

#[test]
fn unit_cube_matches_closed_form() {
    let p = props(&unit_cube(), 1.0);
    assert_close(p.signed_volume, 1.0, 1e-14);
    assert!(!p.flipped);
    assert_close(p.surface_area, 6.0, 1e-14);
    assert_close(p.mass, 1.0, 1e-14);
    for c in p.centroid {
        assert_close(c, 0.5, 1e-14);
    }
    assert_mat_close(&p.inertia_centroid, &box_inertia(1.0, [1.0; 3]), 1e-14);
    for m in p.principal_moments {
        assert_close(m, 1.0 / 6.0, 1e-14);
    }
    // About the origin corner: diagonal 2/3, products of inertia -1/4.
    let expected = [
        [2.0 / 3.0, -0.25, -0.25],
        [-0.25, 2.0 / 3.0, -0.25],
        [-0.25, -0.25, 2.0 / 3.0],
    ];
    assert_mat_close(&p.inertia_origin, &expected, 1e-14);
    assert_frame_valid(&p);
}

#[test]
fn scaled_translated_box_matches_closed_form() {
    let lo = [-3.0, 2.5, 10.0];
    let dims = [2.0, 0.5, 4.0];
    let hi = [lo[0] + dims[0], lo[1] + dims[1], lo[2] + dims[2]];
    let density = 7.85;
    let p = props(&boxed(lo, hi), density);
    let volume = dims[0] * dims[1] * dims[2];
    let mass = density * volume;
    assert_close(p.signed_volume, volume, 1e-13);
    assert_close(
        p.surface_area,
        2.0 * (dims[0] * dims[1] + dims[1] * dims[2] + dims[0] * dims[2]),
        1e-13,
    );
    assert_close(p.mass, mass, 1e-13);
    let c = [-2.0, 2.75, 12.0];
    for k in 0..3 {
        assert_close(p.centroid[k], c[k], 1e-13);
    }
    let ic = box_inertia(mass, dims);
    assert_mat_close(&p.inertia_centroid, &ic, 1e-12);
    assert_mat_close(&p.inertia_origin, &shifted(&ic, mass, c, [0.0; 3]), 1e-11);
    // Principal moments sorted ascending and axes aligned with the box edges.
    let mut diag = [ic[0][0], ic[1][1], ic[2][2]];
    diag.sort_by(f64::total_cmp);
    for k in 0..3 {
        assert_close(p.principal_moments[k], diag[k], 1e-12);
    }
    // Smallest moment is about the long z edge.
    assert_close(p.principal_axes[0][2].abs(), 1.0, 1e-12);
    assert_close(p.principal_axes[2][1].abs(), 1.0, 1e-12);
    assert_frame_valid(&p);
}

#[test]
fn density_scales_mass_and_inertia_linearly() {
    let mesh = l_prism(1.5);
    let p1 = props(&mesh, 1.0);
    let p3 = props(&mesh, 3.0);
    assert_close(p3.mass, 3.0 * p1.mass, 1e-14);
    assert_eq!(p3.signed_volume, p1.signed_volume);
    assert_eq!(p3.centroid, p1.centroid);
    for i in 0..3 {
        assert_close(
            p3.principal_moments[i],
            3.0 * p1.principal_moments[i],
            1e-13,
        );
        for j in 0..3 {
            assert_close(
                p3.inertia_centroid[i][j],
                3.0 * p1.inertia_centroid[i][j],
                1e-13,
            );
        }
    }
}

#[test]
fn regular_tetrahedron_matches_closed_form() {
    let a = 2.0;
    let p = props(&regular_tetra(a), 1.0);
    let volume = a * a * a / (6.0 * 2f64.sqrt());
    assert_close(p.signed_volume, volume, 1e-14);
    assert_close(p.surface_area, 3f64.sqrt() * a * a, 1e-14);
    for c in p.centroid {
        assert!(c.abs() < 1e-14);
    }
    let i = p.mass * a * a / 20.0;
    assert_mat_close(
        &p.inertia_centroid,
        &[[i, 0.0, 0.0], [0.0, i, 0.0], [0.0, 0.0, i]],
        1e-14,
    );
    for m in p.principal_moments {
        assert_close(m, i, 1e-14);
    }
    assert_frame_valid(&p);
}

#[test]
fn irregular_tetrahedron_matches_vertex_covariance_formula() {
    let v = [
        [0.3, -0.2, 1.1],
        [2.4, 0.1, 0.7],
        [0.9, 1.8, -0.4],
        [1.2, 0.6, 2.3],
    ];
    let density = 2.5;
    let p = props(&tetra(v), density);
    let volume = dot(cross(sub(v[1], v[0]), sub(v[2], v[0])), sub(v[3], v[0])).abs() / 6.0;
    let mass = density * volume;
    assert_close(p.signed_volume, volume, 1e-13);
    // ∫ r rᵀ dV = V/20 (Σ vᵢvᵢᵀ + s sᵀ), s = Σ vᵢ (second moment about the origin).
    let s = [0, 1, 2].map(|k| v.iter().map(|p| p[k]).sum::<f64>());
    let mut second = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            let vv: f64 = v.iter().map(|p| p[i] * p[j]).sum();
            second[i][j] = mass / 20.0 * (vv + s[i] * s[j]);
        }
    }
    let trace = second[0][0] + second[1][1] + second[2][2];
    let mut expected = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            expected[i][j] = if i == j { trace } else { 0.0 } - second[i][j];
        }
    }
    assert_mat_close(&p.inertia_origin, &expected, 1e-12);
    for k in 0..3 {
        assert_close(p.centroid[k], s[k] / 4.0, 1e-13);
    }
    assert_frame_valid(&p);
}

#[test]
fn octahedron_matches_closed_form() {
    let r = 1.5;
    let p = props(&octahedron(r), 2.0);
    let volume = 4.0 / 3.0 * r * r * r;
    assert_close(p.signed_volume, volume, 1e-14);
    // Eight equilateral faces with edge r√2.
    let edge = r * 2f64.sqrt();
    assert_close(p.surface_area, 2.0 * 3f64.sqrt() * edge * edge, 1e-13);
    let i = p.mass * r * r / 5.0;
    for m in p.principal_moments {
        assert_close(m, i, 1e-13);
    }
    for (row, values) in p.inertia_centroid.iter().enumerate() {
        for (col, value) in values.iter().enumerate() {
            if row != col {
                assert!(value.abs() < 1e-14);
            }
        }
    }
    assert_frame_valid(&p);
}

#[test]
fn uv_sphere_converges_to_ball() {
    let r = 1.25;
    let density = 3.0;
    let exact_volume = 4.0 / 3.0 * PI * r * r * r;
    let mut prev: Option<(f64, f64, f64)> = None;
    for (slices, stacks) in [(16, 8), (32, 16), (64, 32), (128, 64), (256, 128)] {
        let p = props(&uv_sphere(slices, stacks, |_, _| r), density);
        let exact_moment = 0.4 * p.mass * r * r;
        let ev = rel_err(p.signed_volume, exact_volume);
        let ei = p
            .principal_moments
            .iter()
            .map(|&m| rel_err(m, exact_moment))
            .fold(0.0, f64::max);
        let ea = rel_err(p.surface_area, 4.0 * PI * r * r);
        for c in p.centroid {
            assert!(c.abs() < 1e-12);
        }
        assert!(p.signed_volume < exact_volume, "inscribed polyhedron");
        if let Some((pv, pi, pa)) = prev {
            // Second-order convergence: halving the spacing cuts the error ~4x.
            assert!(ev < pv / 3.5, "volume error {ev} vs {pv}");
            assert!(ei < pi / 3.0, "moment error {ei} vs {pi}");
            assert!(ea < pa / 3.5, "area error {ea} vs {pa}");
        }
        prev = Some((ev, ei, ea));
    }
    let (ev, ei, ea) = prev.unwrap_or_default();
    // At 256 x 128 the inscribed polyhedron is within ~2.5e-4 of the ball.
    assert!(ev < 3e-4, "final volume error {ev}");
    assert!(ei < 3e-4, "final moment error {ei}");
    assert!(ea < 2e-4, "final area error {ea}");
}

#[test]
fn l_prism_centroid_matches_closed_form() {
    let h = 3.0;
    let p = props(&l_prism(h), 1.0);
    assert_close(p.signed_volume, 3.0 * h, 1e-14);
    // (2 * 1 + 1 * 0.5) / 3 in x and (2 * 0.5 + 1 * 1.5) / 3 in y.
    assert_close(p.centroid[0], 5.0 / 6.0, 1e-14);
    assert_close(p.centroid[1], 5.0 / 6.0, 1e-14);
    assert_close(p.centroid[2], h / 2.0, 1e-14);
    // Perimeter 8 times height plus two L faces of area 3.
    assert_close(p.surface_area, 8.0 * h + 6.0, 1e-14);
}

#[test]
fn l_prism_inertia_matches_composite_boxes() {
    let h = 3.0;
    let density = 1.7;
    let p = props(&l_prism(h), density);
    // Composite: [0,2]x[0,1] and [0,1]x[1,2], both z in [0,h].
    let parts = [
        (2.0 * h * density, [1.0, 0.5, h / 2.0], [2.0, 1.0, h]),
        (h * density, [0.5, 1.5, h / 2.0], [1.0, 1.0, h]),
    ];
    let mut expected = [[0.0; 3]; 3];
    for (m, c, dims) in parts {
        expected = mat_add(&expected, &shifted(&box_inertia(m, dims), m, c, p.centroid));
    }
    assert_mat_close(&p.inertia_centroid, &expected, 1e-13);
    assert!(p.inertia_centroid[0][1] > 0.0, "L-shape has a positive Ixy");
    assert_frame_valid(&p);
}

#[test]
fn disjoint_components_are_additive() {
    let (mut pos, mut tris) = boxed([0.0; 3], [1.0, 2.0, 3.0]);
    let (pos_b, tris_b) = boxed([5.0, -1.0, 0.0], [6.0, 0.0, 1.0]);
    let offset = pos.len() as u32;
    pos.extend(pos_b);
    tris.extend(tris_b.iter().map(|t| t.map(|i| i + offset)));
    let p = props(&(pos, tris), 1.0);
    assert_close(p.signed_volume, 7.0, 1e-14);
    let cx = (6.0 * 0.5 + 5.5) / 7.0;
    assert_close(p.centroid[0], cx, 1e-14);
    let a = props(&boxed([0.0; 3], [1.0, 2.0, 3.0]), 1.0);
    let b = props(&boxed([5.0, -1.0, 0.0], [6.0, 0.0, 1.0]), 1.0);
    assert_mat_close(
        &p.inertia_origin,
        &mat_add(&a.inertia_origin, &b.inertia_origin),
        1e-12,
    );
}

// ---------------------------------------------------------------------------
// Invariants
// ---------------------------------------------------------------------------

#[test]
fn rotated_box_preserves_principal_moments() {
    let dims = [3.0, 1.0, 2.0];
    let base = boxed([-1.5, -0.5, -1.0], [1.5, 0.5, 1.0]);
    let reference = props(&base, 2.0);
    let r = rotation([1.0, 2.0, 3.0], 0.7);
    let moved = translate(&rotate(&base, &r), [4.0, -2.0, 9.0]);
    let p = props(&moved, 2.0);
    for k in 0..3 {
        assert_close(
            p.principal_moments[k],
            reference.principal_moments[k],
            1e-12,
        );
    }
    assert_close(p.signed_volume, 6.0, 1e-13);
    // Smallest moment is about the longest edge (x), now rotated.
    let long_axis = apply(&r, [1.0, 0.0, 0.0]);
    assert_close(dot(p.principal_axes[0], long_axis).abs(), 1.0, 1e-12);
    let short_axis = apply(&r, [0.0, 1.0, 0.0]);
    assert_close(dot(p.principal_axes[2], short_axis).abs(), 1.0, 1e-12);
    let expected = box_inertia(p.mass, dims);
    assert_close(p.principal_moments[0], expected[0][0], 1e-12);
    assert_close(p.principal_moments[2], expected[1][1], 1e-12);
    let centroid = [4.0, -2.0, 9.0];
    for k in 0..3 {
        assert_close(p.centroid[k], centroid[k], 1e-13);
    }
    assert_frame_valid(&p);
}

#[test]
fn rotated_box_principal_frame_survives_extreme_density_scales() {
    // Inertia entries beyond sqrt(f64::MAX) or below sqrt(f64::MIN_POSITIVE) used to
    // overflow/underflow the Jacobi convergence norms and return the unrotated diagonal.
    let dims = [3.0, 1.0, 2.0];
    let base = boxed([-1.5, -0.5, -1.0], [1.5, 0.5, 1.0]);
    let r = rotation([1.0, 2.0, 3.0], 0.7);
    let moved = translate(&rotate(&base, &r), [4.0, -2.0, 9.0]);
    let long_axis = apply(&r, [1.0, 0.0, 0.0]);
    let mid_axis = apply(&r, [0.0, 0.0, 1.0]);
    let short_axis = apply(&r, [0.0, 1.0, 0.0]);
    for density in [1e160, 1e-165] {
        let p = props(&moved, density);
        let off_diag = p.inertia_centroid[0][1].abs()
            + p.inertia_centroid[0][2].abs()
            + p.inertia_centroid[1][2].abs();
        assert!(off_diag > 0.0, "rotated box must have products of inertia");
        let expected = box_inertia(p.mass, dims);
        // Relative checks: `assert_close` has an absolute floor of 1.0, which would make
        // the tiny-density moments pass vacuously.
        assert!(rel_err(p.mass, 6.0 * density) < 1e-13);
        for (k, idx) in [0usize, 2, 1].into_iter().enumerate() {
            let err = rel_err(p.principal_moments[k], expected[idx][idx]);
            assert!(err < 1e-12, "density {density} moment {k} rel err {err}");
        }
        assert_close(dot(p.principal_axes[0], long_axis).abs(), 1.0, 1e-12);
        assert_close(dot(p.principal_axes[1], mid_axis).abs(), 1.0, 1e-12);
        assert_close(dot(p.principal_axes[2], short_axis).abs(), 1.0, 1e-12);
        assert_frame_valid(&p);
    }
}

#[test]
fn principal_moments_satisfy_triangle_inequality() {
    let blob = uv_sphere(24, 12, |t, f| 1.0 + 0.3 * (3.0 * t).sin() * (2.0 * f).cos());
    let shapes = [
        unit_cube(),
        boxed([0.0; 3], [10.0, 0.1, 0.1]),
        l_prism(0.2),
        regular_tetra(1.0),
        octahedron(2.0),
        blob,
        tetra([
            [0.0, 0.0, 0.0],
            [5.0, 0.0, 0.0],
            [0.0, 0.2, 0.0],
            [0.0, 0.0, 0.1],
        ]),
    ];
    for mesh in &shapes {
        let p = props(mesh, 1.0);
        let [a, b, c] = p.principal_moments;
        assert!(a > 0.0);
        assert!(a + b >= c * (1.0 - 1e-12), "{a} + {b} < {c}");
        assert_frame_valid(&p);
    }
}

#[test]
fn inertia_origin_is_parallel_axis_shift() {
    let mesh = translate(&l_prism(2.0), [3.0, -4.0, 1.5]);
    let p = props(&mesh, 1.3);
    let expected = shifted(&p.inertia_centroid, p.mass, p.centroid, [0.0; 3]);
    assert_mat_close(&p.inertia_origin, &expected, 1e-13);
    assert_mat_close(&p.inertia_about([0.0; 3]), &p.inertia_origin, 1e-13);
    assert_mat_close(&p.inertia_about(p.centroid), &p.inertia_centroid, 1e-13);
    for m in [&p.inertia_centroid, &p.inertia_origin] {
        for i in 0..3 {
            for j in 0..3 {
                assert_eq!(m[i][j], m[j][i], "inertia tensor must be symmetric");
            }
        }
    }
}

#[test]
fn far_offset_mesh_keeps_precision() {
    let base = props(&unit_cube(), 1.0);
    let far = props(&translate(&unit_cube(), [1e6, -2e6, 3e6]), 1.0);
    assert!(rel_err(far.signed_volume, 1.0) < 1e-12);
    assert_mat_close(&far.inertia_centroid, &base.inertia_centroid, 1e-12);
    assert_close(far.centroid[0], 1e6 + 0.5, 1e-15);
    assert_close(far.centroid[1], -2e6 + 0.5, 1e-15);
    assert_close(far.centroid[2], 3e6 + 0.5, 1e-15);
}

#[test]
fn inverted_mesh_reports_negative_volume_and_same_mass_props() {
    let mesh = l_prism(1.0);
    let outward = props(&mesh, 2.0);
    let inverted: Vec<[u32; 3]> = mesh.1.iter().map(|t| [t[0], t[2], t[1]]).collect();
    let p = MeshProps::compute(&mesh.0, &inverted, 2.0).expect("inverted mesh is valid");
    assert!(p.flipped);
    assert!(!outward.flipped);
    assert_close(p.signed_volume, -3.0, 1e-14);
    assert_close(p.volume(), 3.0, 1e-14);
    assert_close(p.mass, outward.mass, 1e-14);
    for k in 0..3 {
        assert_close(p.centroid[k], outward.centroid[k], 1e-14);
        assert_close(p.principal_moments[k], outward.principal_moments[k], 1e-13);
    }
    assert_mat_close(&p.inertia_centroid, &outward.inertia_centroid, 1e-13);
    assert_mat_close(&p.inertia_origin, &outward.inertia_origin, 1e-13);
}

#[test]
fn triangle_order_permutation_is_deterministic() {
    let blob = translate(
        &uv_sphere(40, 20, |t, f| {
            1.0 + 0.2 * (3.0 * t).sin() * (2.0 * f).cos() + 0.1 * t.cos()
        }),
        [3.0, -2.0, 5.0],
    );
    let base = props(&blob, 1.1);
    let rel = |a: f64, b: f64, scale: f64| (a - b).abs() / scale;
    for seed in [1u64, 7, 42, 2026] {
        let p = props(&permute(&blob, seed), 1.1);
        assert_eq!(p.flipped, base.flipped);
        assert!(
            rel(
                p.signed_volume,
                base.signed_volume,
                base.signed_volume.abs()
            ) <= 1e-12
        );
        assert!(rel(p.surface_area, base.surface_area, base.surface_area) <= 1e-12);
        assert!(rel(p.mass, base.mass, base.mass) <= 1e-12);
        let cscale = base.centroid.iter().fold(0.0f64, |m, c| m.max(c.abs()));
        let iscale = base.principal_moments[2];
        for k in 0..3 {
            assert!(rel(p.centroid[k], base.centroid[k], cscale) <= 1e-12);
            assert!(rel(p.principal_moments[k], base.principal_moments[k], iscale) <= 1e-12);
            for j in 0..3 {
                assert!(
                    rel(
                        p.inertia_centroid[k][j],
                        base.inertia_centroid[k][j],
                        iscale
                    ) <= 1e-12
                );
                let oscale = base.inertia_origin[0][0]
                    .max(base.inertia_origin[1][1])
                    .max(base.inertia_origin[2][2]);
                assert!(rel(p.inertia_origin[k][j], base.inertia_origin[k][j], oscale) <= 1e-12);
                // Distinct moments: the canonical axes must agree too.
                assert!((p.principal_axes[k][j] - base.principal_axes[k][j]).abs() <= 1e-9);
            }
        }
    }
    // Repeated evaluation of the same input is bit-identical.
    assert_eq!(props(&blob, 1.1), base);
}

// ---------------------------------------------------------------------------
// Fail-closed validation
// ---------------------------------------------------------------------------

#[test]
fn empty_input_is_rejected() {
    let (pos, tris) = unit_cube();
    assert_eq!(MeshProps::compute(&[], &tris, 1.0), Err(PropsError::Empty));
    assert_eq!(MeshProps::compute(&pos, &[], 1.0), Err(PropsError::Empty));
}

#[test]
fn open_mesh_is_rejected() {
    let (pos, mut tris) = unit_cube();
    tris.pop();
    match MeshProps::compute(&pos, &tris, 1.0) {
        Err(PropsError::OpenBoundary { edge }) => assert!(edge[0] < edge[1]),
        other => panic!("expected OpenBoundary, got {other:?}"),
    }
}

#[test]
fn inconsistent_winding_is_rejected() {
    let (pos, mut tris) = unit_cube();
    tris[3].swap(1, 2);
    assert!(matches!(
        MeshProps::compute(&pos, &tris, 1.0),
        Err(PropsError::InconsistentOrientation { .. })
    ));
}

#[test]
fn non_manifold_edge_is_rejected() {
    let (mut pos, mut tris) = regular_tetra(1.0);
    pos.push([2.0, 2.0, 2.0]);
    // A back-to-back fin glued onto edge 0-1 makes that edge used four times.
    tris.push([0, 1, 4]);
    tris.push([1, 0, 4]);
    assert_eq!(
        MeshProps::compute(&pos, &tris, 1.0),
        Err(PropsError::NonManifoldEdge {
            edge: [0, 1],
            uses: 4
        })
    );
}

#[test]
fn non_finite_vertex_is_rejected() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let (mut pos, tris) = unit_cube();
        pos[5][1] = bad;
        assert_eq!(
            MeshProps::compute(&pos, &tris, 1.0),
            Err(PropsError::NonFinite { vertex: 5 })
        );
    }
}

#[test]
fn invalid_density_is_rejected() {
    let (pos, tris) = unit_cube();
    for density in [0.0, -0.0, -1.0, f64::NAN, f64::INFINITY] {
        match MeshProps::compute(&pos, &tris, density) {
            Err(PropsError::InvalidDensity { .. }) => {}
            other => panic!("density {density}: expected InvalidDensity, got {other:?}"),
        }
    }
}

#[test]
fn out_of_range_index_is_rejected() {
    let (pos, mut tris) = unit_cube();
    tris[2][1] = 8;
    assert_eq!(
        MeshProps::compute(&pos, &tris, 1.0),
        Err(PropsError::IndexOutOfRange {
            triangle: 2,
            index: 8,
            vertex_count: 8
        })
    );
    tris[2][1] = u32::MAX;
    assert!(matches!(
        MeshProps::compute(&pos, &tris, 1.0),
        Err(PropsError::IndexOutOfRange {
            index: u32::MAX,
            ..
        })
    ));
}

#[test]
fn degenerate_index_triangle_is_rejected() {
    let (pos, mut tris) = unit_cube();
    tris[4] = [1, 1, 2];
    assert_eq!(
        MeshProps::compute(&pos, &tris, 1.0),
        Err(PropsError::DegenerateTriangle { triangle: 4 })
    );
}

#[test]
fn zero_volume_closed_mesh_is_rejected() {
    // Two back-to-back triangles: closed and consistently oriented, but flat.
    let pos = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let tris = [[0, 1, 2], [0, 2, 1]];
    assert!(matches!(
        MeshProps::compute(&pos, &tris, 1.0),
        Err(PropsError::ZeroVolume { .. })
    ));
    // A box squashed to a plane.
    let (pos, tris) = boxed([0.0; 3], [1.0, 1.0, 0.0]);
    assert!(matches!(
        MeshProps::compute(&pos, &tris, 1.0),
        Err(PropsError::ZeroVolume { .. })
    ));
}

#[test]
fn overflowing_coordinates_fail_closed() {
    let (pos, tris) = boxed([-1e300; 3], [1e300; 3]);
    assert_eq!(
        MeshProps::compute(&pos, &tris, 1.0),
        Err(PropsError::NonFiniteResult)
    );
}

#[test]
fn errors_display_and_implement_std_error() {
    let errors = [
        PropsError::Empty,
        PropsError::InvalidDensity { density: 0.0 },
        PropsError::NonFinite { vertex: 3 },
        PropsError::IndexOutOfRange {
            triangle: 1,
            index: 9,
            vertex_count: 4,
        },
        PropsError::DegenerateTriangle { triangle: 2 },
        PropsError::OpenBoundary { edge: [1, 2] },
        PropsError::InconsistentOrientation { edge: [1, 2] },
        PropsError::NonManifoldEdge {
            edge: [1, 2],
            uses: 3,
        },
        PropsError::ZeroVolume { volume: 0.0 },
        PropsError::NonFiniteResult,
    ];
    for e in &errors {
        let dyn_err: &dyn std::error::Error = e;
        assert!(!dyn_err.to_string().is_empty());
    }
}

#[test]
fn unreferenced_vertices_do_not_affect_results() {
    let (mut pos, tris) = unit_cube();
    let base = props(&(pos.clone(), tris.clone()), 1.0);
    pos.push([1e9, -1e9, 1e9]);
    let p = props(&(pos, tris), 1.0);
    assert_eq!(p, base);
}
