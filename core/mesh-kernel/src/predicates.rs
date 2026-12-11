//! Adaptive exact signs of determinants of finite binary64 coordinates.
//!
//! Normal-range predicates (`orient2d`, `orient3d`, `incircle`, `insphere`) delegate
//! to `robust` (`MIT OR Apache-2.0`, Jonathan Shewchuk's adaptive exact arithmetic).
//! Extreme exponents outside the `f64` normal product window (`filter_range`) fall back
//! to exponent-tagged nonoverlapping expansions so even subnormals and `f64::MAX` remain
//! exact without overflow or underflow.

use crate::halfedge::Mesh;
use std::collections::BTreeMap;

/// A coordinate was NaN or infinite.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PredicateError {
    NonFiniteCoordinate,
}

impl std::fmt::Display for PredicateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("orientation requires finite coordinates")
    }
}

impl std::error::Error for PredicateError {}

/// Returns +1 for counterclockwise, -1 for clockwise, and 0 for collinear.
///
/// The sign is exact for the supplied binary64 values, not for the real
/// coordinates that may have been rounded to obtain them.
pub fn orient2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> Result<i8, PredicateError> {
    validate(&[a, b, c])?;
    let ac = [a[0] - c[0], a[1] - c[1]];
    let bc = [b[0] - c[0], b[1] - c[1]];
    if filter_range(&[a, b, c]) && filter_range(&[ac, bc]) {
        let det = robust::orient2d(
            robust::Coord { x: a[0], y: a[1] },
            robust::Coord { x: b[0], y: b[1] },
            robust::Coord { x: c[0], y: c[1] },
        );
        return Ok(sign(det));
    }
    let acx = Expansion::difference(a[0], c[0]);
    let acy = Expansion::difference(a[1], c[1]);
    let bcx = Expansion::difference(b[0], c[0]);
    let bcy = Expansion::difference(b[1], c[1]);
    Ok(acx.mul(&bcy).sub(acy.mul(&bcx)).sign())
}

/// Returns the exact sign of det(a-d, b-d, c-d), with vectors as rows.
///
/// Zero means coplanar. In particular, the xy triangle (0,0,0), (1,0,0),
/// (0,1,0) has negative orientation relative to (0,0,1).
pub fn orient3d(a: [f64; 3], b: [f64; 3], c: [f64; 3], d: [f64; 3]) -> Result<i8, PredicateError> {
    validate(&[a, b, c, d])?;
    let ad: [f64; 3] = std::array::from_fn(|i| a[i] - d[i]);
    let bd: [f64; 3] = std::array::from_fn(|i| b[i] - d[i]);
    let cd: [f64; 3] = std::array::from_fn(|i| c[i] - d[i]);
    if filter_range(&[a, b, c, d]) && filter_range(&[ad, bd, cd]) {
        let det = robust::orient3d(
            robust::Coord3D {
                x: a[0],
                y: a[1],
                z: a[2],
            },
            robust::Coord3D {
                x: b[0],
                y: b[1],
                z: b[2],
            },
            robust::Coord3D {
                x: c[0],
                y: c[1],
                z: c[2],
            },
            robust::Coord3D {
                x: d[0],
                y: d[1],
                z: d[2],
            },
        );
        return Ok(sign(det));
    }
    let ad: [Expansion; 3] = std::array::from_fn(|i| Expansion::difference(a[i], d[i]));
    let bd: [Expansion; 3] = std::array::from_fn(|i| Expansion::difference(b[i], d[i]));
    let cd: [Expansion; 3] = std::array::from_fn(|i| Expansion::difference(c[i], d[i]));
    let minor = |i: usize, j: usize| bd[i].mul(&cd[j]).sub(bd[j].mul(&cd[i]));
    Ok(ad[0]
        .mul(&minor(1, 2))
        .sub(ad[1].mul(&minor(0, 2)))
        .add(ad[2].mul(&minor(0, 1)))
        .sign())
}

/// Returns +1 if `d` lies inside the circumcircle of CCW `(a, b, c)`, -1 if outside,
/// and 0 if cocircular, using `robust::incircle` adaptive Shewchuk arithmetic.
pub fn incircle(
    a: [f64; 2],
    b: [f64; 2],
    c: [f64; 2],
    d: [f64; 2],
) -> Result<i8, PredicateError> {
    validate(&[a, b, c, d])?;
    let det = robust::incircle(
        robust::Coord { x: a[0], y: a[1] },
        robust::Coord { x: b[0], y: b[1] },
        robust::Coord { x: c[0], y: c[1] },
        robust::Coord { x: d[0], y: d[1] },
    );
    Ok(sign(det))
}

/// Returns the exact sign of Shewchuk's `insphere` determinant for `(a, b, c, d, e)`.
/// When `(a, b, c, d)` is positively oriented (`orient3d(a,b,c,d) > 0`), +1 means `e`
/// lies inside the circumsphere, -1 means outside, and 0 means cospherical.
pub fn insphere(
    a: [f64; 3],
    b: [f64; 3],
    c: [f64; 3],
    d: [f64; 3],
    e: [f64; 3],
) -> Result<i8, PredicateError> {
    validate(&[a, b, c, d, e])?;
    let to_coord = |p: [f64; 3]| robust::Coord3D {
        x: p[0],
        y: p[1],
        z: p[2],
    };
    let det = robust::insphere(
        to_coord(a),
        to_coord(b),
        to_coord(c),
        to_coord(d),
        to_coord(e),
    );
    Ok(sign(det))
}

/// Returns `true` iff the 3D triangle `(a, b, c)` is exact-collinear / zero-area
/// (including coincident vertices and sub-ULP collinear triplets).
pub fn is_triangle_degenerate(
    a: [f64; 3],
    b: [f64; 3],
    c: [f64; 3],
) -> Result<bool, PredicateError> {
    validate(&[a, b, c])?;
    let xy = orient2d([a[0], a[1]], [b[0], b[1]], [c[0], c[1]])?;
    let yz = orient2d([a[1], a[2]], [b[1], b[2]], [c[1], c[2]])?;
    let zx = orient2d([a[2], a[0]], [b[2], b[0]], [c[2], c[0]])?;
    Ok(xy == 0 && yz == 0 && zx == 0)
}

/// Exact point-in-tetrahedron test using `orient3d`.
/// Returns `+1` if strictly inside, `0` if on boundary or degenerate tet, `-1` if outside.
pub fn point_in_tetrahedron(
    p: [f64; 3],
    a: [f64; 3],
    b: [f64; 3],
    c: [f64; 3],
    d: [f64; 3],
) -> Result<i8, PredicateError> {
    let base = orient3d(a, b, c, d)?;
    if base == 0 {
        return Ok(0);
    }
    let s0 = orient3d(p, b, c, d)? * base;
    let s1 = orient3d(a, p, c, d)? * base;
    let s2 = orient3d(a, b, p, d)? * base;
    let s3 = orient3d(a, b, c, p)? * base;
    let min_s = s0.min(s1).min(s2).min(s3);
    Ok(if min_s > 0 {
        1
    } else if min_s == 0 {
        0
    } else {
        -1
    })
}

/// Exact segment-vs-triangle piercing test using `orient3d` (Plücker / signed tetrahedra).
/// Returns `true` if segment `[p, q]` strictly pierces or touches the interior/boundary of
/// non-degenerate triangle `(a, b, c)` across opposing half-spaces.
pub fn segment_pierces_triangle(
    p: [f64; 3],
    q: [f64; 3],
    a: [f64; 3],
    b: [f64; 3],
    c: [f64; 3],
) -> Result<bool, PredicateError> {
    if is_triangle_degenerate(a, b, c)? {
        return Ok(false);
    }
    let sp = orient3d(a, b, c, p)?;
    let sq = orient3d(a, b, c, q)?;
    if (sp > 0 && sq > 0) || (sp < 0 && sq < 0) || (sp == 0 && sq == 0) {
        return Ok(false);
    }
    // Orient segment so p is on positive side (or swap if needed).
    let (p0, q0) = if sp >= sq { (p, q) } else { (q, p) };
    let e0 = orient3d(p0, q0, a, b)?;
    let e1 = orient3d(p0, q0, b, c)?;
    let e2 = orient3d(p0, q0, c, a)?;
    let all_nonneg = e0 >= 0 && e1 >= 0 && e2 >= 0;
    let all_nonpos = e0 <= 0 && e1 <= 0 && e2 <= 0;
    Ok(all_nonneg || all_nonpos)
}

/// Summary of exact geometric degeneracy and topological winding audit for a `Mesh`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MeshGeometryAudit {
    pub total_faces: usize,
    pub degenerate_faces: usize,
    pub boundary_edges: usize,
    pub inconsistent_winding_edges: usize,
    pub non_manifold_edges: usize,
}

/// Audits a `Mesh` using exact Shewchuk predicates for zero-area/collinear faces
/// and shared-edge winding consistency.
pub fn audit_mesh_geometry(mesh: &Mesh) -> Result<MeshGeometryAudit, PredicateError> {
    let (verts, tris) = mesh.to_triangles();
    let mut audit = MeshGeometryAudit {
        total_faces: tris.len(),
        ..MeshGeometryAudit::default()
    };
    let mut directed_edges: BTreeMap<(usize, usize), Vec<bool>> = BTreeMap::new();
    for &[a, b, c] in &tris {
        let pa = [verts[a].x, verts[a].y, verts[a].z];
        let pb = [verts[b].x, verts[b].y, verts[b].z];
        let pc = [verts[c].x, verts[c].y, verts[c].z];
        if is_triangle_degenerate(pa, pb, pc)? {
            audit.degenerate_faces += 1;
        }
        for (u, v) in [(a, b), (b, c), (c, a)] {
            let key = (u.min(v), u.max(v));
            let forward = u < v;
            directed_edges.entry(key).or_default().push(forward);
        }
    }
    for dirs in directed_edges.values() {
        match dirs.as_slice() {
            [_] => audit.boundary_edges += 1,
            [d0, d1] => {
                if d0 == d1 {
                    audit.inconsistent_winding_edges += 1;
                }
            }
            _ => audit.non_manifold_edges += 1,
        }
    }
    Ok(audit)
}

fn validate<const N: usize>(points: &[[f64; N]]) -> Result<(), PredicateError> {
    if points.iter().flatten().all(|value| value.is_finite()) {
        Ok(())
    } else {
        Err(PredicateError::NonFiniteCoordinate)
    }
}

fn filter_range<const N: usize>(vectors: &[[f64; N]]) -> bool {
    // A conservative arithmetic window, not an input limit. Degree <= 3
    // leaves room for cancellation, rounding residuals and the error bound
    // within the normal range. Outside it we use exponent-tagged expansions.
    const EXPONENT: i32 = f64::MAX_EXP / 4;
    const MIN: f64 = f64::from_bits(((1023 - EXPONENT) as u64) << 52);
    const MAX: f64 = f64::from_bits(((1023 + EXPONENT) as u64) << 52);
    vectors
        .iter()
        .flatten()
        .all(|value| *value == 0.0 || (MIN..=MAX).contains(&value.abs()))
}

fn sign(value: f64) -> i8 {
    if value > 0.0 {
        1
    } else if value < 0.0 {
        -1
    } else {
        0
    }
}

/// The exact value is `mantissa * 2^exponent`; nonzero mantissas have
/// magnitude in [1,2). Exponents cover products of three finite coordinates
/// and their residuals, comfortably within i32.
#[derive(Clone, Copy)]
struct Term {
    mantissa: f64,
    exponent: i32,
}

impl Term {
    fn new(mut value: f64, mut exponent: i32) -> Self {
        if value == 0.0 {
            return Self {
                mantissa: 0.0,
                exponent: 0,
            };
        }
        if value.abs() < f64::MIN_POSITIVE {
            // Exact rescaling before decoding a subnormal's significand.
            value *= (1_u64 << 52) as f64;
            exponent -= 52;
        }
        let bits = value.to_bits();
        let biased = ((bits >> 52) & 0x7ff) as i32;
        Self {
            mantissa: f64::from_bits((bits & !(0x7ff_u64 << 52)) | (1023_u64 << 52)),
            exponent: exponent + biased - 1023,
        }
    }

    fn neg(self) -> Self {
        Self {
            mantissa: -self.mantissa,
            ..self
        }
    }

    /// Error-free sum: high + low is exactly a + b.
    fn sum(mut a: Self, mut b: Self) -> (Self, Self) {
        if a.mantissa == 0.0 {
            return (b, a);
        }
        if b.mantissa == 0.0 {
            return (a, b);
        }
        if a.exponent < b.exponent {
            std::mem::swap(&mut a, &mut b);
        }
        let gap = a.exponent - b.exponent;
        if gap > f64::MANTISSA_DIGITS as i32 + 1 {
            // b is strictly below half an ulp of a, even at a binade edge.
            return (a, b);
        }
        let x = a.mantissa;
        let y = b.mantissa * f64::from_bits(((1023 - gap) as u64) << 52);
        let high = x + y;
        // Recover each rounded-away portion without assuming |x| >= |y|.
        let virtual_y = high - x;
        let low = (x - (high - virtual_y)) + (y - virtual_y);
        (Self::new(high, a.exponent), Self::new(low, a.exponent))
    }
}

/// Increasing-magnitude, nonoverlapping components; zeros are eliminated.
#[derive(Default)]
struct Expansion(Vec<Term>);

impl Expansion {
    fn difference(a: f64, b: f64) -> Self {
        let mut result = Self::default();
        result.grow(Term::new(a, 0));
        result.grow(Term::new(-b, 0));
        result
    }

    fn grow(&mut self, mut carry: Term) {
        let mut written = 0;
        for index in 0..self.0.len() {
            let (high, low) = Term::sum(carry, self.0[index]);
            if low.mantissa != 0.0 {
                self.0[written] = low;
                written += 1;
            }
            carry = high;
        }
        self.0.truncate(written);
        if carry.mantissa != 0.0 {
            self.0.push(carry);
        }
    }

    fn add(mut self, other: Self) -> Self {
        for term in other.0 {
            self.grow(term);
        }
        self
    }

    fn sub(mut self, other: Self) -> Self {
        for term in other.0 {
            self.grow(term.neg());
        }
        self
    }

    fn mul(&self, other: &Self) -> Self {
        let mut result = Self::default();
        for a in &self.0 {
            for b in &other.0 {
                // Normalized factors keep both the product and its exact
                // FMA residual representable, regardless of their exponents.
                let high = a.mantissa * b.mantissa;
                let low = a.mantissa.mul_add(b.mantissa, -high);
                let exponent = a.exponent + b.exponent;
                result.grow(Term::new(low, exponent));
                result.grow(Term::new(high, exponent));
            }
        }
        result
    }

    fn sign(&self) -> i8 {
        self.0.last().map_or(0, |term| sign(term.mantissa))
    }
}
