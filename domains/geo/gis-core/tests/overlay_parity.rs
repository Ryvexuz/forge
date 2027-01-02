//! Differential tests: owned overlay versus GEOS-backed GDAL on identical WKT.
//! Missing oracle is a failure, not a skip.

use std::path::Path;
use std::process::Command;

use gis_core::overlay::{
    BufferOptions, LinearRing, MultiPolygon, Polygon, buffer, contains, difference, intersection,
    intersects, is_valid, make_valid, overlaps, touches, union, within,
};

fn python_oracle(op: &str, wkt_a: &str, wkt_b: &str, extra: &str) -> f64 {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/gdal_geos_oracle.py");
    let output = Command::new("python3")
        .arg(&script)
        .arg("--op")
        .arg(op)
        .arg("--a")
        .arg(wkt_a)
        .arg("--b")
        .arg(wkt_b)
        .arg("--extra")
        .arg(extra)
        .output()
        .unwrap_or_else(|e| panic!("failed to launch GEOS oracle: {e}"));
    if !output.status.success() {
        panic!(
            "GEOS oracle failed for {op}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("GEOS oracle returned non-numeric output: {e}"))
}

fn assert_close(owned: f64, geos: f64, tol: f64, label: &str) {
    let scale = geos.abs().max(1.0);
    let rel = (owned - geos).abs() / scale;
    assert!(
        rel <= tol,
        "{label}: owned {owned} vs GEOS {geos} (rel {rel})"
    );
}

fn poly_from_wkt_ring(pts: &[[f64; 2]]) -> MultiPolygon {
    MultiPolygon::from_polygon(Polygon::from_exterior(pts).unwrap())
}

fn wkt_poly(pts: &[[f64; 2]]) -> String {
    let mut s = String::from("POLYGON ((");
    for (i, p) in pts.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        s.push_str(&format!("{} {}", p[0], p[1]));
    }
    s.push_str(&format!(", {} {}))", pts[0][0], pts[0][1]));
    s
}

struct Case {
    name: &'static str,
    a: &'static [[f64; 2]],
    b: &'static [[f64; 2]],
}

const SLOPED_A: [[f64; 2]; 4] = [[0.0, 0.0], [2.0, 0.5], [1.5, 2.0], [0.2, 1.5]];
const SLOPED_B: [[f64; 2]; 4] = [[1.0, 0.0], [3.0, 0.2], [2.5, 2.2], [0.8, 1.8]];
const CONCAVE_L: [[f64; 2]; 6] = [
    [0.0, 0.0],
    [3.0, 0.0],
    [3.0, 1.0],
    [1.0, 1.0],
    [1.0, 3.0],
    [0.0, 3.0],
];
const CONCAVE_B: [[f64; 2]; 4] = [[0.5, 0.5], [2.5, 0.5], [2.5, 1.5], [0.5, 1.5]];
const TRI_A: [[f64; 2]; 3] = [[0.0, 0.0], [4.0, 0.0], [0.0, 3.0]];
const TRI_B: [[f64; 2]; 3] = [[1.0, 0.5], [3.5, 0.5], [1.0, 2.5]];

#[test]
fn parity_oracle_is_required() {
    let area = python_oracle("area", "POLYGON ((0 0, 1 0, 1 1, 0 1, 0 0))", "", "");
    assert!((area - 1.0).abs() < 1e-12);
}

#[test]
fn parity_axis_aligned_and_touching() {
    let cases = [
        (
            "overlap",
            &[[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]][..],
            &[[1.0, 1.0], [3.0, 1.0], [3.0, 3.0], [1.0, 3.0]][..],
        ),
        (
            "touch",
            &[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]][..],
            &[[1.0, 0.0], [2.0, 0.0], [2.0, 1.0], [1.0, 1.0]][..],
        ),
        (
            "contain",
            &[[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]][..],
            &[[0.5, 0.5], [1.5, 0.5], [1.5, 1.5], [0.5, 1.5]][..],
        ),
    ];
    for (name, a, b) in cases {
        let ga = poly_from_wkt_ring(a);
        let gb = poly_from_wkt_ring(b);
        let wa = wkt_poly(a);
        let wb = wkt_poly(b);
        assert_close(
            union(&ga, &gb).unwrap().area(),
            python_oracle("union", &wa, &wb, ""),
            1e-4,
            &format!("{name} union"),
        );
        assert_close(
            intersection(&ga, &gb).unwrap().area(),
            python_oracle("intersection", &wa, &wb, ""),
            1e-4,
            &format!("{name} intersection"),
        );
        assert_close(
            difference(&ga, &gb).unwrap().area(),
            python_oracle("difference", &wa, &wb, ""),
            1e-4,
            &format!("{name} difference"),
        );
    }
}

#[test]
fn parity_sloped_concave_and_triangles() {
    let cases = [
        Case {
            name: "sloped",
            a: &SLOPED_A,
            b: &SLOPED_B,
        },
        Case {
            name: "concave",
            a: &CONCAVE_L,
            b: &CONCAVE_B,
        },
        Case {
            name: "triangles",
            a: &TRI_A,
            b: &TRI_B,
        },
    ];
    for case in cases {
        let ga = poly_from_wkt_ring(case.a);
        let gb = poly_from_wkt_ring(case.b);
        let wa = wkt_poly(case.a);
        let wb = wkt_poly(case.b);
        assert_close(
            union(&ga, &gb).unwrap().area(),
            python_oracle("union", &wa, &wb, ""),
            1e-4,
            &format!("{} union", case.name),
        );
        assert_close(
            intersection(&ga, &gb).unwrap().area(),
            python_oracle("intersection", &wa, &wb, ""),
            1e-4,
            &format!("{} intersection", case.name),
        );
        assert_close(
            difference(&ga, &gb).unwrap().area(),
            python_oracle("difference", &wa, &wb, ""),
            1e-4,
            &format!("{} difference", case.name),
        );
        let u = union(&ga, &gb).unwrap();
        assert_eq!(
            u.polygons.len(),
            1,
            "{} union should dissolve to one polygon, got {}",
            case.name,
            u.polygons.len()
        );
    }
}

#[test]
fn parity_collinear_overlap_and_shared_edge() {
    let a = [[0.0, 0.0], [3.0, 0.0], [3.0, 1.0], [0.0, 1.0]];
    let b = [[1.0, 0.0], [4.0, 0.0], [4.0, 1.0], [1.0, 1.0]];
    let ga = poly_from_wkt_ring(&a);
    let gb = poly_from_wkt_ring(&b);
    let wa = wkt_poly(&a);
    let wb = wkt_poly(&b);
    assert_close(
        union(&ga, &gb).unwrap().area(),
        python_oracle("union", &wa, &wb, ""),
        1e-4,
        "collinear union",
    );
    assert_close(
        intersection(&ga, &gb).unwrap().area(),
        python_oracle("intersection", &wa, &wb, ""),
        1e-4,
        "collinear intersection",
    );
}

#[test]
fn parity_holes_and_holes_in_holes() {
    let shell = "POLYGON ((0 0, 6 0, 6 6, 0 6, 0 0), (1 1, 1 5, 5 5, 5 1, 1 1))";
    let island = "POLYGON ((2 2, 4 2, 4 4, 2 4, 2 2))";
    let mut a = Polygon::from_exterior(&[[0.0, 0.0], [6.0, 0.0], [6.0, 6.0], [0.0, 6.0]]).unwrap();
    a.holes
        .push(LinearRing::from_xy(&[[1.0, 1.0], [1.0, 5.0], [5.0, 5.0], [5.0, 1.0]]).unwrap());
    let ga = MultiPolygon::from_polygon(a);
    let gb = poly_from_wkt_ring(&[[2.0, 2.0], [4.0, 2.0], [4.0, 4.0], [2.0, 4.0]]);
    assert_close(
        union(&ga, &gb).unwrap().area(),
        python_oracle("union", shell, island, ""),
        1e-4,
        "hole union",
    );
    assert_close(
        difference(&ga, &gb).unwrap().area(),
        python_oracle("difference", shell, island, ""),
        1e-4,
        "hole difference",
    );
}

#[test]
fn parity_buffers_positive_and_negative() {
    let a = [[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]];
    let ga = poly_from_wkt_ring(&a);
    let wa = wkt_poly(&a);
    let owned_pos = buffer(&ga, 0.25, BufferOptions::default()).unwrap().area();
    let geos_pos = python_oracle("buffer", &wa, "", "0.25");
    assert_close(owned_pos, geos_pos, 0.01, "positive buffer");
    let owned_neg = buffer(&ga, -0.25, BufferOptions::default()).unwrap().area();
    let geos_neg = python_oracle("buffer", &wa, "", "-0.25");
    assert_close(owned_neg, geos_neg, 1e-4, "negative buffer");
}

#[test]
fn parity_make_valid_and_predicates() {
    let bowtie = "POLYGON ((0 0, 2 2, 2 0, 0 2, 0 0))";
    let owned = make_valid(&poly_from_wkt_ring(&[
        [0.0, 0.0],
        [2.0, 2.0],
        [2.0, 0.0],
        [0.0, 2.0],
    ]))
    .unwrap();
    let geos = python_oracle("make_valid", bowtie, "", "");
    assert!(owned.area() > 0.0, "make_valid should recover area");
    assert_close(owned.area(), geos, 1e-3, "make_valid bowtie");
    assert!(
        !is_valid(&poly_from_wkt_ring(&[
            [0.0, 0.0],
            [2.0, 2.0],
            [2.0, 0.0],
            [0.0, 2.0],
        ]))
        .valid
    );

    let a = poly_from_wkt_ring(&[[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]]);
    let b = poly_from_wkt_ring(&[[1.0, 1.0], [3.0, 1.0], [3.0, 3.0], [1.0, 3.0]]);
    let wa = wkt_poly(&[[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]]);
    let wb = wkt_poly(&[[1.0, 1.0], [3.0, 1.0], [3.0, 3.0], [1.0, 3.0]]);
    assert_eq!(
        intersects(&a, &b),
        python_oracle("intersects", &wa, &wb, "") > 0.5
    );
    assert_eq!(
        overlaps(&a, &b),
        python_oracle("overlaps", &wa, &wb, "") > 0.5
    );
    let inner = poly_from_wkt_ring(&[[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]]);
    let winner = wkt_poly(&[[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]]);
    assert_eq!(
        contains(&a, &inner),
        python_oracle("contains", &wa, &winner, "") > 0.5
    );
    assert_eq!(
        within(&inner, &a),
        python_oracle("within", &winner, &wa, "") > 0.5
    );
    let touch_b = poly_from_wkt_ring(&[[2.0, 0.0], [3.0, 0.0], [3.0, 2.0], [2.0, 2.0]]);
    let wt = wkt_poly(&[[2.0, 0.0], [3.0, 0.0], [3.0, 2.0], [2.0, 2.0]]);
    assert_eq!(
        touches(&a, &touch_b),
        python_oracle("touches", &wa, &wt, "") > 0.5
    );
}

#[test]
fn parity_geos_xml_and_qgis_cases() {
    // Classic overlay pairs used by GEOS XML tests and QGIS dissolve/buffer checks.
    let cases = [
        (
            "geos-xml-overlap",
            "POLYGON ((10 10, 10 20, 20 20, 20 10, 10 10))",
            "POLYGON ((15 15, 15 25, 25 25, 25 15, 15 15))",
        ),
        (
            "qgis-shared-edge",
            "POLYGON ((0 0, 2 0, 2 2, 0 2, 0 0))",
            "POLYGON ((2 0, 4 0, 4 2, 2 2, 2 0))",
        ),
        (
            "qgis-hole",
            "POLYGON ((0 0, 4 0, 4 4, 0 4, 0 0))",
            "POLYGON ((1 1, 3 1, 3 3, 1 3, 1 1))",
        ),
    ];
    for (name, wa, wb) in cases {
        let ga = wkt_to_multi(wa);
        let gb = wkt_to_multi(wb);
        assert_close(
            union(&ga, &gb).unwrap().area(),
            python_oracle("union", wa, wb, ""),
            1e-4,
            &format!("{name} union"),
        );
        assert_close(
            intersection(&ga, &gb).unwrap().area(),
            python_oracle("intersection", wa, wb, ""),
            1e-4,
            &format!("{name} intersection"),
        );
        assert_close(
            difference(&ga, &gb).unwrap().area(),
            python_oracle("difference", wa, wb, ""),
            1e-4,
            &format!("{name} difference"),
        );
    }
}

fn wkt_to_multi(wkt: &str) -> MultiPolygon {
    let start = wkt.find("((").expect("wkt") + 2;
    let end = wkt.rfind("))").expect("wkt");
    let body = &wkt[start..end];
    let mut pts = Vec::new();
    for pair in body.split(',') {
        let mut nums = pair.split_whitespace();
        let x: f64 = nums.next().unwrap().parse().unwrap();
        let y: f64 = nums.next().unwrap().parse().unwrap();
        pts.push([x, y]);
    }
    if pts.len() > 1 && pts[0] == pts[pts.len() - 1] {
        pts.pop();
    }
    poly_from_wkt_ring(&pts)
}
