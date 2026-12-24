//! 1D and 2D blend space weighting over authored sample positions.

use crate::AnimError;

/// Up to three samples and their weights; the weights sum to one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlendWeights {
    samples: [(u16, f64); 3],
    len: u8,
}

impl BlendWeights {
    pub(crate) const EMPTY: Self = Self {
        samples: [(0, 0.0); 3],
        len: 0,
    };

    pub(crate) fn single(sample: u16) -> Self {
        let mut out = Self::EMPTY;
        out.push(sample, 1.0);
        out
    }

    fn push(&mut self, sample: u16, weight: f64) {
        if weight > 0.0 {
            self.samples[usize::from(self.len)] = (sample, weight);
            self.len += 1;
        }
    }

    /// `(sample index, weight)` pairs with non-zero weight.
    pub fn as_slice(&self) -> &[(u16, f64)] {
        &self.samples[..usize::from(self.len)]
    }
}

#[derive(Debug, Clone)]
enum Shape {
    Line {
        /// `(position, sample)` sorted by position.
        points: Vec<(f64, u16)>,
    },
    Plane {
        /// Positions scaled so both axes span one unit.
        points: Vec<[f64; 2]>,
        scale: [f64; 2],
        triangles: Vec<[u16; 3]>,
        hull: Vec<[u16; 2]>,
    },
}

/// Sample positions of a blend space, ready to be queried.
#[derive(Debug, Clone)]
pub struct BlendGeometry {
    shape: Shape,
}

fn orient(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

/// Positive when `d` lies inside the circle through the counter-clockwise
/// triangle `a b c`.
fn in_circle(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> f64 {
    let row = |p: [f64; 2]| {
        let (x, y) = (p[0] - d[0], p[1] - d[1]);
        [x, y, x * x + y * y]
    };
    let (a, b, c) = (row(a), row(b), row(c));
    a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
        + a[2] * (b[0] * c[1] - b[1] * c[0])
}

const FLAT: f64 = 1e-9;

/// Delaunay triangulation: a sweep over sorted points, then edge flips.
fn triangulate(points: &[[f64; 2]]) -> Result<Vec<[u16; 3]>, AnimError> {
    let p = |i: u16| points[usize::from(i)];
    let mut order: Vec<u16> = (0..points.len() as u16).collect();
    order.sort_by(|&a, &b| {
        p(a)[0]
            .total_cmp(&p(b)[0])
            .then(p(a)[1].total_cmp(&p(b)[1]))
    });
    let apex = (2..order.len())
        .find(|&i| orient(p(order[0]), p(order[1]), p(order[i])).abs() > FLAT)
        .ok_or_else(|| {
            AnimError::InvalidInput(
                "2D blend space samples lie on one line; give one axis instead".into(),
            )
        })?;

    let c = order[apex];
    let mut triangles: Vec<[u16; 3]> = Vec::new();
    let left = orient(p(order[0]), p(order[1]), p(c)) > 0.0;
    for pair in order[..apex].windows(2) {
        triangles.push(if left {
            [pair[0], pair[1], c]
        } else {
            [pair[1], pair[0], c]
        });
    }
    // Counter-clockwise hull.
    let mut hull: Vec<u16> = order[..apex].to_vec();
    if !left {
        hull.reverse();
    }
    hull.push(c);

    for &next in &order[apex + 1..] {
        let n = hull.len();
        let visible: Vec<bool> = (0..n)
            .map(|i| orient(p(hull[i]), p(hull[(i + 1) % n]), p(next)) < -FLAT)
            .collect();
        let Some(first) = (0..n).find(|&i| visible[i] && !visible[(i + n - 1) % n]) else {
            return Err(AnimError::InvalidInput(
                "2D blend space samples are too close to degenerate to triangulate".into(),
            ));
        };
        let mut run = 0;
        while visible[(first + run) % n] {
            let a = hull[(first + run) % n];
            let b = hull[(first + run + 1) % n];
            triangles.push([b, a, next]);
            run += 1;
        }
        // Keep the run's two end vertices and put the new point between them.
        let mut grown = Vec::with_capacity(n + 1);
        for k in 0..=n - run {
            grown.push(hull[(first + run + k) % n]);
        }
        grown.push(next);
        hull = grown;
    }

    let limit = points.len() * points.len() * points.len();
    for _ in 0..limit {
        if !flip_one(points, &mut triangles) {
            break;
        }
    }
    Ok(triangles)
}

fn flip_one(points: &[[f64; 2]], triangles: &mut [[u16; 3]]) -> bool {
    let p = |i: u16| points[usize::from(i)];
    for i in 0..triangles.len() {
        for e in 0..3 {
            let t = triangles[i];
            let (a, b, c) = (t[e], t[(e + 1) % 3], t[(e + 2) % 3]);
            for j in i + 1..triangles.len() {
                let u = triangles[j];
                let Some(k) = (0..3).find(|&k| u[k] == b && u[(k + 1) % 3] == a) else {
                    continue;
                };
                let d = u[(k + 2) % 3];
                if in_circle(p(a), p(b), p(c), p(d)) > FLAT
                    && orient(p(c), p(a), p(d)) > FLAT
                    && orient(p(d), p(b), p(c)) > FLAT
                {
                    triangles[i] = [c, a, d];
                    triangles[j] = [d, b, c];
                    return true;
                }
            }
        }
    }
    false
}

impl BlendGeometry {
    pub fn line(positions: &[f64]) -> Result<Self, AnimError> {
        if positions.is_empty() || positions.len() > usize::from(u16::MAX) {
            return Err(AnimError::InvalidInput(
                "a blend space needs at least one sample".into(),
            ));
        }
        if positions.iter().any(|p| !p.is_finite()) {
            return Err(AnimError::NonFinite("blend sample position".into()));
        }
        let mut points: Vec<(f64, u16)> = positions.iter().copied().zip(0..).collect();
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        if points.windows(2).any(|w| w[0].0 == w[1].0) {
            return Err(AnimError::InvalidInput(
                "two blend samples share a position".into(),
            ));
        }
        Ok(Self {
            shape: Shape::Line { points },
        })
    }

    pub fn plane(positions: &[[f64; 2]]) -> Result<Self, AnimError> {
        if positions.len() < 3 || positions.len() > 256 {
            return Err(AnimError::InvalidInput(
                "a 2D blend space needs between 3 and 256 samples".into(),
            ));
        }
        if positions.iter().flatten().any(|p| !p.is_finite()) {
            return Err(AnimError::NonFinite("blend sample position".into()));
        }
        let scale = [0, 1].map(|axis| {
            let lo = positions.iter().map(|p| p[axis]).fold(f64::MAX, f64::min);
            let hi = positions.iter().map(|p| p[axis]).fold(f64::MIN, f64::max);
            if hi > lo { 1.0 / (hi - lo) } else { 1.0 }
        });
        let points: Vec<[f64; 2]> = positions
            .iter()
            .map(|p| [p[0] * scale[0], p[1] * scale[1]])
            .collect();
        for (i, a) in points.iter().enumerate() {
            if points[..i]
                .iter()
                .any(|b| (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6)
            {
                return Err(AnimError::InvalidInput(
                    "two blend samples share a position".into(),
                ));
            }
        }
        let triangles = triangulate(&points)?;
        let edges: Vec<[u16; 2]> = triangles
            .iter()
            .flat_map(|t| [[t[0], t[1]], [t[1], t[2]], [t[2], t[0]]])
            .collect();
        let hull = edges
            .iter()
            .filter(|e| !edges.contains(&[e[1], e[0]]))
            .copied()
            .collect();
        Ok(Self {
            shape: Shape::Plane {
                points,
                scale,
                triangles,
                hull,
            },
        })
    }

    /// Weights at a query position (`y` is ignored by a 1D space). Queries
    /// outside the samples clamp to the nearest point of their hull, measuring
    /// each axis as a fraction of the range its samples cover, so that axes in
    /// different units count alike.
    pub fn weights(&self, x: f64, y: f64) -> BlendWeights {
        let mut out = BlendWeights::EMPTY;
        match &self.shape {
            Shape::Line { points } => {
                let i = points.partition_point(|p| p.0 <= x);
                if i == 0 {
                    out.push(points[0].1, 1.0);
                } else if i == points.len() {
                    out.push(points[i - 1].1, 1.0);
                } else {
                    let (x0, a) = points[i - 1];
                    let (x1, b) = points[i];
                    let t = (x - x0) / (x1 - x0);
                    out.push(a, 1.0 - t);
                    out.push(b, t);
                }
            }
            Shape::Plane {
                points,
                scale,
                triangles,
                hull,
            } => {
                let q = [x * scale[0], y * scale[1]];
                let p = |i: u16| points[usize::from(i)];
                for t in triangles {
                    let [a, b, c] = t.map(p);
                    let area = orient(a, b, c);
                    let mut w = [orient(b, c, q), orient(c, a, q), orient(a, b, q)];
                    if w.iter().all(|&v| v >= -1e-12) {
                        for v in &mut w {
                            *v = (*v / area).max(0.0);
                        }
                        let sum: f64 = w.iter().sum();
                        for (&sample, v) in t.iter().zip(w) {
                            out.push(sample, v / sum);
                        }
                        return out;
                    }
                }
                let mut best = (f64::MAX, [0u16; 2], 0.0);
                for edge in hull {
                    let [a, b] = edge.map(p);
                    let d = [b[0] - a[0], b[1] - a[1]];
                    let t = (((q[0] - a[0]) * d[0] + (q[1] - a[1]) * d[1])
                        / (d[0] * d[0] + d[1] * d[1]))
                        .clamp(0.0, 1.0);
                    let off = [a[0] + d[0] * t - q[0], a[1] + d[1] * t - q[1]];
                    let distance = off[0] * off[0] + off[1] * off[1];
                    if distance < best.0 {
                        best = (distance, *edge, t);
                    }
                }
                out.push(best.1[0], 1.0 - best.2);
                out.push(best.1[1], best.2);
            }
        }
        out
    }
}
