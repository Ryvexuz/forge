use render::ray_aabb::{Aabb, Hit, Ray, RayError, V3, intersect, segment_intersects};

fn unit_box() -> Aabb {
    Aabb::new(V3::new(-1.0, -1.0, -1.0), V3::new(1.0, 1.0, 1.0)).unwrap()
}

fn approx_eq(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

fn assert_v3_eq(actual: V3, expected: V3) {
    assert_eq!(actual, expected, "expected {expected:?}, got {actual:?}");
}

/// Deterministic xorshift64* PRNG so the 10k cross-check test is identical across platforms.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_f64(&mut self) -> f64 {
        let bits = self.next_u64() >> 11; // 53 bits of precision
        (bits as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

/// Independent textbook per-axis interval intersection reference implementation.
fn reference_intersect(ray: Ray, aabb: Aabb, t_min: f64, t_max: f64) -> Option<Hit> {
    let o = [ray.origin.x, ray.origin.y, ray.origin.z];
    let d = [ray.dir.x, ray.dir.y, ray.dir.z];
    let bmin = [aabb.min.x, aabb.min.y, aabb.min.z];
    let bmax = [aabb.max.x, aabb.max.y, aabb.max.z];

    let mut t_enter_raw = f64::NEG_INFINITY;
    let mut t_exit_raw = f64::INFINITY;
    let mut enter_axis = None;
    let mut exit_axis = None;
    let mut enter_sign = 1.0;
    let mut exit_neg_sign = 1.0;
    let mut fallback_axis = 0;
    let mut fallback_sign = 1.0;
    let mut found_fallback = false;

    for axis in 0..3 {
        if d[axis] == 0.0 {
            if o[axis] < bmin[axis] || o[axis] > bmax[axis] {
                return None;
            }
            continue;
        }

        let sign = if d[axis] > 0.0 { -1.0 } else { 1.0 };
        if !found_fallback {
            fallback_axis = axis;
            fallback_sign = sign;
            found_fallback = true;
        }

        let (lo_t, hi_t) = if d[axis] > 0.0 {
            (
                (bmin[axis] - o[axis]) / d[axis],
                (bmax[axis] - o[axis]) / d[axis],
            )
        } else {
            (
                (bmax[axis] - o[axis]) / d[axis],
                (bmin[axis] - o[axis]) / d[axis],
            )
        };

        if lo_t > t_enter_raw {
            t_enter_raw = lo_t;
            enter_axis = Some(axis);
            enter_sign = sign;
        }
        if hi_t < t_exit_raw {
            t_exit_raw = hi_t;
            exit_axis = Some(axis);
            exit_neg_sign = sign;
        }
    }

    let t_enter = t_enter_raw.max(t_min);
    let t_exit = t_exit_raw.min(t_max);
    if t_enter > t_exit {
        return None;
    }

    let origin_inside = t_enter_raw < 0.0 && t_exit_raw >= 0.0;
    let (axis, sign) = if origin_inside {
        match exit_axis {
            Some(a) => (a, exit_neg_sign),
            None => (fallback_axis, fallback_sign),
        }
    } else {
        match enter_axis {
            Some(a) => (a, enter_sign),
            None => (fallback_axis, fallback_sign),
        }
    };

    let normal = match axis {
        0 => V3::new(sign, 0.0, 0.0),
        1 => V3::new(0.0, sign, 0.0),
        _ => V3::new(0.0, 0.0, sign),
    };

    Some(Hit {
        t_enter,
        t_exit,
        normal,
    })
}

#[test]
fn axis_aligned_hit_neg_x_face() {
    let ray = Ray::new(V3::new(-5.0, 0.0, 0.0), V3::new(1.0, 0.0, 0.0)).unwrap();
    let hit = intersect(ray, unit_box(), 0.0, 100.0).unwrap().unwrap();
    assert_eq!(hit.t_enter, 4.0);
    assert_eq!(hit.t_exit, 6.0);
    assert_v3_eq(hit.normal, V3::new(-1.0, 0.0, 0.0));
}

#[test]
fn axis_aligned_hit_pos_x_face() {
    let ray = Ray::new(V3::new(5.0, 0.25, -0.5), V3::new(-1.0, 0.0, 0.0)).unwrap();
    let hit = intersect(ray, unit_box(), 0.0, 100.0).unwrap().unwrap();
    assert_eq!(hit.t_enter, 4.0);
    assert_eq!(hit.t_exit, 6.0);
    assert_v3_eq(hit.normal, V3::new(1.0, 0.0, 0.0));
}

#[test]
fn axis_aligned_hit_neg_y_face() {
    let ray = Ray::new(V3::new(0.1, -4.0, -0.1), V3::new(0.0, 1.0, 0.0)).unwrap();
    let hit = intersect(ray, unit_box(), 0.0, 100.0).unwrap().unwrap();
    assert_eq!(hit.t_enter, 3.0);
    assert_eq!(hit.t_exit, 5.0);
    assert_v3_eq(hit.normal, V3::new(0.0, -1.0, 0.0));
}

#[test]
fn axis_aligned_hit_pos_y_face() {
    let ray = Ray::new(V3::new(-0.2, 4.0, 0.3), V3::new(0.0, -1.0, 0.0)).unwrap();
    let hit = intersect(ray, unit_box(), 0.0, 100.0).unwrap().unwrap();
    assert_eq!(hit.t_enter, 3.0);
    assert_eq!(hit.t_exit, 5.0);
    assert_v3_eq(hit.normal, V3::new(0.0, 1.0, 0.0));
}

#[test]
fn axis_aligned_hit_neg_z_face() {
    let ray = Ray::new(V3::new(0.0, 0.0, -3.5), V3::new(0.0, 0.0, 1.0)).unwrap();
    let hit = intersect(ray, unit_box(), 0.0, 100.0).unwrap().unwrap();
    assert_eq!(hit.t_enter, 2.5);
    assert_eq!(hit.t_exit, 4.5);
    assert_v3_eq(hit.normal, V3::new(0.0, 0.0, -1.0));
}

#[test]
fn axis_aligned_hit_pos_z_face() {
    let ray = Ray::new(V3::new(0.0, 0.0, 3.5), V3::new(0.0, 0.0, -1.0)).unwrap();
    let hit = intersect(ray, unit_box(), 0.0, 100.0).unwrap().unwrap();
    assert_eq!(hit.t_enter, 2.5);
    assert_eq!(hit.t_exit, 4.5);
    assert_v3_eq(hit.normal, V3::new(0.0, 0.0, 1.0));
}

#[test]
fn miss_beside_box() {
    let ray = Ray::new(V3::new(-5.0, 1.5, 0.0), V3::new(1.0, 0.0, 0.0)).unwrap();
    assert_eq!(intersect(ray, unit_box(), 0.0, 100.0).unwrap(), None);

    let angled = Ray::new(V3::new(-2.0, -2.0, 0.0), V3::new(1.0, 0.01, 0.0)).unwrap();
    assert_eq!(intersect(angled, unit_box(), 0.0, 100.0).unwrap(), None);
}

#[test]
fn ray_pointing_away_returns_none() {
    let ray = Ray::new(V3::new(-5.0, 0.0, 0.0), V3::new(-1.0, 0.0, 0.0)).unwrap();
    assert_eq!(
        intersect(ray, unit_box(), 0.0, f64::INFINITY).unwrap(),
        None
    );
}

#[test]
fn origin_inside_clamps_t_enter_and_negates_exit_normal() {
    // Origin near +Y face heading (+1, +1, 0): enters behind on X (-0.2), exits ahead on Y (+0.1).
    let aabb = Aabb::new(V3::new(0.0, 0.0, 0.0), V3::new(1.0, 1.0, 1.0)).unwrap();
    let ray = Ray::new(V3::new(0.2, 0.9, 0.5), V3::new(1.0, 1.0, 0.0)).unwrap();
    let hit = intersect(ray, aabb, 0.0, 10.0).unwrap().unwrap();
    assert_eq!(hit.t_enter, 0.0);
    assert!(approx_eq(hit.t_exit, 0.1, 1e-12));
    // Exit face is +Y (0, +1, 0), negated is (0, -1, 0).
    assert_v3_eq(hit.normal, V3::new(0.0, -1.0, 0.0));

    // With non-zero t_min inside the exit interval, t_enter clamps to t_min.
    let hit2 = intersect(ray, aabb, 0.05, 10.0).unwrap().unwrap();
    assert_eq!(hit2.t_enter, 0.05);
    assert!(approx_eq(hit2.t_exit, 0.1, 1e-12));
    assert_v3_eq(hit2.normal, V3::new(0.0, -1.0, 0.0));
}

#[test]
fn grazing_edge_counts_as_hit() {
    let ray = Ray::new(V3::new(-3.0, 1.0, 1.0), V3::new(1.0, 0.0, 0.0)).unwrap();
    let hit = intersect(ray, unit_box(), 0.0, 10.0).unwrap().unwrap();
    assert_eq!(hit.t_enter, 2.0);
    assert_eq!(hit.t_exit, 4.0);
    assert_v3_eq(hit.normal, V3::new(-1.0, 0.0, 0.0));
}

#[test]
fn grazing_corner_counts_as_hit() {
    let aabb = Aabb::new(V3::new(0.0, 0.0, 0.0), V3::new(1.0, 1.0, 1.0)).unwrap();
    let ray = Ray::new(V3::new(0.0, 2.0, 2.0), V3::new(1.0, -1.0, -1.0)).unwrap();
    let hit = intersect(ray, aabb, 0.0, 10.0).unwrap().unwrap();
    assert_eq!(hit.t_enter, 1.0);
    assert_eq!(hit.t_exit, 1.0);
    assert_v3_eq(hit.normal, V3::new(0.0, 1.0, 0.0));
}

#[test]
fn parallel_outside_returns_none_even_for_infinite_interval() {
    let aabb = unit_box();
    for &dz in &[0.0_f64, -0.0_f64] {
        let ray = Ray::new(V3::new(2.0, 0.0, 0.0), V3::new(0.0, 1.0, dz)).unwrap();
        assert_eq!(
            intersect(ray, aabb, f64::NEG_INFINITY, f64::INFINITY).unwrap(),
            None
        );

        let ray2 = Ray::new(V3::new(-2.0, 0.0, 0.0), V3::new(-0.0, 1.0, dz)).unwrap();
        assert_eq!(
            intersect(ray2, aabb, f64::NEG_INFINITY, f64::INFINITY).unwrap(),
            None
        );
    }
}

#[test]
fn parallel_on_face_plane_hits_with_both_zero_signs() {
    let aabb = Aabb::new(V3::new(0.0, 0.0, 0.0), V3::new(2.0, 2.0, 2.0)).unwrap();
    for &zero in &[0.0_f64, -0.0_f64] {
        // On the min-X plane (x == 0), moving in +Y with dir.x == ±0.0 (causes 0.0 * ±inf = NaN).
        let ray_min = Ray::new(V3::new(0.0, -1.0, 1.0), V3::new(zero, 1.0, zero)).unwrap();
        let hit_min = intersect(ray_min, aabb, 0.0, 10.0).unwrap().unwrap();
        assert_eq!(hit_min.t_enter, 1.0);
        assert_eq!(hit_min.t_exit, 3.0);
        assert_v3_eq(hit_min.normal, V3::new(0.0, -1.0, 0.0));

        // On the max-X plane (x == 2), moving in -Z with dir.x == ±0.0.
        let ray_max = Ray::new(V3::new(2.0, 1.0, 5.0), V3::new(zero, zero, -1.0)).unwrap();
        let hit_max = intersect(ray_max, aabb, 0.0, 10.0).unwrap().unwrap();
        assert_eq!(hit_max.t_enter, 3.0);
        assert_eq!(hit_max.t_exit, 5.0);
        assert_v3_eq(hit_max.normal, V3::new(0.0, 0.0, 1.0));
    }
}

#[test]
fn degenerate_flat_box_is_intersectable() {
    let flat_x = Aabb::new(V3::new(3.0, -1.0, -1.0), V3::new(3.0, 1.0, 1.0)).unwrap();

    let hit_ray = Ray::new(V3::new(0.0, 0.5, -0.5), V3::new(1.0, 0.0, 0.0)).unwrap();
    let hit = intersect(hit_ray, flat_x, 0.0, 10.0).unwrap().unwrap();
    assert_eq!(hit.t_enter, 3.0);
    assert_eq!(hit.t_exit, 3.0);
    assert_v3_eq(hit.normal, V3::new(-1.0, 0.0, 0.0));

    // Ray travelling inside the flat plane itself (0.0 * ±inf on X).
    let in_plane = Ray::new(V3::new(3.0, -2.0, 0.0), V3::new(0.0, 1.0, 0.0)).unwrap();
    let hit_in_plane = intersect(in_plane, flat_x, 0.0, 10.0).unwrap().unwrap();
    assert_eq!(hit_in_plane.t_enter, 1.0);
    assert_eq!(hit_in_plane.t_exit, 3.0);
    assert_v3_eq(hit_in_plane.normal, V3::new(0.0, -1.0, 0.0));

    // Parallel ray offset from flat plane misses.
    let miss_plane = Ray::new(V3::new(3.0001, -2.0, 0.0), V3::new(0.0, 1.0, 0.0)).unwrap();
    assert_eq!(intersect(miss_plane, flat_x, 0.0, 10.0).unwrap(), None);
}

#[test]
fn t_max_cutoff_before_box_and_exact_touch() {
    let ray = Ray::new(V3::new(-5.0, 0.0, 0.0), V3::new(1.0, 0.0, 0.0)).unwrap();
    assert_eq!(intersect(ray, unit_box(), 0.0, 3.9999).unwrap(), None);

    let touch = intersect(ray, unit_box(), 0.0, 4.0).unwrap().unwrap();
    assert_eq!(touch.t_enter, 4.0);
    assert_eq!(touch.t_exit, 4.0);
}

#[test]
fn t_min_after_box_and_exact_touch() {
    let ray = Ray::new(V3::new(-5.0, 0.0, 0.0), V3::new(1.0, 0.0, 0.0)).unwrap();
    assert_eq!(intersect(ray, unit_box(), 6.0001, 20.0).unwrap(), None);

    let touch = intersect(ray, unit_box(), 6.0, 20.0).unwrap().unwrap();
    assert_eq!(touch.t_enter, 6.0);
    assert_eq!(touch.t_exit, 6.0);

    // t_min inside the box while origin is outside: clips t_enter, preserves entry face normal.
    let clipped = intersect(ray, unit_box(), 5.0, 20.0).unwrap().unwrap();
    assert_eq!(clipped.t_enter, 5.0);
    assert_eq!(clipped.t_exit, 6.0);
    assert_v3_eq(clipped.normal, V3::new(-1.0, 0.0, 0.0));
}

#[test]
fn negative_direction_diagonal_hit() {
    let ray = Ray::new(V3::new(5.0, 3.0, 3.0), V3::new(-2.0, -1.0, -1.0)).unwrap();
    let hit = intersect(ray, unit_box(), 0.0, 20.0).unwrap().unwrap();
    // X enters at (1-5)/(-2)=2, exits at (-1-5)/(-2)=3.
    // Y and Z enter at (1-3)/(-1)=2, exit at (-1-3)/(-1)=4.
    assert_eq!(hit.t_enter, 2.0);
    assert_eq!(hit.t_exit, 3.0);
    assert_v3_eq(hit.normal, V3::new(1.0, 0.0, 0.0));
}

#[test]
fn non_unit_direction_scales_t() {
    let aabb = unit_box();
    let unit = Ray::new(V3::new(-5.0, 0.0, 0.0), V3::new(1.0, 0.0, 0.0)).unwrap();
    let scaled = Ray::new(V3::new(-5.0, 0.0, 0.0), V3::new(4.0, 0.0, 0.0)).unwrap();

    let h_unit = intersect(unit, aabb, 0.0, 100.0).unwrap().unwrap();
    let h_scaled = intersect(scaled, aabb, 0.0, 100.0).unwrap().unwrap();

    assert_eq!(h_unit.t_enter, 4.0);
    assert_eq!(h_unit.t_exit, 6.0);
    assert_eq!(h_scaled.t_enter, 1.0);
    assert_eq!(h_scaled.t_exit, 1.5);
    assert_v3_eq(h_scaled.normal, h_unit.normal);
}

#[test]
fn segment_fully_inside_crossing_and_short() {
    let aabb = unit_box();

    // Fully inside.
    assert!(segment_intersects(V3::new(-0.5, 0.0, 0.0), V3::new(0.5, 0.2, -0.3), aabb).unwrap());
    // Crossing completely through.
    assert!(segment_intersects(V3::new(-5.0, 0.0, 0.0), V3::new(5.0, 0.0, 0.0), aabb).unwrap());
    // Touching face endpoint exactly.
    assert!(segment_intersects(V3::new(-5.0, 0.0, 0.0), V3::new(-1.0, 0.0, 0.0), aabb).unwrap());
    // Short of box.
    assert!(!segment_intersects(V3::new(-5.0, 0.0, 0.0), V3::new(-1.01, 0.0, 0.0), aabb).unwrap());
    // Degenerate zero-length segments.
    assert!(segment_intersects(V3::new(0.0, 1.0, 0.0), V3::new(0.0, 1.0, 0.0), aabb).unwrap());
    assert!(!segment_intersects(V3::new(2.0, 0.0, 0.0), V3::new(2.0, 0.0, 0.0), aabb).unwrap());
}

#[test]
fn from_points_handles_empty_valid_and_non_finite() {
    assert_eq!(Aabb::from_points(&[]), None);

    let single = Aabb::from_points(&[V3::new(1.0, 2.0, 3.0)]).unwrap();
    assert_v3_eq(single.min, V3::new(1.0, 2.0, 3.0));
    assert_v3_eq(single.max, V3::new(1.0, 2.0, 3.0));

    let pts = [
        V3::new(3.0, -2.0, 5.0),
        V3::new(-1.0, 4.0, 0.0),
        V3::new(2.0, 1.0, -7.0),
    ];
    let box_pts = Aabb::from_points(&pts).unwrap();
    assert_v3_eq(box_pts.min, V3::new(-1.0, -2.0, -7.0));
    assert_v3_eq(box_pts.max, V3::new(3.0, 4.0, 5.0));

    assert_eq!(
        Aabb::from_points(&[V3::new(0.0, 0.0, 0.0), V3::new(f64::NAN, 0.0, 0.0)]),
        None
    );
    assert_eq!(Aabb::from_points(&[V3::new(0.0, f64::INFINITY, 0.0)]), None);
}

#[test]
fn contains_closed_boundary_and_rejects_invalid() {
    let aabb = Aabb::new(V3::new(-1.0, 0.0, 2.0), V3::new(3.0, 4.0, 5.0)).unwrap();

    // Interior, face, edge, and corner.
    assert!(aabb.contains(V3::new(1.0, 2.0, 3.5)));
    assert!(aabb.contains(V3::new(-1.0, 2.0, 3.5)));
    assert!(aabb.contains(V3::new(3.0, 4.0, 3.5)));
    assert!(aabb.contains(V3::new(-1.0, 0.0, 2.0)));
    assert!(aabb.contains(V3::new(3.0, 4.0, 5.0)));

    // Outside and non-finite.
    assert!(!aabb.contains(V3::new(-1.0001, 2.0, 3.5)));
    assert!(!aabb.contains(V3::new(1.0, 4.0001, 3.5)));
    assert!(!aabb.contains(V3::new(f64::NAN, 2.0, 3.5)));
    assert!(!aabb.contains(V3::new(f64::INFINITY, 2.0, 3.5)));

    // Struct-literal inverted box fails closed.
    let inverted = Aabb {
        min: V3::new(2.0, 0.0, 0.0),
        max: V3::new(1.0, 1.0, 1.0),
    };
    assert!(!inverted.contains(V3::new(1.5, 0.5, 0.5)));
}

#[test]
fn surface_area_regular_flat_point_and_invalid() {
    let cube = unit_box();
    assert_eq!(cube.surface_area(), 24.0);

    let rect = Aabb::new(V3::new(1.0, 2.0, 3.0), V3::new(4.0, 6.0, 8.0)).unwrap();
    // Extents: 3, 4, 5 -> 2 * (12 + 20 + 15) = 94.
    assert_eq!(rect.surface_area(), 94.0);

    let flat = Aabb::new(V3::new(2.0, 0.0, 0.0), V3::new(2.0, 3.0, 4.0)).unwrap();
    assert_eq!(flat.surface_area(), 24.0);

    let point = Aabb::new(V3::new(1.0, 1.0, 1.0), V3::new(1.0, 1.0, 1.0)).unwrap();
    assert_eq!(point.surface_area(), 0.0);

    let inverted = Aabb {
        min: V3::new(5.0, 0.0, 0.0),
        max: V3::new(1.0, 1.0, 1.0),
    };
    assert_eq!(inverted.surface_area(), 0.0);
}

#[test]
fn union_combines_and_is_commutative() {
    let a = Aabb::new(V3::new(-2.0, 0.0, 1.0), V3::new(1.0, 3.0, 4.0)).unwrap();
    let b = Aabb::new(V3::new(0.0, -5.0, 2.0), V3::new(6.0, 1.0, 8.0)).unwrap();
    let expected = Aabb::new(V3::new(-2.0, -5.0, 1.0), V3::new(6.0, 3.0, 8.0)).unwrap();
    assert_eq!(a.union(b), expected);
    assert_eq!(b.union(a), expected);
}

#[test]
fn every_error_variant_and_display() {
    // NonFinite
    assert_eq!(
        Ray::new(V3::new(f64::NAN, 0.0, 0.0), V3::new(1.0, 0.0, 0.0)),
        Err(RayError::NonFinite)
    );
    assert_eq!(
        Ray::new(V3::new(0.0, 0.0, 0.0), V3::new(f64::INFINITY, 0.0, 0.0)),
        Err(RayError::NonFinite)
    );
    assert_eq!(
        Aabb::new(V3::new(f64::NEG_INFINITY, 0.0, 0.0), V3::new(1.0, 1.0, 1.0)),
        Err(RayError::NonFinite)
    );
    assert_eq!(
        segment_intersects(
            V3::new(f64::NAN, 0.0, 0.0),
            V3::new(1.0, 0.0, 0.0),
            unit_box()
        ),
        Err(RayError::NonFinite)
    );
    assert_eq!(
        segment_intersects(
            V3::new(-f64::MAX, 0.0, 0.0),
            V3::new(f64::MAX, 0.0, 0.0),
            unit_box()
        ),
        Err(RayError::NonFinite)
    );
    let bad_inv_ray = Ray {
        origin: V3::new(0.0, 0.0, 0.0),
        dir: V3::new(1.0, 0.0, 0.0),
        inv_dir: V3::new(f64::NAN, f64::INFINITY, f64::INFINITY),
    };
    assert_eq!(
        intersect(bad_inv_ray, unit_box(), 0.0, 1.0),
        Err(RayError::NonFinite)
    );

    // ZeroDirection
    assert_eq!(
        Ray::new(V3::new(0.0, 0.0, 0.0), V3::new(0.0, -0.0, 0.0)),
        Err(RayError::ZeroDirection)
    );
    let zero_ray = Ray {
        origin: V3::new(0.0, 0.0, 0.0),
        dir: V3::new(0.0, 0.0, 0.0),
        inv_dir: V3::new(f64::INFINITY, f64::INFINITY, f64::INFINITY),
    };
    assert_eq!(
        intersect(zero_ray, unit_box(), 0.0, 1.0),
        Err(RayError::ZeroDirection)
    );

    // InvertedBox
    assert_eq!(
        Aabb::new(V3::new(1.0, 0.0, 0.0), V3::new(0.0, 1.0, 1.0)),
        Err(RayError::InvertedBox)
    );
    assert_eq!(
        Aabb::new(V3::new(0.0, 2.0, 0.0), V3::new(1.0, 1.0, 1.0)),
        Err(RayError::InvertedBox)
    );
    let inverted = Aabb {
        min: V3::new(0.0, 0.0, 5.0),
        max: V3::new(1.0, 1.0, 4.0),
    };
    let good_ray = Ray::new(V3::new(0.0, 0.0, 0.0), V3::new(1.0, 0.0, 0.0)).unwrap();
    assert_eq!(
        intersect(good_ray, inverted, 0.0, 10.0),
        Err(RayError::InvertedBox)
    );
    assert_eq!(
        segment_intersects(V3::new(0.0, 0.0, 0.0), V3::new(1.0, 0.0, 0.0), inverted),
        Err(RayError::InvertedBox)
    );

    // InvalidInterval
    assert_eq!(
        intersect(good_ray, unit_box(), 5.0, 4.0),
        Err(RayError::InvalidInterval)
    );
    assert_eq!(
        intersect(good_ray, unit_box(), f64::NAN, 4.0),
        Err(RayError::InvalidInterval)
    );
    assert_eq!(
        intersect(good_ray, unit_box(), 0.0, f64::NAN),
        Err(RayError::InvalidInterval)
    );

    // Display formatting is non-empty for every variant.
    for err in [
        RayError::NonFinite,
        RayError::ZeroDirection,
        RayError::InvertedBox,
        RayError::InvalidInterval,
    ] {
        assert!(!err.to_string().is_empty());
    }
}

#[test]
fn ray_new_precomputes_inv_dir_with_signed_infinities() {
    let ray = Ray::new(V3::new(1.0, 2.0, 3.0), V3::new(2.0, 0.0, -0.0)).unwrap();
    assert_eq!(ray.inv_dir.x, 0.5);
    assert_eq!(ray.inv_dir.y, f64::INFINITY);
    assert_eq!(ray.inv_dir.z, f64::NEG_INFINITY);
}

#[test]
fn subnormal_direction_on_slab_plane_avoids_nan() {
    let tiny = f64::from_bits(1); // smallest positive subnormal (~5e-324), 1.0 / tiny == +inf
    let aabb = Aabb::new(V3::new(0.0, 0.0, 0.0), V3::new(1.0, 1.0, 1.0)).unwrap();
    let ray = Ray::new(V3::new(0.0, 0.5, 0.5), V3::new(tiny, 0.0, 0.0)).unwrap();
    let hit = intersect(ray, aabb, 0.0, f64::INFINITY).unwrap().unwrap();
    assert_eq!(hit.t_enter, 0.0);
    assert_eq!(hit.t_exit, f64::INFINITY);
    assert_v3_eq(hit.normal, V3::new(-1.0, 0.0, 0.0));
}

#[test]
fn cross_check_10k_seeded_random_rays_against_reference() {
    let mut rng = Rng(0xBADC_0FFE_E0DD_F00D);
    let mut hit_count = 0usize;
    let mut miss_count = 0usize;

    for i in 0..10_000 {
        let min = V3::new(
            rng.range(-5.0, 2.0),
            rng.range(-5.0, 2.0),
            rng.range(-5.0, 2.0),
        );
        // Include degenerate flat boxes periodically.
        let max = if i % 17 == 0 {
            V3::new(
                min.x,
                min.y + rng.range(0.0, 4.0),
                min.z + rng.range(0.0, 4.0),
            )
        } else {
            V3::new(
                min.x + rng.range(0.0, 6.0),
                min.y + rng.range(0.0, 6.0),
                min.z + rng.range(0.0, 6.0),
            )
        };
        let aabb = Aabb::new(min, max).unwrap();

        let origin = if i % 11 == 0 {
            // Force origin onto one of the slab planes.
            V3::new(min.x, rng.range(-6.0, 6.0), rng.range(-6.0, 6.0))
        } else {
            V3::new(
                rng.range(-8.0, 8.0),
                rng.range(-8.0, 8.0),
                rng.range(-8.0, 8.0),
            )
        };

        let mut dir = if i % 2 == 0 {
            // Aim loosely toward the box so roughly half the suite exercises hit paths.
            let target = V3::new(
                rng.range(min.x - 0.5, max.x + 0.5),
                rng.range(min.y - 0.5, max.y + 0.5),
                rng.range(min.z - 0.5, max.z + 0.5),
            );
            V3::new(
                target.x - origin.x,
                target.y - origin.y,
                target.z - origin.z,
            )
        } else {
            V3::new(
                rng.range(-5.0, 5.0),
                rng.range(-5.0, 5.0),
                rng.range(-5.0, 5.0),
            )
        };
        // Force zero direction components on some rays (both +0.0 and -0.0).
        if i % 5 == 0 {
            dir.x = if i % 10 == 0 { 0.0 } else { -0.0 };
        }
        if i % 7 == 0 {
            dir.y = if i % 14 == 0 { 0.0 } else { -0.0 };
        }
        if dir.x == 0.0 && dir.y == 0.0 && dir.z == 0.0 {
            dir.z = 1.0;
        }
        let ray = Ray::new(origin, dir).unwrap();

        let (t_min, t_max) = match i % 4 {
            0 => (0.0, f64::INFINITY),
            1 => (f64::NEG_INFINITY, f64::INFINITY),
            2 => (rng.range(-2.0, 1.0), rng.range(1.0, 12.0)),
            _ => (0.0, rng.range(0.5, 10.0)),
        };

        let actual = intersect(ray, aabb, t_min, t_max).unwrap();
        let expected = reference_intersect(ray, aabb, t_min, t_max);

        match (actual, expected) {
            (Some(a), Some(e)) => {
                hit_count += 1;
                assert!(t_min <= a.t_enter && a.t_enter <= a.t_exit && a.t_exit <= t_max);
                assert!(
                    approx_eq(a.t_enter, e.t_enter, 1e-11 * (1.0 + e.t_enter.abs())),
                    "case {i}: t_enter mismatch actual={} expected={}",
                    a.t_enter,
                    e.t_enter
                );
                assert!(
                    approx_eq(a.t_exit, e.t_exit, 1e-11 * (1.0 + e.t_exit.abs())),
                    "case {i}: t_exit mismatch actual={} expected={}",
                    a.t_exit,
                    e.t_exit
                );
                assert_v3_eq(a.normal, e.normal);
            }
            (None, None) => {
                miss_count += 1;
            }
            (a, e) => {
                panic!(
                    "case {i}: hit/miss mismatch: actual={a:?}, expected={e:?}, ray={ray:?}, aabb={aabb:?}, interval=[{t_min}, {t_max}]"
                );
            }
        }
    }

    assert!(hit_count > 1000, "expected plenty of hits, got {hit_count}");
    assert!(
        miss_count > 1000,
        "expected plenty of misses, got {miss_count}"
    );
}
