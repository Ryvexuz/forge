use destruction::convex_plane_slice::{ConvexPoly, Plane, SliceError, SliceResult, Vec3, slice};

const EPS: f64 = 1e-9;

// ---------------------------------------------------------------------------
// Fixtures and helpers
// ---------------------------------------------------------------------------

fn v(x: f64, y: f64, z: f64) -> Vec3 {
    Vec3::new(x, y, z)
}

/// Axis-aligned box; vertex `i` has bits (x, y, z) = (i & 1, i & 2, i & 4).
fn aabb(min: Vec3, max: Vec3) -> ConvexPoly {
    let vertices = (0..8)
        .map(|i| {
            v(
                if i & 1 == 0 { min.x } else { max.x },
                if i & 2 == 0 { min.y } else { max.y },
                if i & 4 == 0 { min.z } else { max.z },
            )
        })
        .collect();
    let faces = vec![
        vec![0, 4, 6, 2],
        vec![1, 3, 7, 5],
        vec![0, 1, 5, 4],
        vec![2, 6, 7, 3],
        vec![0, 2, 3, 1],
        vec![4, 5, 7, 6],
    ];
    ConvexPoly::new(vertices, faces).expect("valid box")
}

fn unit_cube() -> ConvexPoly {
    aabb(v(0.0, 0.0, 0.0), v(1.0, 1.0, 1.0))
}

fn tetra() -> ConvexPoly {
    ConvexPoly::new(
        vec![
            v(0.0, 0.0, 0.0),
            v(1.0, 0.0, 0.0),
            v(0.0, 1.0, 0.0),
            v(0.0, 0.0, 1.0),
        ],
        vec![vec![0, 2, 1], vec![0, 1, 3], vec![0, 3, 2], vec![1, 2, 3]],
    )
    .expect("valid tetra")
}

fn plane(n: (f64, f64, f64), offset: f64) -> Plane {
    Plane::new(v(n.0, n.1, n.2), offset).expect("valid plane")
}

fn both(result: &SliceResult) -> (&ConvexPoly, &ConvexPoly) {
    (
        result.above.as_ref().expect("above half"),
        result.below.as_ref().expect("below half"),
    )
}

fn close(a: f64, b: f64, rel: f64) -> bool {
    (a - b).abs() <= rel * a.abs().max(b.abs()).max(f64::MIN_POSITIVE)
}

/// Newell normal (length = twice the polygon area).
fn newell(poly: &ConvexPoly, face: &[usize]) -> Vec3 {
    let mut n = Vec3::zero();
    for (k, &i) in face.iter().enumerate() {
        let a = poly.vertices[i];
        let b = poly.vertices[face[(k + 1) % face.len()]];
        n = n + (a - poly.vertices[face[0]]).cross(b - poly.vertices[face[0]]);
    }
    n
}

fn face_area(poly: &ConvexPoly, face: &[usize]) -> f64 {
    newell(poly, face).length() * 0.5
}

fn bbox_diag(poly: &ConvexPoly) -> f64 {
    let mut lo = poly.vertices[0];
    let mut hi = poly.vertices[0];
    for p in &poly.vertices {
        lo = v(lo.x.min(p.x), lo.y.min(p.y), lo.z.min(p.z));
        hi = v(hi.x.max(p.x), hi.y.max(p.y), hi.z.max(p.z));
    }
    (hi - lo).length()
}

/// Every face has >= 3 distinct indices, is planar, convex and winds outward; volume > 0.
fn assert_well_formed(poly: &ConvexPoly) {
    let volume = poly.volume();
    assert!(volume > 0.0, "volume {volume} must be positive");
    assert!(poly.faces.len() >= 4 && poly.vertices.len() >= 4);
    let centre = poly.centroid();
    let diag = bbox_diag(poly);
    let tol = 1e-9 * diag;
    for face in &poly.faces {
        assert!(face.len() >= 3, "face {face:?} too small");
        let mut sorted = face.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), face.len(), "face {face:?} repeats a vertex");
        let n = newell(poly, face);
        let len = n.length();
        assert!(len > 0.0, "face {face:?} has zero area");
        let unit = n * (1.0 / len);
        let p0 = poly.vertices[face[0]];
        for &i in face {
            let d = unit.dot(poly.vertices[i] - p0);
            assert!(d.abs() <= tol, "face {face:?} not planar ({d})");
        }
        for k in 0..face.len() {
            let a = poly.vertices[face[k]];
            let b = poly.vertices[face[(k + 1) % face.len()]];
            let c = poly.vertices[face[(k + 2) % face.len()]];
            let turn = (b - a).cross(c - b).dot(unit);
            assert!(turn >= -tol * diag, "face {face:?} not convex ({turn})");
        }
        let fc = face
            .iter()
            .fold(Vec3::zero(), |acc, &i| acc + poly.vertices[i])
            * (1.0 / face.len() as f64);
        assert!(unit.dot(fc - centre) > 0.0, "face {face:?} winds inward");
    }
}

/// Both halves are well formed and their volumes sum to the input volume.
fn assert_conserves(input: &ConvexPoly, result: &SliceResult) {
    let (above, below) = both(result);
    assert_well_formed(above);
    assert_well_formed(below);
    let sum = above.volume() + below.volume();
    assert!(
        close(sum, input.volume(), 1e-9),
        "volume {sum} != {}",
        input.volume()
    );
}

/// Faces of `poly` lying in `plane`.
fn cap_faces<'a>(poly: &'a ConvexPoly, p: &Plane, tol: f64) -> Vec<&'a Vec<usize>> {
    poly.faces
        .iter()
        .filter(|f| {
            f.iter()
                .all(|&i| p.signed_distance(poly.vertices[i]).abs() <= tol)
        })
        .collect()
}

fn rotate(p: Vec3, axis: Vec3, angle: f64) -> Vec3 {
    let k = axis * (1.0 / axis.length());
    let (s, c) = angle.sin_cos();
    p * c + k.cross(p) * s + k * (k.dot(p) * (1.0 - c))
}

fn bits(poly: &ConvexPoly) -> (Vec<[u64; 3]>, Vec<Vec<usize>>) {
    (
        poly.vertices
            .iter()
            .map(|p| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()])
            .collect(),
        poly.faces.clone(),
    )
}

// ---------------------------------------------------------------------------
// Axis cuts
// ---------------------------------------------------------------------------

#[test]
fn unit_cube_halved_on_x() {
    let cube = unit_cube();
    let r = slice(&cube, &plane((1.0, 0.0, 0.0), 0.5), EPS).unwrap();
    assert_conserves(&cube, &r);
    let (above, below) = both(&r);
    assert!(close(above.volume(), 0.5, 1e-12));
    assert!(close(below.volume(), 0.5, 1e-12));
    assert!(above.vertices.iter().all(|p| p.x >= 0.5));
    assert!(below.vertices.iter().all(|p| p.x <= 0.5));
    assert_eq!(above.faces.len(), 6);
    assert_eq!(below.faces.len(), 6);
}

#[test]
fn unit_cube_halved_on_y() {
    let cube = unit_cube();
    let r = slice(&cube, &plane((0.0, 1.0, 0.0), 0.5), EPS).unwrap();
    assert_conserves(&cube, &r);
    let (above, below) = both(&r);
    assert!(close(above.volume(), 0.5, 1e-12));
    assert!(close(below.volume(), 0.5, 1e-12));
    assert_eq!(above.vertices.len(), 8);
}

#[test]
fn unit_cube_halved_on_z() {
    let cube = unit_cube();
    let r = slice(&cube, &plane((0.0, 0.0, 1.0), 0.5), EPS).unwrap();
    assert_conserves(&cube, &r);
    let (above, below) = both(&r);
    assert!(close(above.volume(), 0.5, 1e-12));
    assert!(close(below.volume(), 0.5, 1e-12));
}

#[test]
fn negative_normal_swaps_halves() {
    let cube = unit_cube();
    let r = slice(&cube, &plane((0.0, 0.0, -1.0), -0.25), EPS).unwrap();
    assert_conserves(&cube, &r);
    let (above, below) = both(&r);
    // Above means -z >= -0.25, i.e. z <= 0.25.
    assert!(close(above.volume(), 0.25, 1e-12));
    assert!(close(below.volume(), 0.75, 1e-12));
    assert!(above.vertices.iter().all(|p| p.z <= 0.25 + 1e-15));
}

#[test]
fn plane_new_normalises_and_rescales_offset() {
    let p = Plane::new(v(0.0, 0.0, 2.0), 1.0).unwrap();
    assert_eq!(p.normal, v(0.0, 0.0, 1.0));
    assert_eq!(p.offset, 0.5);
    let p = Plane::new(v(3.0, 4.0, 0.0), 10.0).unwrap();
    assert!(close(p.normal.length(), 1.0, 1e-15));
    assert!(close(p.offset, 2.0, 1e-15));
}

// ---------------------------------------------------------------------------
// Oblique cuts
// ---------------------------------------------------------------------------

#[test]
fn diagonal_cut_through_cube_edges() {
    // x + y = 1 passes through the edges x=1,y=0 and x=0,y=1: two triangular prisms.
    let cube = unit_cube();
    let p = plane((1.0, 1.0, 0.0), 1.0);
    let r = slice(&cube, &p, EPS).unwrap();
    assert_conserves(&cube, &r);
    let (above, below) = both(&r);
    assert!(close(above.volume(), 0.5, 1e-12));
    assert!(close(below.volume(), 0.5, 1e-12));
    // Each prism: 6 vertices, 5 faces (no slivers from the touched edges).
    assert_eq!(above.vertices.len(), 6);
    assert_eq!(above.faces.len(), 5);
    assert_eq!(below.vertices.len(), 6);
    assert_eq!(below.faces.len(), 5);
    let cap = cap_faces(above, &p, 1e-12);
    assert_eq!(cap.len(), 1);
    assert!(close(face_area(above, cap[0]), 2f64.sqrt(), 1e-12));
}

#[test]
fn hexagonal_cross_section_from_body_diagonal_cut() {
    let cube = unit_cube();
    let p = plane((1.0, 1.0, 1.0), 1.5);
    let r = slice(&cube, &p, EPS).unwrap();
    assert_conserves(&cube, &r);
    let (above, below) = both(&r);
    assert!(close(above.volume(), 0.5, 1e-12));
    assert!(close(below.volume(), 0.5, 1e-12));
    let expected = 3.0 * 3f64.sqrt() / 4.0;
    for half in [above, below] {
        let cap = cap_faces(half, &p, 1e-12);
        assert_eq!(cap.len(), 1);
        assert_eq!(cap[0].len(), 6, "cap must be a hexagon");
        assert!(close(face_area(half, cap[0]), expected, 1e-12));
    }
    // Opposite windings: the cap normals point in opposite directions.
    let na = newell(above, cap_faces(above, &p, 1e-12)[0]);
    let nb = newell(below, cap_faces(below, &p, 1e-12)[0]);
    assert!(na.dot(p.normal) < 0.0);
    assert!(nb.dot(p.normal) > 0.0);
}

#[test]
fn square_cap_area_matches_cross_section() {
    let cube = unit_cube();
    let p = plane((0.0, 1.0, 0.0), 0.3);
    let r = slice(&cube, &p, EPS).unwrap();
    let (above, below) = both(&r);
    for half in [above, below] {
        let cap = cap_faces(half, &p, 1e-12);
        assert_eq!(cap.len(), 1);
        assert_eq!(cap[0].len(), 4);
        assert!(close(face_area(half, cap[0]), 1.0, 1e-12));
    }
    assert!(close(above.volume(), 0.7, 1e-12));
    assert!(close(below.volume(), 0.3, 1e-12));
}

#[test]
fn tetrahedron_oblique_cut_conserves_volume() {
    let t = tetra();
    let r = slice(&t, &plane((1.0, 0.2, -0.3), 0.25), EPS).unwrap();
    assert_conserves(&t, &r);
    assert!(close(t.volume(), 1.0 / 6.0, 1e-14));
}

// ---------------------------------------------------------------------------
// Touching, coincident and missing planes
// ---------------------------------------------------------------------------

#[test]
fn tetrahedron_vertex_touching_cut_has_no_sliver() {
    let t = tetra();
    // z = 1 touches only the apex.
    let r = slice(&t, &plane((0.0, 0.0, 1.0), 1.0), EPS).unwrap();
    assert!(r.above.is_none());
    assert_eq!(r.below.as_ref(), Some(&t));
    // x + y + z = 0 touches only the origin vertex from below.
    let r = slice(&t, &plane((1.0, 1.0, 1.0), 0.0), EPS).unwrap();
    assert!(r.below.is_none());
    assert_eq!(r.above.as_ref(), Some(&t));
}

#[test]
fn edge_touching_cut_has_no_sliver() {
    let cube = unit_cube();
    // x + y = 2 touches only the edge x = y = 1.
    let r = slice(&cube, &plane((1.0, 1.0, 0.0), 2.0), EPS).unwrap();
    assert!(r.above.is_none());
    assert_eq!(r.below.as_ref(), Some(&cube));
}

#[test]
fn face_coincident_cut_gives_no_zero_volume_half() {
    let cube = unit_cube();
    let r = slice(&cube, &plane((0.0, 0.0, 1.0), 1.0), EPS).unwrap();
    assert!(r.above.is_none());
    assert_eq!(r.below.as_ref(), Some(&cube));
    let r = slice(&cube, &plane((1.0, 0.0, 0.0), 0.0), EPS).unwrap();
    assert!(r.below.is_none());
    assert_eq!(r.above.as_ref(), Some(&cube));
}

#[test]
fn plane_missing_above_returns_clone_below() {
    let cube = unit_cube();
    let r = slice(&cube, &plane((0.3, 0.4, 1.0), 5.0), EPS).unwrap();
    assert!(r.above.is_none());
    assert_eq!(r.below, Some(cube));
}

#[test]
fn plane_missing_below_returns_clone_above() {
    let cube = unit_cube();
    let r = slice(&cube, &plane((0.3, 0.4, 1.0), -5.0), EPS).unwrap();
    assert!(r.below.is_none());
    assert_eq!(r.above, Some(cube));
}

#[test]
fn near_parallel_plane_snaps_within_eps() {
    let cube = unit_cube();
    // Tilted by 1e-12 about the top face: every top vertex is within eps of the plane.
    let p = plane((1e-12, 0.0, 1.0), 1.0);
    let r = slice(&cube, &p, 1e-9).unwrap();
    assert!(r.above.is_none());
    assert_eq!(r.below.as_ref(), Some(&cube));

    // Same tilt at mid height: snapped cap vertices lie exactly on the plane.
    let p = plane((1e-12, 0.0, 1.0), 0.5);
    let r = slice(&cube, &p, 1e-9).unwrap();
    assert_conserves(&cube, &r);
    let (above, _) = both(&r);
    let cap = cap_faces(above, &p, 1e-15);
    assert_eq!(cap.len(), 1);
    assert_eq!(cap[0].len(), 4);

    // A vertex 1e-10 below the cut plane is snapped onto it, so it is shared, not clipped.
    let r = slice(&cube, &plane((0.0, 0.0, 1.0), 1.0 + 1e-10), 1e-9).unwrap();
    assert!(r.above.is_none());
}

#[test]
fn snapped_edge_is_shared_not_split() {
    // The plane passes ~7e-12 from the edge x=1, y=0: that edge snaps onto the plane and every
    // other vertex is below, so the plane only touches the cube.
    let cube = unit_cube();
    let r = slice(&cube, &plane((1.0, -1.0, 0.0), 1.0 - 1e-11), 1e-9).unwrap();
    assert!(r.above.is_none());
    assert_eq!(r.below.as_ref(), Some(&cube));
}

#[test]
fn small_corner_cut_yields_tetrahedron_without_duplicates() {
    let cube = unit_cube();
    let delta = 1e-3;
    let p = plane((1.0, 1.0, 1.0), 3.0 - delta);
    let r = slice(&cube, &p, EPS).unwrap();
    assert_conserves(&cube, &r);
    let (above, below) = both(&r);
    assert_eq!(above.vertices.len(), 4);
    assert_eq!(above.faces.len(), 4);
    assert!(close(above.volume(), delta * delta * delta / 6.0, 1e-6));
    assert_eq!(below.vertices.len(), 10);
    assert_eq!(below.faces.len(), 7);
    for half in [above, below] {
        for (i, a) in half.vertices.iter().enumerate() {
            for b in &half.vertices[i + 1..] {
                assert!((*a - *b).length() > EPS, "duplicate vertices {a:?} {b:?}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Mass properties and orientation
// ---------------------------------------------------------------------------

#[test]
fn centroid_of_halves_weighted_sum_equals_original() {
    let cube = unit_cube();
    let original = cube.centroid();
    assert!((original - v(0.5, 0.5, 0.5)).length() < 1e-15);
    for (n, off) in [
        ((1.0, 0.0, 0.0), 0.3),
        ((1.0, 1.0, 1.0), 1.1),
        ((0.2, -0.7, 0.4), 0.05),
    ] {
        let r = slice(&cube, &plane(n, off), EPS).unwrap();
        let (above, below) = both(&r);
        let va = above.volume();
        let vb = below.volume();
        let weighted = (above.centroid() * va + below.centroid() * vb) * (1.0 / (va + vb));
        assert!(
            (weighted - original).length() < 1e-12,
            "weighted centroid {weighted:?}"
        );
    }
}

#[test]
fn all_output_faces_wind_outward() {
    let cube = unit_cube();
    let t = tetra();
    for (poly, n, off) in [
        (&cube, (0.3, 0.5, 0.8), 0.7),
        (&cube, (-1.0, 2.0, 0.5), 0.4),
        (&t, (0.0, 1.0, 1.0), 0.5),
        (&t, (1.0, -1.0, 0.0), 0.0),
    ] {
        let r = slice(poly, &plane(n, off), EPS).unwrap();
        assert_conserves(poly, &r);
    }
}

#[test]
fn eight_octants_sum_to_unit_volume() {
    let cube = unit_cube();
    let mut pieces = vec![cube.clone()];
    for axis in [(1.0, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 1.0)] {
        let p = plane(axis, 0.5);
        let mut next = Vec::new();
        for piece in &pieces {
            let r = slice(piece, &p, EPS).unwrap();
            assert_conserves(piece, &r);
            let (above, below) = both(&r);
            next.push(above.clone());
            next.push(below.clone());
        }
        pieces = next;
    }
    assert_eq!(pieces.len(), 8);
    let total: f64 = pieces.iter().map(ConvexPoly::volume).sum();
    assert!(close(total, 1.0, 1e-12));
    for piece in &pieces {
        assert_well_formed(piece);
        assert!(close(piece.volume(), 0.125, 1e-12));
    }
}

#[test]
fn rotated_cube_halved_through_centre() {
    let cube = unit_cube();
    let axis = v(0.3, -0.8, 0.5);
    let angle = 0.7;
    let centre = v(0.5, 0.5, 0.5);
    let rotated = ConvexPoly::new(
        cube.vertices
            .iter()
            .map(|&p| rotate(p - centre, axis, angle) + v(2.0, -1.0, 3.0))
            .collect(),
        cube.faces.clone(),
    )
    .unwrap();
    assert!(close(rotated.volume(), 1.0, 1e-12));
    let n = rotate(v(1.0, 0.0, 0.0), axis, angle);
    let c = v(2.0, -1.0, 3.0);
    let p = Plane::new(n, n.dot(c)).unwrap();
    let r = slice(&rotated, &p, EPS).unwrap();
    assert_conserves(&rotated, &r);
    let (above, below) = both(&r);
    assert!(close(above.volume(), 0.5, 1e-12));
    assert!(close(below.volume(), 0.5, 1e-12));
    let cap = cap_faces(above, &p, 1e-12);
    assert_eq!(cap.len(), 1);
    assert!(close(face_area(above, cap[0]), 1.0, 1e-12));
}

// ---------------------------------------------------------------------------
// Validation errors
// ---------------------------------------------------------------------------

#[test]
fn zero_normal_is_rejected() {
    assert_eq!(
        Plane::new(v(0.0, 0.0, 0.0), 1.0),
        Err(SliceError::ZeroNormal)
    );
    let bad = Plane {
        normal: v(0.0, 0.0, 0.0),
        offset: 0.0,
    };
    assert_eq!(slice(&unit_cube(), &bad, EPS), Err(SliceError::ZeroNormal));
}

#[test]
fn nan_and_infinite_plane_values_are_rejected() {
    assert_eq!(
        Plane::new(v(0.0, 0.0, 1.0), f64::NAN),
        Err(SliceError::NonFinite)
    );
    assert_eq!(
        Plane::new(v(f64::INFINITY, 0.0, 1.0), 0.0),
        Err(SliceError::NonFinite)
    );
    let bad = Plane {
        normal: v(0.0, 0.0, 1.0),
        offset: f64::NAN,
    };
    assert_eq!(slice(&unit_cube(), &bad, EPS), Err(SliceError::NonFinite));
}

#[test]
fn invalid_eps_is_rejected() {
    let cube = unit_cube();
    let p = plane((0.0, 0.0, 1.0), 0.5);
    assert_eq!(slice(&cube, &p, 0.0), Err(SliceError::Degenerate));
    assert_eq!(slice(&cube, &p, -1e-9), Err(SliceError::Degenerate));
    assert_eq!(slice(&cube, &p, f64::NAN), Err(SliceError::NonFinite));
    assert_eq!(slice(&cube, &p, f64::INFINITY), Err(SliceError::NonFinite));
}

#[test]
fn bad_face_index_is_rejected() {
    let cube = unit_cube();
    let mut faces = cube.faces.clone();
    faces[2][1] = 8;
    assert_eq!(
        ConvexPoly::new(cube.vertices.clone(), faces.clone()),
        Err(SliceError::InvalidFaceIndex)
    );
    let raw = ConvexPoly {
        vertices: cube.vertices.clone(),
        faces,
    };
    assert_eq!(
        slice(&raw, &plane((0.0, 0.0, 1.0), 0.5), EPS),
        Err(SliceError::InvalidFaceIndex)
    );
}

#[test]
fn fewer_than_four_vertices_is_rejected() {
    let err = ConvexPoly::new(
        vec![v(0.0, 0.0, 0.0), v(1.0, 0.0, 0.0), v(0.0, 1.0, 0.0)],
        vec![vec![0, 1, 2], vec![0, 2, 1], vec![0, 1, 2], vec![0, 2, 1]],
    );
    assert_eq!(err, Err(SliceError::TooFewVertices));
}

#[test]
fn malformed_polyhedra_are_rejected() {
    let cube = unit_cube();
    // Non-finite coordinate.
    let mut verts = cube.vertices.clone();
    verts[3].y = f64::NAN;
    assert_eq!(
        ConvexPoly::new(verts, cube.faces.clone()),
        Err(SliceError::NonFinite)
    );
    // Too few faces.
    assert_eq!(
        ConvexPoly::new(cube.vertices.clone(), cube.faces[..3].to_vec()),
        Err(SliceError::Degenerate)
    );
    // Inside-out winding has negative volume and is refused by slice.
    let inverted = ConvexPoly::new(
        cube.vertices.clone(),
        cube.faces
            .iter()
            .map(|f| f.iter().rev().copied().collect())
            .collect(),
    )
    .unwrap();
    assert!(inverted.volume() < 0.0);
    assert_eq!(
        slice(&inverted, &plane((0.0, 0.0, 1.0), 0.5), EPS),
        Err(SliceError::Degenerate)
    );
}

// ---------------------------------------------------------------------------
// Determinism and scale
// ---------------------------------------------------------------------------

#[test]
fn two_runs_are_bitwise_identical() {
    let cube = unit_cube();
    let p = plane((0.31, -0.77, 0.54), 0.12);
    let a = slice(&cube, &p, EPS).unwrap();
    let b = slice(&cube, &p, EPS).unwrap();
    let (aa, ab) = both(&a);
    let (ba, bb) = both(&b);
    assert_eq!(bits(aa), bits(ba));
    assert_eq!(bits(ab), bits(bb));
}

fn scaled_cube_check(scale: f64, shift: Vec3) {
    let lo = shift;
    let hi = shift + v(scale, scale, scale);
    let cube = aabb(lo, hi);
    let n = v(1.0, 1.0, 1.0);
    let centre = shift + v(0.5, 0.5, 0.5) * scale;
    let p = Plane::new(n, n.dot(centre)).unwrap();
    let r = slice(&cube, &p, 1e-9 * scale).unwrap();
    assert_conserves(&cube, &r);
    let (above, below) = both(&r);
    let full = scale * scale * scale;
    assert!(close(above.volume(), 0.5 * full, 1e-9));
    assert!(close(below.volume(), 0.5 * full, 1e-9));
    let cap = cap_faces(above, &p, 1e-9 * scale);
    assert_eq!(cap.len(), 1);
    assert_eq!(cap[0].len(), 6);
    let expected = 3.0 * 3f64.sqrt() / 4.0 * scale * scale;
    assert!(close(face_area(above, cap[0]), expected, 1e-9));
}

#[test]
fn large_coordinates_scale_invariant() {
    scaled_cube_check(1e6, v(1e6, -2e6, 3e6));
}

#[test]
fn tiny_coordinates_scale_invariant() {
    scaled_cube_check(1e-6, v(1e-6, -2e-6, 3e-6));
}

#[test]
fn errors_display_and_never_panic_on_garbage() {
    for e in [
        SliceError::NonFinite,
        SliceError::ZeroNormal,
        SliceError::Degenerate,
        SliceError::TooFewVertices,
        SliceError::InvalidFaceIndex,
    ] {
        assert!(!e.to_string().is_empty());
    }
    // Flat "polyhedron": four coplanar points with valid-looking faces.
    let flat = ConvexPoly::new(
        vec![
            v(0.0, 0.0, 0.0),
            v(1.0, 0.0, 0.0),
            v(1.0, 1.0, 0.0),
            v(0.0, 1.0, 0.0),
        ],
        vec![vec![0, 1, 2], vec![0, 2, 3], vec![0, 3, 2], vec![0, 2, 1]],
    )
    .unwrap();
    assert_eq!(
        slice(&flat, &plane((0.0, 0.0, 1.0), 0.0), EPS),
        Err(SliceError::Degenerate)
    );
    // Empty face list on a raw struct.
    let raw = ConvexPoly {
        vertices: unit_cube().vertices,
        faces: vec![vec![], vec![], vec![], vec![]],
    };
    assert_eq!(
        slice(&raw, &plane((0.0, 0.0, 1.0), 0.5), EPS),
        Err(SliceError::Degenerate)
    );
}
