//! Differential tests: owned overlay versus GEOS-backed GDAL on identical WKT.

use std::path::Path;
use std::process::Command;

use gis_core::overlay::{
    BufferOptions, MultiPolygon, Polygon, buffer, difference, intersection, union,
};

fn geos_oracle_available() -> bool {
    Command::new("python3")
        .args(["-c", "from osgeo import ogr"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn python_oracle(op: &str, wkt_a: &str, wkt_b: &str, extra: &str) -> Option<f64> {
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
        .ok()?;
    if !output.status.success() {
        eprintln!("oracle failed: {}", String::from_utf8_lossy(&output.stderr));
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> (MultiPolygon, String) {
    let geom = MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[x0, y0], [x1, y0], [x1, y1], [x0, y1]]).unwrap(),
    );
    let wkt = format!("POLYGON (({x0} {y0}, {x1} {y0}, {x1} {y1}, {x0} {y1}, {x0} {y0}))");
    (geom, wkt)
}

fn require_oracle() -> bool {
    if !geos_oracle_available() {
        eprintln!("skipping GEOS parity: osgeo.gdal is not available");
        return false;
    }
    true
}

fn assert_close(owned: f64, geos: f64, label: &str) {
    let scale = geos.abs().max(1.0);
    let rel = (owned - geos).abs() / scale;
    assert!(
        rel <= 1e-4,
        "{label}: owned area {owned} vs GEOS {geos} (rel {rel})"
    );
}

#[test]
fn parity_union_intersection_difference_overlapping_squares() {
    if !require_oracle() {
        return;
    }
    let (a, wa) = rect(0.0, 0.0, 2.0, 2.0);
    let (b, wb) = rect(1.0, 1.0, 3.0, 3.0);
    let geos_u = python_oracle("union", &wa, &wb, "").expect("GEOS union");
    let geos_i = python_oracle("intersection", &wa, &wb, "").expect("GEOS intersection");
    let geos_d = python_oracle("difference", &wa, &wb, "").expect("GEOS difference");
    assert_close(union(&a, &b).unwrap().area(), geos_u, "union");
    assert_close(intersection(&a, &b).unwrap().area(), geos_i, "intersection");
    assert_close(difference(&a, &b).unwrap().area(), geos_d, "difference");
}

#[test]
fn parity_disjoint_and_contained() {
    if !require_oracle() {
        return;
    }
    let (a, wa) = rect(0.0, 0.0, 1.0, 1.0);
    let (b, wb) = rect(2.0, 0.0, 3.0, 1.0);
    let geos_u = python_oracle("union", &wa, &wb, "").expect("GEOS union");
    assert_close(union(&a, &b).unwrap().area(), geos_u, "disjoint union");

    let (c, wc) = rect(0.25, 0.25, 0.75, 0.75);
    let geos_i = python_oracle("intersection", &wa, &wc, "").expect("GEOS contained");
    assert_close(
        intersection(&a, &c).unwrap().area(),
        geos_i,
        "contained intersection",
    );
}

#[test]
fn parity_buffer_square() {
    if !require_oracle() {
        return;
    }
    let (a, wa) = rect(0.0, 0.0, 1.0, 1.0);
    let geos = python_oracle("buffer", &wa, "", "0.25").expect("GEOS buffer");
    let owned = buffer(&a, 0.25, BufferOptions::default()).unwrap().area();
    // Round joins are discretized; allow 1% area error versus GEOS.
    let rel = (owned - geos).abs() / geos.abs().max(1.0);
    assert!(
        rel <= 0.01,
        "buffer: owned area {owned} vs GEOS {geos} (rel {rel})"
    );
}

#[test]
fn parity_degenerate_touching_squares() {
    if !require_oracle() {
        return;
    }
    let (a, wa) = rect(0.0, 0.0, 1.0, 1.0);
    let (b, wb) = rect(1.0, 0.0, 2.0, 1.0);
    let geos_u = python_oracle("union", &wa, &wb, "").expect("GEOS touching union");
    let geos_i = python_oracle("intersection", &wa, &wb, "").expect("GEOS touching intersection");
    assert_close(union(&a, &b).unwrap().area(), geos_u, "touching union");
    let owned_i = intersection(&a, &b).unwrap().area();
    assert!(
        owned_i <= 1e-8 && geos_i <= 1e-8,
        "touching intersection should have ~0 area, owned {owned_i} geos {geos_i}"
    );
}

#[test]
fn parity_hole_difference() {
    if !require_oracle() {
        return;
    }
    let shell = "POLYGON ((0 0, 4 0, 4 4, 0 4, 0 0))";
    let hole = "POLYGON ((1 1, 3 1, 3 3, 1 3, 1 1))";
    let a = MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0]]).unwrap(),
    );
    let b = MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[1.0, 1.0], [3.0, 1.0], [3.0, 3.0], [1.0, 3.0]]).unwrap(),
    );
    let geos = python_oracle("difference", shell, hole, "").expect("GEOS hole");
    assert_close(difference(&a, &b).unwrap().area(), geos, "hole difference");
}
