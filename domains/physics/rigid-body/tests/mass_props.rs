use std::collections::BTreeMap;

use rigid_body::mass_props::{
    M3, MassError, MassProps, Principal, V3, combine, from_triangle_mesh, from_triangle_mesh_with,
    solid_box, solid_capsule, solid_cylinder, solid_sphere,
};

// ------------------------------------------------------------------ helpers

fn close(a: f64, b: f64, rel: f64) -> bool {
    (a - b).abs() <= rel * b.abs().max(1.0)
}

fn assert_scalar(a: f64, b: f64, rel: f64, what: &str) {
    assert!(
        close(a, b, rel),
        "{what}: expected {b:e}, got {a:e} (rel {rel:e})"
    );
}

fn assert_v3(a: V3, b: V3, rel: f64, what: &str) {
    for k in 0..3 {
        assert_scalar(a[k], b[k], rel, &format!("{what}[{k}]"));
    }
}

fn assert_m3(a: &M3, b: &M3, rel: f64, what: &str) {
    for r in 0..3 {
        for c in 0..3 {
            assert_scalar(a[r][c], b[r][c], rel, &format!("{what}[{r}][{c}]"));
        }
    }
}

fn assert_props(a: &MassProps, b: &MassProps, rel: f64) {
    assert_scalar(a.mass, b.mass, rel, "mass");
    assert_v3(a.center, b.center, rel, "center");
    assert_m3(&a.inertia, &b.inertia, rel, "inertia");
}

fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn normalize(a: V3) -> V3 {
    let n = dot(a, a).sqrt();
    [a[0] / n, a[1] / n, a[2] / n]
}

fn mat_vec(m: &M3, v: V3) -> V3 {
    [dot(m[0], v), dot(m[1], v), dot(m[2], v)]
}

fn column(m: &M3, c: usize) -> V3 {
    [m[0][c], m[1][c], m[2][c]]
}

fn det(m: &M3) -> f64 {
    dot(m[0], cross(m[1], m[2]))
}

/// Rodrigues rotation matrix for a (not necessarily unit) axis and angle.
fn rotation(axis: V3, angle: f64) -> M3 {
    let [x, y, z] = normalize(axis);
    let (s, c) = angle.sin_cos();
    let t = 1.0 - c;
    [
        [t * x * x + c, t * x * y - s * z, t * x * z + s * y],
        [t * x * y + s * z, t * y * y + c, t * y * z - s * x],
        [t * x * z - s * y, t * y * z + s * x, t * z * z + c],
    ]
}

/// Closed, outward-wound box mesh.
fn box_mesh(center: V3, half: V3) -> (Vec<V3>, Vec<[u32; 3]>) {
    let mut verts = Vec::new();
    for i in 0..8u32 {
        let sx = if i & 1 == 0 { -1.0 } else { 1.0 };
        let sy = if i & 2 == 0 { -1.0 } else { 1.0 };
        let sz = if i & 4 == 0 { -1.0 } else { 1.0 };
        verts.push([
            center[0] + sx * half[0],
            center[1] + sy * half[1],
            center[2] + sz * half[2],
        ]);
    }
    let tris = vec![
        [0, 2, 1],
        [1, 2, 3], // -z
        [4, 5, 6],
        [5, 7, 6], // +z
        [0, 1, 4],
        [1, 5, 4], // -y
        [2, 6, 3],
        [3, 6, 7], // +y
        [0, 4, 2],
        [2, 4, 6], // -x
        [1, 3, 5],
        [3, 7, 5], // +x
    ];
    (verts, tris)
}

fn icosphere(radius: f64, levels: u32) -> (Vec<V3>, Vec<[u32; 3]>) {
    let t = (1.0 + 5f64.sqrt()) / 2.0;
    let mut verts: Vec<V3> = [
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
    ]
    .iter()
    .map(|&v| normalize(v))
    .collect();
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
    for _ in 0..levels {
        let mut cache: BTreeMap<(u32, u32), u32> = BTreeMap::new();
        let mut mid = |a: u32, b: u32, verts: &mut Vec<V3>| -> u32 {
            let key = (a.min(b), a.max(b));
            *cache.entry(key).or_insert_with(|| {
                let (pa, pb) = (verts[a as usize], verts[b as usize]);
                verts.push(normalize([pa[0] + pb[0], pa[1] + pb[1], pa[2] + pb[2]]));
                (verts.len() - 1) as u32
            })
        };
        let mut next = Vec::with_capacity(tris.len() * 4);
        for &[a, b, c] in &tris {
            let ab = mid(a, b, &mut verts);
            let bc = mid(b, c, &mut verts);
            let ca = mid(c, a, &mut verts);
            next.extend_from_slice(&[[a, ab, ca], [b, bc, ab], [c, ca, bc], [ab, bc, ca]]);
        }
        tris = next;
    }
    for v in &mut verts {
        *v = [v[0] * radius, v[1] * radius, v[2] * radius];
    }
    (verts, tris)
}

/// Deterministic 64-bit LCG (Knuth MMIX constants).
struct Lcg(u64);

impl Lcg {
    fn next_f64(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

/// Brute-force convex hull of points in general position: a triple is a face
/// when every other point lies strictly on one side; it is wound outward.
fn convex_hull(points: &[V3]) -> Vec<[u32; 3]> {
    let n = points.len();
    let mut tris = Vec::new();
    for i in 0..n {
        for j in (i + 1)..n {
            for k in (j + 1)..n {
                let normal = cross(sub(points[j], points[i]), sub(points[k], points[i]));
                let (mut pos, mut neg) = (false, false);
                for (m, &p) in points.iter().enumerate() {
                    if m == i || m == j || m == k {
                        continue;
                    }
                    let side = dot(normal, sub(p, points[i]));
                    if side > 0.0 {
                        pos = true;
                    } else {
                        neg = true;
                    }
                }
                let (i, j, k) = (i as u32, j as u32, k as u32);
                if !pos {
                    tris.push([i, j, k]);
                } else if !neg {
                    tris.push([i, k, j]);
                }
            }
        }
    }
    tris
}

fn random_hull(rng: &mut Lcg, count: usize) -> (Vec<V3>, Vec<[u32; 3]>) {
    let stretch = [
        rng.range(0.3, 3.0),
        rng.range(0.3, 3.0),
        rng.range(0.3, 3.0),
    ];
    let offset = [
        rng.range(-5.0, 5.0),
        rng.range(-5.0, 5.0),
        rng.range(-5.0, 5.0),
    ];
    let pts: Vec<V3> = (0..count)
        .map(|_| {
            [
                offset[0] + stretch[0] * rng.range(-1.0, 1.0),
                offset[1] + stretch[1] * rng.range(-1.0, 1.0),
                offset[2] + stretch[2] * rng.range(-1.0, 1.0),
            ]
        })
        .collect();
    let tris = convex_hull(&pts);
    (pts, tris)
}

fn assert_valid_tensor(i: &M3, what: &str) {
    let scale = i[0][0].abs() + i[1][1].abs() + i[2][2].abs();
    let tol = 1e-12 * scale;
    for r in 0..3 {
        for c in 0..3 {
            assert!(
                (i[r][c] - i[c][r]).abs() <= tol,
                "{what}: not symmetric at [{r}][{c}]"
            );
        }
    }
    let (a, b, c) = (i[0][0], i[1][1], i[2][2]);
    assert!(a + b >= c - tol, "{what}: Ixx+Iyy < Izz");
    assert!(b + c >= a - tol, "{what}: Iyy+Izz < Ixx");
    assert!(a + c >= b - tol, "{what}: Ixx+Izz < Iyy");
}

fn assert_principal_frame(p: &Principal, inertia: &M3, rel: f64) {
    assert!(p.moments[0] <= p.moments[1] && p.moments[1] <= p.moments[2]);
    let scale = p.moments[2].abs().max(1e-300);
    for k in 0..3 {
        let v = column(&p.axes, k);
        assert!((dot(v, v) - 1.0).abs() <= 1e-12, "axis {k} not unit");
        for j in (k + 1)..3 {
            assert!(
                dot(v, column(&p.axes, j)).abs() <= 1e-12,
                "axes {k},{j} not orthogonal"
            );
        }
        let iv = mat_vec(inertia, v);
        for r in 0..3 {
            assert!(
                (iv[r] - p.moments[k] * v[r]).abs() <= rel * scale,
                "axis {k} is not an eigenvector"
            );
        }
    }
    assert!(
        (det(&p.axes) - 1.0).abs() <= 1e-12,
        "frame not right-handed"
    );
}

// ------------------------------------------------------------ mesh vs analytic

#[test]
fn box_mesh_matches_solid_box() {
    let half = [1.0, 2.0, 3.0];
    let center = [0.5, -1.0, 2.0];
    let (v, t) = box_mesh(center, half);
    let mesh = from_triangle_mesh(&v, &t, 2.5).expect("box mesh");
    let analytic = solid_box(half, 2.5).expect("solid box");
    assert_scalar(mesh.mass, analytic.mass, 1e-12, "mass");
    assert_v3(mesh.center, center, 1e-12, "center");
    assert_m3(&mesh.inertia, &analytic.inertia, 1e-12, "inertia");
}

#[test]
fn box_mesh_far_from_origin_keeps_precision() {
    let half = [0.5, 0.25, 2.0];
    let center = [1.0e6, -2.0e6, 3.0e5];
    let (v, t) = box_mesh(center, half);
    let mesh = from_triangle_mesh(&v, &t, 7.0).expect("box mesh");
    let analytic = solid_box(half, 7.0).expect("solid box");
    assert_scalar(mesh.mass, analytic.mass, 1e-12, "mass");
    assert_v3(mesh.center, center, 1e-12, "center");
    assert_m3(&mesh.inertia, &analytic.inertia, 1e-9, "inertia");
}

#[test]
fn tetrahedron_matches_closed_form() {
    let v = vec![
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    let t = vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]];
    let p = from_triangle_mesh(&v, &t, 3.0).expect("tetrahedron");
    // V = 1/6, centroid (1/4,1/4,1/4); about the centroid
    // Ixx = V(1/10 - 1/16)*2 = 1/80, Ixy = -(1/120 - V/16) = +1/480 (unit density).
    let rho = 3.0;
    assert_scalar(p.mass, rho / 6.0, 1e-14, "mass");
    assert_v3(p.center, [0.25; 3], 1e-14, "center");
    let d = rho / 80.0;
    let o = rho / 480.0;
    let expected = [[d, o, o], [o, d, o], [o, o, d]];
    assert_m3(&p.inertia, &expected, 1e-13, "inertia");
}

#[test]
fn icosphere_converges_to_solid_sphere() {
    let r = 1.7;
    let sphere = solid_sphere(r, 1.3).expect("sphere");
    let mut last_err = f64::INFINITY;
    for level in 2..=4 {
        let (v, t) = icosphere(r, level);
        let p = from_triangle_mesh(&v, &t, 1.3).expect("icosphere");
        let err = ((p.inertia[0][0] - sphere.inertia[0][0]) / sphere.inertia[0][0]).abs();
        assert!(
            err < last_err,
            "level {level} did not improve: {err} >= {last_err}"
        );
        last_err = err;
        if level == 4 {
            assert_scalar(p.mass, sphere.mass, 0.01, "mass");
            for k in 0..3 {
                assert_scalar(p.inertia[k][k], sphere.inertia[k][k], 0.01, "moment");
                assert!(p.center[k].abs() < 1e-12);
            }
            for (r, row) in p.inertia.iter().enumerate() {
                for (c, &value) in row.iter().enumerate() {
                    if r != c {
                        assert!(value.abs() < 1e-3 * sphere.inertia[0][0]);
                    }
                }
            }
        }
    }
}

#[test]
fn analytic_primitives_have_expected_values() {
    use std::f64::consts::PI;
    let b = solid_box([1.0, 2.0, 3.0], 1.0).unwrap();
    assert_scalar(b.mass, 48.0, 1e-15, "box mass");
    assert_scalar(b.inertia[0][0], 48.0 * 13.0 / 3.0, 1e-15, "box Ixx");
    let s = solid_sphere(2.0, 1.0).unwrap();
    assert_scalar(s.mass, 32.0 * PI / 3.0, 1e-15, "sphere mass");
    assert_scalar(s.inertia[1][1], 0.4 * s.mass * 4.0, 1e-15, "sphere I");
    let c = solid_cylinder(1.0, 4.0, 2.0).unwrap();
    assert_scalar(c.mass, 8.0 * PI, 1e-15, "cyl mass");
    assert_scalar(c.inertia[1][1], 0.5 * c.mass, 1e-15, "cyl Iyy");
    assert_scalar(
        c.inertia[0][0],
        c.mass * (3.0 + 16.0) / 12.0,
        1e-15,
        "cyl Ixx",
    );
    assert_eq!(c.inertia[0][0], c.inertia[2][2]);
}

#[test]
fn capsule_matches_cylinder_plus_hemispheres_and_degenerates_to_sphere() {
    let (r, h, rho) = (0.5, 2.0, 3.0);
    let cap = solid_capsule(r, h, rho).unwrap();
    let cyl = solid_cylinder(r, h, rho).unwrap();
    let sph = solid_sphere(r, rho).unwrap();
    assert_scalar(cap.mass, cyl.mass + sph.mass, 1e-14, "mass");
    assert_scalar(
        cap.inertia[1][1],
        cyl.inertia[1][1] + sph.inertia[1][1],
        1e-14,
        "axial",
    );
    // Capsule side moment exceeds cylinder + whole sphere at the center.
    assert!(cap.inertia[0][0] > cyl.inertia[0][0] + sph.inertia[0][0]);
    // Hemisphere caps, independently: 83/320 m r^2 at distance h/2 + 3r/8.
    let half_mass = sph.mass / 2.0;
    let d = h / 2.0 + 3.0 * r / 8.0;
    let caps = 2.0 * half_mass * (83.0 / 320.0 * r * r + d * d);
    assert_scalar(cap.inertia[0][0], cyl.inertia[0][0] + caps, 1e-14, "side");
    let zero = solid_capsule(r, 0.0, rho).unwrap();
    assert_props(&zero, &sph, 1e-14);
}

// ---------------------------------------------------------------- operations

#[test]
fn translating_mesh_moves_center_and_keeps_inertia() {
    let (v, t) = box_mesh([0.0; 3], [0.7, 1.1, 0.4]);
    let base = from_triangle_mesh(&v, &t, 1.0).unwrap();
    let offset = [3.0, -4.5, 12.25];
    let moved: Vec<V3> = v
        .iter()
        .map(|p| [p[0] + offset[0], p[1] + offset[1], p[2] + offset[2]])
        .collect();
    let shifted = from_triangle_mesh(&moved, &t, 1.0).unwrap();
    assert_props(&shifted, &base.translated(offset).unwrap(), 1e-12);
}

#[test]
fn parallel_axis_round_trip() {
    let body = solid_box([0.5, 1.0, 1.5], 2.0)
        .unwrap()
        .translated([1.0, 2.0, 3.0])
        .unwrap();
    let offset = [-7.0, 0.25, 4.0];
    let back = body
        .translated(offset)
        .unwrap()
        .translated([7.0, -0.25, -4.0])
        .unwrap();
    assert_props(&back, &body, 1e-14);
    // Inertia about a point moves with the body.
    let p = [0.3, -0.2, 9.0];
    let p_moved = [p[0] + offset[0], p[1] + offset[1], p[2] + offset[2]];
    let a = body.inertia_about(p).unwrap();
    let b = body
        .translated(offset)
        .unwrap()
        .inertia_about(p_moved)
        .unwrap();
    assert_m3(&a, &b, 1e-12, "moved inertia");
    // About its own center it is the stored tensor.
    assert_m3(
        &body.inertia_about(body.center).unwrap(),
        &body.inertia,
        0.0,
        "self",
    );
}

#[test]
fn inertia_about_corner_matches_textbook() {
    // Box with full sizes (a,b,c): about a corner, Ixx = m(b^2+c^2)/3,
    // Ixy = -m a b / 4.
    let (a, b, c) = (2.0, 4.0, 6.0);
    let body = solid_box([a / 2.0, b / 2.0, c / 2.0], 1.0).unwrap();
    let m = body.mass;
    let i = body.inertia_about([-a / 2.0, -b / 2.0, -c / 2.0]).unwrap();
    let expected = [
        [
            m * (b * b + c * c) / 3.0,
            -m * a * b / 4.0,
            -m * a * c / 4.0,
        ],
        [
            -m * a * b / 4.0,
            m * (a * a + c * c) / 3.0,
            -m * b * c / 4.0,
        ],
        [
            -m * a * c / 4.0,
            -m * b * c / 4.0,
            m * (a * a + b * b) / 3.0,
        ],
    ];
    assert_m3(&i, &expected, 1e-14, "corner inertia");
}

#[test]
fn rotated_mesh_matches_rotated_props_and_keeps_eigenvalues() {
    let mut rng = Lcg(0x5eed_0001);
    let (v, t) = random_hull(&mut rng, 14);
    let base = from_triangle_mesh(&v, &t, 1.9).unwrap();
    let rot = rotation([0.3, -1.0, 0.6], 1.234);
    let rv: Vec<V3> = v.iter().map(|&p| mat_vec(&rot, p)).collect();
    let mesh_rot = from_triangle_mesh(&rv, &t, 1.9).unwrap();
    let props_rot = base.rotated(rot).unwrap();
    assert_props(&mesh_rot, &props_rot, 1e-10);
    let p0 = base.principal().unwrap();
    let p1 = props_rot.principal().unwrap();
    assert_v3(p1.moments, p0.moments, 1e-12, "moments");
}

#[test]
fn rotated_rejects_non_rotations() {
    let body = solid_sphere(1.0, 1.0).unwrap();
    let reflect = [[-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    assert_eq!(body.rotated(reflect), Err(MassError::Degenerate));
    let shear = [[1.0, 0.5, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    assert_eq!(body.rotated(shear), Err(MassError::Degenerate));
    let nan = [[f64::NAN, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    assert_eq!(body.rotated(nan), Err(MassError::NonFinite));
}

#[test]
fn combining_two_boxes_equals_one_long_box() {
    let left = solid_box([1.0, 0.5, 0.25], 3.0)
        .unwrap()
        .translated([-1.0, 0.0, 0.0])
        .unwrap();
    let right = solid_box([1.0, 0.5, 0.25], 3.0)
        .unwrap()
        .translated([1.0, 0.0, 0.0])
        .unwrap();
    let merged = combine(&[left, right]).unwrap();
    let long = solid_box([2.0, 0.5, 0.25], 3.0).unwrap();
    assert_props(&merged, &long, 1e-14);
    // Also against the mesh of the long box shifted off-origin.
    let shift = [4.0, 5.0, -6.0];
    let merged_off = combine(&[
        left.translated(shift).unwrap(),
        right.translated(shift).unwrap(),
    ])
    .unwrap();
    let (v, t) = box_mesh(shift, [2.0, 0.5, 0.25]);
    let mesh = from_triangle_mesh(&v, &t, 3.0).unwrap();
    assert_props(&merged_off, &mesh, 1e-12);
}

#[test]
fn combine_is_mass_weighted_and_validates() {
    let a = solid_sphere(1.0, 1.0)
        .unwrap()
        .translated([0.0, 0.0, 0.0])
        .unwrap();
    let b = solid_sphere(1.0, 3.0)
        .unwrap()
        .translated([4.0, 0.0, 0.0])
        .unwrap();
    let c = combine(&[a, b]).unwrap();
    assert_scalar(c.center[0], 3.0, 1e-14, "weighted center");
    assert_scalar(c.mass, a.mass + b.mass, 1e-14, "mass");
    assert_eq!(combine(&[]), Err(MassError::EmptyMesh));
    let mut bad = a;
    bad.mass = 0.0;
    assert_eq!(combine(&[a, bad]), Err(MassError::Degenerate));
    bad.mass = f64::INFINITY;
    assert_eq!(combine(&[a, bad]), Err(MassError::NonFinite));
}

// ----------------------------------------------------------------- principal

#[test]
fn principal_axes_of_rotated_box_recover_rotation() {
    let half = [1.0, 2.0, 3.0];
    let (v, t) = box_mesh([0.0; 3], half);
    let rot = rotation([1.0, 2.0, -0.5], 0.8);
    let rv: Vec<V3> = v.iter().map(|&p| mat_vec(&rot, p)).collect();
    let props = from_triangle_mesh(&rv, &t, 1.0).unwrap();
    let p = props.principal().unwrap();
    assert_principal_frame(&p, &props.inertia, 1e-12);
    let reference = solid_box(half, 1.0).unwrap();
    // Ascending moments: z (smallest), y, x (largest) for half (1,2,3).
    assert_v3(
        p.moments,
        [
            reference.inertia[2][2],
            reference.inertia[1][1],
            reference.inertia[0][0],
        ],
        1e-12,
        "moments",
    );
    for (k, body_axis) in [2usize, 1, 0].into_iter().enumerate() {
        let expected = column(&rot, body_axis);
        let got = column(&p.axes, k);
        assert!(
            (dot(expected, got).abs() - 1.0).abs() <= 1e-12,
            "axis {k} does not match rotation column {body_axis}"
        );
    }
}

#[test]
fn principal_sign_convention_is_deterministic() {
    let (v, t) = box_mesh([0.0; 3], [1.0, 2.0, 3.0]);
    let rot = rotation([-0.4, 0.1, 1.0], 2.2);
    let rv: Vec<V3> = v.iter().map(|&p| mat_vec(&rot, p)).collect();
    let p = from_triangle_mesh(&rv, &t, 1.0)
        .unwrap()
        .principal()
        .unwrap();
    for k in 0..2 {
        let col = column(&p.axes, k);
        let big = (0..3)
            .max_by(|&a, &b| col[a].abs().total_cmp(&col[b].abs()))
            .unwrap();
        assert!(col[big] > 0.0, "axis {k} largest component is negative");
    }
    assert_eq!(det(&p.axes).signum(), 1.0);
    // Same input gives bit-identical output.
    let again = from_triangle_mesh(&rv, &t, 1.0)
        .unwrap()
        .principal()
        .unwrap();
    assert_eq!(p, again);
}

#[test]
fn isotropic_sphere_has_identity_axes() {
    let s = solid_sphere(1.5, 2.0).unwrap();
    let p = s.principal().unwrap();
    let i = s.inertia[0][0];
    assert_eq!(p.moments, [i, i, i]);
    assert_eq!(p.axes, [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    // Rotating an isotropic body leaves a triple eigenvalue.
    let pr = s
        .rotated(rotation([1.0, 1.0, 1.0], 0.7))
        .unwrap()
        .principal()
        .unwrap();
    assert_v3(pr.moments, [i, i, i], 1e-14, "isotropic moments");
    assert_principal_frame(
        &pr,
        &s.rotated(rotation([1.0, 1.0, 1.0], 0.7)).unwrap().inertia,
        1e-12,
    );
}

#[test]
fn repeated_eigenvalue_cylinder_recovers_unique_axis() {
    // Long thin cylinder: Iyy (axial) is the smallest, Ixx = Izz repeated.
    let cyl = solid_cylinder(0.5, 6.0, 1.0).unwrap();
    let rot = rotation([0.2, 0.9, -0.4], 1.1);
    let body = cyl.rotated(rot).unwrap();
    let p = body.principal().unwrap();
    assert_principal_frame(&p, &body.inertia, 1e-12);
    assert_scalar(p.moments[0], cyl.inertia[1][1], 1e-12, "axial");
    assert_scalar(p.moments[1], cyl.inertia[0][0], 1e-12, "side 1");
    assert_scalar(p.moments[2], cyl.inertia[0][0], 1e-12, "side 2");
    let axis = column(&rot, 1);
    assert!((dot(axis, column(&p.axes, 0)).abs() - 1.0).abs() <= 1e-12);
    // The repeated pair spans the plane orthogonal to the axis.
    assert!(dot(axis, column(&p.axes, 1)).abs() <= 1e-12);
    assert!(dot(axis, column(&p.axes, 2)).abs() <= 1e-12);
}

// ------------------------------------------------------------ invariants

#[test]
fn random_convex_hulls_satisfy_tensor_invariants() {
    let mut rng = Lcg(0x00C0_FFEE);
    for case in 0..40 {
        let (v, t) = random_hull(&mut rng, 8 + case % 10);
        let p = from_triangle_mesh(&v, &t, rng.range(0.1, 10.0))
            .unwrap_or_else(|e| panic!("hull {case}: {e}"));
        assert!(p.mass > 0.0);
        assert_valid_tensor(&p.inertia, &format!("hull {case}"));
        let pr = p.principal().unwrap();
        assert!(pr.moments[0] > 0.0, "hull {case}: not positive definite");
        let [a, b, c] = pr.moments;
        assert!(
            a + b >= c * (1.0 - 1e-12),
            "hull {case}: principal triangle inequality"
        );
        assert_principal_frame(&pr, &p.inertia, 1e-10);
        // Center lies inside the bounding box of the hull points.
        for k in 0..3 {
            let lo = v.iter().map(|q| q[k]).fold(f64::INFINITY, f64::min);
            let hi = v.iter().map(|q| q[k]).fold(f64::NEG_INFINITY, f64::max);
            assert!(p.center[k] > lo && p.center[k] < hi);
        }
    }
}

#[test]
fn result_is_independent_of_triangle_order() {
    let (v, t) = icosphere(1.0, 2);
    let base = from_triangle_mesh(&v, &t, 1.0).unwrap();
    let mut rng = Lcg(42);
    for _ in 0..5 {
        let mut shuffled = t.clone();
        for i in (1..shuffled.len()).rev() {
            let j = (rng.next_f64() * (i + 1) as f64) as usize;
            shuffled.swap(i, j.min(i));
        }
        let p = from_triangle_mesh(&v, &shuffled, 1.0).unwrap();
        assert_eq!(p, base, "triangle order changed the result");
    }
}

#[test]
fn analytic_tensors_are_valid() {
    let bodies = [
        solid_box([0.1, 5.0, 2.0], 1.0).unwrap(),
        solid_sphere(3.0, 0.5).unwrap(),
        solid_cylinder(0.2, 9.0, 2.0).unwrap(),
        solid_capsule(1.0, 3.0, 1.0).unwrap(),
    ];
    for (n, b) in bodies.iter().enumerate() {
        assert_valid_tensor(&b.inertia, &format!("body {n}"));
        assert!(b.principal().unwrap().moments[0] > 0.0);
    }
    let all = combine(&bodies).unwrap();
    assert_valid_tensor(&all.inertia, "combined");
}

// --------------------------------------------------------------- validation

#[test]
fn open_mesh_is_not_closed() {
    let (v, mut t) = box_mesh([0.0; 3], [1.0; 3]);
    t.pop();
    assert_eq!(from_triangle_mesh(&v, &t, 1.0), Err(MassError::NotClosed));
    // Non-manifold: an extra face on an existing edge.
    let (v, mut t) = box_mesh([0.0; 3], [1.0; 3]);
    t.push([0, 1, 7]);
    assert_eq!(from_triangle_mesh(&v, &t, 1.0), Err(MassError::NotClosed));
}

#[test]
fn closedness_check_is_optional() {
    // Tetrahedron with its z = 0 base face missing: with the check on the
    // mesh must be rejected. With it off the integrals run, but the missing
    // face's flux leaves a non-physical tensor (Ixx = Iyy < 0 about the
    // computed center), which the solid-body result check rejects.
    let v = vec![
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    let open = vec![[0, 1, 3], [0, 3, 2], [1, 2, 3]];
    assert_eq!(
        from_triangle_mesh(&v, &open, 1.0),
        Err(MassError::NotClosed)
    );
    assert_eq!(
        from_triangle_mesh_with(&v, &open, 1.0, true),
        Err(MassError::NotClosed)
    );
    assert_eq!(
        from_triangle_mesh_with(&v, &open, 1.0, false),
        Err(MassError::Degenerate)
    );
    let closed = vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]];
    assert_eq!(
        from_triangle_mesh_with(&v, &closed, 1.0, false),
        from_triangle_mesh(&v, &closed, 1.0)
    );
}

#[test]
fn flipped_winding_is_negative_volume() {
    let (v, t) = box_mesh([1.0, 2.0, 3.0], [1.0, 0.5, 2.0]);
    let flipped: Vec<[u32; 3]> = t.iter().map(|&[a, b, c]| [a, c, b]).collect();
    assert_eq!(
        from_triangle_mesh(&v, &flipped, 1.0),
        Err(MassError::NegativeVolume)
    );
}

#[test]
fn out_of_range_index_is_rejected() {
    let (v, mut t) = box_mesh([0.0; 3], [1.0; 3]);
    t[3] = [1, 2, 8];
    assert_eq!(
        from_triangle_mesh(&v, &t, 1.0),
        Err(MassError::IndexOutOfRange)
    );
    t[3] = [u32::MAX, 2, 3];
    assert_eq!(
        from_triangle_mesh(&v, &t, 1.0),
        Err(MassError::IndexOutOfRange)
    );
}

#[test]
fn non_positive_density_is_rejected() {
    let (v, t) = box_mesh([0.0; 3], [1.0; 3]);
    for d in [0.0, -0.0, -1.0] {
        assert_eq!(
            from_triangle_mesh(&v, &t, d),
            Err(MassError::NonPositiveDensity)
        );
        assert_eq!(solid_box([1.0; 3], d), Err(MassError::NonPositiveDensity));
        assert_eq!(solid_sphere(1.0, d), Err(MassError::NonPositiveDensity));
        assert_eq!(
            solid_cylinder(1.0, 1.0, d),
            Err(MassError::NonPositiveDensity)
        );
        assert_eq!(
            solid_capsule(1.0, 1.0, d),
            Err(MassError::NonPositiveDensity)
        );
    }
    for d in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(from_triangle_mesh(&v, &t, d), Err(MassError::NonFinite));
    }
}

#[test]
fn empty_mesh_is_rejected() {
    let (v, t) = box_mesh([0.0; 3], [1.0; 3]);
    assert_eq!(from_triangle_mesh(&[], &t, 1.0), Err(MassError::EmptyMesh));
    assert_eq!(from_triangle_mesh(&v, &[], 1.0), Err(MassError::EmptyMesh));
    assert_eq!(from_triangle_mesh(&[], &[], 1.0), Err(MassError::EmptyMesh));
}

#[test]
fn non_finite_and_degenerate_inputs_fail_closed() {
    let (mut v, t) = box_mesh([0.0; 3], [1.0; 3]);
    v[5][1] = f64::NAN;
    assert_eq!(from_triangle_mesh(&v, &t, 1.0), Err(MassError::NonFinite));
    v[5][1] = f64::INFINITY;
    assert_eq!(from_triangle_mesh(&v, &t, 1.0), Err(MassError::NonFinite));
    // Huge but finite coordinates overflow the integrals.
    let (v, t) = box_mesh([0.0; 3], [1e120; 3]);
    assert_eq!(from_triangle_mesh(&v, &t, 1.0), Err(MassError::NonFinite));
    // Closed but flat: a double-sided triangle encloses no volume.
    let flat_v = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let flat_t = vec![[0, 1, 2], [0, 2, 1]];
    assert_eq!(
        from_triangle_mesh(&flat_v, &flat_t, 1.0),
        Err(MassError::Degenerate)
    );
    // Analytic dimensions.
    assert_eq!(solid_box([1.0, 0.0, 1.0], 1.0), Err(MassError::Degenerate));
    assert_eq!(
        solid_box([1.0, f64::NAN, 1.0], 1.0),
        Err(MassError::NonFinite)
    );
    assert_eq!(solid_sphere(-1.0, 1.0), Err(MassError::Degenerate));
    assert_eq!(solid_cylinder(1.0, 0.0, 1.0), Err(MassError::Degenerate));
    assert_eq!(solid_capsule(1.0, -0.1, 1.0), Err(MassError::Degenerate));
    assert_eq!(
        solid_capsule(f64::INFINITY, 1.0, 1.0),
        Err(MassError::NonFinite)
    );
    // Operations on finite bodies with bad arguments.
    let s = solid_sphere(1.0, 1.0).unwrap();
    assert_eq!(
        s.translated([f64::NAN, 0.0, 0.0]),
        Err(MassError::NonFinite)
    );
    assert_eq!(
        s.inertia_about([0.0, f64::INFINITY, 0.0]),
        Err(MassError::NonFinite)
    );
    let mut broken = s;
    broken.inertia[0][1] = f64::NAN;
    assert_eq!(broken.principal(), Err(MassError::NonFinite));
}

#[test]
fn errors_display_meaningful_text() {
    let all = [
        MassError::EmptyMesh,
        MassError::IndexOutOfRange,
        MassError::NonPositiveDensity,
        MassError::NotClosed,
        MassError::NegativeVolume,
        MassError::NonFinite,
        MassError::Degenerate,
    ];
    let texts: Vec<String> = all.iter().map(|e| e.to_string()).collect();
    for (i, a) in texts.iter().enumerate() {
        assert!(!a.is_empty());
        for b in &texts[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

// ------------------------------------------------------- HR-G2203 regressions

/// `R diag(1, 2, 3) Rᵀ` scaled by `s`, with R a generic rotation.
fn scaled_rotated_tensor(s: f64) -> (M3, M3) {
    let r = rotation([0.3, -0.7, 0.5], 0.9);
    let d = [1.0, 2.0, 3.0];
    let mut out = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            let v: f64 = (0..3).map(|k| r[i][k] * d[k] * r[j][k]).sum();
            out[i][j] = v * s;
        }
    }
    (out, r)
}

#[test]
fn principal_survives_huge_and_tiny_tensors() {
    // Squaring entries of these tensors overflows (1e200) or underflows
    // (1e-268, 1e-160) in f64; the Jacobi solver must still find the moments
    // and axes instead of returning NaN or zeros with identity axes.
    for (mass, s) in [(1.0, 1e200), (4.8e-169, 1e-268), (1.0, 1e-160)] {
        let (inertia, r) = scaled_rotated_tensor(s);
        let props = MassProps {
            mass,
            center: [0.0; 3],
            inertia,
        };
        let p = props.principal().expect("principal");
        assert_v3(
            [p.moments[0] / s, p.moments[1] / s, p.moments[2] / s],
            [1.0, 2.0, 3.0],
            1e-12,
            &format!("moments at scale {s:e}"),
        );
        assert_principal_frame(&p, &inertia, 1e-12);
        for k in 0..3 {
            let got = dot(column(&p.axes, k), column(&r, k)).abs();
            assert_scalar(got, 1.0, 1e-12, &format!("axis {k} at scale {s:e}"));
        }
    }
    // A small but representable analytic body also has well-defined axes.
    let tiny = solid_box([1e-50, 2e-50, 3e-50], 1.0).expect("tiny box");
    let p = tiny.principal().expect("tiny principal");
    let mut diag = [tiny.inertia[0][0], tiny.inertia[1][1], tiny.inertia[2][2]];
    diag.sort_by(f64::total_cmp);
    assert_v3(
        [
            p.moments[0] / diag[0],
            p.moments[1] / diag[1],
            p.moments[2] / diag[2],
        ],
        [1.0; 3],
        1e-12,
        "tiny box moments",
    );
}

#[test]
fn inconsistently_wound_closed_meshes_are_not_closed() {
    let (v, t) = box_mesh([0.0; 3], [1.0; 3]);
    // One -z face flipped: every undirected edge is still shared twice and
    // the x-flux volume is still +8, but the surface is not oriented.
    let mut one = t.clone();
    one[0] = [0, 1, 2];
    assert_eq!(from_triangle_mesh(&v, &one, 1.0), Err(MassError::NotClosed));
    // Both -z faces flipped.
    let mut both = one.clone();
    both[1] = [1, 3, 2];
    assert_eq!(
        from_triangle_mesh(&v, &both, 1.0),
        Err(MassError::NotClosed)
    );
    // Duplicate same-wound faces: each undirected edge twice, same direction.
    let dup_v = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let dup_t = vec![[0, 1, 2], [0, 1, 2]];
    assert_eq!(
        from_triangle_mesh(&dup_v, &dup_t, 1.0),
        Err(MassError::NotClosed)
    );
    // Non-orientable: a tetrahedron with one face flipped.
    let tv = vec![
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    let tt = vec![[0, 1, 2], [0, 1, 3], [0, 3, 2], [1, 2, 3]];
    assert_eq!(from_triangle_mesh(&tv, &tt, 1.0), Err(MassError::NotClosed));
    // A collapsed edge is never part of a closed surface.
    let mut collapsed = t.clone();
    collapsed.push([0, 0, 1]);
    assert_eq!(
        from_triangle_mesh(&v, &collapsed, 1.0),
        Err(MassError::NotClosed)
    );
    // Consistent windings still work: outward gives the box, uniformly
    // inward reaches the negative-volume check.
    let ok = from_triangle_mesh(&v, &t, 1.0).expect("outward box");
    assert_props(&ok, &solid_box([1.0; 3], 1.0).unwrap(), 1e-14);
    let inward: Vec<[u32; 3]> = t.iter().map(|&[a, b, c]| [a, c, b]).collect();
    assert_eq!(
        from_triangle_mesh(&v, &inward, 1.0),
        Err(MassError::NegativeVolume)
    );
}

#[test]
fn underflowed_mass_or_inertia_is_degenerate() {
    // Mass underflows to zero.
    assert_eq!(solid_box([1e-110; 3], 1.0), Err(MassError::Degenerate));
    assert_eq!(solid_sphere(1e-110, 1.0), Err(MassError::Degenerate));
    assert_eq!(
        solid_cylinder(1e-110, 1e-110, 1.0),
        Err(MassError::Degenerate)
    );
    assert_eq!(
        solid_capsule(1e-110, 1e-110, 1.0),
        Err(MassError::Degenerate)
    );
    let (v, t) = box_mesh([0.0; 3], [1e-60; 3]);
    assert_eq!(
        from_triangle_mesh(&v, &t, 1e-200),
        Err(MassError::Degenerate)
    );
    // Mass is positive but the inertia underflows to zero.
    let b = solid_box([1e-100; 3], 1.0);
    assert_eq!(b, Err(MassError::Degenerate));
    assert_eq!(solid_sphere(1e-100, 1.0), Err(MassError::Degenerate));
    let (v, t) = box_mesh([0.0; 3], [1e-80; 3]);
    assert_eq!(from_triangle_mesh(&v, &t, 1.0), Err(MassError::Degenerate));
    // Every accepted body supports every operation.
    for body in [
        solid_box([1e-50; 3], 1.0).unwrap(),
        solid_sphere(1e-50, 1.0).unwrap(),
        solid_cylinder(1e-50, 1e-50, 1.0).unwrap(),
        solid_capsule(1e-50, 1e-50, 1.0).unwrap(),
    ] {
        assert!(body.mass > 0.0);
        body.translated([1.0, 2.0, 3.0]).expect("translated");
        body.rotated(rotation([1.0, 1.0, 0.0], 0.4))
            .expect("rotated");
        body.inertia_about([1.0, 0.0, 0.0]).expect("inertia_about");
        body.principal().expect("principal");
        combine(&[body, body]).expect("combine");
    }
}

#[test]
fn combine_handles_subnormal_masses() {
    let point = |mass: f64, center: V3| MassProps {
        mass,
        center,
        inertia: [[1e-300, 0.0, 0.0], [0.0, 1e-300, 0.0], [0.0, 0.0, 1e-300]],
    };
    for center in [[0.0; 3], [1.0, -2.0, 3.0]] {
        let single = point(1e-315, center);
        let merged = combine(&[single]).expect("single subnormal body");
        assert_eq!(merged.mass, single.mass);
        assert_v3(merged.center, center, 1e-15, "single center");
        assert_m3(&merged.inertia, &single.inertia, 1e-15, "single inertia");
    }
    // Two equal subnormal bodies merge at their midpoint.
    let merged = combine(&[point(1e-315, [0.0; 3]), point(1e-315, [2.0, 4.0, -6.0])])
        .expect("two subnormal bodies");
    assert_v3(merged.center, [1.0, 2.0, -3.0], 1e-15, "midpoint");
}
