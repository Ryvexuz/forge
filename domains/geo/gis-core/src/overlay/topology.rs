//! DE-9IM style planar predicates on multipolygons.

use super::boolean::intersection;
use super::geom::{Coord, MultiPolygon};

/// Leftover area treated as rounding noise, as a fraction of the input area.
const AREA_TOLERANCE: f64 = 1e-10;

pub fn intersects(a: &MultiPolygon, b: &MultiPolygon) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if intersection(a, b).map(|g| !g.is_empty()).unwrap_or(false) {
        return true;
    }
    // Boundary-only contact: any vertex of one lies on the other boundary.
    for poly in &a.polygons {
        for ring in poly.rings() {
            for &c in &ring.coords {
                if b.on_boundary(c) || b.contains_point(c) {
                    return true;
                }
            }
        }
    }
    for poly in &b.polygons {
        for ring in poly.rings() {
            for &c in &ring.coords {
                if a.on_boundary(c) || a.contains_point(c) {
                    return true;
                }
            }
        }
    }
    false
}

pub fn disjoint(a: &MultiPolygon, b: &MultiPolygon) -> bool {
    !intersects(a, b)
}

pub fn contains(a: &MultiPolygon, b: &MultiPolygon) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let Ok(leftover) = super::boolean::difference(b, a) else {
        return false;
    };
    leftover.area() <= AREA_TOLERANCE * b.area()
}

pub fn within(a: &MultiPolygon, b: &MultiPolygon) -> bool {
    contains(b, a)
}

pub fn touches(a: &MultiPolygon, b: &MultiPolygon) -> bool {
    let noise = AREA_TOLERANCE * a.area().min(b.area());
    intersects(a, b)
        && intersection(a, b)
            .map(|g| g.area() <= noise)
            .unwrap_or(false)
}

pub fn overlaps(a: &MultiPolygon, b: &MultiPolygon) -> bool {
    let Ok(i) = intersection(a, b) else {
        return false;
    };
    let noise = AREA_TOLERANCE * a.area().min(b.area());
    let ia = i.area();
    ia > noise && ia < a.area() - noise && ia < b.area() - noise
}

#[allow(dead_code)]
pub fn contains_point(geom: &MultiPolygon, p: Coord) -> bool {
    geom.contains_point(p)
}
