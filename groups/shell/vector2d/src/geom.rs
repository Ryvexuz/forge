//! 2D geometry primitives: points, polylines, and 3x2 affine matrices.

use std::fmt;

/// Error returned by geometry operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeomError {
    SingularMatrix,
    NonFiniteValue,
}

impl fmt::Display for GeomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SingularMatrix => write!(f, "singular affine matrix cannot be inverted"),
            Self::NonFiniteValue => write!(f, "geometry contains NaN or infinite coordinate"),
        }
    }
}

impl std::error::Error for GeomError {}

/// A 2D point in pixel/user space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    #[must_use]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    #[must_use]
    pub fn distance(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        (dx * dx + dy * dy).sqrt()
    }
}

/// A flattened sequence of vertices, optionally closed back to its start.
#[derive(Debug, Clone, PartialEq)]
pub struct Polyline {
    pub points: Vec<Point>,
    pub closed: bool,
}

impl Polyline {
    #[must_use]
    pub const fn new(points: Vec<Point>, closed: bool) -> Self {
        Self { points, closed }
    }
}

/// 3x2 affine transform matrix stored in SVG/PostScript order `[a, b, c, d, e, f]`:
///
/// ```text
/// [ x' ]   [ a  c  e ] [ x ]
/// [ y' ] = [ b  d  f ] [ y ]
/// [ 1  ]   [ 0  0  1 ] [ 1 ]
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Default for Matrix {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Matrix {
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    #[must_use]
    pub const fn new(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> Self {
        Self { a, b, c, d, e, f }
    }

    #[must_use]
    pub const fn translate(tx: f32, ty: f32) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, tx, ty)
    }

    #[must_use]
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self::new(sx, 0.0, 0.0, sy, 0.0, 0.0)
    }

    #[must_use]
    pub fn rotate(radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self::new(cos, sin, -sin, cos, 0.0, 0.0)
    }

    #[must_use]
    pub fn skew_x(radians: f32) -> Self {
        Self::new(1.0, 0.0, radians.tan(), 1.0, 0.0, 0.0)
    }

    #[must_use]
    pub fn skew_y(radians: f32) -> Self {
        Self::new(1.0, radians.tan(), 0.0, 1.0, 0.0, 0.0)
    }

    #[must_use]
    pub fn is_finite(self) -> bool {
        self.a.is_finite()
            && self.b.is_finite()
            && self.c.is_finite()
            && self.d.is_finite()
            && self.e.is_finite()
            && self.f.is_finite()
    }

    /// Returns `self * rhs` (apply `rhs` first, then `self`).
    #[must_use]
    pub fn multiply(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }

    #[must_use]
    pub fn apply(self, p: Point) -> Point {
        Point {
            x: self.a * p.x + self.c * p.y + self.e,
            y: self.b * p.x + self.d * p.y + self.f,
        }
    }

    #[must_use]
    pub fn determinant(self) -> f32 {
        self.a * self.d - self.b * self.c
    }

    /// Computes the inverse affine matrix, or returns `GeomError::SingularMatrix` if `|det| <= 1e-12`.
    pub fn invert(self) -> Result<Self, GeomError> {
        if !self.is_finite() {
            return Err(GeomError::NonFiniteValue);
        }
        let det = (self.a as f64) * (self.d as f64) - (self.b as f64) * (self.c as f64);
        if det.abs() <= 1e-12 {
            return Err(GeomError::SingularMatrix);
        }
        let inv_det = 1.0 / det;
        let a = ((self.d as f64) * inv_det) as f32;
        let b = (-(self.b as f64) * inv_det) as f32;
        let c = (-(self.c as f64) * inv_det) as f32;
        let d = ((self.a as f64) * inv_det) as f32;
        let e = (((self.c as f64) * (self.f as f64) - (self.d as f64) * (self.e as f64)) * inv_det) as f32;
        let f = (((self.b as f64) * (self.e as f64) - (self.a as f64) * (self.f as f64)) * inv_det) as f32;
        Ok(Self { a, b, c, d, e, f })
    }
}
