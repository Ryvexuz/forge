use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};

use constraint_sketch::region_props::{
    P2, RegionError, is_simple, parallel_axis, parallel_axis_shift, parallel_axis_to_centroid,
    polygon_props, region_with_holes,
};

const TOL: f64 = 1e-9;

fn assert_near(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: expected {expected}, got {actual} (diff = {})",
        (actual - expected).abs()
    );
}

fn assert_p2_near(actual: P2, expected: P2, tol: f64, label: &str) {
    assert_near(actual.x, expected.x, tol, &format!("{label}.x"));
    assert_near(actual.y, expected.y, tol, &format!("{label}.y"));
}

fn rect_ccw(x0: f64, y0: f64, w: f64, h: f64) -> Vec<P2> {
    vec![
        P2::new(x0, y0),
        P2::new(x0 + w, y0),
        P2::new(x0 + w, y0 + h),
        P2::new(x0, y0 + h),
    ]
}

fn rotated_rect(cx: f64, cy: f64, b: f64, h: f64, angle: f64) -> Vec<P2> {
    let (s, c) = angle.sin_cos();
    let hw = 0.5 * b;
    let hh = 0.5 * h;
    [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)]
        .into_iter()
        .map(|(u, v)| P2::new(cx + u * c - v * s, cy + u * s + v * c))
        .collect()
}

fn regular_hexagon(r: f64) -> Vec<P2> {
    (0..6)
        .map(|k| {
            let a = (k as f64) * PI / 3.0;
            P2::new(r * a.cos(), r * a.sin())
        })
        .collect()
}

#[test]
fn unit_square_properties() {
    let sq = rect_ccw(0.0, 0.0, 1.0, 1.0);
    let p = polygon_props(&sq).unwrap();

    assert_near(p.signed_area, 1.0, TOL, "signed_area");
    assert_near(p.area, 1.0, TOL, "area");
    assert_p2_near(p.centroid, P2::new(0.5, 0.5), TOL, "centroid");
    assert_near(p.ixx_c, 1.0 / 12.0, TOL, "ixx_c");
    assert_near(p.iyy_c, 1.0 / 12.0, TOL, "iyy_c");
    assert_near(p.ixy_c, 0.0, TOL, "ixy_c");
    assert_near(p.ixx, 1.0 / 3.0, TOL, "ixx");
    assert_near(p.iyy, 1.0 / 3.0, TOL, "iyy");
    assert_near(p.ixy, 0.25, TOL, "ixy");
    assert_near(p.principal_i1, 1.0 / 12.0, TOL, "principal_i1");
    assert_near(p.principal_i2, 1.0 / 12.0, TOL, "principal_i2");
    assert_near(p.principal_angle, 0.0, TOL, "principal_angle");
    assert_near(p.perimeter, 4.0, TOL, "perimeter");
}

#[test]
fn rectangle_b_by_h() {
    let b = 6.0;
    let h = 2.0;
    let r = rect_ccw(0.0, 0.0, b, h);
    let p = polygon_props(&r).unwrap();

    assert_near(p.area, b * h, TOL, "area");
    assert_p2_near(p.centroid, P2::new(b / 2.0, h / 2.0), TOL, "centroid");
    assert_near(p.ixx_c, b * h.powi(3) / 12.0, TOL, "ixx_c");
    assert_near(p.iyy_c, h * b.powi(3) / 12.0, TOL, "iyy_c");
    assert_near(p.ixy_c, 0.0, TOL, "ixy_c");
    assert_near(p.ixx, b * h.powi(3) / 3.0, TOL, "ixx");
    assert_near(p.iyy, h * b.powi(3) / 3.0, TOL, "iyy");
    assert!(p.principal_i1 >= p.principal_i2);
    assert_near(p.principal_i1, h * b.powi(3) / 12.0, TOL, "principal_i1");
    assert_near(p.principal_i2, b * h.powi(3) / 12.0, TOL, "principal_i2");
}

#[test]
fn right_triangle_known_values() {
    let b = 3.0;
    let h = 4.0;
    let tri = vec![P2::new(0.0, 0.0), P2::new(b, 0.0), P2::new(0.0, h)];
    let p = polygon_props(&tri).unwrap();

    assert_near(p.area, 0.5 * b * h, TOL, "area");
    assert_p2_near(p.centroid, P2::new(b / 3.0, h / 3.0), TOL, "centroid");
    assert_near(p.ixx_c, b * h.powi(3) / 36.0, TOL, "ixx_c");
    assert_near(p.iyy_c, h * b.powi(3) / 36.0, TOL, "iyy_c");
    assert_near(p.ixy_c, -(b * b * h * h) / 72.0, TOL, "ixy_c");
    assert_near(p.ixx, b * h.powi(3) / 12.0, TOL, "ixx");
    assert_near(p.iyy, h * b.powi(3) / 12.0, TOL, "iyy");
    assert_near(p.ixy, b * b * h * h / 24.0, TOL, "ixy");
    assert_near(p.perimeter, 12.0, TOL, "perimeter");
    assert!(p.principal_i1 >= p.principal_i2);
    assert!(p.principal_angle > -FRAC_PI_2 && p.principal_angle <= FRAC_PI_2);
}

#[test]
fn regular_hexagon_area_and_moments() {
    let r = 2.0;
    let hex = regular_hexagon(r);
    let p = polygon_props(&hex).unwrap();

    let expected_area = 1.5 * 3.0_f64.sqrt() * r * r;
    let expected_i = 5.0 * 3.0_f64.sqrt() / 16.0 * r.powi(4);
    assert_near(p.area, expected_area, TOL, "area");
    assert_p2_near(p.centroid, P2::new(0.0, 0.0), TOL, "centroid");
    assert_near(p.ixx_c, expected_i, TOL, "ixx_c");
    assert_near(p.iyy_c, expected_i, TOL, "iyy_c");
    assert_near(p.ixy_c, 0.0, TOL, "ixy_c");
    assert_near(p.perimeter, 6.0 * r, TOL, "perimeter");
    assert_near(p.principal_angle, 0.0, TOL, "principal_angle");
}

#[test]
fn cw_and_ccw_give_positive_area_and_matching_props() {
    let ccw = vec![
        P2::new(0.0, 0.0),
        P2::new(5.0, 0.0),
        P2::new(4.0, 3.0),
        P2::new(1.0, 2.0),
    ];
    let mut cw = ccw.clone();
    cw.reverse();

    let p_ccw = polygon_props(&ccw).unwrap();
    let p_cw = polygon_props(&cw).unwrap();

    assert!(p_ccw.signed_area > 0.0);
    assert!(p_cw.signed_area < 0.0);
    assert_near(p_cw.signed_area, -p_ccw.signed_area, TOL, "signed_area");
    assert!(p_cw.area > 0.0);
    assert_near(p_cw.area, p_ccw.area, TOL, "area");
    assert_p2_near(p_cw.centroid, p_ccw.centroid, TOL, "centroid");
    assert_near(p_cw.ixx, p_ccw.ixx, TOL, "ixx");
    assert_near(p_cw.iyy, p_ccw.iyy, TOL, "iyy");
    assert_near(p_cw.ixy, p_ccw.ixy, TOL, "ixy");
    assert_near(p_cw.ixx_c, p_ccw.ixx_c, TOL, "ixx_c");
    assert_near(p_cw.iyy_c, p_ccw.iyy_c, TOL, "iyy_c");
    assert_near(p_cw.ixy_c, p_ccw.ixy_c, TOL, "ixy_c");
    assert_near(p_cw.principal_i1, p_ccw.principal_i1, TOL, "principal_i1");
    assert_near(p_cw.principal_i2, p_ccw.principal_i2, TOL, "principal_i2");
    assert_near(
        p_cw.principal_angle,
        p_ccw.principal_angle,
        TOL,
        "principal_angle",
    );
    assert_near(p_cw.perimeter, p_ccw.perimeter, TOL, "perimeter");
}

#[test]
fn vertex_rotation_invariance() {
    let base = vec![
        P2::new(0.0, 0.0),
        P2::new(4.0, 0.0),
        P2::new(4.0, 1.0),
        P2::new(2.0, 1.0),
        P2::new(2.0, 3.0),
        P2::new(0.0, 3.0),
    ];
    let p0 = polygon_props(&base).unwrap();

    for shift in 1..base.len() {
        let mut rotated = base.clone();
        rotated.rotate_left(shift);
        let ps = polygon_props(&rotated).unwrap();
        assert_near(ps.signed_area, p0.signed_area, TOL, "signed_area");
        assert_near(ps.area, p0.area, TOL, "area");
        assert_p2_near(ps.centroid, p0.centroid, TOL, "centroid");
        assert_near(ps.ixx_c, p0.ixx_c, TOL, "ixx_c");
        assert_near(ps.iyy_c, p0.iyy_c, TOL, "iyy_c");
        assert_near(ps.ixy_c, p0.ixy_c, TOL, "ixy_c");
        assert_near(ps.ixx, p0.ixx, TOL, "ixx");
        assert_near(ps.iyy, p0.iyy, TOL, "iyy");
        assert_near(ps.ixy, p0.ixy, TOL, "ixy");
        assert_near(ps.principal_i1, p0.principal_i1, TOL, "principal_i1");
        assert_near(ps.principal_i2, p0.principal_i2, TOL, "principal_i2");
        assert_near(
            ps.principal_angle,
            p0.principal_angle,
            TOL,
            "principal_angle",
        );
        assert_near(ps.perimeter, p0.perimeter, TOL, "perimeter");
    }
}

#[test]
fn translation_invariance_and_parallel_axis() {
    let base = vec![
        P2::new(0.0, 0.0),
        P2::new(3.0, 0.0),
        P2::new(4.0, 2.0),
        P2::new(1.0, 4.0),
    ];
    let dx = 12.5;
    let dy = -7.25;
    let shifted: Vec<P2> = base.iter().map(|p| P2::new(p.x + dx, p.y + dy)).collect();

    let p0 = polygon_props(&base).unwrap();
    let p1 = polygon_props(&shifted).unwrap();

    assert_near(p1.area, p0.area, TOL, "area");
    assert_p2_near(
        p1.centroid,
        P2::new(p0.centroid.x + dx, p0.centroid.y + dy),
        TOL,
        "centroid",
    );
    assert_near(p1.ixx_c, p0.ixx_c, TOL, "ixx_c");
    assert_near(p1.iyy_c, p0.iyy_c, TOL, "iyy_c");
    assert_near(p1.ixy_c, p0.ixy_c, TOL, "ixy_c");
    assert_near(p1.principal_i1, p0.principal_i1, TOL, "principal_i1");
    assert_near(p1.principal_i2, p0.principal_i2, TOL, "principal_i2");
    assert_near(
        p1.principal_angle,
        p0.principal_angle,
        TOL,
        "principal_angle",
    );
    assert_near(p1.perimeter, p0.perimeter, TOL, "perimeter");

    let (ex_ixx, ex_iyy, ex_ixy) =
        parallel_axis_shift(p0.ixx_c, p0.iyy_c, p0.ixy_c, p0.area, p1.centroid);
    assert_near(p1.ixx, ex_ixx, TOL, "shifted ixx");
    assert_near(p1.iyy, ex_iyy, TOL, "shifted iyy");
    assert_near(p1.ixy, ex_ixy, TOL, "shifted ixy");
}

#[test]
fn large_translation_preserves_centroidal_precision() {
    let offset = 1e6;
    let sq = rect_ccw(offset, -offset, 1.0, 1.0);
    let p = polygon_props(&sq).unwrap();

    assert_near(p.area, 1.0, 1e-8, "area");
    assert_p2_near(
        p.centroid,
        P2::new(offset + 0.5, -offset + 0.5),
        1e-8,
        "centroid",
    );
    assert_near(p.ixx_c, 1.0 / 12.0, 1e-9, "ixx_c");
    assert_near(p.iyy_c, 1.0 / 12.0, 1e-9, "iyy_c");
    assert_near(p.ixy_c, 0.0, 1e-9, "ixy_c");
    assert!(is_simple(&sq));
}

#[test]
fn l_shape_centroid_and_moments() {
    let l = vec![
        P2::new(0.0, 0.0),
        P2::new(3.0, 0.0),
        P2::new(3.0, 1.0),
        P2::new(1.0, 1.0),
        P2::new(1.0, 3.0),
        P2::new(0.0, 3.0),
    ];
    let p = polygon_props(&l).unwrap();

    assert_near(p.area, 5.0, TOL, "area");
    assert_p2_near(p.centroid, P2::new(1.1, 1.1), TOL, "centroid");
    assert_near(p.ixx_c, 217.0 / 60.0, TOL, "ixx_c");
    assert_near(p.iyy_c, 217.0 / 60.0, TOL, "iyy_c");
    assert_near(p.ixy_c, -1.8, TOL, "ixy_c");
    assert_near(p.perimeter, 12.0, TOL, "perimeter");
    assert_near(p.principal_i1, 217.0 / 60.0 + 1.8, TOL, "principal_i1");
    assert_near(p.principal_i2, 217.0 / 60.0 - 1.8, TOL, "principal_i2");
    assert_near(p.principal_angle, -FRAC_PI_4, TOL, "principal_angle");
}

#[test]
fn square_with_centered_square_hole() {
    let outer = rect_ccw(0.0, 0.0, 4.0, 4.0);
    let hole = rect_ccw(1.0, 1.0, 2.0, 2.0);
    let p = region_with_holes(&outer, &[hole]).unwrap();

    assert_near(p.area, 12.0, TOL, "area");
    assert_p2_near(p.centroid, P2::new(2.0, 2.0), TOL, "centroid");
    assert_near(p.ixx_c, 20.0, TOL, "ixx_c");
    assert_near(p.iyy_c, 20.0, TOL, "iyy_c");
    assert_near(p.ixy_c, 0.0, TOL, "ixy_c");
    assert_near(p.perimeter, 24.0, TOL, "perimeter");
}

#[test]
fn square_with_multiple_disjoint_holes() {
    let outer = rect_ccw(0.0, 0.0, 10.0, 6.0);
    let h1 = rect_ccw(1.0, 1.0, 2.0, 2.0);
    let mut h2 = rect_ccw(6.0, 3.0, 2.0, 2.0);
    h2.reverse(); // CW hole should still subtract cleanly.

    let p = region_with_holes(&outer, &[h1, h2]).unwrap();
    let expected_area = 60.0 - 4.0 - 4.0;
    let ex_cx = (60.0 * 5.0 - 4.0 * 2.0 - 4.0 * 7.0) / expected_area;
    let ex_cy = (60.0 * 3.0 - 4.0 * 2.0 - 4.0 * 4.0) / expected_area;

    assert_near(p.area, expected_area, TOL, "area");
    assert_p2_near(p.centroid, P2::new(ex_cx, ex_cy), TOL, "centroid");
    assert_near(p.perimeter, 32.0 + 8.0 + 8.0, TOL, "perimeter");
    assert!(p.principal_i1 >= p.principal_i2);
    assert!(p.principal_angle > -FRAC_PI_2 && p.principal_angle <= FRAC_PI_2);
}

#[test]
fn hole_outside_errors() {
    let outer = rect_ccw(0.0, 0.0, 4.0, 4.0);

    // Completely outside.
    let outside = rect_ccw(5.0, 1.0, 2.0, 2.0);
    assert_eq!(
        region_with_holes(&outer, &[outside]),
        Err(RegionError::HoleOutside)
    );

    // Straddling the boundary.
    let straddle = rect_ccw(3.0, 1.0, 2.0, 2.0);
    assert_eq!(
        region_with_holes(&outer, &[straddle]),
        Err(RegionError::HoleOutside)
    );

    // Touching the outer boundary along an edge.
    let touching = rect_ccw(0.0, 1.0, 1.0, 1.0);
    assert_eq!(
        region_with_holes(&outer, &[touching]),
        Err(RegionError::HoleOutside)
    );

    // Hole encloses the outer polygon.
    let enclosing = rect_ccw(-1.0, -1.0, 6.0, 6.0);
    assert_eq!(
        region_with_holes(&outer, &[enclosing]),
        Err(RegionError::HoleOutside)
    );
}

#[test]
fn hole_overlap_errors() {
    let outer = rect_ccw(0.0, 0.0, 10.0, 10.0);

    // Properly overlapping holes.
    let h1 = rect_ccw(1.0, 1.0, 4.0, 4.0);
    let h2 = rect_ccw(3.0, 3.0, 4.0, 4.0);
    assert_eq!(
        region_with_holes(&outer, &[h1, h2]),
        Err(RegionError::HoleOverlap)
    );

    // Holes touching at an edge.
    let t1 = rect_ccw(1.0, 1.0, 2.0, 2.0);
    let t2 = rect_ccw(3.0, 1.0, 2.0, 2.0);
    assert_eq!(
        region_with_holes(&outer, &[t1, t2]),
        Err(RegionError::HoleOverlap)
    );

    // Nested hole strictly inside another hole.
    let big = rect_ccw(1.0, 1.0, 8.0, 8.0);
    let inner = rect_ccw(3.0, 3.0, 2.0, 2.0);
    assert_eq!(
        region_with_holes(&outer, &[big, inner]),
        Err(RegionError::HoleOverlap)
    );
}

#[test]
fn self_intersecting_bow_tie() {
    // Symmetric bow-tie has net signed area 0 and must still report SelfIntersecting.
    let sym = vec![
        P2::new(0.0, 0.0),
        P2::new(2.0, 2.0),
        P2::new(2.0, 0.0),
        P2::new(0.0, 2.0),
    ];
    assert!(!is_simple(&sym));
    assert_eq!(polygon_props(&sym), Err(RegionError::SelfIntersecting));

    // Asymmetric bow-tie has nonzero net area.
    let asym = vec![
        P2::new(0.0, 0.0),
        P2::new(3.0, 2.0),
        P2::new(3.0, 0.0),
        P2::new(0.0, 1.0),
    ];
    assert!(!is_simple(&asym));
    assert_eq!(polygon_props(&asym), Err(RegionError::SelfIntersecting));
}

#[test]
fn collinear_zero_area() {
    let tri = vec![P2::new(0.0, 0.0), P2::new(1.0, 0.0), P2::new(2.0, 0.0)];
    assert!(!is_simple(&tri));
    assert_eq!(polygon_props(&tri), Err(RegionError::ZeroArea));

    let line = vec![
        P2::new(0.0, 0.0),
        P2::new(1.0, 1.0),
        P2::new(2.0, 2.0),
        P2::new(3.0, 3.0),
    ];
    assert_eq!(polygon_props(&line), Err(RegionError::ZeroArea));

    // Extremely thin sliver (area = 1e-13 * bbox² <= 1e-12 * bbox²).
    let sliver = rect_ccw(0.0, 0.0, 1.0, 1e-13);
    assert_eq!(polygon_props(&sliver), Err(RegionError::ZeroArea));
}

#[test]
fn fewer_than_three_vertices() {
    assert_eq!(polygon_props(&[]), Err(RegionError::TooFewVertices));
    assert_eq!(
        polygon_props(&[P2::new(0.0, 0.0)]),
        Err(RegionError::TooFewVertices)
    );
    assert_eq!(
        polygon_props(&[P2::new(0.0, 0.0), P2::new(1.0, 0.0)]),
        Err(RegionError::TooFewVertices)
    );
    // Duplicates collapse to 2 distinct vertices.
    assert_eq!(
        polygon_props(&[
            P2::new(0.0, 0.0),
            P2::new(1.0, 0.0),
            P2::new(1.0, 0.0),
            P2::new(0.0, 0.0),
        ]),
        Err(RegionError::TooFewVertices)
    );
}

#[test]
fn non_finite_vertex_errors() {
    let with_nan = vec![P2::new(0.0, 0.0), P2::new(f64::NAN, 0.0), P2::new(1.0, 1.0)];
    assert_eq!(polygon_props(&with_nan), Err(RegionError::NonFinite(1)));
    assert!(!is_simple(&with_nan));

    let with_inf = vec![
        P2::new(0.0, 0.0),
        P2::new(1.0, 0.0),
        P2::new(1.0, f64::INFINITY),
    ];
    assert_eq!(polygon_props(&with_inf), Err(RegionError::NonFinite(2)));

    let huge = rect_ccw(0.0, 0.0, 1e160, 1e160);
    assert!(matches!(
        polygon_props(&huge),
        Err(RegionError::NonFinite(_))
    ));
}

#[test]
fn duplicate_closing_and_consecutive_vertices_removed() {
    let clean = rect_ccw(0.0, 0.0, 2.0, 3.0);
    let messy = vec![
        P2::new(0.0, 0.0),
        P2::new(0.0, 0.0),
        P2::new(2.0, 0.0),
        P2::new(2.0, 0.0),
        P2::new(2.0, 3.0),
        P2::new(0.0, 3.0),
        P2::new(0.0, 0.0),
        P2::new(0.0, 0.0),
    ];

    let p_clean = polygon_props(&clean).unwrap();
    let p_messy = polygon_props(&messy).unwrap();

    assert_eq!(p_clean, p_messy);
    assert!(is_simple(&messy));
}

#[test]
fn perimeter_cases() {
    assert_near(
        polygon_props(&rect_ccw(0.0, 0.0, 3.0, 5.0))
            .unwrap()
            .perimeter,
        16.0,
        TOL,
        "rect perimeter",
    );
    assert_near(
        polygon_props(&[P2::new(0.0, 0.0), P2::new(3.0, 0.0), P2::new(0.0, 4.0)])
            .unwrap()
            .perimeter,
        12.0,
        TOL,
        "3-4-5 triangle perimeter",
    );
    assert_near(
        polygon_props(&regular_hexagon(1.5)).unwrap().perimeter,
        9.0,
        TOL,
        "hexagon perimeter",
    );
}

#[test]
fn principal_angle_axis_aligned_rectangle() {
    let wide = rect_ccw(-2.0, -0.5, 4.0, 1.0);
    let p_wide = polygon_props(&wide).unwrap();
    assert_near(p_wide.principal_angle, 0.0, TOL, "wide rect angle");
    assert!(p_wide.principal_i1 > p_wide.principal_i2);

    let tall = rect_ccw(-0.5, -2.0, 1.0, 4.0);
    let p_tall = polygon_props(&tall).unwrap();
    assert_near(p_tall.principal_angle, FRAC_PI_2, TOL, "tall rect angle");
    assert!(p_tall.principal_i1 > p_tall.principal_i2);
}

#[test]
fn rotated_rectangle_principal_angle() {
    let b = 6.0_f64;
    let h = 1.5_f64;
    let expected_i1 = h * b.powi(3) / 12.0;
    let expected_i2 = b * h.powi(3) / 12.0;

    for deg in [-75.0_f64, -30.0, 0.0, 22.5, 45.0, 60.0, 90.0] {
        let theta = deg.to_radians();
        let poly = rotated_rect(2.0, -1.0, b, h, theta);
        let p = polygon_props(&poly).unwrap();

        assert_near(p.area, b * h, TOL, "area");
        assert_near(p.principal_i1, expected_i1, TOL, "principal_i1");
        assert_near(p.principal_i2, expected_i2, TOL, "principal_i2");
        assert_near(p.principal_angle, theta, TOL, &format!("angle {deg} deg"));
        assert!(p.principal_angle > -FRAC_PI_2 && p.principal_angle <= FRAC_PI_2);
    }
}

#[test]
fn parallel_axis_helpers_round_trip() {
    let area = 8.0;
    let ixx_c = 2.0;
    let iyy_c = 5.0;
    let ixy_c = -1.25;
    let d = P2::new(3.0, -4.0);

    assert_near(
        parallel_axis(ixx_c, area, d.y),
        2.0 + 8.0 * 16.0,
        TOL,
        "scalar",
    );

    let (ixx, iyy, ixy) = parallel_axis_shift(ixx_c, iyy_c, ixy_c, area, d);
    assert_near(ixx, ixx_c + area * 16.0, TOL, "ixx");
    assert_near(iyy, iyy_c + area * 9.0, TOL, "iyy");
    assert_near(ixy, ixy_c + area * (-12.0), TOL, "ixy");

    let (rxx, ryy, rxy) = parallel_axis_to_centroid(ixx, iyy, ixy, area, d);
    assert_near(rxx, ixx_c, TOL, "round-trip ixx_c");
    assert_near(ryy, iyy_c, TOL, "round-trip iyy_c");
    assert_near(rxy, ixy_c, TOL, "round-trip ixy_c");
}

#[test]
fn is_simple_edge_cases() {
    // Valid square with extra collinear midpoint on bottom edge.
    let with_mid = vec![
        P2::new(0.0, 0.0),
        P2::new(0.5, 0.0),
        P2::new(1.0, 0.0),
        P2::new(1.0, 1.0),
        P2::new(0.0, 1.0),
    ];
    assert!(is_simple(&with_mid));
    assert_near(polygon_props(&with_mid).unwrap().area, 1.0, TOL, "area");

    // Pinched figure touching at a vertex.
    let pinched = vec![
        P2::new(0.0, 0.0),
        P2::new(2.0, 0.0),
        P2::new(2.0, 2.0),
        P2::new(1.0, 1.0),
        P2::new(2.0, 0.0),
        P2::new(0.0, 2.0),
    ];
    assert!(!is_simple(&pinched));
    assert_eq!(polygon_props(&pinched), Err(RegionError::SelfIntersecting));
}

#[test]
fn region_error_display_messages() {
    let errors = [
        RegionError::TooFewVertices,
        RegionError::NonFinite(3),
        RegionError::ZeroArea,
        RegionError::SelfIntersecting,
        RegionError::HoleOutside,
        RegionError::HoleOverlap,
    ];
    for err in errors {
        assert!(!err.to_string().is_empty());
    }
    assert!(RegionError::NonFinite(3).to_string().contains('3'));
}
