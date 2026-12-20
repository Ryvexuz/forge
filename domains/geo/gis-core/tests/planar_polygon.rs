//! Integration tests for `gis_core::planar_polygon`.

use gis_core::planar_polygon::{
    Orientation, PointLocation, PolygonError, centroid, locate, orientation, perimeter,
    signed_area, winding_number,
};

const UNIT_SQUARE_CCW: [[f64; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
const UNIT_SQUARE_CW: [[f64; 2]; 4] = [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]];
const L_SHAPE_CCW: [[f64; 2]; 6] = [
    [0.0, 0.0],
    [2.0, 0.0],
    [2.0, 1.0],
    [1.0, 1.0],
    [1.0, 2.0],
    [0.0, 2.0],
];
const FIGURE_EIGHT: [[f64; 2]; 4] = [[0.0, 0.0], [2.0, 2.0], [2.0, 0.0], [0.0, 2.0]];

fn assert_approx(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: expected {expected}, got {actual} (diff = {})",
        (actual - expected).abs()
    );
}

fn assert_rel_approx(actual: f64, expected: f64, rel_tol: f64, label: &str) {
    let scale = expected.abs().max(1.0);
    assert!(
        (actual - expected).abs() <= rel_tol * scale,
        "{label}: expected {expected}, got {actual} (rel diff = {})",
        (actual - expected).abs() / scale
    );
}

#[test]
fn unit_square_area_perimeter_centroid() {
    let area = signed_area(&UNIT_SQUARE_CCW).unwrap();
    let perim = perimeter(&UNIT_SQUARE_CCW).unwrap();
    let c = centroid(&UNIT_SQUARE_CCW).unwrap();
    let orient = orientation(&UNIT_SQUARE_CCW).unwrap();

    assert_approx(area, 1.0, 1e-15, "area");
    assert_approx(perim, 4.0, 1e-15, "perimeter");
    assert_approx(c[0], 0.5, 1e-15, "centroid.x");
    assert_approx(c[1], 0.5, 1e-15, "centroid.y");
    assert_eq!(orient, Orientation::CounterClockwise);
}

#[test]
fn clockwise_square_negative_area_and_orientation() {
    let area = signed_area(&UNIT_SQUARE_CW).unwrap();
    let perim = perimeter(&UNIT_SQUARE_CW).unwrap();
    let c = centroid(&UNIT_SQUARE_CW).unwrap();
    let orient = orientation(&UNIT_SQUARE_CW).unwrap();

    assert_approx(area, -1.0, 1e-15, "cw area");
    assert_approx(perim, 4.0, 1e-15, "cw perimeter");
    assert_approx(c[0], 0.5, 1e-15, "cw centroid.x");
    assert_approx(c[1], 0.5, 1e-15, "cw centroid.y");
    assert_eq!(orient, Orientation::Clockwise);
}

#[test]
fn triangle_area_perimeter_centroid_orientation() {
    let tri = [[0.0, 0.0], [3.0, 0.0], [0.0, 4.0]];

    assert_approx(signed_area(&tri).unwrap(), 6.0, 1e-15, "tri area");
    assert_approx(perimeter(&tri).unwrap(), 12.0, 1e-15, "tri perimeter");
    let c = centroid(&tri).unwrap();
    assert_approx(c[0], 1.0, 1e-15, "tri centroid.x");
    assert_approx(c[1], 4.0 / 3.0, 1e-15, "tri centroid.y");
    assert_eq!(orientation(&tri).unwrap(), Orientation::CounterClockwise);
}

#[test]
fn l_shape_concave_centroid_and_area() {
    // Decomposes into three 1x1 squares centered at (0.5, 0.5), (1.5, 0.5), (0.5, 1.5).
    let area = signed_area(&L_SHAPE_CCW).unwrap();
    let perim = perimeter(&L_SHAPE_CCW).unwrap();
    let c = centroid(&L_SHAPE_CCW).unwrap();

    assert_approx(area, 3.0, 1e-15, "l-shape area");
    assert_approx(perim, 8.0, 1e-15, "l-shape perimeter");
    assert_approx(c[0], 5.0 / 6.0, 1e-15, "l-shape centroid.x");
    assert_approx(c[1], 5.0 / 6.0, 1e-15, "l-shape centroid.y");
    assert_eq!(
        orientation(&L_SHAPE_CCW).unwrap(),
        Orientation::CounterClockwise
    );
}

#[test]
fn closing_vertex_duplication_matches_open_ring() {
    let mut closed = L_SHAPE_CCW.to_vec();
    closed.push(L_SHAPE_CCW[0]);

    assert_eq!(
        signed_area(&closed).unwrap(),
        signed_area(&L_SHAPE_CCW).unwrap()
    );
    assert_eq!(
        orientation(&closed).unwrap(),
        orientation(&L_SHAPE_CCW).unwrap()
    );
    assert_eq!(centroid(&closed).unwrap(), centroid(&L_SHAPE_CCW).unwrap());
    assert_eq!(
        perimeter(&closed).unwrap(),
        perimeter(&L_SHAPE_CCW).unwrap()
    );

    for p in [[0.5, 0.5], [1.5, 1.5], [1.0, 1.0], [0.0, 0.0], [3.0, 3.0]] {
        assert_eq!(
            winding_number(&closed, p).unwrap(),
            winding_number(&L_SHAPE_CCW, p).unwrap()
        );
        assert_eq!(
            locate(&closed, p, 1e-12).unwrap(),
            locate(&L_SHAPE_CCW, p, 1e-12).unwrap()
        );
    }
}

#[test]
fn multiple_trailing_closing_vertices_ignored() {
    let mut closed = UNIT_SQUARE_CCW.to_vec();
    closed.push(UNIT_SQUARE_CCW[0]);
    closed.push(UNIT_SQUARE_CCW[0]);

    assert_approx(signed_area(&closed).unwrap(), 1.0, 1e-15, "area");
    assert_approx(perimeter(&closed).unwrap(), 4.0, 1e-15, "perimeter");
    assert_eq!(centroid(&closed).unwrap(), [0.5, 0.5]);
}

#[test]
fn vertex_rotation_invariance() {
    let poly = [
        [0.0, 0.0],
        [4.2, -1.1],
        [6.5, 2.3],
        [3.1, 2.0],
        [2.7, 5.4],
        [-1.3, 3.8],
        [-0.8, 1.2],
    ];
    let base_area = signed_area(&poly).unwrap();
    let base_perim = perimeter(&poly).unwrap();
    let base_c = centroid(&poly).unwrap();
    let base_orient = orientation(&poly).unwrap();
    let probes = [[1.0, 1.0], [3.0, 4.0], [5.0, 5.0], [-2.0, 0.0], [2.5, 1.5]];
    let base_wns: Vec<i32> = probes
        .iter()
        .map(|&p| winding_number(&poly, p).unwrap())
        .collect();

    for shift in 1..poly.len() {
        let mut rotated = poly.to_vec();
        rotated.rotate_left(shift);

        assert_rel_approx(
            signed_area(&rotated).unwrap(),
            base_area,
            1e-12,
            "rotated area",
        );
        assert_rel_approx(
            perimeter(&rotated).unwrap(),
            base_perim,
            1e-12,
            "rotated perimeter",
        );
        let c = centroid(&rotated).unwrap();
        assert_rel_approx(c[0], base_c[0], 1e-12, "rotated centroid.x");
        assert_rel_approx(c[1], base_c[1], 1e-12, "rotated centroid.y");
        assert_eq!(orientation(&rotated).unwrap(), base_orient);

        for (p, &expected_wn) in probes.iter().zip(base_wns.iter()) {
            assert_eq!(winding_number(&rotated, *p).unwrap(), expected_wn);
        }
    }
}

#[test]
fn translation_by_1e6_stability() {
    let tx = 1.0e6;
    let ty = -2.5e6;
    let shifted: Vec<[f64; 2]> = L_SHAPE_CCW.iter().map(|&[x, y]| [x + tx, y + ty]).collect();

    assert_rel_approx(
        signed_area(&shifted).unwrap(),
        signed_area(&L_SHAPE_CCW).unwrap(),
        1e-12,
        "translated area",
    );
    assert_rel_approx(
        perimeter(&shifted).unwrap(),
        perimeter(&L_SHAPE_CCW).unwrap(),
        1e-12,
        "translated perimeter",
    );

    let c0 = centroid(&L_SHAPE_CCW).unwrap();
    let c1 = centroid(&shifted).unwrap();
    assert_approx(c1[0] - tx, c0[0], 1e-9, "translated centroid.x");
    assert_approx(c1[1] - ty, c0[1], 1e-9, "translated centroid.y");

    assert_eq!(
        winding_number(&shifted, [0.5 + tx, 0.5 + ty]).unwrap(),
        winding_number(&L_SHAPE_CCW, [0.5, 0.5]).unwrap()
    );
    assert_eq!(
        locate(&shifted, [0.5 + tx, 0.5 + ty], 1e-9).unwrap(),
        PointLocation::Inside
    );
    assert_eq!(
        locate(&shifted, [1.5 + tx, 1.5 + ty], 1e-9).unwrap(),
        PointLocation::Outside
    );
    assert_eq!(
        locate(&shifted, [1.0 + tx, 1.5 + ty], 1e-9).unwrap(),
        PointLocation::OnBoundary
    );
}

#[test]
fn locate_point_inside_outside_ccw_and_cw() {
    assert_eq!(
        locate(&UNIT_SQUARE_CCW, [0.5, 0.5], 0.0).unwrap(),
        PointLocation::Inside
    );
    assert_eq!(
        locate(&UNIT_SQUARE_CCW, [1.5, 0.5], 0.0).unwrap(),
        PointLocation::Outside
    );
    assert_eq!(
        locate(&UNIT_SQUARE_CCW, [-0.5, 0.5], 0.0).unwrap(),
        PointLocation::Outside
    );
    assert_eq!(
        locate(&UNIT_SQUARE_CW, [0.5, 0.5], 0.0).unwrap(),
        PointLocation::Inside
    );
    assert_eq!(
        locate(&UNIT_SQUARE_CW, [0.5, -0.5], 0.0).unwrap(),
        PointLocation::Outside
    );
    assert_eq!(winding_number(&UNIT_SQUARE_CCW, [0.5, 0.5]).unwrap(), 1);
    assert_eq!(winding_number(&UNIT_SQUARE_CW, [0.5, 0.5]).unwrap(), -1);
}

#[test]
fn locate_point_on_edge_including_closing_edge() {
    // Bottom edge, right edge, top edge, and implicit closing left edge.
    for p in [[0.5, 0.0], [1.0, 0.25], [0.75, 1.0], [0.0, 0.5]] {
        assert_eq!(
            locate(&UNIT_SQUARE_CCW, p, 0.0).unwrap(),
            PointLocation::OnBoundary,
            "expected OnBoundary for {p:?}"
        );
    }
    // Midpoint of diagonal edge.
    let tri = [[0.0, 0.0], [2.0, 0.0], [0.0, 2.0]];
    assert_eq!(
        locate(&tri, [1.0, 1.0], 0.0).unwrap(),
        PointLocation::OnBoundary
    );
}

#[test]
fn locate_point_on_vertex() {
    for &v in &UNIT_SQUARE_CCW {
        assert_eq!(
            locate(&UNIT_SQUARE_CCW, v, 0.0).unwrap(),
            PointLocation::OnBoundary,
            "expected OnBoundary for vertex {v:?}"
        );
    }
}

#[test]
fn locate_point_within_and_outside_tolerance() {
    assert_eq!(
        locate(&UNIT_SQUARE_CCW, [0.5, -0.01], 0.01).unwrap(),
        PointLocation::OnBoundary
    );
    assert_eq!(
        locate(&UNIT_SQUARE_CCW, [0.5, -0.01], 0.005).unwrap(),
        PointLocation::Outside
    );
    assert_eq!(
        locate(&UNIT_SQUARE_CCW, [0.5, 0.01], 0.01).unwrap(),
        PointLocation::OnBoundary
    );
    assert_eq!(
        locate(&UNIT_SQUARE_CCW, [0.5, 0.01], 0.005).unwrap(),
        PointLocation::Inside
    );
}

#[test]
fn concave_notch_outside_point() {
    // Upper-right quadrant (1, 1) x (2, 2) is outside the L-shape even though
    // it lies inside its axis-aligned bounding box.
    assert_eq!(winding_number(&L_SHAPE_CCW, [1.5, 1.5]).unwrap(), 0);
    assert_eq!(
        locate(&L_SHAPE_CCW, [1.5, 1.5], 0.0).unwrap(),
        PointLocation::Outside
    );
    // Point inside the concave arms.
    assert_eq!(
        locate(&L_SHAPE_CCW, [1.5, 0.5], 0.0).unwrap(),
        PointLocation::Inside
    );
    assert_eq!(
        locate(&L_SHAPE_CCW, [0.5, 1.5], 0.0).unwrap(),
        PointLocation::Inside
    );
    // Reflex corner vertex itself.
    assert_eq!(
        locate(&L_SHAPE_CCW, [1.0, 1.0], 0.0).unwrap(),
        PointLocation::OnBoundary
    );
}

#[test]
fn figure_eight_winding_zero_and_plus_minus_one() {
    assert_eq!(winding_number(&FIGURE_EIGHT, [0.5, 1.0]).unwrap(), 1);
    assert_eq!(winding_number(&FIGURE_EIGHT, [1.5, 1.0]).unwrap(), -1);
    assert_eq!(winding_number(&FIGURE_EIGHT, [1.0, 0.2]).unwrap(), 0);
    assert_eq!(winding_number(&FIGURE_EIGHT, [1.0, 1.8]).unwrap(), 0);
    assert_eq!(winding_number(&FIGURE_EIGHT, [3.0, 1.0]).unwrap(), 0);

    // Nonzero winding classifies both lobes as Inside.
    assert_eq!(
        locate(&FIGURE_EIGHT, [0.5, 1.0], 0.0).unwrap(),
        PointLocation::Inside
    );
    assert_eq!(
        locate(&FIGURE_EIGHT, [1.5, 1.0], 0.0).unwrap(),
        PointLocation::Inside
    );
    assert_eq!(
        locate(&FIGURE_EIGHT, [1.0, 0.2], 0.0).unwrap(),
        PointLocation::Outside
    );
}

#[test]
fn doubly_wound_square_nonzero_winding_rule() {
    let double_ccw = [
        [0.0, 0.0],
        [1.0, 0.0],
        [1.0, 1.0],
        [0.0, 1.0],
        [0.0, 0.0],
        [1.0, 0.0],
        [1.0, 1.0],
        [0.0, 1.0],
    ];
    assert_approx(signed_area(&double_ccw).unwrap(), 2.0, 1e-15, "area");
    assert_eq!(winding_number(&double_ccw, [0.5, 0.5]).unwrap(), 2);
    // Even-odd would call winding 2 outside; nonzero winding calls it Inside.
    assert_eq!(
        locate(&double_ccw, [0.5, 0.5], 0.0).unwrap(),
        PointLocation::Inside
    );
    assert_eq!(
        locate(&double_ccw, [2.0, 0.5], 0.0).unwrap(),
        PointLocation::Outside
    );
}

#[test]
fn reversed_polygon_negates_area_and_winding() {
    let polygons: [&[[f64; 2]]; 3] = [&UNIT_SQUARE_CCW, &L_SHAPE_CCW, &FIGURE_EIGHT];
    let probes = [[0.5, 0.5], [1.5, 0.5], [0.5, 1.0], [1.5, 1.0], [3.0, 3.0]];

    for poly in polygons {
        let mut rev = poly.to_vec();
        rev.reverse();

        assert_rel_approx(
            signed_area(&rev).unwrap(),
            -signed_area(poly).unwrap(),
            1e-12,
            "reversed area",
        );
        assert_rel_approx(
            perimeter(&rev).unwrap(),
            perimeter(poly).unwrap(),
            1e-12,
            "reversed perimeter",
        );

        for &p in &probes {
            assert_eq!(
                winding_number(&rev, p).unwrap(),
                -winding_number(poly, p).unwrap(),
                "winding negation failed for {p:?}"
            );
        }
    }
}

#[test]
fn centroid_of_convex_polygons_is_inside() {
    let triangle = [[0.0, 0.0], [5.0, 1.0], [2.0, 4.0]];
    let irregular_hex = [
        [0.0, 0.0],
        [3.0, 0.2],
        [4.5, 2.0],
        [3.2, 4.1],
        [0.5, 4.3],
        [-1.0, 2.1],
    ];
    let pentagon: Vec<[f64; 2]> = (0..5)
        .map(|k| {
            let a = std::f64::consts::TAU * (k as f64) / 5.0;
            [a.cos(), a.sin()]
        })
        .collect();
    let heptadecagon: Vec<[f64; 2]> = (0..17)
        .map(|k| {
            let a = std::f64::consts::TAU * (k as f64) / 17.0;
            [10.0 * a.cos() - 3.0, 6.0 * a.sin() + 7.0]
        })
        .collect();

    for poly in [
        UNIT_SQUARE_CCW.as_slice(),
        triangle.as_slice(),
        irregular_hex.as_slice(),
        pentagon.as_slice(),
        heptadecagon.as_slice(),
    ] {
        let c = centroid(poly).unwrap();
        assert_eq!(locate(poly, c, 0.0).unwrap(), PointLocation::Inside);
    }
}

#[test]
fn error_too_few_vertices() {
    let cases: [&[[f64; 2]]; 7] = [
        &[],
        &[[0.0, 0.0]],
        &[[0.0, 0.0], [1.0, 0.0]],
        &[[0.0, 0.0], [1.0, 0.0], [0.0, 0.0]],
        &[[0.0, 0.0], [0.0, 0.0], [0.0, 0.0]],
        &[[0.0, 0.0], [1.0, 0.0], [0.0, 0.0], [1.0, 0.0]],
        &[[1.0, 2.0], [1.0, 2.0], [3.0, 4.0], [3.0, 4.0], [1.0, 2.0]],
    ];
    for case in cases {
        assert_eq!(signed_area(case), Err(PolygonError::TooFewVertices));
        assert_eq!(orientation(case), Err(PolygonError::TooFewVertices));
        assert_eq!(centroid(case), Err(PolygonError::TooFewVertices));
        assert_eq!(perimeter(case), Err(PolygonError::TooFewVertices));
        assert_eq!(
            winding_number(case, [0.0, 0.0]),
            Err(PolygonError::TooFewVertices)
        );
        assert_eq!(
            locate(case, [0.0, 0.0], 0.0),
            Err(PolygonError::TooFewVertices)
        );
    }
}

#[test]
fn error_non_finite_polygon_vertices_report_exact_index() {
    let bad_values = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
    for bad in bad_values {
        for index in 0..4 {
            let mut poly_x = UNIT_SQUARE_CCW;
            poly_x[index][0] = bad;
            assert_eq!(signed_area(&poly_x), Err(PolygonError::NonFinite { index }));
            assert_eq!(orientation(&poly_x), Err(PolygonError::NonFinite { index }));
            assert_eq!(centroid(&poly_x), Err(PolygonError::NonFinite { index }));
            assert_eq!(perimeter(&poly_x), Err(PolygonError::NonFinite { index }));
            assert_eq!(
                winding_number(&poly_x, [0.5, 0.5]),
                Err(PolygonError::NonFinite { index })
            );
            assert_eq!(
                locate(&poly_x, [0.5, 0.5], 0.0),
                Err(PolygonError::NonFinite { index })
            );

            let mut poly_y = UNIT_SQUARE_CCW;
            poly_y[index][1] = bad;
            assert_eq!(signed_area(&poly_y), Err(PolygonError::NonFinite { index }));
        }
    }
}

#[test]
fn error_non_finite_query_point_reports_usize_max() {
    let bad_points = [
        [f64::NAN, 0.5],
        [0.5, f64::NAN],
        [f64::INFINITY, 0.5],
        [0.5, f64::NEG_INFINITY],
    ];
    for p in bad_points {
        assert_eq!(
            winding_number(&UNIT_SQUARE_CCW, p),
            Err(PolygonError::NonFinite { index: usize::MAX })
        );
        assert_eq!(
            locate(&UNIT_SQUARE_CCW, p, 0.0),
            Err(PolygonError::NonFinite { index: usize::MAX })
        );
    }
}

#[test]
fn non_finite_before_too_few_vertices() {
    let poly = [[0.0, 0.0], [f64::NAN, 1.0]];
    assert_eq!(
        signed_area(&poly),
        Err(PolygonError::NonFinite { index: 1 })
    );
}

#[test]
fn error_zero_area_centroid_and_orientation() {
    let collinear_h = [[0.0, 0.0], [1.0, 0.0], [2.0, 0.0]];
    let collinear_v = [[3.0, 0.0], [3.0, 2.0], [3.0, 5.0]];
    let collinear_d = [[0.0, 0.0], [1.0, 1.0], [3.0, 3.0]];

    for poly in [collinear_h, collinear_v, collinear_d] {
        assert_eq!(signed_area(&poly).unwrap(), 0.0);
        assert_eq!(centroid(&poly), Err(PolygonError::ZeroArea));
        assert_eq!(orientation(&poly), Err(PolygonError::ZeroArea));
        assert!(perimeter(&poly).unwrap() > 0.0);
    }

    // Symmetric figure-eight has equal positive and negative lobes -> zero signed area.
    assert_eq!(signed_area(&FIGURE_EIGHT).unwrap(), 0.0);
    assert_eq!(centroid(&FIGURE_EIGHT), Err(PolygonError::ZeroArea));
    assert_eq!(orientation(&FIGURE_EIGHT), Err(PolygonError::ZeroArea));
}

#[test]
fn error_negative_and_nan_tolerance() {
    for tol in [-1e-15, -1.0, f64::NEG_INFINITY, f64::NAN] {
        assert_eq!(
            locate(&UNIT_SQUARE_CCW, [0.5, 0.5], tol),
            Err(PolygonError::NegativeTolerance),
            "expected NegativeTolerance for tol={tol}"
        );
    }
    // Zero and negative zero are valid tolerances.
    assert_eq!(
        locate(&UNIT_SQUARE_CCW, [0.5, 0.5], 0.0).unwrap(),
        PointLocation::Inside
    );
    assert_eq!(
        locate(&UNIT_SQUARE_CCW, [0.5, 0.5], -0.0).unwrap(),
        PointLocation::Inside
    );
}

#[test]
fn winding_number_horizontal_ray_through_vertex() {
    // Ray along y = 1 passes straight through vertices (0, 1) and (2, 1) of a diamond.
    let diamond = [[1.0, 0.0], [2.0, 1.0], [1.0, 2.0], [0.0, 1.0]];
    assert_eq!(winding_number(&diamond, [1.0, 1.0]).unwrap(), 1);
    assert_eq!(winding_number(&diamond, [-1.0, 1.0]).unwrap(), 0);
    assert_eq!(winding_number(&diamond, [3.0, 1.0]).unwrap(), 0);

    // Ray along y = 0 lies directly on the bottom horizontal edge of the unit square.
    assert_eq!(winding_number(&UNIT_SQUARE_CCW, [-0.5, 0.0]).unwrap(), 0);
    assert_eq!(winding_number(&UNIT_SQUARE_CCW, [1.5, 0.0]).unwrap(), 0);
}

#[test]
fn duplicate_interior_vertex_handled_cleanly() {
    let with_dup = [[0.0, 0.0], [1.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    assert_approx(signed_area(&with_dup).unwrap(), 1.0, 1e-15, "area");
    assert_approx(perimeter(&with_dup).unwrap(), 4.0, 1e-15, "perimeter");
    assert_eq!(centroid(&with_dup).unwrap(), [0.5, 0.5]);
    assert_eq!(
        locate(&with_dup, [0.5, 0.5], 0.0).unwrap(),
        PointLocation::Inside
    );
    assert_eq!(
        locate(&with_dup, [1.0, 0.0], 0.0).unwrap(),
        PointLocation::OnBoundary
    );
}

#[test]
fn extreme_scale_edge_distance_no_panic() {
    let tiny = [[0.0, 0.0], [1e-200, 0.0], [1e-200, 1e-200], [0.0, 1e-200]];
    assert_eq!(
        locate(&tiny, [0.5e-200, 0.5e-200], 0.0).unwrap(),
        PointLocation::Inside
    );
    assert_eq!(
        locate(&tiny, [0.5e-200, 0.0], 0.0).unwrap(),
        PointLocation::OnBoundary
    );

    let huge = [[0.0, 0.0], [1e150, 0.0], [1e150, 1e150], [0.0, 1e150]];
    assert_eq!(
        locate(&huge, [0.5e150, 0.5e150], 0.0).unwrap(),
        PointLocation::Inside
    );
    assert_eq!(
        locate(&huge, [2.0e150, 0.5e150], 0.0).unwrap(),
        PointLocation::Outside
    );
    assert_eq!(
        locate(&huge, [0.5e150, 0.0], 0.0).unwrap(),
        PointLocation::OnBoundary
    );
}

#[test]
fn determinism_across_repeated_calls() {
    let area0 = signed_area(&L_SHAPE_CCW).unwrap().to_bits();
    let perim0 = perimeter(&L_SHAPE_CCW).unwrap().to_bits();
    let c0 = centroid(&L_SHAPE_CCW).unwrap().map(f64::to_bits);
    let orient0 = orientation(&L_SHAPE_CCW).unwrap();
    let wn0 = winding_number(&L_SHAPE_CCW, [0.5, 0.5]).unwrap();
    let loc0 = locate(&L_SHAPE_CCW, [0.5, 0.5], 1e-12).unwrap();

    for _ in 0..10 {
        assert_eq!(signed_area(&L_SHAPE_CCW).unwrap().to_bits(), area0);
        assert_eq!(perimeter(&L_SHAPE_CCW).unwrap().to_bits(), perim0);
        assert_eq!(centroid(&L_SHAPE_CCW).unwrap().map(f64::to_bits), c0);
        assert_eq!(orientation(&L_SHAPE_CCW).unwrap(), orient0);
        assert_eq!(winding_number(&L_SHAPE_CCW, [0.5, 0.5]).unwrap(), wn0);
        assert_eq!(locate(&L_SHAPE_CCW, [0.5, 0.5], 1e-12).unwrap(), loc0);
    }
}

#[test]
fn large_square_1e155_no_nan_or_inf() {
    let s = 1.0e155;
    let ccw = [[0.0, 0.0], [s, 0.0], [s, s], [0.0, s]];
    let cw = [[0.0, 0.0], [0.0, s], [s, s], [s, 0.0]];

    // Mathematical area 1e310 exceeds f64::MAX, so signed_area must report Overflow.
    assert_eq!(signed_area(&ccw), Err(PolygonError::Overflow));
    assert_eq!(signed_area(&cw), Err(PolygonError::Overflow));

    // Scaled orientation and centroid remain exact and finite, matching locate/winding_number.
    assert_eq!(orientation(&ccw), Ok(Orientation::CounterClockwise));
    assert_eq!(orientation(&cw), Ok(Orientation::Clockwise));

    let c_ccw = centroid(&ccw).unwrap();
    assert!(c_ccw[0].is_finite() && c_ccw[1].is_finite());
    assert_rel_approx(c_ccw[0], 0.5 * s, 1e-12, "1e155 ccw centroid.x");
    assert_rel_approx(c_ccw[1], 0.5 * s, 1e-12, "1e155 ccw centroid.y");

    let c_cw = centroid(&cw).unwrap();
    assert!(c_cw[0].is_finite() && c_cw[1].is_finite());
    assert_rel_approx(c_cw[0], 0.5 * s, 1e-12, "1e155 cw centroid.x");
    assert_rel_approx(c_cw[1], 0.5 * s, 1e-12, "1e155 cw centroid.y");

    let p = perimeter(&ccw).unwrap();
    assert!(p.is_finite());
    assert_rel_approx(p, 4.0 * s, 1e-12, "1e155 perimeter");

    assert_eq!(winding_number(&ccw, c_ccw).unwrap(), 1);
    assert_eq!(locate(&ccw, c_ccw, 0.0).unwrap(), PointLocation::Inside);
}

#[test]
fn large_square_1e103_centroid_and_area_finite() {
    let s = 1.0e103;
    let sq = [[0.0, 0.0], [s, 0.0], [s, s], [0.0, s]];

    let area = signed_area(&sq).unwrap();
    assert!(area.is_finite());
    assert_rel_approx(area, s * s, 1e-12, "1e103 area");

    assert_eq!(orientation(&sq), Ok(Orientation::CounterClockwise));

    let c = centroid(&sq).unwrap();
    assert!(c[0].is_finite() && c[1].is_finite());
    assert_rel_approx(c[0], 0.5 * s, 1e-12, "1e103 centroid.x");
    assert_rel_approx(c[1], 0.5 * s, 1e-12, "1e103 centroid.y");

    let p = perimeter(&sq).unwrap();
    assert!(p.is_finite());
    assert_rel_approx(p, 4.0 * s, 1e-12, "1e103 perimeter");
}

#[test]
fn large_square_1e154_signed_area_remains_finite() {
    let s = 1.0e154;
    let sq = [[0.0, 0.0], [s, 0.0], [s, s], [0.0, s]];

    // True area 1e308 < f64::MAX, though 2 * area would overflow without scaling.
    let area = signed_area(&sq).unwrap();
    assert!(area.is_finite());
    assert_rel_approx(area, 1.0e308, 1e-12, "1e154 area");
    assert_eq!(orientation(&sq), Ok(Orientation::CounterClockwise));

    let c = centroid(&sq).unwrap();
    assert_rel_approx(c[0], 0.5 * s, 1e-12, "1e154 centroid.x");
    assert_rel_approx(c[1], 0.5 * s, 1e-12, "1e154 centroid.y");
}

#[test]
fn near_f64_max_perimeter_reports_overflow() {
    let s = 1.0e308;
    let sq = [[0.0, 0.0], [s, 0.0], [s, s], [0.0, s]];
    assert_eq!(perimeter(&sq), Err(PolygonError::Overflow));
    assert_eq!(signed_area(&sq), Err(PolygonError::Overflow));
    assert_eq!(orientation(&sq), Ok(Orientation::CounterClockwise));
    let c = centroid(&sq).unwrap();
    assert!(c[0].is_finite() && c[1].is_finite());
    assert_rel_approx(c[0], 0.5 * s, 1e-12, "1e308 sq centroid.x");
    assert_rel_approx(c[1], 0.5 * s, 1e-12, "1e308 sq centroid.y");

    // Edge difference 1e308 - (-1e308) overflows to infinity.
    let tri = [[-s, 0.0], [s, 0.0], [0.0, s]];
    assert_eq!(perimeter(&tri), Err(PolygonError::Overflow));
    assert_eq!(signed_area(&tri), Err(PolygonError::Overflow));
    assert_eq!(orientation(&tri), Ok(Orientation::CounterClockwise));
    let ct = centroid(&tri).unwrap();
    assert!(ct[0].is_finite() && ct[1].is_finite());
    assert_approx(ct[0], 0.0, 1e-12 * s, "1e308 tri centroid.x");
    assert_rel_approx(ct[1], s / 3.0, 1e-12, "1e308 tri centroid.y");
}

#[test]
fn overflowing_edge_span_winding_and_locate() {
    let s = 1.0e308;
    // Edge A->B has dx = 2e308, overflowing unscaled f64 subtraction.
    let tri_ccw = [[-s, 0.0], [s, s], [-s, s]];
    let tri_cw = [[-s, 0.0], [-s, s], [s, s]];

    let inside = [-0.5 * s, 0.75 * s];
    assert_eq!(winding_number(&tri_ccw, inside), Ok(1));
    assert_eq!(locate(&tri_ccw, inside, 0.0), Ok(PointLocation::Inside));
    assert_eq!(winding_number(&tri_cw, inside), Ok(-1));
    assert_eq!(locate(&tri_cw, inside, 0.0), Ok(PointLocation::Inside));

    // Points lying strictly on the overflowing diagonal edge A->B.
    for on_edge in [[0.0, 0.5 * s], [-0.5 * s, 0.25 * s]] {
        assert_eq!(
            locate(&tri_ccw, on_edge, 0.0),
            Ok(PointLocation::OnBoundary)
        );
        assert_eq!(locate(&tri_cw, on_edge, 0.0), Ok(PointLocation::OnBoundary));
    }

    // Points strictly outside below the overflowing diagonal edge A->B.
    for outside in [[0.0, 0.25 * s], [0.5 * s, 0.0]] {
        assert_eq!(winding_number(&tri_ccw, outside), Ok(0));
        assert_eq!(locate(&tri_ccw, outside, 0.0), Ok(PointLocation::Outside));
    }

    // Full f64::MAX span where both coordinate differences and 0.5-scaled hypot overflow.
    let m = f64::MAX;
    let max_tri = [[-m, -m], [m, m], [-m, m]];
    assert_eq!(winding_number(&max_tri, [-0.5 * m, 0.5 * m]), Ok(1));
    assert_eq!(
        locate(&max_tri, [-0.5 * m, 0.5 * m], 0.0),
        Ok(PointLocation::Inside)
    );
    assert_eq!(
        locate(&max_tri, [0.0, 0.0], 0.0),
        Ok(PointLocation::OnBoundary)
    );
    assert_eq!(winding_number(&max_tri, [0.5 * m, -0.5 * m]), Ok(0));
    assert_eq!(
        locate(&max_tri, [0.5 * m, -0.5 * m], 0.0),
        Ok(PointLocation::Outside)
    );

    // Subnormal offset from an overflowing horizontal edge must not collapse to OnBoundary.
    let horiz = [[-m, 0.0], [m, 0.0], [0.0, m]];
    let subnormal_in = [0.0, f64::from_bits(1)];
    assert_eq!(winding_number(&horiz, subnormal_in), Ok(1));
    assert_eq!(locate(&horiz, subnormal_in, 0.0), Ok(PointLocation::Inside));
    assert_eq!(
        locate(&horiz, subnormal_in, f64::from_bits(2)),
        Ok(PointLocation::OnBoundary)
    );
    assert_eq!(
        locate(&horiz, [0.5 * m, -0.5 * m], f64::INFINITY),
        Ok(PointLocation::OnBoundary)
    );
}

#[test]
fn tiny_square_1e_minus_200_orientation_and_centroid() {
    let s = 1.0e-200;
    let sq = [[0.0, 0.0], [s, 0.0], [s, s], [0.0, s]];
    assert_eq!(orientation(&sq), Ok(Orientation::CounterClockwise));
    let c = centroid(&sq).unwrap();
    assert!(c[0].is_finite() && c[1].is_finite());
    assert_approx(c[0], 0.5 * s, 1e-12 * s, "1e-200 centroid.x");
    assert_approx(c[1], 0.5 * s, 1e-12 * s, "1e-200 centroid.y");
}

#[test]
fn display_formats_are_non_empty() {
    let messages = [
        Orientation::CounterClockwise.to_string(),
        Orientation::Clockwise.to_string(),
        PointLocation::Inside.to_string(),
        PointLocation::Outside.to_string(),
        PointLocation::OnBoundary.to_string(),
        PolygonError::TooFewVertices.to_string(),
        PolygonError::NonFinite { index: 2 }.to_string(),
        PolygonError::NonFinite { index: usize::MAX }.to_string(),
        PolygonError::ZeroArea.to_string(),
        PolygonError::NegativeTolerance.to_string(),
        PolygonError::Overflow.to_string(),
    ];
    for msg in messages {
        assert!(!msg.is_empty());
    }
}
