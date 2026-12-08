use mesh_kernel::attr::AttrError;
use mesh_kernel::halfedge::Mesh;
use mesh_kernel::subdiv::{
    catmull_clark, try_catmull_clark, try_catmull_clark_open_uv, AttributedPolyMesh, PolyMesh,
};
use mesh_kernel::tangent::compute_corner_tangents;
use mesh_kernel::vec3::Vec3;
use std::collections::BTreeSet;

fn cube() -> PolyMesh {
    PolyMesh {
        vertices: [
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, 1.0, -1.0],
            [-1.0, 1.0, -1.0],
            [-1.0, -1.0, 1.0],
            [1.0, -1.0, 1.0],
            [1.0, 1.0, 1.0],
            [-1.0, 1.0, 1.0],
        ]
        .map(|[x, y, z]| Vec3::new(x, y, z))
        .to_vec(),
        faces: vec![
            vec![0, 3, 2, 1],
            vec![4, 5, 6, 7],
            vec![0, 1, 5, 4],
            vec![3, 7, 6, 2],
            vec![0, 4, 7, 3],
            vec![1, 2, 6, 5],
        ],
    }
}

fn counts(mesh: &PolyMesh, expected: (usize, usize, usize)) {
    let mut edges = BTreeSet::new();
    for face in &mesh.faces {
        for i in 0..face.len() {
            let (a, b) = (face[i], face[(i + 1) % face.len()]);
            edges.insert((a.min(b), a.max(b)));
        }
    }
    assert_eq!(
        (mesh.vertices.len(), edges.len(), mesh.faces.len()),
        expected
    );
    assert_eq!(
        mesh.vertices.len() as i128 - edges.len() as i128 + mesh.faces.len() as i128,
        2
    );
    assert!(mesh.to_mesh().unwrap().is_watertight());
}

#[test]
fn catmull_clark_cube_counts() {
    let original = cube();
    counts(&original, (8, 12, 6));
    assert_eq!(catmull_clark(&original, 0), original);
    let one = catmull_clark(&original, 1);
    counts(&one, (26, 48, 24));
    counts(&catmull_clark(&original, 2), (98, 192, 96));
    // At a cube corner F=P/3, R=2P/3, n=3, hence P'=5P/9.
    // Removing the F term yields 4P/9 and fails this position assertion,
    // even though all topology counts remain unchanged.
    for (p, q) in original.vertices.iter().zip(&one.vertices) {
        assert_ne!(p, q);
        for (a, b) in [(p.x, q.x), (p.y, q.y), (p.z, q.z)] {
            assert!((b - a * (5.0 / 9.0)).abs() <= 16.0 * f64::EPSILON);
        }
    }
    let triangles = original.to_mesh().unwrap();
    let triangle_cube = PolyMesh::from_mesh(&triangles);
    counts(&triangle_cube, (8, 18, 12));
    counts(&catmull_clark(&triangle_cube, 1), (38, 72, 36));
    let (vertices, faces) = triangles.to_triangles();
    assert_eq!(
        triangle_cube.to_mesh().unwrap(),
        Mesh::from_triangles(vertices, &faces).unwrap()
    );
}

#[test]
fn invalid_input_is_rejected_even_at_zero_levels() {
    let mut mesh = cube();
    mesh.vertices[0].x = f64::NAN;
    assert!(try_catmull_clark(&mesh, 0).is_err());
    mesh = cube();
    mesh.faces[0][0] = usize::MAX;
    assert!(try_catmull_clark(&mesh, 1).is_err());
    mesh = cube();
    mesh.faces[0].clear();
    assert!(try_catmull_clark(&mesh, 1).is_err());
    mesh = cube();
    mesh.faces.pop();
    assert!(try_catmull_clark(&mesh, 1).is_err());
    assert!(try_catmull_clark(&PolyMesh::default(), 0).is_err());
}

#[test]
fn extreme_finite_coordinates_remain_finite() {
    for scale in [f64::MAX, f64::MIN_POSITIVE, f64::from_bits(1)] {
        let mut mesh = cube();
        for p in &mut mesh.vertices {
            *p = *p * scale;
        }
        let result = try_catmull_clark(&mesh, 1).unwrap();
        for p in result.vertices {
            for c in [p.x, p.y, p.z] {
                assert!(c.is_finite());
                assert!(c.abs() <= scale);
            }
        }
    }
}


#[test]
fn open_uv_catmull_clark_matches_closed_cube() {
    let closed = cube();
    let expected = try_catmull_clark(&closed, 2).unwrap();
    let open_mesh = AttributedPolyMesh {
        vertices: closed.vertices,
        uvs: Vec::new(),
        faces: closed.faces,
        uv_faces: Vec::new(),
        crease_edges: BTreeSet::new(),
    };
    let actual = try_catmull_clark_open_uv(&open_mesh, 2).unwrap();
    assert_eq!(actual.vertices.len(), expected.vertices.len());
    assert_eq!(actual.faces, expected.faces);
    for (a, b) in actual.vertices.iter().zip(&expected.vertices) {
        assert!((*a - *b).length() <= 1e-12);
    }
}

#[test]
fn open_uv_boundary_corner_crease_and_uv_rules() {
    // 2x1 bent quad strip along X with a smooth boundary vertex at x=1 (bent up to y=1 at x=1)
    // Vertices:
    // 0: (0,0,0), 1: (1,1,0), 2: (2,0,0)
    // 3: (0,0,1), 4: (1,1,1), 5: (2,0,1)
    let mesh = AttributedPolyMesh {
        vertices: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(2.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(1.0, 1.0, 1.0),
            Vec3::new(2.0, 0.0, 1.0),
        ],
        uvs: vec![
            [0.0, 0.0],
            [0.4, 0.0],
            [0.6, 0.0], // UV seam split on x=1
            [1.0, 0.0],
            [0.0, 1.0],
            [0.4, 1.0],
            [0.6, 1.0],
            [1.0, 1.0],
        ],
        faces: vec![vec![0, 1, 4, 3], vec![1, 2, 5, 4]],
        uv_faces: vec![vec![0, 1, 5, 4], vec![2, 3, 7, 6]],
        crease_edges: BTreeSet::from([(1, 4)]),
    };

    let lvl1 = try_catmull_clark_open_uv(&mesh, 1).unwrap();
    // 6 original vertices + 7 edges + 2 faces = 15 vertices, 8 quads.
    assert_eq!(lvl1.vertices.len(), 15);
    assert_eq!(lvl1.faces.len(), 8);
    assert_eq!(lvl1.uv_faces.len(), 8);
    // Crease edge (1,4) split into 2 child crease edges across 1 level.
    assert_eq!(lvl1.crease_edges.len(), 2);

    // Corners (0, 2, 3, 5) have 1 incident face -> pinned exactly at rest position.
    for corner in [0, 2, 3, 5] {
        assert_eq!(lvl1.vertices[corner], mesh.vertices[corner]);
    }
    // Vertices 1 and 4 are boundary vertices ALSO incident to crease edge (1,4) -> pinned as corner/junction.
    assert_eq!(lvl1.vertices[1], mesh.vertices[1]);
    assert_eq!(lvl1.vertices[4], mesh.vertices[4]);

    // Test smooth boundary vertex rule (P_prev + 6*P + P_next) / 8 when NO crease is at vertex 1/4:
    let mut smooth_mesh = mesh.clone();
    smooth_mesh.crease_edges.clear();
    let smooth1 = try_catmull_clark_open_uv(&smooth_mesh, 1).unwrap();
    // Vertex 1 has boundary neighbors 0:(0,0,0) and 2:(2,0,0), P=(1,1,0) -> (0 + 6*1 + 2)/8 = 1.0, y=(0 + 6*1 + 0)/8 = 0.75.
    assert!((smooth1.vertices[1].x - 1.0).abs() <= 1e-12);
    assert!((smooth1.vertices[1].y - 0.75).abs() <= 1e-12);
    assert!((smooth1.vertices[1].z - 0.0).abs() <= 1e-12);

    // Check UV seam preservation on lvl1: left island max u stays 0.4, right island min u stays 0.6.
    let left_u_max = lvl1.uv_faces[0..4]
        .iter()
        .flatten()
        .map(|&ui| lvl1.uvs[ui][0])
        .fold(f64::NEG_INFINITY, f64::max);
    let right_u_min = lvl1.uv_faces[4..8]
        .iter()
        .flatten()
        .map(|&ui| lvl1.uvs[ui][0])
        .fold(f64::INFINITY, f64::min);
    assert!((left_u_max - 0.4).abs() <= 1e-12);
    assert!((right_u_min - 0.6).abs() <= 1e-12);

    // Multi-level crease preservation (level 2 -> 4 child crease segments).
    let lvl2 = try_catmull_clark_open_uv(&mesh, 2).unwrap();
    assert_eq!(lvl2.crease_edges.len(), 4);
    assert_eq!(lvl2.faces.len(), 32);
}

#[test]
fn open_uv_catmull_clark_rejects_invalid_inputs() {
    let valid = AttributedPolyMesh {
        vertices: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        ],
        uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
        faces: vec![vec![0, 1, 2, 3]],
        uv_faces: vec![vec![0, 1, 2, 3]],
        crease_edges: BTreeSet::new(),
    };
    assert!(try_catmull_clark_open_uv(&valid, 0).is_ok());

    let mut bad_nan = valid.clone();
    bad_nan.uvs[0][0] = f64::NAN;
    assert!(try_catmull_clark_open_uv(&bad_nan, 0).is_err());

    let mut bad_uv_faces = valid.clone();
    bad_uv_faces.uv_faces.clear();
    assert!(try_catmull_clark_open_uv(&bad_uv_faces, 0).is_err());

    let mut bad_crease = valid.clone();
    bad_crease.crease_edges.insert((0, 99));
    assert!(try_catmull_clark_open_uv(&bad_crease, 0).is_err());
}

#[test]
fn corner_tangents_orthonormal_handedness_and_degenerate_uv_fallback() {
    let positions = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(1.0, 1.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
    ];
    let normals = vec![Vec3::new(0.0, 0.0, 1.0); 4];
    let uvs = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let indices = vec![[0, 1, 2], [0, 2, 3]];

    let tangents = compute_corner_tangents(&positions, &normals, &uvs, &indices).unwrap();
    assert_eq!(tangents.len(), 6);
    for t in &tangents {
        assert!((t[0] - 1.0).abs() <= 1e-12);
        assert!(t[1].abs() <= 1e-12);
        assert!(t[2].abs() <= 1e-12);
        assert_eq!(t[3], 1.0);
    }

    // Mirrored UV -> handedness -1.0 and tangent along -X.
    let mirrored_uvs = vec![[1.0, 0.0], [0.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
    let mirrored = compute_corner_tangents(&positions, &normals, &mirrored_uvs, &indices).unwrap();
    for t in &mirrored {
        assert!((t[0] + 1.0).abs() <= 1e-12);
        assert_eq!(t[3], -1.0);
        let tv = Vec3::new(t[0], t[1], t[2]);
        let n = Vec3::new(0.0, 0.0, 1.0);
        let bitangent = n.cross(tv) * t[3];
        assert!((bitangent - Vec3::new(0.0, 1.0, 0.0)).length() <= 1e-12);
    }

    // Degenerate UVs -> safe orthonormal fallback.
    let zero_uvs = vec![[0.5, 0.5]; 4];
    let fallback = compute_corner_tangents(&positions, &normals, &zero_uvs, &indices).unwrap();
    for t in &fallback {
        let tv = Vec3::new(t[0], t[1], t[2]);
        assert!((tv.length() - 1.0).abs() <= 1e-12);
        assert!(tv.dot(Vec3::new(0.0, 0.0, 1.0)).abs() <= 1e-12);
        assert!(t[3] == 1.0 || t[3] == -1.0);
    }

    // Error cases.
    let mut bad_n = normals.clone();
    bad_n[0] = Vec3::new(0.0, 0.0, 0.0);
    assert_eq!(
        compute_corner_tangents(&positions, &bad_n, &uvs, &indices),
        Err(AttrError::CancelledNormal)
    );
    let mut nan_uv = uvs.clone();
    nan_uv[0][1] = f64::INFINITY;
    assert_eq!(
        compute_corner_tangents(&positions, &normals, &nan_uv, &indices),
        Err(AttrError::NonFinite)
    );
}
