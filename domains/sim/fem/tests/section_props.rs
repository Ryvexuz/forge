use fem::section_props::{
    Section, SectionError, angle, channel, circle, from_polygon, hollow_circle, i_beam, rect,
};
use std::f64::consts::PI;

fn assert_approx(actual: f64, expected: f64, tol: f64, label: &str) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "{label}: actual={actual:.15e}, expected={expected:.15e}, diff={diff:.3e} > tol={tol:.3e}"
    );
}

fn assert_rel_approx(actual: f64, expected: f64, rel_tol: f64, label: &str) {
    let scale = expected.abs().max(1.0);
    let diff = (actual - expected).abs();
    assert!(
        diff <= rel_tol * scale,
        "{label}: actual={actual:.15e}, expected={expected:.15e}, rel={:.3e} > tol={rel_tol:.3e}",
        diff / scale
    );
}

fn assert_sections_close(a: &Section, b: &Section, tol: f64, ctx: &str) {
    assert_approx(a.area, b.area, tol, &format!("{ctx}.area"));
    assert_approx(a.cx, b.cx, tol, &format!("{ctx}.cx"));
    assert_approx(a.cy, b.cy, tol, &format!("{ctx}.cy"));
    assert_approx(a.ixx, b.ixx, tol, &format!("{ctx}.ixx"));
    assert_approx(a.iyy, b.iyy, tol, &format!("{ctx}.iyy"));
    assert_approx(a.ixy, b.ixy, tol, &format!("{ctx}.ixy"));
    assert_approx(a.i1, b.i1, tol, &format!("{ctx}.i1"));
    assert_approx(a.i2, b.i2, tol, &format!("{ctx}.i2"));
    assert_approx(a.theta_rad, b.theta_rad, tol, &format!("{ctx}.theta_rad"));
    assert_approx(a.rx, b.rx, tol, &format!("{ctx}.rx"));
    assert_approx(a.ry, b.ry, tol, &format!("{ctx}.ry"));
    assert_approx(a.sx_top, b.sx_top, tol, &format!("{ctx}.sx_top"));
    assert_approx(a.sx_bot, b.sx_bot, tol, &format!("{ctx}.sx_bot"));
    assert_approx(a.sy_left, b.sy_left, tol, &format!("{ctx}.sy_left"));
    assert_approx(a.sy_right, b.sy_right, tol, &format!("{ctx}.sy_right"));
}

fn regular_ngon(r: f64, n: usize, ccw: bool) -> Vec<[f64; 2]> {
    let mut pts = Vec::with_capacity(n);
    for i in 0..n {
        let ang = 2.0 * PI * (i as f64) / (n as f64);
        let a = if ccw { ang } else { -ang };
        pts.push([r * a.cos(), r * a.sin()]);
    }
    pts
}

fn rotate_poly(pts: &[[f64; 2]], theta_rad: f64) -> Vec<[f64; 2]> {
    let (s, c) = theta_rad.sin_cos();
    pts.iter()
        .map(|&[x, y]| [x * c - y * s, x * s + y * c])
        .collect()
}

fn shift_poly(pts: &[[f64; 2]], dx: f64, dy: f64) -> Vec<[f64; 2]> {
    pts.iter().map(|&[x, y]| [x + dx, y + dy]).collect()
}

#[test]
fn rect_exact_area_and_moments() {
    let b = 2.0;
    let h = 4.0;
    let s = rect(b, h).unwrap();

    assert_approx(s.area, 8.0, 1e-14, "area");
    assert_approx(s.cx, 0.0, 1e-14, "cx");
    assert_approx(s.cy, 0.0, 1e-14, "cy");
    assert_approx(s.ixx, b * h.powi(3) / 12.0, 1e-13, "ixx");
    assert_approx(s.iyy, h * b.powi(3) / 12.0, 1e-13, "iyy");
    assert_approx(s.ixy, 0.0, 1e-14, "ixy");
    assert_approx(s.i1, s.ixx, 1e-13, "i1");
    assert_approx(s.i2, s.iyy, 1e-13, "i2");
    assert_approx(s.theta_rad, 0.0, 1e-14, "theta_rad");
    assert_approx(s.rx, (s.ixx / s.area).sqrt(), 1e-14, "rx");
    assert_approx(s.ry, (s.iyy / s.area).sqrt(), 1e-14, "ry");
    assert!(s.j_approx > 0.0 && s.j_approx < s.ixx + s.iyy);
}

#[test]
fn rect_section_moduli() {
    let b = 2.0;
    let h = 4.0;
    let s = rect(b, h).unwrap();

    let expected_sx = b * h * h / 6.0;
    let expected_sy = h * b * b / 6.0;
    assert_approx(s.sx_top, expected_sx, 1e-13, "sx_top");
    assert_approx(s.sx_bot, expected_sx, 1e-13, "sx_bot");
    assert_approx(s.sy_left, expected_sy, 1e-13, "sy_left");
    assert_approx(s.sy_right, expected_sy, 1e-13, "sy_right");
}

#[test]
fn polygon_rect_equals_analytic_rect() {
    let b = 2.0;
    let h = 4.0;
    let analytic = rect(b, h).unwrap();
    let poly = [
        [-0.5 * b, -0.5 * h],
        [0.5 * b, -0.5 * h],
        [0.5 * b, 0.5 * h],
        [-0.5 * b, 0.5 * h],
    ];
    let from_poly = from_polygon(&poly, &[]).unwrap();

    assert_sections_close(&from_poly, &analytic, 1e-12, "poly_rect_vs_analytic");
}

#[test]
fn offset_rect_preserves_centroidal_moments() {
    let base = rect(2.0, 4.0).unwrap();
    let dx = 17.5;
    let dy = -31.25;
    let poly = shift_poly(
        &[[-1.0, -2.0], [1.0, -2.0], [1.0, 2.0], [-1.0, 2.0]],
        dx,
        dy,
    );
    let offset = from_polygon(&poly, &[]).unwrap();

    assert_approx(offset.cx, dx, 1e-12, "cx");
    assert_approx(offset.cy, dy, 1e-12, "cy");
    assert_approx(offset.area, base.area, 1e-12, "area");
    assert_approx(offset.ixx, base.ixx, 1e-12, "ixx");
    assert_approx(offset.iyy, base.iyy, 1e-12, "iyy");
    assert_approx(offset.ixy, base.ixy, 1e-12, "ixy");
    assert_approx(offset.i1, base.i1, 1e-12, "i1");
    assert_approx(offset.i2, base.i2, 1e-12, "i2");
    assert_approx(offset.sx_top, base.sx_top, 1e-12, "sx_top");
    assert_approx(offset.sx_bot, base.sx_bot, 1e-12, "sx_bot");
    assert_approx(offset.sy_left, base.sy_left, 1e-12, "sy_left");
    assert_approx(offset.sy_right, base.sy_right, 1e-12, "sy_right");
}

#[test]
fn large_offset_rect_avoids_cancellation() {
    let base = rect(2.0, 4.0).unwrap();
    let dx = 1.0e6;
    let dy = -2.0e6;
    let poly = shift_poly(
        &[[-1.0, -2.0], [1.0, -2.0], [1.0, 2.0], [-1.0, 2.0]],
        dx,
        dy,
    );
    let offset = from_polygon(&poly, &[]).unwrap();

    assert_rel_approx(offset.cx, dx, 1e-12, "cx");
    assert_rel_approx(offset.cy, dy, 1e-12, "cy");
    assert_rel_approx(offset.ixx, base.ixx, 1e-9, "ixx");
    assert_rel_approx(offset.iyy, base.iyy, 1e-9, "iyy");
    assert_approx(offset.ixy, 0.0, 1e-9, "ixy");
}

#[test]
fn circle_1024gon_matches_analytic_within_1e4() {
    let r = 3.5;
    let exact = circle(r).unwrap();
    let poly = regular_ngon(r, 1024, true);
    let approx = from_polygon(&poly, &[]).unwrap();

    assert_rel_approx(approx.area, exact.area, 1e-4, "area");
    assert_approx(approx.cx, 0.0, 1e-12, "cx");
    assert_approx(approx.cy, 0.0, 1e-12, "cy");
    assert_rel_approx(approx.ixx, exact.ixx, 1e-4, "ixx");
    assert_rel_approx(approx.iyy, exact.iyy, 1e-4, "iyy");
    assert_approx(approx.ixy, 0.0, 1e-9, "ixy");
    assert_rel_approx(approx.j_approx, exact.j_approx, 1e-4, "j_approx");
    assert_rel_approx(approx.i1, exact.i1, 1e-4, "i1");
    assert_rel_approx(approx.i2, exact.i2, 1e-4, "i2");
    assert_rel_approx(approx.rx, exact.rx, 1e-4, "rx");
    assert_rel_approx(approx.ry, exact.ry, 1e-4, "ry");
    assert_rel_approx(approx.sx_top, exact.sx_top, 1e-4, "sx_top");
    assert_rel_approx(approx.sy_right, exact.sy_right, 1e-4, "sy_right");
}

#[test]
fn hollow_circle_vs_polygon_with_hole() {
    let ro = 5.0;
    let ri = 3.0;
    let exact = hollow_circle(ro, ri).unwrap();
    let outer = regular_ngon(ro, 512, true);
    let hole_cw = regular_ngon(ri, 512, false);
    let hole_ccw = regular_ngon(ri, 512, true);

    let with_cw_hole = from_polygon(&outer, &[hole_cw]).unwrap();
    let with_ccw_hole = from_polygon(&outer, &[hole_ccw]).unwrap();

    assert_rel_approx(with_cw_hole.area, exact.area, 1e-3, "area");
    assert_rel_approx(with_cw_hole.ixx, exact.ixx, 1e-3, "ixx");
    assert_rel_approx(with_cw_hole.iyy, exact.iyy, 1e-3, "iyy");
    assert_rel_approx(with_cw_hole.j_approx, exact.j_approx, 1e-3, "j_approx");
    assert_rel_approx(with_cw_hole.sx_top, exact.sx_top, 1e-3, "sx_top");
    assert_rel_approx(with_cw_hole.sy_left, exact.sy_left, 1e-3, "sy_left");
    assert_sections_close(&with_cw_hole, &with_ccw_hole, 1e-11, "hole_winding");
}

#[test]
fn circle_and_hollow_circle_exact_torsion_and_radii() {
    let r = 2.5;
    let c = circle(r).unwrap();
    assert_approx(c.j_approx, 0.5 * PI * r.powi(4), 1e-12, "circle.j_approx");
    assert_approx(c.rx, 0.5 * r, 1e-14, "circle.rx");
    assert_approx(c.ry, 0.5 * r, 1e-14, "circle.ry");
    assert_approx(c.sx_top, 0.25 * PI * r.powi(3), 1e-13, "circle.sx_top");
    assert_approx(c.theta_rad, 0.0, 1e-14, "circle.theta_rad");

    let ro = 4.0;
    let ri = 2.0;
    let hc = hollow_circle(ro, ri).unwrap();
    assert_approx(
        hc.j_approx,
        0.5 * PI * (ro.powi(4) - ri.powi(4)),
        1e-11,
        "hollow.j_approx",
    );
    assert_approx(hc.ixx + hc.iyy, hc.j_approx, 1e-11, "hollow.polar");
    assert_approx(hc.theta_rad, 0.0, 1e-14, "hollow.theta_rad");
}

#[test]
fn i_beam_golden_values_and_polygon_match() {
    // Symmetric wide-flange-like section: b=200, h=300, tf=15, tw=10
    let (b, h, tf, tw): (f64, f64, f64, f64) = (200.0, 300.0, 15.0, 10.0);
    let hw = h - 2.0 * tf; // 270
    let expected_area = 2.0 * b * tf + hw * tw; // 6000 + 2700 = 8700
    let expected_ixx = (b * h.powi(3) - (b - tw) * hw.powi(3)) / 12.0;
    let expected_iyy = (2.0 * tf * b.powi(3) + hw * tw.powi(3)) / 12.0;
    let expected_j = (2.0 * b * tf.powi(3) + hw * tw.powi(3)) / 3.0;

    let s = i_beam(b, h, tf, tw).unwrap();
    assert_approx(s.area, expected_area, 1e-10, "area");
    assert_approx(s.cx, 0.0, 1e-12, "cx");
    assert_approx(s.cy, 0.0, 1e-12, "cy");
    assert_approx(s.ixx, expected_ixx, 1e-6, "ixx");
    assert_approx(s.iyy, expected_iyy, 1e-6, "iyy");
    assert_approx(s.ixy, 0.0, 1e-12, "ixy");
    assert_approx(s.j_approx, expected_j, 1e-8, "j_approx");
    assert_approx(s.sx_top, expected_ixx / (0.5 * h), 1e-8, "sx_top");
    assert_approx(s.sx_bot, s.sx_top, 1e-10, "sx_bot");
    assert_approx(s.sy_left, expected_iyy / (0.5 * b), 1e-8, "sy_left");
    assert_approx(s.sy_right, s.sy_left, 1e-10, "sy_right");

    let poly = [
        [-0.5 * b, -0.5 * h],
        [0.5 * b, -0.5 * h],
        [0.5 * b, -0.5 * h + tf],
        [0.5 * tw, -0.5 * h + tf],
        [0.5 * tw, 0.5 * h - tf],
        [0.5 * b, 0.5 * h - tf],
        [0.5 * b, 0.5 * h],
        [-0.5 * b, 0.5 * h],
        [-0.5 * b, 0.5 * h - tf],
        [-0.5 * tw, 0.5 * h - tf],
        [-0.5 * tw, -0.5 * h + tf],
        [-0.5 * b, -0.5 * h + tf],
    ];
    let from_poly = from_polygon(&poly, &[]).unwrap();
    assert_sections_close(&from_poly, &s, 1e-6, "i_beam_poly");
}

#[test]
fn channel_centroid_offset_and_polygon_match() {
    let (b, h, tf, tw): (f64, f64, f64, f64) = (80.0, 200.0, 12.0, 8.0);
    let hw = h - 2.0 * tf; // 176
    let expected_area = 2.0 * b * tf + hw * tw;
    let expected_cx = (b * b * tf + 0.5 * hw * tw * tw) / expected_area;
    let expected_ixx = (b * h.powi(3) - (b - tw) * hw.powi(3)) / 12.0;
    let expected_j = (2.0 * b * tf.powi(3) + hw * tw.powi(3)) / 3.0;

    let s = channel(b, h, tf, tw).unwrap();
    assert_approx(s.area, expected_area, 1e-10, "area");
    assert_approx(s.cx, expected_cx, 1e-12, "cx");
    assert!(s.cx > 0.0 && s.cx < 0.5 * b, "cx shifted toward web");
    assert_approx(s.cy, 0.0, 1e-12, "cy");
    assert_approx(s.ixx, expected_ixx, 1e-6, "ixx");
    assert_approx(s.ixy, 0.0, 1e-12, "ixy");
    assert_approx(s.j_approx, expected_j, 1e-8, "j_approx");
    assert!(s.sy_left > s.sy_right, "web side is closer to centroid");

    let poly = [
        [0.0, -0.5 * h],
        [b, -0.5 * h],
        [b, -0.5 * h + tf],
        [tw, -0.5 * h + tf],
        [tw, 0.5 * h - tf],
        [b, 0.5 * h - tf],
        [b, 0.5 * h],
        [0.0, 0.5 * h],
    ];
    let from_poly = from_polygon(&poly, &[]).unwrap();
    assert_sections_close(&from_poly, &s, 1e-6, "channel_poly");
}

#[test]
fn angle_section_has_nonzero_ixy_and_principal_angle() {
    let (b, h, t): (f64, f64, f64) = (100.0, 150.0, 10.0);
    let s = angle(b, h, t).unwrap();
    let expected_j = (b + h - t) * t.powi(3) / 3.0;

    assert!(s.ixy < 0.0, "expected negative Ixy, got {}", s.ixy);
    assert!(
        s.theta_rad.abs() > 1e-3,
        "expected nonzero principal angle, got {}",
        s.theta_rad
    );
    assert!(s.i1 > s.ixx && s.i2 < s.iyy);
    assert_approx(s.j_approx, expected_j, 1e-8, "j_approx");

    let poly = [[0.0, 0.0], [b, 0.0], [b, t], [t, t], [t, h], [0.0, h]];
    let from_poly = from_polygon(&poly, &[]).unwrap();
    assert_sections_close(&from_poly, &s, 1e-6, "angle_poly");
}

#[test]
fn equal_leg_angle_principal_angle_is_45_deg() {
    let s = angle(100.0, 100.0, 10.0).unwrap();
    assert_approx(s.ixx, s.iyy, 1e-8, "ixx == iyy");
    assert!(s.ixy < 0.0);
    assert_approx(s.theta_rad, PI / 4.0, 1e-12, "theta_rad");
}

#[test]
fn symmetric_shapes_have_zero_ixy() {
    assert_approx(rect(3.0, 7.0).unwrap().ixy, 0.0, 1e-15, "rect");
    assert_approx(circle(4.0).unwrap().ixy, 0.0, 1e-15, "circle");
    assert_approx(hollow_circle(4.0, 2.0).unwrap().ixy, 0.0, 1e-15, "hollow");
    assert_approx(
        i_beam(100.0, 200.0, 10.0, 6.0).unwrap().ixy,
        0.0,
        1e-15,
        "i",
    );
    assert_approx(
        channel(60.0, 120.0, 8.0, 5.0).unwrap().ixy,
        0.0,
        1e-15,
        "channel",
    );

    let diamond = [[0.0, -3.0], [2.0, 0.0], [0.0, 3.0], [-2.0, 0.0]];
    assert_approx(
        from_polygon(&diamond, &[]).unwrap().ixy,
        0.0,
        1e-14,
        "diamond",
    );
}

#[test]
fn rotating_polygon_by_30_deg_preserves_principal_moments() {
    let base_poly = [
        [0.0, 0.0],
        [5.0, 0.0],
        [5.0, 1.0],
        [1.0, 1.0],
        [1.0, 3.0],
        [0.0, 3.0],
    ];
    let rot_angle = 30.0_f64.to_radians();
    let rotated_poly = rotate_poly(&base_poly, rot_angle);

    let base = from_polygon(&base_poly, &[]).unwrap();
    let rot = from_polygon(&rotated_poly, &[]).unwrap();

    assert_approx(rot.area, base.area, 1e-12, "area");
    assert_approx(rot.i1, base.i1, 1e-12, "i1");
    assert_approx(rot.i2, base.i2, 1e-12, "i2");
    assert_approx(rot.ixx + rot.iyy, base.ixx + base.iyy, 1e-12, "trace");
    assert_approx(rot.j_approx, base.j_approx, 1e-12, "j_approx");

    // Principal axis angle shifts by +30° modulo π.
    let diff = (rot.theta_rad - base.theta_rad - rot_angle).rem_euclid(PI);
    let wrapped = diff.min(PI - diff);
    assert_approx(wrapped, 0.0, 1e-12, "principal_axis_shift");
}

#[test]
fn cw_input_equals_ccw_input() {
    let ccw = [
        [0.0, 0.0],
        [6.0, 0.0],
        [6.0, 1.5],
        [1.5, 1.5],
        [1.5, 4.0],
        [0.0, 4.0],
    ];
    let mut cw = ccw;
    cw.reverse();

    let s_ccw = from_polygon(&ccw, &[]).unwrap();
    let s_cw = from_polygon(&cw, &[]).unwrap();
    assert_sections_close(&s_cw, &s_ccw, 1e-12, "cw_vs_ccw");
}

#[test]
fn start_index_rotation_invariance() {
    let base = [
        [0.0, 0.0],
        [5.0, 0.0],
        [5.0, 1.2],
        [2.0, 1.2],
        [2.0, 4.0],
        [0.0, 4.0],
    ];
    let expected = from_polygon(&base, &[]).unwrap();

    for shift in 1..base.len() {
        let mut rotated = base;
        rotated.rotate_left(shift);
        let actual = from_polygon(&rotated, &[]).unwrap();
        assert_sections_close(&actual, &expected, 1e-12, &format!("shift_{shift}"));
    }
}

#[test]
fn closed_ring_matches_open_ring() {
    let open = [[0.0, 0.0], [2.0, 0.0], [2.0, 4.0], [0.0, 4.0]];
    let closed = [[0.0, 0.0], [2.0, 0.0], [2.0, 4.0], [0.0, 4.0], [0.0, 0.0]];

    let s_open = from_polygon(&open, &[]).unwrap();
    let s_closed = from_polygon(&closed, &[]).unwrap();
    assert_sections_close(&s_closed, &s_open, 1e-14, "closed_vs_open");
}

#[test]
fn collinear_points_return_zero_area() {
    let line3 = [[0.0, 0.0], [1.0, 0.0], [2.0, 0.0]];
    assert_eq!(from_polygon(&line3, &[]), Err(SectionError::ZeroArea));

    let line4 = [[0.0, 0.0], [1.0, 0.0], [2.0, 0.0], [3.0, 0.0]];
    assert_eq!(from_polygon(&line4, &[]), Err(SectionError::ZeroArea));

    let rotated_line = rotate_poly(&line3, 37.0_f64.to_radians());
    assert_eq!(
        from_polygon(&rotated_line, &[]),
        Err(SectionError::ZeroArea)
    );
}

#[test]
fn bowtie_and_self_intersecting_polygons_rejected() {
    let bowtie = [[0.0, 0.0], [2.0, 2.0], [2.0, 0.0], [0.0, 2.0]];
    assert_eq!(
        from_polygon(&bowtie, &[]),
        Err(SectionError::SelfIntersecting)
    );

    let bowtie_closed = [[0.0, 0.0], [2.0, 2.0], [2.0, 0.0], [0.0, 2.0], [0.0, 0.0]];
    assert_eq!(
        from_polygon(&bowtie_closed, &[]),
        Err(SectionError::SelfIntersecting)
    );

    // Adjacent fold-back spike.
    let spike = [
        [0.0, 0.0],
        [2.0, 0.0],
        [1.0, 0.0],
        [2.0, 0.0],
        [2.0, 2.0],
        [0.0, 2.0],
    ];
    assert_eq!(
        from_polygon(&spike, &[]),
        Err(SectionError::SelfIntersecting)
    );

    // Self-intersecting hole inside a valid outer rectangle.
    let outer = [[-5.0, -5.0], [5.0, -5.0], [5.0, 5.0], [-5.0, 5.0]];
    let bad_hole = vec![[-1.0, -1.0], [1.0, 1.0], [1.0, -1.0], [-1.0, 1.0]];
    assert_eq!(
        from_polygon(&outer, &[bad_hole]),
        Err(SectionError::SelfIntersecting)
    );
}

#[test]
fn crossing_and_outside_holes_rejected() {
    let outer = [[-2.0, -2.0], [2.0, -2.0], [2.0, 2.0], [-2.0, 2.0]];
    let crossing_hole = vec![[1.0, -1.0], [3.0, -1.0], [3.0, 1.0], [1.0, 1.0]];
    assert_eq!(
        from_polygon(&outer, &[crossing_hole]),
        Err(SectionError::SelfIntersecting)
    );

    let outside_hole = vec![[4.0, -1.0], [5.0, -1.0], [5.0, 1.0], [4.0, 1.0]];
    assert_eq!(
        from_polygon(&outer, &[outside_hole]),
        Err(SectionError::InvalidDimension)
    );
}

#[test]
fn too_few_vertices_rejected() {
    assert_eq!(from_polygon(&[], &[]), Err(SectionError::TooFewVertices));
    assert_eq!(
        from_polygon(&[[0.0, 0.0]], &[]),
        Err(SectionError::TooFewVertices)
    );
    assert_eq!(
        from_polygon(&[[0.0, 0.0], [1.0, 0.0]], &[]),
        Err(SectionError::TooFewVertices)
    );

    let outer = [[-2.0, -2.0], [2.0, -2.0], [2.0, 2.0], [-2.0, 2.0]];
    assert_eq!(
        from_polygon(&outer, &[vec![[0.0, 0.0], [1.0, 0.0]]]),
        Err(SectionError::TooFewVertices)
    );
}

#[test]
fn non_finite_inputs_rejected() {
    let nan_poly = [[0.0, 0.0], [f64::NAN, 0.0], [1.0, 1.0]];
    assert_eq!(from_polygon(&nan_poly, &[]), Err(SectionError::NonFinite));

    let inf_poly = [[0.0, 0.0], [f64::INFINITY, 0.0], [1.0, 1.0]];
    assert_eq!(from_polygon(&inf_poly, &[]), Err(SectionError::NonFinite));

    let outer = [[-2.0, -2.0], [2.0, -2.0], [2.0, 2.0], [-2.0, 2.0]];
    let nan_hole = vec![[0.0, 0.0], [f64::NAN, 0.0], [0.5, 0.5]];
    assert_eq!(
        from_polygon(&outer, &[nan_hole]),
        Err(SectionError::NonFinite)
    );

    assert_eq!(rect(f64::NAN, 1.0), Err(SectionError::NonFinite));
    assert_eq!(rect(1.0, f64::INFINITY), Err(SectionError::NonFinite));
    assert_eq!(circle(f64::NEG_INFINITY), Err(SectionError::NonFinite));
    assert_eq!(hollow_circle(f64::NAN, 1.0), Err(SectionError::NonFinite));
    assert_eq!(
        i_beam(10.0, f64::NAN, 1.0, 1.0),
        Err(SectionError::NonFinite)
    );
    assert_eq!(
        channel(10.0, 20.0, f64::INFINITY, 1.0),
        Err(SectionError::NonFinite)
    );
    assert_eq!(angle(10.0, 10.0, f64::NAN), Err(SectionError::NonFinite));
}

#[test]
fn non_positive_and_invalid_dimensions_rejected() {
    assert_eq!(rect(0.0, 4.0), Err(SectionError::InvalidDimension));
    assert_eq!(rect(2.0, -1.0), Err(SectionError::InvalidDimension));
    assert_eq!(circle(0.0), Err(SectionError::InvalidDimension));
    assert_eq!(circle(-2.0), Err(SectionError::InvalidDimension));
    assert_eq!(hollow_circle(0.0, 0.0), Err(SectionError::InvalidDimension));
    assert_eq!(hollow_circle(2.0, 0.0), Err(SectionError::InvalidDimension));
    assert_eq!(hollow_circle(2.0, 2.0), Err(SectionError::InvalidDimension));
    assert_eq!(hollow_circle(2.0, 3.0), Err(SectionError::InvalidDimension));
    assert_eq!(
        i_beam(10.0, 20.0, 0.0, 2.0),
        Err(SectionError::InvalidDimension)
    );
    assert_eq!(
        i_beam(10.0, 20.0, 10.0, 2.0),
        Err(SectionError::InvalidDimension)
    );
    assert_eq!(
        i_beam(10.0, 20.0, 2.0, 10.0),
        Err(SectionError::InvalidDimension)
    );
    assert_eq!(
        channel(10.0, 20.0, 10.0, 2.0),
        Err(SectionError::InvalidDimension)
    );
    assert_eq!(
        channel(10.0, 20.0, 2.0, -1.0),
        Err(SectionError::InvalidDimension)
    );
    assert_eq!(angle(10.0, 10.0, 0.0), Err(SectionError::InvalidDimension));
    assert_eq!(angle(10.0, 10.0, 10.0), Err(SectionError::InvalidDimension));
    assert_eq!(angle(10.0, 20.0, 12.0), Err(SectionError::InvalidDimension));
}

#[test]
fn trace_invariant_holds_across_all_shapes() {
    let sections = [
        rect(2.0, 4.0).unwrap(),
        circle(3.0).unwrap(),
        hollow_circle(5.0, 2.5).unwrap(),
        i_beam(120.0, 240.0, 14.0, 9.0).unwrap(),
        channel(75.0, 150.0, 10.0, 7.0).unwrap(),
        angle(80.0, 120.0, 8.0).unwrap(),
        from_polygon(
            &rotate_poly(
                &[
                    [0.0, 0.0],
                    [5.0, 0.0],
                    [5.0, 1.0],
                    [1.0, 1.0],
                    [1.0, 4.0],
                    [0.0, 4.0],
                ],
                0.7,
            ),
            &[],
        )
        .unwrap(),
        from_polygon(
            &[[-4.0, -4.0], [4.0, -4.0], [4.0, 4.0], [-4.0, 4.0]],
            &[vec![[-1.0, -2.0], [2.0, -2.0], [2.0, 1.0], [-1.0, 1.0]]],
        )
        .unwrap(),
    ];

    for (idx, s) in sections.iter().enumerate() {
        assert!(s.i1 >= s.i2, "shape {idx}: i1 ({}) < i2 ({})", s.i1, s.i2);
        let trace_principal = s.i1 + s.i2;
        let trace_cartesian = s.ixx + s.iyy;
        assert_rel_approx(
            trace_principal,
            trace_cartesian,
            1e-13,
            &format!("shape_{idx}_trace"),
        );
    }
}

#[test]
fn section_error_display_and_error_trait() {
    let errors = [
        SectionError::TooFewVertices,
        SectionError::ZeroArea,
        SectionError::SelfIntersecting,
        SectionError::NonFinite,
        SectionError::InvalidDimension,
    ];
    for err in errors {
        let msg = format!("{err}");
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
}
