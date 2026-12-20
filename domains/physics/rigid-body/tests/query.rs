use rigid_body::query::{
    QueryShape, Ray, RayHit, cast_nearest, ray_aabb, ray_obb, ray_plane, ray_sphere,
};
use rigid_body::{Aabb, PhysicsError, Quat, Transform, Vec3};

const EPS: f64 = 1e-12;

fn ray(o: [f64; 3], d: [f64; 3]) -> Ray {
    Ray::new(Vec3::new(o[0], o[1], o[2]), Vec3::new(d[0], d[1], d[2])).expect("valid ray")
}

fn unit_box() -> Aabb {
    Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0))
}

fn assert_vec_close(a: Vec3, b: Vec3, tol: f64) {
    assert!(
        (a - b).max_abs_component() <= tol,
        "expected {b:?}, got {a:?} (tol {tol:e})"
    );
}

fn assert_hit(hit: RayHit, t: f64, point: Vec3, normal: Vec3) {
    assert!((hit.t - t).abs() <= 1e-9, "t: expected {t}, got {}", hit.t);
    assert_vec_close(hit.point, point, 1e-9);
    assert_vec_close(hit.normal, normal, 1e-9);
    assert!((hit.normal.norm() - 1.0).abs() <= EPS);
}

fn quat_axis_angle(axis: Vec3, angle: f64) -> Quat {
    let a = axis * (1.0 / axis.norm());
    let (s, c) = (0.5 * angle).sin_cos();
    Quat::new(c, a.x * s, a.y * s, a.z * s)
}

// ---------------------------------------------------------------- Ray::new

#[test]
fn ray_new_normalizes_direction() {
    let r = ray([1.0, 2.0, 3.0], [0.0, 3.0, 4.0]);
    assert_vec_close(r.dir, Vec3::new(0.0, 0.6, 0.8), EPS);
    assert_eq!(r.origin, Vec3::new(1.0, 2.0, 3.0));
    // Huge and tiny directions normalize without overflow/underflow.
    let big = ray([0.0; 3], [1e308, 1e308, 0.0]);
    assert!((big.dir.norm() - 1.0).abs() <= EPS);
    let tiny = ray([0.0; 3], [0.0, 0.0, -1e-310]);
    assert_vec_close(tiny.dir, Vec3::new(0.0, 0.0, -1.0), EPS);
}

#[test]
fn ray_new_rejects_nan_and_infinity() {
    for (o, d) in [
        (Vec3::new(f64::NAN, 0.0, 0.0), Vec3::X),
        (Vec3::ZERO, Vec3::new(0.0, f64::NAN, 0.0)),
        (Vec3::new(0.0, 0.0, f64::INFINITY), Vec3::X),
        (Vec3::ZERO, Vec3::new(f64::NEG_INFINITY, 0.0, 0.0)),
    ] {
        assert!(
            matches!(Ray::new(o, d), Err(PhysicsError::NonFinite { .. })),
            "origin {o:?} dir {d:?}"
        );
    }
}

#[test]
fn ray_new_rejects_zero_direction() {
    assert!(matches!(
        Ray::new(Vec3::ZERO, Vec3::ZERO),
        Err(PhysicsError::InvalidBody { .. })
    ));
    assert!(matches!(
        Ray::new(Vec3::ONE, Vec3::new(-0.0, 0.0, -0.0)),
        Err(PhysicsError::InvalidBody { .. })
    ));
}

// ---------------------------------------------------------------- AABB

#[test]
fn aabb_hits_each_face_with_outward_normal() {
    let b = unit_box();
    let cases = [
        // origin, direction, expected point, expected normal
        (
            [-5.0, 0.2, -0.3],
            [1.0, 0.0, 0.0],
            [-1.0, 0.2, -0.3],
            [-1.0, 0.0, 0.0],
        ),
        (
            [5.0, 0.2, -0.3],
            [-1.0, 0.0, 0.0],
            [1.0, 0.2, -0.3],
            [1.0, 0.0, 0.0],
        ),
        (
            [0.4, -5.0, 0.1],
            [0.0, 1.0, 0.0],
            [0.4, -1.0, 0.1],
            [0.0, -1.0, 0.0],
        ),
        (
            [0.4, 5.0, 0.1],
            [0.0, -1.0, 0.0],
            [0.4, 1.0, 0.1],
            [0.0, 1.0, 0.0],
        ),
        (
            [-0.6, 0.5, -5.0],
            [0.0, 0.0, 1.0],
            [-0.6, 0.5, -1.0],
            [0.0, 0.0, -1.0],
        ),
        (
            [-0.6, 0.5, 5.0],
            [0.0, 0.0, -1.0],
            [-0.6, 0.5, 1.0],
            [0.0, 0.0, 1.0],
        ),
    ];
    for (o, d, p, n) in cases {
        let hit = ray_aabb(&ray(o, d), &b, 100.0).expect("face hit");
        assert_hit(
            hit,
            4.0,
            Vec3::new(p[0], p[1], p[2]),
            Vec3::new(n[0], n[1], n[2]),
        );
    }
}

#[test]
fn aabb_oblique_hit_matches_analytic_entry() {
    // Ray from (-3, -2, 0) along (1, 1, 0)/sqrt2 enters x = -1 at y = 0.
    let r = ray([-3.0, -2.0, 0.0], [1.0, 1.0, 0.0]);
    let hit = ray_aabb(&r, &unit_box(), 100.0).expect("hit");
    assert_hit(
        hit,
        2.0 * 2.0_f64.sqrt(),
        Vec3::new(-1.0, 0.0, 0.0),
        Vec3::new(-1.0, 0.0, 0.0),
    );
}

#[test]
fn aabb_misses() {
    let b = unit_box();
    // Passes beside the box.
    assert!(ray_aabb(&ray([-5.0, 2.0, 0.0], [1.0, 0.0, 0.0]), &b, 100.0).is_none());
    // Diagonal that clears the corner.
    assert!(ray_aabb(&ray([-5.0, -3.0, 0.0], [1.0, 2.0, 0.0]), &b, 100.0).is_none());
    // Box behind the ray.
    assert!(ray_aabb(&ray([5.0, 0.0, 0.0], [1.0, 0.0, 0.0]), &b, 100.0).is_none());
}

#[test]
fn aabb_parallel_rays_handle_zero_components_without_nan() {
    let b = unit_box();
    // Parallel to the x slab and outside it: miss.
    assert!(ray_aabb(&ray([2.0, -5.0, 0.0], [0.0, 1.0, 0.0]), &b, 100.0).is_none());
    // Parallel to two slabs, inside both: clean hit.
    let hit = ray_aabb(&ray([0.0, -5.0, 0.0], [0.0, 1.0, 0.0]), &b, 100.0).expect("hit");
    assert_hit(
        hit,
        4.0,
        Vec3::new(0.0, -1.0, 0.0),
        Vec3::new(0.0, -1.0, 0.0),
    );
    // Origin on a slab boundary with a zero component: (lo - o) would be 0
    // and 0 * inf = NaN with a reciprocal formulation.
    let hit = ray_aabb(&ray([1.0, -5.0, -1.0], [0.0, 1.0, 0.0]), &b, 100.0).expect("graze");
    assert!(hit.t.is_finite() && hit.point.is_finite() && hit.normal.is_finite());
    assert_hit(
        hit,
        4.0,
        Vec3::new(1.0, -1.0, -1.0),
        Vec3::new(0.0, -1.0, 0.0),
    );
}

#[test]
fn aabb_origin_inside_returns_zero_t_and_reverse_normal() {
    let r = ray([0.1, -0.2, 0.3], [0.0, 0.6, 0.8]);
    let hit = ray_aabb(&r, &unit_box(), 100.0).expect("inside");
    assert_hit(hit, 0.0, r.origin, -r.dir);
}

#[test]
fn aabb_invalid_inputs_yield_none() {
    let r = ray([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
    let inverted = Aabb::new(Vec3::splat(1.0), Vec3::splat(-1.0));
    assert!(ray_aabb(&r, &inverted, 100.0).is_none());
    assert!(ray_aabb(&r, &unit_box(), f64::NAN).is_none());
    assert!(ray_aabb(&r, &unit_box(), 0.0).is_none());
    let non_unit = Ray {
        origin: Vec3::new(-5.0, 0.0, 0.0),
        dir: Vec3::new(2.0, 0.0, 0.0),
    };
    assert!(ray_aabb(&non_unit, &unit_box(), 100.0).is_none());
}

// ---------------------------------------------------------------- Sphere

#[test]
fn sphere_front_hit() {
    let c = Vec3::new(1.0, 2.0, 3.0);
    let r = ray([1.0, 2.0, -7.0], [0.0, 0.0, 1.0]);
    let hit = ray_sphere(&r, c, 2.0, 100.0).unwrap().expect("hit");
    assert_hit(
        hit,
        8.0,
        Vec3::new(1.0, 2.0, 1.0),
        Vec3::new(0.0, 0.0, -1.0),
    );
}

#[test]
fn sphere_origin_inside() {
    let r = ray([0.5, 0.0, 0.0], [1.0, 1.0, 0.0]);
    let hit = ray_sphere(&r, Vec3::ZERO, 1.0, 100.0)
        .unwrap()
        .expect("inside");
    assert_hit(hit, 0.0, r.origin, -r.dir);
}

#[test]
fn sphere_tangent_ray_touches_once() {
    let r = ray([-5.0, 1.0, 0.0], [1.0, 0.0, 0.0]);
    let hit = ray_sphere(&r, Vec3::ZERO, 1.0, 100.0)
        .unwrap()
        .expect("tangent");
    assert_hit(hit, 5.0, Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
    // Just outside the tangent line: miss.
    let r = ray([-5.0, 1.0 + 1e-9, 0.0], [1.0, 0.0, 0.0]);
    assert!(ray_sphere(&r, Vec3::ZERO, 1.0, 100.0).unwrap().is_none());
}

#[test]
fn sphere_misses_beside_and_behind() {
    let beside = ray([-5.0, 2.0, 0.0], [1.0, 0.0, 0.0]);
    assert!(
        ray_sphere(&beside, Vec3::ZERO, 1.0, 100.0)
            .unwrap()
            .is_none()
    );
    let behind = ray([5.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
    assert!(
        ray_sphere(&behind, Vec3::ZERO, 1.0, 100.0)
            .unwrap()
            .is_none()
    );
}

#[test]
fn sphere_rejects_negative_zero_and_nan_radius() {
    let r = ray([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
    assert!(matches!(
        ray_sphere(&r, Vec3::ZERO, -1.0, 100.0),
        Err(PhysicsError::InvalidBody { .. })
    ));
    assert!(matches!(
        ray_sphere(&r, Vec3::ZERO, 0.0, 100.0),
        Err(PhysicsError::InvalidBody { .. })
    ));
    assert!(matches!(
        ray_sphere(&r, Vec3::ZERO, f64::NAN, 100.0),
        Err(PhysicsError::NonFinite { .. })
    ));
    assert!(matches!(
        ray_sphere(&r, Vec3::new(f64::NAN, 0.0, 0.0), 1.0, 100.0),
        Err(PhysicsError::NonFinite { .. })
    ));
}

// ---------------------------------------------------------------- Plane

#[test]
fn plane_hit_from_above() {
    // Ground half-space y <= 1, ray falling diagonally.
    let r = ray([0.0, 4.0, 0.0], [3.0, -4.0, 0.0]);
    let hit = ray_plane(&r, Vec3::Y, 1.0, 100.0).unwrap().expect("hit");
    assert_hit(hit, 3.75, Vec3::new(2.25, 1.0, 0.0), Vec3::Y);
}

#[test]
fn plane_accepts_non_unit_normal() {
    // 2y = 2 is the plane y = 1.
    let r = ray([0.0, 4.0, 0.0], [0.0, -1.0, 0.0]);
    let hit = ray_plane(&r, Vec3::new(0.0, 2.0, 0.0), 2.0, 100.0)
        .unwrap()
        .expect("hit");
    assert_hit(hit, 3.0, Vec3::new(0.0, 1.0, 0.0), Vec3::Y);
}

#[test]
fn plane_behind_ray_misses() {
    let r = ray([0.0, 4.0, 0.0], [0.0, 1.0, 0.0]);
    assert!(ray_plane(&r, Vec3::Y, 1.0, 100.0).unwrap().is_none());
}

#[test]
fn plane_parallel_ray_above_misses() {
    let r = ray([0.0, 4.0, 0.0], [1.0, 0.0, 1.0]);
    assert!(ray_plane(&r, Vec3::Y, 1.0, 100.0).unwrap().is_none());
}

#[test]
fn plane_origin_inside_half_space() {
    let r = ray([0.0, -3.0, 0.0], [0.0, 1.0, 0.0]);
    let hit = ray_plane(&r, Vec3::Y, 1.0, 100.0).unwrap().expect("inside");
    assert_hit(hit, 0.0, r.origin, -r.dir);
}

#[test]
fn plane_rejects_zero_and_nan_normal() {
    let r = ray([0.0, 4.0, 0.0], [0.0, -1.0, 0.0]);
    assert!(matches!(
        ray_plane(&r, Vec3::ZERO, 1.0, 100.0),
        Err(PhysicsError::InvalidBody { .. })
    ));
    assert!(matches!(
        ray_plane(&r, Vec3::new(0.0, f64::NAN, 0.0), 1.0, 100.0),
        Err(PhysicsError::NonFinite { .. })
    ));
    assert!(matches!(
        ray_plane(&r, Vec3::Y, f64::INFINITY, 100.0),
        Err(PhysicsError::NonFinite { .. })
    ));
}

// ---------------------------------------------------------------- OBB

#[test]
fn obb_rotated_45_degrees_matches_analytic_result() {
    // Unit cube rotated 45 degrees about z: its side faces have normals
    // (+-1, +-1, 0)/sqrt2 at distance 1 from the center.
    let xf = Transform::new(
        Vec3::ZERO,
        quat_axis_angle(Vec3::Z, std::f64::consts::FRAC_PI_4),
    );
    let r = ray([-5.0, 0.25, 0.0], [1.0, 0.0, 0.0]);
    let hit = ray_obb(&r, &xf, Vec3::ONE, 100.0).unwrap().expect("hit");
    // Face -x + y = sqrt2  =>  x = 0.25 - sqrt2.
    let s2 = 2.0_f64.sqrt();
    let entry_x = 0.25 - s2;
    assert_hit(
        hit,
        entry_x + 5.0,
        Vec3::new(entry_x, 0.25, 0.0),
        Vec3::new(-1.0 / s2, 1.0 / s2, 0.0),
    );
}

#[test]
fn obb_translated_and_rotated_hits_top_face() {
    // Translated box rotated 90 degrees about y: local x maps to world -z and
    // local z to world +x.
    let xf = Transform::new(
        Vec3::new(10.0, 0.0, -2.0),
        quat_axis_angle(Vec3::Y, std::f64::consts::FRAC_PI_2),
    );
    // Half extents (3, 1, 0.5) rotated 90 deg about y => world (0.5, 1, 3).
    let r = ray([10.2, 5.0, -1.0], [0.0, -1.0, 0.0]);
    let hit = ray_obb(&r, &xf, Vec3::new(3.0, 1.0, 0.5), 100.0)
        .unwrap()
        .expect("hit");
    assert_hit(hit, 4.0, Vec3::new(10.2, 1.0, -1.0), Vec3::Y);
    // Outside the rotated footprint (world x half-extent is 0.5): miss.
    let r = ray([11.0, 5.0, -1.0], [0.0, -1.0, 0.0]);
    assert!(
        ray_obb(&r, &xf, Vec3::new(3.0, 1.0, 0.5), 100.0)
            .unwrap()
            .is_none()
    );
}

#[test]
fn obb_identity_matches_aabb() {
    let xf = Transform::new(Vec3::new(1.0, 2.0, 3.0), Quat::IDENTITY);
    let he = Vec3::new(0.5, 1.5, 2.0);
    let aabb = Aabb::from_center_half_extents(xf.position, he);
    let r = ray([-4.0, 1.0, 2.0], [2.0, 0.5, 0.25]);
    let a = ray_aabb(&r, &aabb, 100.0).expect("aabb hit");
    let o = ray_obb(&r, &xf, he, 100.0).unwrap().expect("obb hit");
    assert!((a.t - o.t).abs() <= 1e-12);
    assert_vec_close(a.point, o.point, 1e-12);
    assert_vec_close(a.normal, o.normal, 1e-12);
}

#[test]
fn obb_origin_inside() {
    let xf = Transform::new(
        Vec3::new(1.0, 1.0, 1.0),
        quat_axis_angle(Vec3::new(1.0, 1.0, 0.0), 0.7),
    );
    let r = ray([1.1, 0.9, 1.0], [0.0, 0.0, -1.0]);
    let hit = ray_obb(&r, &xf, Vec3::ONE, 100.0).unwrap().expect("inside");
    assert_hit(hit, 0.0, r.origin, -r.dir);
}

#[test]
fn obb_rejects_negative_half_extents_and_bad_transform() {
    let r = ray([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
    let xf = Transform::IDENTITY;
    assert!(matches!(
        ray_obb(&r, &xf, Vec3::new(1.0, -0.5, 1.0), 100.0),
        Err(PhysicsError::InvalidBody { .. })
    ));
    assert!(matches!(
        ray_obb(&r, &xf, Vec3::new(1.0, f64::NAN, 1.0), 100.0),
        Err(PhysicsError::NonFinite { .. })
    ));
    let zero_q = Transform::new(Vec3::ZERO, Quat::new(0.0, 0.0, 0.0, 0.0));
    assert!(matches!(
        ray_obb(&r, &zero_q, Vec3::ONE, 100.0),
        Err(PhysicsError::InvalidBody { .. })
    ));
    let nan_pos = Transform::new(Vec3::new(f64::NAN, 0.0, 0.0), Quat::IDENTITY);
    assert!(matches!(
        ray_obb(&r, &nan_pos, Vec3::ONE, 100.0),
        Err(PhysicsError::NonFinite { .. })
    ));
}

// ---------------------------------------------------------------- max_t

#[test]
fn max_t_cuts_off_hits_for_every_shape() {
    let r = ray([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
    // Every shape below is first hit at t = 4.
    assert!(ray_aabb(&r, &unit_box(), 4.0).is_some());
    assert!(ray_aabb(&r, &unit_box(), 3.999).is_none());

    assert!(ray_sphere(&r, Vec3::ZERO, 1.0, 4.0).unwrap().is_some());
    assert!(ray_sphere(&r, Vec3::ZERO, 1.0, 3.999).unwrap().is_none());

    let n = Vec3::new(-1.0, 0.0, 0.0);
    assert!(ray_plane(&r, n, 1.0, 4.0).unwrap().is_some());
    assert!(ray_plane(&r, n, 1.0, 3.999).unwrap().is_none());

    let xf = Transform::IDENTITY;
    assert!(ray_obb(&r, &xf, Vec3::ONE, 4.0).unwrap().is_some());
    assert!(ray_obb(&r, &xf, Vec3::ONE, 3.999).unwrap().is_none());

    let shapes = [(7, QueryShape::Aabb(unit_box()))];
    assert!(cast_nearest(&r, &shapes, 4.0).unwrap().is_some());
    assert!(cast_nearest(&r, &shapes, 3.999).unwrap().is_none());
}

#[test]
fn max_t_must_be_finite_and_positive() {
    let r = ray([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(ray_sphere(&r, Vec3::ZERO, 1.0, bad).is_err(), "{bad}");
        assert!(ray_plane(&r, Vec3::X, 0.0, bad).is_err(), "{bad}");
        assert!(
            ray_obb(&r, &Transform::IDENTITY, Vec3::ONE, bad).is_err(),
            "{bad}"
        );
        assert!(cast_nearest(&r, &[], bad).is_err(), "{bad}");
    }
    assert!(matches!(
        ray_sphere(&r, Vec3::ZERO, 1.0, -1.0),
        Err(PhysicsError::InvalidBody { .. })
    ));
    assert!(matches!(
        ray_sphere(&r, Vec3::ZERO, 1.0, f64::NAN),
        Err(PhysicsError::NonFinite { .. })
    ));
}

// ---------------------------------------------------------------- cast_nearest

#[test]
fn cast_nearest_picks_closest_shape() {
    let r = ray([-10.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
    let shapes = [
        (
            1,
            QueryShape::Sphere {
                center: Vec3::new(5.0, 0.0, 0.0),
                radius: 1.0,
            },
        ),
        (
            2,
            QueryShape::Aabb(Aabb::from_center_half_extents(
                Vec3::new(-2.0, 0.0, 0.0),
                Vec3::splat(0.5),
            )),
        ),
        (
            3,
            QueryShape::Obb {
                xf: Transform::new(Vec3::new(0.0, 0.0, 0.0), Quat::IDENTITY),
                half_extents: Vec3::ONE,
            },
        ),
        (
            4,
            QueryShape::Sphere {
                center: Vec3::new(-2.0, 5.0, 0.0),
                radius: 1.0,
            },
        ),
    ];
    let (id, hit) = cast_nearest(&r, &shapes, 100.0).unwrap().expect("hit");
    assert_eq!(id, 2);
    assert_hit(
        hit,
        7.5,
        Vec3::new(-2.5, 0.0, 0.0),
        Vec3::new(-1.0, 0.0, 0.0),
    );

    // Nothing hit.
    let up = ray([-10.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
    assert!(cast_nearest(&up, &shapes, 100.0).unwrap().is_none());
    assert!(cast_nearest(&r, &[], 100.0).unwrap().is_none());
}

#[test]
fn cast_nearest_breaks_ties_by_lowest_id() {
    let r = ray([-10.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
    // Identical t = 9 from three different shapes, listed in shuffled id order.
    let shapes = [
        (
            42,
            QueryShape::Sphere {
                center: Vec3::ZERO,
                radius: 1.0,
            },
        ),
        (5, QueryShape::Aabb(unit_box())),
        (
            17,
            QueryShape::Obb {
                xf: Transform::IDENTITY,
                half_extents: Vec3::ONE,
            },
        ),
    ];
    let (id, hit) = cast_nearest(&r, &shapes, 100.0).unwrap().expect("hit");
    assert_eq!(id, 5);
    assert_eq!(hit.t, 9.0);

    let mut reversed = shapes;
    reversed.reverse();
    let (id, _) = cast_nearest(&r, &reversed, 100.0).unwrap().expect("hit");
    assert_eq!(id, 5);
}

#[test]
fn cast_nearest_reports_invalid_shapes() {
    let r = ray([-10.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
    let shapes = [
        (1, QueryShape::Aabb(unit_box())),
        (
            2,
            QueryShape::Sphere {
                center: Vec3::new(0.0, 50.0, 0.0),
                radius: -1.0,
            },
        ),
    ];
    assert!(matches!(
        cast_nearest(&r, &shapes, 100.0),
        Err(PhysicsError::InvalidBody { .. })
    ));
    let shapes = [(
        1,
        QueryShape::Aabb(Aabb::new(Vec3::splat(f64::NAN), Vec3::ONE)),
    )];
    assert!(matches!(
        cast_nearest(&r, &shapes, 100.0),
        Err(PhysicsError::NonFinite { .. })
    ));
}

// ---------------------------------------------------------------- normals

#[test]
fn normals_have_unit_length_across_sweep() {
    let xf = Transform::new(
        Vec3::new(0.3, -0.2, 0.1),
        quat_axis_angle(Vec3::new(1.0, 2.0, 3.0), 1.1),
    );
    let shapes = [
        (0, QueryShape::Aabb(unit_box())),
        (
            1,
            QueryShape::Sphere {
                center: Vec3::new(0.2, 0.1, -0.1),
                radius: 1.3,
            },
        ),
        (
            2,
            QueryShape::Obb {
                xf,
                half_extents: Vec3::new(1.2, 0.7, 0.9),
            },
        ),
    ];
    let mut hits = 0;
    for i in 0..64 {
        let a = i as f64 * 0.37;
        let b = i as f64 * 0.11 - 3.0;
        let origin = Vec3::new(8.0 * a.cos(), 8.0 * a.sin(), 2.0 * b.sin());
        let target = Vec3::new(0.1 * b.cos(), 0.1 * a.sin(), 0.1 * b.sin());
        let r = Ray::new(origin, target - origin).unwrap();
        for shape in &shapes {
            let hit = cast_nearest(&r, std::slice::from_ref(shape), 100.0)
                .unwrap()
                .map(|(_, h)| h);
            let hit = hit.expect("ray aimed near the center must hit");
            hits += 1;
            assert!((hit.normal.norm() - 1.0).abs() <= 1e-12, "{hit:?}");
            // Outward normal faces against the incoming ray.
            assert!(hit.normal.dot(r.dir) < 0.0, "{hit:?}");
            assert!(hit.t > 0.0 && hit.t.is_finite());
        }
        // Non-unit plane normal: the reported normal is still unit length.
        if let Some(h) = ray_plane(&r, Vec3::new(1.0, 2.0, -2.0), -20.0, 100.0).unwrap() {
            assert!((h.normal.norm() - 1.0).abs() <= 1e-12);
        }
    }
    assert_eq!(hits, 64 * 3);
}

// ---------------------------------------------------------------- Overflow regressions (HR-G2002)

#[test]
fn sphere_overflowing_c_does_not_report_false_zero_hit() {
    // Unscaled: |m|^2 overflows to inf, disc = inf - inf = NaN, t clamped to 0.
    let r = Ray::new(Vec3::new(-1e160, 100.0, 0.0), Vec3::X).unwrap();
    assert_eq!(ray_sphere(&r, Vec3::ZERO, 1.0, 1.0).unwrap(), None);
    // The same ray with an unbounded range still misses (it passes 100 above).
    assert_eq!(ray_sphere(&r, Vec3::ZERO, 1.0, f64::MAX).unwrap(), None);
}

#[test]
fn sphere_overflowing_radius_squared_does_not_report_false_zero_hit() {
    // Unscaled: |m|^2 and r^2 both overflow, c = inf - inf = NaN.
    let r = Ray::new(Vec3::new(2e200, 0.0, 0.0), -Vec3::X).unwrap();
    assert_eq!(ray_sphere(&r, Vec3::ZERO, 1e200, 1.0).unwrap(), None);
    // With enough range it hits the near surface at t = 1e200.
    let hit = ray_sphere(&r, Vec3::ZERO, 1e200, 1e300)
        .unwrap()
        .expect("hit");
    assert!((hit.t - 1e200).abs() <= 1e200 * 1e-12, "t = {:e}", hit.t);
    assert_vec_close(hit.normal, Vec3::X, 1e-12);
}

#[test]
fn sphere_overflowing_origin_minus_center_misses() {
    // origin - center overflows to inf without scaling.
    let r = Ray::new(Vec3::new(1e308, 0.0, 0.0), Vec3::X).unwrap();
    assert_eq!(
        ray_sphere(&r, Vec3::new(-1e308, 0.0, 0.0), 1.0, 1e300).unwrap(),
        None
    );
    // Heading toward it, the sphere is 2e308 away: beyond any finite max_t.
    let r = Ray::new(Vec3::new(1e308, 0.0, 0.0), -Vec3::X).unwrap();
    assert_eq!(
        ray_sphere(&r, Vec3::new(-1e308, 0.0, 0.0), 1.0, f64::MAX).unwrap(),
        None
    );
}

#[test]
fn sphere_large_coordinates_hit_matches_analytic() {
    let c = Vec3::new(1e300, 0.0, 0.0);
    let r = Ray::new(Vec3::new(1e300 - 5e299, 0.0, 0.0), Vec3::X).unwrap();
    let hit = ray_sphere(&r, c, 1e299, f64::MAX).unwrap().expect("hit");
    assert!((hit.t - 4e299).abs() <= 4e299 * 1e-12, "t = {:e}", hit.t);
    assert_vec_close(hit.normal, -Vec3::X, 1e-12);
}

#[test]
fn obb_overflowing_local_origin_fails_closed() {
    let r = Ray::new(Vec3::new(1e308, 1e308, 0.0), Vec3::X).unwrap();
    let xf = Transform::new(
        Vec3::new(-1e308, -1e308, 0.0),
        quat_axis_angle(Vec3::Z, std::f64::consts::FRAC_PI_2),
    );
    let res = ray_obb(&r, &xf, Vec3::ONE, 100.0);
    assert!(
        matches!(&res, Err(PhysicsError::NonFinite { context }) if context == "obb.local_origin"),
        "got {res:?}"
    );
    // cast_nearest propagates the error instead of reporting a t = 0 hit.
    let shapes = [(
        7,
        QueryShape::Obb {
            xf,
            half_extents: Vec3::ONE,
        },
    )];
    assert!(matches!(
        cast_nearest(&r, &shapes, 100.0),
        Err(PhysicsError::NonFinite { .. })
    ));
}

#[test]
fn obb_large_but_representable_offset_still_misses() {
    // Offset is finite (2e307): normal path, plain miss behind the ray.
    let r = Ray::new(Vec3::new(1e307, 0.0, 0.0), Vec3::X).unwrap();
    let xf = Transform::new(
        Vec3::new(-1e307, 0.0, 0.0),
        quat_axis_angle(Vec3::Z, std::f64::consts::FRAC_PI_2),
    );
    assert_eq!(ray_obb(&r, &xf, Vec3::ONE, 100.0).unwrap(), None);
}
