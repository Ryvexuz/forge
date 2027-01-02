//! Planar geometry types used by overlay, buffer and topology.

use std::fmt;

use crate::planar_polygon::{self, PolygonError};

use super::predicates::{self, orient2d_sign};

/// Finite planar coordinate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coord {
    pub x: f64,
    pub y: f64,
}

impl Coord {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    pub fn as_array(self) -> [f64; 2] {
        [self.x, self.y]
    }
}

impl From<[f64; 2]> for Coord {
    fn from(value: [f64; 2]) -> Self {
        Self {
            x: value[0],
            y: value[1],
        }
    }
}

impl From<(f64, f64)> for Coord {
    fn from(value: (f64, f64)) -> Self {
        Self {
            x: value.0,
            y: value.1,
        }
    }
}

/// Closed or open ring of vertices. Overlay operations close rings internally.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearRing {
    pub coords: Vec<Coord>,
}

impl LinearRing {
    pub fn new(coords: Vec<Coord>) -> Result<Self, OverlayError> {
        let ring = Self { coords };
        ring.validate_finite()?;
        Ok(ring)
    }

    pub fn from_xy(points: &[[f64; 2]]) -> Result<Self, OverlayError> {
        Self::new(points.iter().copied().map(Coord::from).collect())
    }

    fn validate_finite(&self) -> Result<(), OverlayError> {
        for (i, c) in self.coords.iter().enumerate() {
            if !c.is_finite() {
                return Err(OverlayError::NonFinite { index: i });
            }
        }
        Ok(())
    }

    /// Vertices without a repeated closing coordinate.
    pub fn open_coords(&self) -> Vec<Coord> {
        let mut pts = self.coords.clone();
        while pts.len() > 1 && predicates::points_equal(pts[0], *pts.last().unwrap()) {
            pts.pop();
        }
        pts
    }

    pub fn closed_coords(&self) -> Vec<Coord> {
        let mut pts = self.open_coords();
        if let Some(&first) = pts.first()
            && pts.last().copied() != Some(first)
        {
            pts.push(first);
        }
        pts
    }

    pub fn signed_area(&self) -> f64 {
        let pts = self.open_coords();
        if pts.len() < 3 {
            return 0.0;
        }
        let slice: Vec<[f64; 2]> = pts.iter().map(|c| c.as_array()).collect();
        planar_polygon::signed_area(&slice).unwrap_or(0.0)
    }

    pub fn is_ccw(&self) -> bool {
        self.signed_area() > 0.0
    }

    pub fn reversed(&self) -> Self {
        let mut coords = self.coords.clone();
        coords.reverse();
        Self { coords }
    }

    pub fn ensure_ccw(&self) -> Self {
        if self.signed_area() < 0.0 {
            self.reversed()
        } else {
            self.clone()
        }
    }

    pub fn ensure_cw(&self) -> Self {
        if self.signed_area() > 0.0 {
            self.reversed()
        } else {
            self.clone()
        }
    }
}

/// Polygon with one exterior ring and zero or more holes.
#[derive(Debug, Clone, PartialEq)]
pub struct Polygon {
    pub exterior: LinearRing,
    pub holes: Vec<LinearRing>,
}

impl Polygon {
    pub fn new(exterior: LinearRing, holes: Vec<LinearRing>) -> Result<Self, OverlayError> {
        exterior.validate_finite()?;
        for hole in &holes {
            hole.validate_finite()?;
        }
        Ok(Self { exterior, holes })
    }

    pub fn from_exterior(points: &[[f64; 2]]) -> Result<Self, OverlayError> {
        Ok(Self {
            exterior: LinearRing::from_xy(points)?,
            holes: Vec::new(),
        })
    }

    pub fn area(&self) -> f64 {
        let mut area = self.exterior.signed_area().abs();
        for hole in &self.holes {
            area -= hole.signed_area().abs();
        }
        area.max(0.0)
    }

    pub fn rings(&self) -> impl Iterator<Item = &LinearRing> {
        std::iter::once(&self.exterior).chain(self.holes.iter())
    }
}

/// Collection of polygons. Empty means no area.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MultiPolygon {
    pub polygons: Vec<Polygon>,
}

impl MultiPolygon {
    pub fn new(polygons: Vec<Polygon>) -> Self {
        Self { polygons }
    }

    pub fn empty() -> Self {
        Self {
            polygons: Vec::new(),
        }
    }

    pub fn from_polygon(polygon: Polygon) -> Self {
        Self {
            polygons: vec![polygon],
        }
    }

    pub fn area(&self) -> f64 {
        self.polygons.iter().map(Polygon::area).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.polygons.iter().all(|p| p.area() == 0.0)
    }

    /// Even-odd / winding location of `p`. Holes reverse the winding.
    pub fn winding(&self, p: Coord) -> i32 {
        let mut w = 0;
        for poly in &self.polygons {
            w += ring_winding(&poly.exterior, p);
            for hole in &poly.holes {
                w += ring_winding(hole, p);
            }
        }
        w
    }

    pub fn contains_point(&self, p: Coord) -> bool {
        self.winding(p) != 0
    }

    pub fn on_boundary(&self, p: Coord) -> bool {
        for poly in &self.polygons {
            for ring in poly.rings() {
                let pts = ring.closed_coords();
                for pair in pts.windows(2) {
                    if predicates::on_segment(pair[0], pair[1], p) {
                        return true;
                    }
                }
            }
        }
        false
    }
}

fn ring_winding(ring: &LinearRing, p: Coord) -> i32 {
    let pts = ring.open_coords();
    if pts.len() < 3 {
        return 0;
    }
    let slice: Vec<[f64; 2]> = pts.iter().map(|c| c.as_array()).collect();
    planar_polygon::winding_number(&slice, p.as_array()).unwrap_or(0)
}

/// Errors from overlay construction and operations.
#[derive(Debug, Clone, PartialEq)]
pub enum OverlayError {
    NonFinite { index: usize },
    TooFewVertices,
    InvalidGeometry { reason: String },
    EmptyInput,
}

impl fmt::Display for OverlayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite { index } => write!(f, "non-finite coordinate at index {index}"),
            Self::TooFewVertices => write!(f, "ring must have at least 3 distinct vertices"),
            Self::InvalidGeometry { reason } => write!(f, "invalid geometry: {reason}"),
            Self::EmptyInput => write!(f, "overlay input is empty"),
        }
    }
}

impl std::error::Error for OverlayError {}

impl From<PolygonError> for OverlayError {
    fn from(err: PolygonError) -> Self {
        match err {
            PolygonError::TooFewVertices => Self::TooFewVertices,
            PolygonError::NonFinite { index } => Self::NonFinite { index },
            other => Self::InvalidGeometry {
                reason: other.to_string(),
            },
        }
    }
}

/// Drop consecutive duplicates and close the ring.
pub fn normalize_ring(ring: &LinearRing) -> Result<LinearRing, OverlayError> {
    ring.validate_finite()?;
    let mut pts = Vec::new();
    for &c in &ring.coords {
        if pts.last().copied() != Some(c) {
            pts.push(c);
        }
    }
    while pts.len() > 1 && predicates::points_equal(pts[0], *pts.last().unwrap()) {
        pts.pop();
    }
    if pts.len() < 3 {
        return Err(OverlayError::TooFewVertices);
    }
    pts.push(pts[0]);
    Ok(LinearRing { coords: pts })
}

pub fn normalize_polygon(poly: &Polygon) -> Result<Polygon, OverlayError> {
    let exterior = normalize_ring(&poly.exterior)?.ensure_ccw();
    let mut holes = Vec::new();
    for hole in &poly.holes {
        holes.push(normalize_ring(hole)?.ensure_cw());
    }
    Ok(Polygon { exterior, holes })
}

pub fn normalize_multi(geom: &MultiPolygon) -> Result<MultiPolygon, OverlayError> {
    let mut polygons = Vec::new();
    for poly in &geom.polygons {
        match normalize_polygon(poly) {
            Ok(p) if p.area() > 0.0 => polygons.push(p),
            Ok(_) => {}
            Err(OverlayError::TooFewVertices) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(MultiPolygon { polygons })
}

/// Representative interior point: centroid if inside, otherwise an offset from an edge midpoint.
pub fn interior_point(poly: &Polygon) -> Option<Coord> {
    let pts = poly.exterior.open_coords();
    if pts.len() < 3 {
        return None;
    }
    let slice: Vec<[f64; 2]> = pts.iter().map(|c| c.as_array()).collect();
    if let Ok(c) = planar_polygon::centroid(&slice) {
        let p = Coord::from(c);
        let mp = MultiPolygon::from_polygon(poly.clone());
        if mp.contains_point(p) && !mp.on_boundary(p) {
            return Some(p);
        }
    }
    for pair in poly.exterior.closed_coords().windows(2) {
        let mid = Coord::new((pair[0].x + pair[1].x) * 0.5, (pair[0].y + pair[1].y) * 0.5);
        let dx = pair[1].x - pair[0].x;
        let dy = pair[1].y - pair[0].y;
        let len = dx.hypot(dy);
        if len == 0.0 {
            continue;
        }
        // Left of a CCW exterior is interior.
        let nx = -dy / len;
        let ny = dx / len;
        for scale in [1e-8, 1e-6, 1e-4, 1e-3, 1e-2] {
            let cand = Coord::new(mid.x + nx * scale * len, mid.y + ny * scale * len);
            let mp = MultiPolygon::from_polygon(poly.clone());
            if mp.contains_point(cand) && !mp.on_boundary(cand) {
                return Some(cand);
            }
        }
    }
    pts.first().copied()
}

#[allow(dead_code)]
pub fn bbox(geom: &MultiPolygon) -> Option<(Coord, Coord)> {
    let mut min = Coord::new(f64::INFINITY, f64::INFINITY);
    let mut max = Coord::new(f64::NEG_INFINITY, f64::NEG_INFINITY);
    let mut any = false;
    for poly in &geom.polygons {
        for ring in poly.rings() {
            for c in &ring.coords {
                any = true;
                min.x = min.x.min(c.x);
                min.y = min.y.min(c.y);
                max.x = max.x.max(c.x);
                max.y = max.y.max(c.y);
            }
        }
    }
    any.then_some((min, max))
}

pub fn ring_self_intersects(ring: &LinearRing) -> bool {
    let pts = ring.closed_coords();
    let n = pts.len().saturating_sub(1);
    if n < 4 {
        return false;
    }
    for i in 0..n {
        let a0 = pts[i];
        let a1 = pts[i + 1];
        for j in (i + 1)..n {
            if j == i || j == i + 1 || (i == 0 && j == n - 1) {
                continue;
            }
            if (j + 1) % n == i {
                continue;
            }
            let b0 = pts[j];
            let b1 = pts[j + 1];
            match predicates::segment_intersection(a0, a1, b0, b1) {
                predicates::SegmentHit::None => {}
                predicates::SegmentHit::Point(p) => {
                    let shared_vertex = (predicates::points_equal(p, a0)
                        || predicates::points_equal(p, a1))
                        && (predicates::points_equal(p, b0) || predicates::points_equal(p, b1));
                    if !shared_vertex {
                        return true;
                    }
                }
                predicates::SegmentHit::Overlap { .. } => return true,
            }
        }
    }
    false
}

#[allow(dead_code)]
pub fn edges_of_ring(ring: &LinearRing) -> Vec<(Coord, Coord)> {
    ring.closed_coords()
        .windows(2)
        .map(|w| (w[0], w[1]))
        .filter(|(a, b)| !predicates::points_equal(*a, *b))
        .collect()
}

pub fn signed_area_coords(pts: &[Coord]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut acc = 0.0;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        acc += a.x * b.y - b.x * a.y;
    }
    0.5 * acc
}

#[allow(dead_code)]
pub fn turn_sign(prev: Coord, cur: Coord, next: Coord) -> i32 {
    orient2d_sign(prev, cur, next)
}
