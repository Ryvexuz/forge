//! Solid and gradient paints following SVG 1.1 color stop and spread rules.

use std::fmt;

use crate::geom::{Matrix, Point};

/// Straight RGBA color with components in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Self = Self::new(0.0, 0.0, 0.0, 0.0);
    pub const BLACK: Self = Self::new(0.0, 0.0, 0.0, 1.0);
    pub const WHITE: Self = Self::new(1.0, 1.0, 1.0, 1.0);

    #[must_use]
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    #[must_use]
    pub fn from_rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: (r as f32) / 255.0,
            g: (g as f32) / 255.0,
            b: (b as f32) / 255.0,
            a: (a as f32) / 255.0,
        }
    }

    #[must_use]
    pub fn to_rgba8(self) -> [u8; 4] {
        [
            (self.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.b.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    }

    #[must_use]
    pub fn is_finite(self) -> bool {
        self.r.is_finite() && self.g.is_finite() && self.b.is_finite() && self.a.is_finite()
    }
}

/// Gradient spread behavior outside `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpreadMode {
    #[default]
    Pad,
    Reflect,
    Repeat,
}

/// A gradient stop `(offset in [0.0, 1.0], straight RGBA color)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    pub offset: f32,
    pub color: Color,
}

/// Errors produced when validating gradient definitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaintError {
    EmptyStops,
    StopOutOfRange,
    StopsOutOfOrder,
    NonFiniteValue,
    NegativeRadius,
    SingularTransform,
}

impl fmt::Display for PaintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyStops => write!(f, "gradient must contain at least one stop"),
            Self::StopOutOfRange => write!(f, "gradient stop offset must be within [0.0, 1.0]"),
            Self::StopsOutOfOrder => write!(f, "gradient stops must be non-decreasing"),
            Self::NonFiniteValue => write!(f, "paint contains NaN or infinite parameter"),
            Self::NegativeRadius => write!(f, "radial gradient radius must be >= 0"),
            Self::SingularTransform => write!(f, "gradient transform matrix is singular"),
        }
    }
}

impl std::error::Error for PaintError {}

/// Paint source for filling or stroking shapes.
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    Solid(Color),
    LinearGradient {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        spread: SpreadMode,
        stops: Vec<GradientStop>,
        transform: Matrix,
    },
    RadialGradient {
        cx: f32,
        cy: f32,
        r: f32,
        fx: f32,
        fy: f32,
        spread: SpreadMode,
        stops: Vec<GradientStop>,
        transform: Matrix,
    },
}

pub fn validate_stops(stops: &[GradientStop]) -> Result<(), PaintError> {
    if stops.is_empty() {
        return Err(PaintError::EmptyStops);
    }
    let mut prev = -1.0_f32;
    for s in stops {
        if !s.offset.is_finite() || !s.color.is_finite() {
            return Err(PaintError::NonFiniteValue);
        }
        if !(0.0..=1.0).contains(&s.offset) {
            return Err(PaintError::StopOutOfRange);
        }
        if s.offset < prev {
            return Err(PaintError::StopsOutOfOrder);
        }
        prev = s.offset;
    }
    Ok(())
}

impl Paint {
    /// Validates paint parameters and gradient stop ordering/bounds.
    pub fn validate(&self) -> Result<(), PaintError> {
        match self {
            Self::Solid(c) => {
                if !c.is_finite() {
                    return Err(PaintError::NonFiniteValue);
                }
                Ok(())
            }
            Self::LinearGradient {
                x1,
                y1,
                x2,
                y2,
                stops,
                transform,
                ..
            } => {
                if !x1.is_finite()
                    || !y1.is_finite()
                    || !x2.is_finite()
                    || !y2.is_finite()
                    || !transform.is_finite()
                {
                    return Err(PaintError::NonFiniteValue);
                }
                transform
                    .invert()
                    .map_err(|_| PaintError::SingularTransform)?;
                validate_stops(stops)
            }
            Self::RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                stops,
                transform,
                ..
            } => {
                if !cx.is_finite()
                    || !cy.is_finite()
                    || !r.is_finite()
                    || !fx.is_finite()
                    || !fy.is_finite()
                    || !transform.is_finite()
                {
                    return Err(PaintError::NonFiniteValue);
                }
                if *r < 0.0 {
                    return Err(PaintError::NegativeRadius);
                }
                transform
                    .invert()
                    .map_err(|_| PaintError::SingularTransform)?;
                validate_stops(stops)
            }
        }
    }

    /// Samples straight RGBA color at device pixel `(px, py)` using pixel center `(px + 0.5, py + 0.5)`.
    #[must_use]
    pub fn sample_pixel(&self, px: u32, py: u32) -> Color {
        self.sample_at(Point::new(px as f32 + 0.5, py as f32 + 0.5))
    }

    /// Samples straight RGBA color at an arbitrary device-space point.
    #[must_use]
    pub fn sample_at(&self, pt: Point) -> Color {
        match self {
            Self::Solid(c) => *c,
            Self::LinearGradient {
                x1,
                y1,
                x2,
                y2,
                spread,
                stops,
                transform,
            } => {
                if stops.is_empty() {
                    return Color::TRANSPARENT;
                }
                let p = match transform.invert() {
                    Ok(inv) => inv.apply(pt),
                    Err(_) => return stops.last().expect("non-empty").color,
                };
                let dx = (*x2 as f64) - (*x1 as f64);
                let dy = (*y2 as f64) - (*y1 as f64);
                let len_sq = dx * dx + dy * dy;
                // SVG 1.1 §13.2.2: zero-length gradient vector uses the color of the last stop.
                if len_sq <= 1e-18 {
                    return stops.last().expect("non-empty").color;
                }
                let t = (((p.x as f64) - (*x1 as f64)) * dx + ((p.y as f64) - (*y1 as f64)) * dy)
                    / len_sq;
                sample_stops(stops, apply_spread(t as f32, *spread))
            }
            Self::RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                spread,
                stops,
                transform,
            } => {
                if stops.is_empty() {
                    return Color::TRANSPARENT;
                }
                if *r <= 1e-12 {
                    return stops.last().expect("non-empty").color;
                }
                let p = match transform.invert() {
                    Ok(inv) => inv.apply(pt),
                    Err(_) => return stops.last().expect("non-empty").color,
                };
                let cx = *cx as f64;
                let cy = *cy as f64;
                let r = *r as f64;
                // SVG 1.1 §13.2.3: if (fx, fy) lies outside the circle, clamp it inside at 0.999 * r.
                let mut fdx = (*fx as f64) - cx;
                let mut fdy = (*fy as f64) - cy;
                let f_dist = (fdx * fdx + fdy * fdy).sqrt();
                if f_dist >= r {
                    let scale = (r * 0.999) / f_dist;
                    fdx *= scale;
                    fdy *= scale;
                }
                let fx_clamped = cx + fdx;
                let fy_clamped = cy + fdy;

                // Solve ||F + s*(P - F) - C||^2 = r^2 for s >= 1 (or ray t = 1/s):
                // In SVG 1.1, gradient parameter t satisfies P = F + t * (Q - F) where ||Q - C|| = r.
                let px = p.x as f64;
                let py = p.y as f64;
                let dx = px - fx_clamped;
                let dy = py - fy_clamped;
                if dx.abs() <= 1e-12 && dy.abs() <= 1e-12 {
                    return sample_stops(stops, apply_spread(0.0, *spread));
                }
                // Let Q = F + u * (P - F) with u > 0 on the circle ||F - C + u * D||^2 = r^2.
                // Then t = 1 / u.
                let a = dx * dx + dy * dy;
                let b = 2.0 * (fdx * dx + fdy * dy);
                let c = fdx * fdx + fdy * fdy - r * r;
                let disc = (b * b - 4.0 * a * c).max(0.0);
                let u = (-b + disc.sqrt()) / (2.0 * a);
                let t = if u <= 1e-12 { 1.0 } else { 1.0 / u };
                sample_stops(stops, apply_spread(t as f32, *spread))
            }
        }
    }
}

/// Paint with per-draw invariants (inverse transform, gradient vector/focal terms) precomputed
/// once per command instead of on every shaded pixel.
pub(crate) enum PreparedPaint<'a> {
    Solid(Color),
    Linear {
        inv: Matrix,
        x1: f64,
        y1: f64,
        dx: f64,
        dy: f64,
        len_sq: f64,
        spread: SpreadMode,
        stops: &'a [GradientStop],
    },
    Radial {
        inv: Matrix,
        fx_clamped: f64,
        fy_clamped: f64,
        fdx: f64,
        fdy: f64,
        c: f64,
        spread: SpreadMode,
        stops: &'a [GradientStop],
    },
}

impl<'a> PreparedPaint<'a> {
    pub(crate) fn prepare(paint: &'a Paint) -> Self {
        match paint {
            Paint::Solid(c) => Self::Solid(*c),
            Paint::LinearGradient {
                x1,
                y1,
                x2,
                y2,
                spread,
                stops,
                transform,
            } => {
                if stops.is_empty() {
                    return Self::Solid(Color::TRANSPARENT);
                }
                let Ok(inv) = transform.invert() else {
                    return Self::Solid(stops.last().expect("non-empty").color);
                };
                let x1 = *x1 as f64;
                let y1 = *y1 as f64;
                let dx = (*x2 as f64) - x1;
                let dy = (*y2 as f64) - y1;
                let len_sq = dx * dx + dy * dy;
                if len_sq <= 1e-18 {
                    return Self::Solid(stops.last().expect("non-empty").color);
                }
                Self::Linear {
                    inv,
                    x1,
                    y1,
                    dx,
                    dy,
                    len_sq,
                    spread: *spread,
                    stops,
                }
            }
            Paint::RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                spread,
                stops,
                transform,
            } => {
                if stops.is_empty() {
                    return Self::Solid(Color::TRANSPARENT);
                }
                if *r <= 1e-12 {
                    return Self::Solid(stops.last().expect("non-empty").color);
                }
                let Ok(inv) = transform.invert() else {
                    return Self::Solid(stops.last().expect("non-empty").color);
                };
                let cx = *cx as f64;
                let cy = *cy as f64;
                let r = *r as f64;
                let mut fdx = (*fx as f64) - cx;
                let mut fdy = (*fy as f64) - cy;
                let f_dist = (fdx * fdx + fdy * fdy).sqrt();
                if f_dist >= r {
                    let scale = (r * 0.999) / f_dist;
                    fdx *= scale;
                    fdy *= scale;
                }
                let fx_clamped = cx + fdx;
                let fy_clamped = cy + fdy;
                let c = fdx * fdx + fdy * fdy - r * r;
                Self::Radial {
                    inv,
                    fx_clamped,
                    fy_clamped,
                    fdx,
                    fdy,
                    c,
                    spread: *spread,
                    stops,
                }
            }
        }
    }

    #[inline]
    pub(crate) fn sample_pixel(&self, px: u32, py: u32) -> Color {
        let pt = Point::new(px as f32 + 0.5, py as f32 + 0.5);
        match *self {
            Self::Solid(c) => c,
            Self::Linear {
                inv,
                x1,
                y1,
                dx,
                dy,
                len_sq,
                spread,
                stops,
            } => {
                let p = inv.apply(pt);
                let t = (((p.x as f64) - x1) * dx + ((p.y as f64) - y1) * dy) / len_sq;
                sample_stops(stops, apply_spread(t as f32, spread))
            }
            Self::Radial {
                inv,
                fx_clamped,
                fy_clamped,
                fdx,
                fdy,
                c,
                spread,
                stops,
            } => {
                let p = inv.apply(pt);
                let px = p.x as f64;
                let py = p.y as f64;
                let dx = px - fx_clamped;
                let dy = py - fy_clamped;
                if dx.abs() <= 1e-12 && dy.abs() <= 1e-12 {
                    return sample_stops(stops, apply_spread(0.0, spread));
                }
                let a = dx * dx + dy * dy;
                let b = 2.0 * (fdx * dx + fdy * dy);
                let disc = (b * b - 4.0 * a * c).max(0.0);
                let u = (-b + disc.sqrt()) / (2.0 * a);
                let t = if u <= 1e-12 { 1.0 } else { 1.0 / u };
                sample_stops(stops, apply_spread(t as f32, spread))
            }
        }
    }
}

#[must_use]
pub fn apply_spread(t: f32, spread: SpreadMode) -> f32 {
    match spread {
        SpreadMode::Pad => t.clamp(0.0, 1.0),
        SpreadMode::Repeat => t - t.floor(),
        SpreadMode::Reflect => {
            let m = t.rem_euclid(2.0);
            if m > 1.0 { 2.0 - m } else { m }
        }
    }
}

#[must_use]
pub fn sample_stops(stops: &[GradientStop], t: f32) -> Color {
    if stops.len() == 1 || t <= stops[0].offset {
        return stops[0].color;
    }
    let last = stops[stops.len() - 1];
    if t >= last.offset {
        return last.color;
    }
    for win in stops.windows(2) {
        let s0 = win[0];
        let s1 = win[1];
        if t <= s1.offset {
            let span = s1.offset - s0.offset;
            if span <= 1e-12 {
                return s1.color;
            }
            let f = ((t - s0.offset) / span).clamp(0.0, 1.0);
            return Color::new(
                s0.color.r + (s1.color.r - s0.color.r) * f,
                s0.color.g + (s1.color.g - s0.color.g) * f,
                s0.color.b + (s1.color.b - s0.color.b) * f,
                s0.color.a + (s1.color.a - s0.color.a) * f,
            );
        }
    }
    last.color
}
