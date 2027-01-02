//! Owned planar topology and overlay for GIS, CAM and EDA.
//!
//! This module is the in-house replacement for GEOS-backed GDAL operations
//! (union, intersection, difference, xor, buffer, validity, predicates).
//! GEOS remains the comparison provider until parity is shown; this crate
//! does not call GEOS or change the default GDAL SDK.
//!
//! Coordinates are planar `f64`. Predicates use a filtered adaptive
//! orientation test. Overlay nodes every edge crossing, walks the planar
//! arrangement, classifies faces, and dissolves the kept faces.

mod boolean;
mod buffer;
mod geom;
mod noding;
mod predicates;
mod topology;
mod validity;

pub use boolean::{BooleanOp, difference, intersection, overlay, symmetric_difference, union};
pub use buffer::{BufferOptions, CapStyle, JoinStyle, buffer, buffer_linestring};
pub use geom::{Coord, LinearRing, MultiPolygon, OverlayError, Polygon};
pub use topology::{contains, disjoint, intersects, overlaps, touches, within};
pub use validity::{Validity, is_valid, make_valid};

/// Absolute area of a multipolygon, holes subtracted.
pub fn area(geom: &MultiPolygon) -> f64 {
    geom.area()
}
