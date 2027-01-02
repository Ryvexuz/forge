//! Unit tests for owned planar overlay, buffer, validity and topology.

use gis_core::overlay::{
    BufferOptions, MultiPolygon, Polygon, buffer, difference, intersection, is_valid, make_valid,
    union,
};

fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> MultiPolygon {
    MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[x0, y0], [x1, y0], [x1, y1], [x0, y1]]).unwrap(),
    )
}

fn assert_area(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: expected area {expected}, got {actual}"
    );
}

#[test]
fn union_of_overlapping_squares() {
    let a = rect(0.0, 0.0, 2.0, 2.0);
    let b = rect(1.0, 1.0, 3.0, 3.0);
    let u = union(&a, &b).expect("union");
    assert_area(u.area(), 7.0, 1e-6, "union overlapping squares");
}

#[test]
fn intersection_of_overlapping_squares() {
    let a = rect(0.0, 0.0, 2.0, 2.0);
    let b = rect(1.0, 1.0, 3.0, 3.0);
    let i = intersection(&a, &b).expect("intersection");
    assert_area(i.area(), 1.0, 1e-6, "intersection overlapping squares");
}

#[test]
fn difference_of_overlapping_squares() {
    let a = rect(0.0, 0.0, 2.0, 2.0);
    let b = rect(1.0, 1.0, 3.0, 3.0);
    let d = difference(&a, &b).expect("difference");
    assert_area(d.area(), 3.0, 1e-6, "difference overlapping squares");
}

#[test]
fn disjoint_union_keeps_both_areas() {
    let a = rect(0.0, 0.0, 1.0, 1.0);
    let b = rect(2.0, 0.0, 3.0, 1.0);
    let u = union(&a, &b).expect("union");
    assert_area(u.area(), 2.0, 1e-6, "disjoint union");
}

#[test]
fn polygon_with_hole_area() {
    let poly = Polygon::new(
        gis_core::overlay::LinearRing::from_xy(&[[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0]])
            .unwrap(),
        vec![
            gis_core::overlay::LinearRing::from_xy(&[
                [1.0, 1.0],
                [1.0, 3.0],
                [3.0, 3.0],
                [3.0, 1.0],
            ])
            .unwrap(),
        ],
    )
    .unwrap();
    assert_area(poly.area(), 12.0, 1e-9, "square with hole");
}

#[test]
fn validity_rejects_bowtie() {
    let bowtie = MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[0.0, 0.0], [2.0, 2.0], [2.0, 0.0], [0.0, 2.0]]).unwrap(),
    );
    assert!(!is_valid(&bowtie).valid);
}

#[test]
fn validity_accepts_square() {
    let square = rect(0.0, 0.0, 1.0, 1.0);
    assert!(is_valid(&square).valid);
}

#[test]
fn make_valid_repairs_bowtie_to_positive_area() {
    let bowtie = MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[0.0, 0.0], [2.0, 2.0], [2.0, 0.0], [0.0, 2.0]]).unwrap(),
    );
    let repaired = make_valid(&bowtie).expect("make_valid");
    assert!(repaired.area() > 0.0, "repaired bowtie should have area");
}

#[test]
fn positive_buffer_grows_square() {
    let square = rect(0.0, 0.0, 1.0, 1.0);
    let grown = buffer(&square, 0.5, BufferOptions::default()).expect("buffer");
    assert!(
        grown.area() > square.area(),
        "positive buffer should grow area, got {}",
        grown.area()
    );
}

#[test]
fn sloped_union_matches_expected_area() {
    let a = MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[0.0, 0.0], [2.0, 0.5], [1.5, 2.0], [0.2, 1.5]]).unwrap(),
    );
    let b = MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[1.0, 0.0], [3.0, 0.2], [2.5, 2.2], [0.8, 1.8]]).unwrap(),
    );
    let u = union(&a, &b).expect("sloped union");
    assert_area(u.area(), 4.80171742457808, 1e-6, "sloped union");
    assert_eq!(u.polygons.len(), 1);
}

#[test]
fn union_dissolves_overlapping_squares() {
    let a = rect(0.0, 0.0, 2.0, 2.0);
    let b = rect(1.0, 1.0, 3.0, 3.0);
    let u = union(&a, &b).expect("union");
    assert_eq!(u.polygons.len(), 1);
    assert_area(u.area(), 7.0, 1e-6, "dissolved union");
}

#[test]
fn negative_buffer_shrinks_square() {
    let square = rect(0.0, 0.0, 2.0, 2.0);
    let shrunk = buffer(&square, -0.25, BufferOptions::default()).expect("negative buffer");
    assert_eq!(shrunk.polygons.len(), 1);
    assert_area(shrunk.area(), 2.25, 1e-6, "negative buffer");
}

#[test]
fn contains_rejects_empty_and_hole_cover() {
    let outer = rect(0.0, 0.0, 4.0, 4.0);
    assert!(!gis_core::overlay::contains(&outer, &MultiPolygon::empty()));
    let mut shell =
        Polygon::from_exterior(&[[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0]]).unwrap();
    shell.holes.push(
        gis_core::overlay::LinearRing::from_xy(&[[1.0, 1.0], [1.0, 3.0], [3.0, 3.0], [3.0, 1.0]])
            .unwrap(),
    );
    let holed = MultiPolygon::from_polygon(shell);
    let cover = rect(0.5, 0.5, 3.5, 3.5);
    assert!(!gis_core::overlay::contains(&holed, &cover));
}

#[test]
fn identical_intersection_preserves_area() {
    let a = rect(0.0, 0.0, 1.0, 1.0);
    let i = intersection(&a, &a).expect("self intersection");
    assert_area(i.area(), 1.0, 1e-6, "self intersection");
}
