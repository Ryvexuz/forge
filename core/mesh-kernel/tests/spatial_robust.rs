use mesh_kernel::r#gen;
use mesh_kernel::halfedge::Mesh;
use mesh_kernel::predicates::{
    audit_mesh_geometry, incircle, insphere, is_triangle_degenerate, orient2d, orient3d,
    point_in_tetrahedron, segment_pierces_triangle,
};
use mesh_kernel::spatial::{
    RayCulling, SpatialMeshQuery, SpatialQueryError, gjk_distance_convex_hulls,
    gjk_epa_contact_convex_hulls,
};
use mesh_kernel::vec3::Vec3;

fn convert(fixture: r#gen::Mesh, offset: [f64; 3]) -> Mesh {
    Mesh::from_triangles(
        fixture
            .vertices
            .into_iter()
            .map(|[x, y, z]| Vec3::new(x + offset[0], y + offset[1], z + offset[2]))
            .collect(),
        &fixture.triangles,
    )
    .unwrap()
}

#[test]
fn parry3d_bvh_point_projection_raycast_and_overlap() {
    let cube = convert(r#gen::closed_box_with_triangles(48).unwrap(), [0.0; 3]);
    let query = SpatialMeshQuery::from_mesh_oriented(&cube).expect("build SpatialMeshQuery");
    assert_eq!(query.triangle_count(), 48);

    // Outside point projection onto cube [-1, 1]^3.
    let outside = Vec3::new(3.0, 0.25, -0.5);
    let hit = query.project_point(outside, false);
    assert!(!hit.is_inside);
    assert!((hit.point.x - 1.0).abs() < 1e-4);
    assert!((hit.distance - 2.0).abs() < 1e-4);

    // Inside point containment & signed distance.
    let inside = Vec3::new(0.1, -0.2, 0.3);
    assert!(query.contains_point(inside));
    assert!(query.distance_to_point(inside, false) < 0.0);

    // Max-dist filter.
    assert!(query.project_point_with_max_dist(outside, false, 1.5).is_none());
    assert!(query.project_point_with_max_dist(outside, false, 2.5).is_some());

    // Raycast hitting +X face from x = 5.0 along -X.
    let ray_hit = query
        .cast_ray(
            Vec3::new(5.0, 0.15, -0.2),
            Vec3::new(-1.0, 0.0, 0.0),
            20.0,
            false,
            RayCulling::IgnoreBackfaces,
        )
        .expect("ray must hit cube");
    assert!((ray_hit.time_of_impact - 4.0).abs() < 1e-4);
    assert!((ray_hit.point.x - 1.0).abs() < 1e-4);
    assert!(ray_hit.normal.x > 0.9);

    // Raycast from inside with IgnoreFrontfaces hits exit face.
    let exit_hit = query
        .cast_ray(
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            10.0,
            false,
            RayCulling::IgnoreFrontfaces,
        )
        .expect("ray from inside must hit exit face");
    assert!((exit_hit.time_of_impact - 1.0).abs() < 1e-4);

    // BVH overlap pairs against shifted cube.
    let shifted = convert(r#gen::closed_box_with_triangles(48).unwrap(), [1.5, 0.0, 0.0]);
    let query_b = SpatialMeshQuery::from_mesh(&shifted).unwrap();
    let pairs = query.bvh_overlap_pairs(&query_b);
    assert!(!pairs.is_empty());
    let aabb_tris = query.intersect_aabb(Vec3::new(0.4, -0.5, -0.5), Vec3::new(1.1, 0.5, 0.5));
    assert!(!aabb_tris.is_empty());
    let sphere_tris = query.intersect_sphere_aabb(Vec3::new(1.0, 0.0, 0.0), 0.5);
    assert!(!sphere_tris.is_empty());
}

#[test]
fn parry3d_gjk_epa_distance_and_penetration() {
    let cube = convert(r#gen::closed_box_with_triangles(12).unwrap(), [0.0; 3]);
    let query = SpatialMeshQuery::from_mesh(&cube).unwrap();

    // Sphere separated by 1.0 unit from +X face (x=1.0).
    let sep = query
        .contact_with_sphere(Vec3::new(3.0, 0.0, 0.0), 1.0, 1.5)
        .expect("within prediction");
    assert!((sep.penetration_depth + 1.0).abs() < 1e-3);

    // Box penetrating cube on +X face.
    let pen = query
        .contact_with_box(Vec3::new(1.5, 0.0, 0.0), Vec3::new(1.0, 0.5, 0.5), 0.1)
        .expect("penetrating box contact");
    assert!(pen.penetration_depth > 0.4, "depth={}", pen.penetration_depth);

    // GJK / EPA between two convex hulls.
    let hull_a = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(2.0, 0.0, 0.0),
        Vec3::new(2.0, 2.0, 0.0),
        Vec3::new(0.0, 2.0, 0.0),
        Vec3::new(0.0, 0.0, 2.0),
        Vec3::new(2.0, 0.0, 2.0),
        Vec3::new(2.0, 2.0, 2.0),
        Vec3::new(0.0, 2.0, 2.0),
    ];
    let hull_b_sep: Vec<Vec3> = hull_a
        .iter()
        .map(|&p| Vec3::new(p.x + 3.5, p.y, p.z))
        .collect();
    let (dist, p1, p2) = gjk_distance_convex_hulls(&hull_a, &hull_b_sep)
        .unwrap()
        .expect("separated hulls");
    assert!((dist - 1.5).abs() < 1e-4);
    assert!((p1.x - 2.0).abs() < 1e-4 && (p2.x - 3.5).abs() < 1e-4);

    let hull_b_pen: Vec<Vec3> = hull_a
        .iter()
        .map(|&p| Vec3::new(p.x + 1.25, p.y, p.z))
        .collect();
    assert!(
        gjk_distance_convex_hulls(&hull_a, &hull_b_pen)
            .unwrap()
            .is_none()
    );
    let epa_hit = gjk_epa_contact_convex_hulls(&hull_a, &hull_b_pen).unwrap();
    assert!(
        (epa_hit.penetration_depth - 0.75).abs() < 1e-3,
        "epa depth={}",
        epa_hit.penetration_depth
    );

    assert_eq!(
        SpatialMeshQuery::from_mesh(&Mesh::default()).err(),
        Some(SpatialQueryError::EmptyMesh)
    );
}

#[test]
fn adversarial_nearly_collinear_and_robust_predicates() {
    // 1e-12 nearly-collinear 3D triangle vs exact collinear triangle.
    let a = [0.0, 0.0, 0.0];
    let b = [1.0, 0.0, 0.0];
    let c_nearly = [0.5, 1e-12, 1e-12];
    let c_exact = [0.5, 0.0, 0.0];
    assert!(!is_triangle_degenerate(a, b, c_nearly).unwrap());
    assert!(is_triangle_degenerate(a, b, c_exact).unwrap());
    assert!(is_triangle_degenerate(a, a, b).unwrap());

    // Exact 1e-12 off-plane orient2d & orient3d.
    assert_eq!(orient2d([0.0, 0.0], [1.0, 0.0], [0.5, 1e-12]).unwrap(), 1);
    assert_eq!(orient2d([0.0, 0.0], [1.0, 0.0], [0.5, -1e-12]).unwrap(), -1);
    assert_eq!(
        orient3d([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.25, 0.25, 1e-12]).unwrap(),
        -1
    );

    // Exact incircle & insphere (cocircular / cospherical and 1e-12 perturbation).
    assert_eq!(
        incircle([1.0, 0.0], [0.0, 1.0], [-1.0, 0.0], [0.0, -1.0]).unwrap(),
        0
    );
    assert_eq!(
        incircle([1.0, 0.0], [0.0, 1.0], [-1.0, 0.0], [0.0, -1.0 + 1e-12]).unwrap(),
        1
    );
    assert_eq!(
        incircle([1.0, 0.0], [0.0, 1.0], [-1.0, 0.0], [0.0, -1.0 - 1e-12]).unwrap(),
        -1
    );

    let t = [
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [-1.0, 0.0, 0.0],
    ];
    let tet_orient = orient3d(t[0], t[1], t[2], t[3]).unwrap();
    assert_ne!(tet_orient, 0);
    // Point on unit sphere vs slightly inside / outside.
    assert_eq!(
        insphere(t[0], t[1], t[2], t[3], [0.0, -1.0, 0.0]).unwrap(),
        0
    );
    assert_eq!(
        insphere(t[0], t[1], t[2], t[3], [0.0, -1.0 + 1e-12, 0.0]).unwrap() * tet_orient,
        1
    );

    // Segment piercing a nearly-degenerate 1e-12 sliver triangle.
    let sliver = [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [1.0, 1e-12, 0.0]];
    assert!(
        segment_pierces_triangle(
            [1.0, 5e-13, -1.0],
            [1.0, 5e-13, 1.0],
            sliver[0],
            sliver[1],
            sliver[2]
        )
        .unwrap()
    );
    assert!(
        !segment_pierces_triangle(
            [1.0, 2e-12, -1.0],
            [1.0, 2e-12, 1.0],
            sliver[0],
            sliver[1],
            sliver[2]
        )
        .unwrap()
    );

    // Point in tetrahedron.
    assert_eq!(
        point_in_tetrahedron(
            [0.1, 0.1, 0.1],
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        )
        .unwrap(),
        1
    );
    assert_eq!(
        point_in_tetrahedron(
            [1.0, 1.0, 1.0],
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        )
        .unwrap(),
        -1
    );

    // Geometry audit catches degenerate and inverted-winding faces.
    let bad_mesh = Mesh::from_triangles(
        vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.5, 0.0, 0.0), // collinear with 0 and 1
            Vec3::new(0.5, 1.0, 0.0),
        ],
        &[[0, 1, 2], [0, 1, 3]],
    )
    .unwrap();
    let audit = audit_mesh_geometry(&bad_mesh).unwrap();
    assert_eq!(audit.degenerate_faces, 1);
    assert_eq!(audit.inconsistent_winding_edges, 1);
}
