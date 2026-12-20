//! Many-light sampling with a conservative-importance light tree.
//!
//! Pure CPU (`std`-only) light tree after Conty Estevez & Kulla, "Importance Sampling of
//! Many Lights with Adaptive Tree Splitting" (2018), in the formulation popularised by pbrt-v4:
//!
//! - Every light carries a world-space [`Aabb`] and an orientation [`LtCone`] (`axis`,
//!   `theta_o` = spread of normals, `theta_e` = emission falloff beyond the normals).
//! - [`LightTree::build`] splits binary nodes with the surface-area-orientation heuristic
//!   (SAOH) over 12 buckets per axis. Cones are merged with the Conty-Kulla bounding-cone
//!   union. Every leaf holds exactly one light. The build is deterministic: the partition
//!   is stable, ties prefer the lowest axis and split, and the fallback split works on prims
//!   sorted by index.
//! - [`LightTree::sample`] descends from the root and chooses a child with probability
//!   proportional to its conservative importance
//!   `power * max(0, cos(theta')) * max(0, cos(theta_i')) / d^2`, with `d^2` clamped to the
//!   squared half node diagonal. It rescales `u` at every level.
//! - [`LightTree::pdf`] replays the same traversal for one light, so the result equals the
//!   pdf returned by `sample` bit for bit.
//!
//! Conservative bounds can give an interior node nonzero importance while both of its
//! children are zero. In that case the traversal splits by child power. Probabilities stay
//! normalised and every light keeps a pdf that matches what `sample` would return. Only a
//! root with zero importance (for example every light behind the surface) yields `None`.

use std::f64::consts::{FRAC_PI_2, PI};
use std::fmt;

/// Number of SAOH buckets per axis.
pub const SAOH_BUCKETS: usize = 12;

/// Largest `f64` strictly below `1.0`.
const ONE_MINUS_EPSILON: f64 = 1.0 - f64::EPSILON / 2.0;

/// Sentinel parent index for the root node.
const NO_PARENT: usize = usize::MAX;

type V3 = [f64; 3];

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn scale(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn length(a: V3) -> f64 {
    dot(a, a).sqrt()
}

fn all_finite(a: V3) -> bool {
    a.iter().all(|c| c.is_finite())
}

/// Normalises `a`, or returns `None` for zero-length or non-finite input.
fn normalize(a: V3) -> Option<V3> {
    if !all_finite(a) {
        return None;
    }
    let len = length(a);
    if len > 0.0 && len.is_finite() {
        Some(scale(a, 1.0 / len))
    } else {
        None
    }
}

/// Angle between two vectors in `[0, pi]`, accurate near `0` and `pi` (unlike `acos`).
fn angle_between(a: V3, b: V3) -> f64 {
    length(cross(a, b)).atan2(dot(a, b))
}

/// Any unit vector perpendicular to the unit vector `a`.
fn any_perpendicular(a: V3) -> V3 {
    let helper = if a[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    normalize(cross(a, helper)).unwrap_or([0.0, 0.0, 1.0])
}

/// Axis-aligned bounding box with inclusive `min` and `max` corners.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    /// Minimum corner.
    pub min: [f64; 3],
    /// Maximum corner.
    pub max: [f64; 3],
}

impl Aabb {
    /// Box spanning `min` to `max`.
    pub const fn new(min: [f64; 3], max: [f64; 3]) -> Self {
        Self { min, max }
    }

    /// Degenerate box at a single point.
    pub const fn point(p: [f64; 3]) -> Self {
        Self { min: p, max: p }
    }

    /// True when both corners are finite and `min <= max` on every axis.
    pub fn is_valid(&self) -> bool {
        all_finite(self.min) && all_finite(self.max) && (0..3).all(|k| self.min[k] <= self.max[k])
    }

    /// Smallest box containing `self` and `other`.
    pub fn union(&self, other: &Self) -> Self {
        let mut out = *self;
        for k in 0..3 {
            out.min[k] = out.min[k].min(other.min[k]);
            out.max[k] = out.max[k].max(other.max[k]);
        }
        out
    }

    /// Box centre.
    pub fn centroid(&self) -> [f64; 3] {
        [
            0.5 * (self.min[0] + self.max[0]),
            0.5 * (self.min[1] + self.max[1]),
            0.5 * (self.min[2] + self.max[2]),
        ]
    }

    /// `max - min`.
    pub fn diagonal(&self) -> [f64; 3] {
        sub(self.max, self.min)
    }

    /// Total surface area of the six faces.
    pub fn surface_area(&self) -> f64 {
        let d = self.diagonal();
        2.0 * (d[0] * d[1] + d[1] * d[2] + d[2] * d[0])
    }

    /// True when `p` lies inside the box or on its boundary.
    pub fn contains_point(&self, p: [f64; 3]) -> bool {
        (0..3).all(|k| self.min[k] <= p[k] && p[k] <= self.max[k])
    }

    /// True when `other` lies entirely inside `self`.
    pub fn contains_box(&self, other: &Self) -> bool {
        self.contains_point(other.min) && self.contains_point(other.max)
    }
}

/// Orientation bounding cone: emitter normals lie within `theta_o` of `axis`, and emission
/// falls to zero `theta_e` beyond those normals.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LtCone {
    /// Unit cone axis.
    pub axis: [f64; 3],
    /// Normal spread around `axis`, in `[0, pi]`.
    pub theta_o: f64,
    /// Emission spread beyond the normal bound, in `[0, pi]`.
    pub theta_e: f64,
}

impl LtCone {
    /// Conty-Kulla bounding-cone union. The result bounds every normal of both inputs and
    /// keeps the larger emission spread.
    pub fn union(&self, other: &Self) -> Self {
        let (a, b) = if other.theta_o > self.theta_o {
            (other, self)
        } else {
            (self, other)
        };
        let theta_e = a.theta_e.max(b.theta_e);
        let theta_d = angle_between(a.axis, b.axis);
        if (theta_d + b.theta_o).min(PI) <= a.theta_o {
            return Self {
                axis: a.axis,
                theta_o: a.theta_o,
                theta_e,
            };
        }
        let theta_o = 0.5 * (a.theta_o + theta_d + b.theta_o);
        if theta_o >= PI {
            return Self {
                axis: a.axis,
                theta_o: PI,
                theta_e,
            };
        }
        // Rotate a.axis towards b.axis by theta_r inside their common plane.
        let theta_r = theta_o - a.theta_o;
        let ortho = sub(b.axis, scale(a.axis, dot(a.axis, b.axis)));
        let w = normalize(ortho).unwrap_or_else(|| any_perpendicular(a.axis));
        let (s, c) = theta_r.sin_cos();
        let axis = [
            a.axis[0] * c + w[0] * s,
            a.axis[1] * c + w[1] * s,
            a.axis[2] * c + w[2] * s,
        ];
        let axis = normalize(axis).unwrap_or(a.axis);
        Self {
            axis,
            theta_o,
            theta_e,
        }
    }

    /// Solid-angle orientation measure `M_omega` used by the SAOH.
    ///
    /// Emission falloff is `cos(theta_p).max(0)`, which is zero past `pi / 2`, so
    /// `theta_e` is clamped to `pi / 2` here; otherwise the closed form would subtract
    /// the negative cosine lobe and shrink (even zero) the measure of wide emitters.
    pub fn orientation_measure(&self) -> f64 {
        let theta_o = self.theta_o;
        let theta_w = (theta_o + self.theta_e.min(FRAC_PI_2)).min(PI);
        let (sin_o, cos_o) = theta_o.sin_cos();
        2.0 * PI * (1.0 - cos_o)
            + FRAC_PI_2
                * (2.0 * theta_w * sin_o - (theta_o - 2.0 * theta_w).cos() - 2.0 * theta_o * sin_o
                    + cos_o)
    }
}

/// One emitter as seen by the light tree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightPrim {
    /// Representative position. Must lie inside `bounds`.
    pub position: [f64; 3],
    /// Emitted power. Must be finite and positive.
    pub power: f64,
    /// World-space extent of the emitter.
    pub bounds: Aabb,
    /// Emitter normal axis. Normalised by [`LightTree::build`].
    pub axis: [f64; 3],
    /// Normal spread around `axis`, in `[0, pi]`.
    pub theta_o: f64,
    /// Emission spread beyond the normal bound, in `[0, pi]`.
    pub theta_e: f64,
}

impl LightPrim {
    /// Isotropic point light (`theta_o = pi`, `theta_e = pi / 2`).
    pub fn point(position: [f64; 3], power: f64) -> Self {
        Self {
            position,
            power,
            bounds: Aabb::point(position),
            axis: [0.0, 0.0, 1.0],
            theta_o: PI,
            theta_e: FRAC_PI_2,
        }
    }

    /// Point light emitting into a cone around `axis` (`theta_o = 0`, `theta_e` = half angle).
    pub fn spot(position: [f64; 3], power: f64, axis: [f64; 3], half_angle: f64) -> Self {
        Self {
            position,
            power,
            bounds: Aabb::point(position),
            axis,
            theta_o: 0.0,
            theta_e: half_angle,
        }
    }

    /// One-sided cosine emitter covering `bounds` and facing `normal`.
    pub fn area(bounds: Aabb, power: f64, normal: [f64; 3]) -> Self {
        Self {
            position: bounds.centroid(),
            power,
            bounds,
            axis: normal,
            theta_o: 0.0,
            theta_e: FRAC_PI_2,
        }
    }

    /// Orientation cone of this light.
    pub fn cone(&self) -> LtCone {
        LtCone {
            axis: self.axis,
            theta_o: self.theta_o,
            theta_e: self.theta_e,
        }
    }

    /// Checks the light and returns a copy with a unit axis.
    fn validated(&self, index: usize) -> Result<Self, LtError> {
        if !all_finite(self.position) {
            return Err(LtError::NonFinitePosition { index });
        }
        if !self.power.is_finite() || self.power <= 0.0 {
            return Err(LtError::InvalidPower { index });
        }
        if !self.bounds.is_valid() || !self.bounds.contains_point(self.position) {
            return Err(LtError::InvalidBounds { index });
        }
        let axis = normalize(self.axis).ok_or(LtError::InvalidAxis { index })?;
        for theta in [self.theta_o, self.theta_e] {
            if !(0.0..=PI).contains(&theta) {
                return Err(LtError::ThetaOutOfRange { index });
            }
        }
        Ok(Self { axis, ..*self })
    }
}

/// Node link: two children or one light.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LtLink {
    /// Interior node with `left` and `right` node indices.
    Children {
        /// Left child node index.
        left: usize,
        /// Right child node index.
        right: usize,
    },
    /// Leaf holding the light at this index of [`LightTree::prims`].
    Prim(usize),
}

/// Light tree node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LtNode {
    /// Union of the subtree's light bounds.
    pub bounds: Aabb,
    /// Union of the subtree's orientation cones.
    pub cone: LtCone,
    /// Sum of the subtree's light power.
    pub power: f64,
    /// Children or the held light.
    pub child_or_prim: LtLink,
}

/// Result of [`LightTree::sample`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightSample {
    /// Index into the light list passed to [`LightTree::build`].
    pub index: usize,
    /// Discrete probability of choosing this light.
    pub pdf: f64,
}

/// Light-tree build and query errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LtError {
    /// No lights were supplied.
    Empty,
    /// A light position has a NaN or infinite component.
    NonFinitePosition {
        /// Offending light index.
        index: usize,
    },
    /// A light power is NaN, infinite, zero or negative.
    InvalidPower {
        /// Offending light index.
        index: usize,
    },
    /// Light bounds are non-finite, inverted or do not contain the position.
    InvalidBounds {
        /// Offending light index.
        index: usize,
    },
    /// A light axis is zero-length or non-finite.
    InvalidAxis {
        /// Offending light index.
        index: usize,
    },
    /// `theta_o` or `theta_e` lies outside `[0, pi]` or is NaN.
    ThetaOutOfRange {
        /// Offending light index.
        index: usize,
    },
    /// The summed power of all lights, or of any tree node, overflows to infinity.
    TotalPowerOverflow,
    /// The shading point has a NaN or infinite component.
    NonFiniteShadingPoint,
    /// The shading normal is non-finite. A zero normal means "no normal".
    InvalidNormal,
    /// `u` lies outside `[0, 1)` or is NaN.
    UOutOfRange,
    /// `pdf` was asked about a light that is not in the tree.
    LightIndexOutOfRange {
        /// Requested light index.
        index: usize,
        /// Number of lights in the tree.
        len: usize,
    },
}

impl fmt::Display for LtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "light tree needs at least one light"),
            Self::NonFinitePosition { index } => {
                write!(f, "light {index} has a non-finite position")
            }
            Self::InvalidPower { index } => {
                write!(f, "light {index} power must be finite and positive")
            }
            Self::InvalidBounds { index } => write!(
                f,
                "light {index} bounds must be finite, ordered and contain the position"
            ),
            Self::InvalidAxis { index } => {
                write!(f, "light {index} axis must be finite and nonzero")
            }
            Self::ThetaOutOfRange { index } => {
                write!(f, "light {index} theta_o and theta_e must lie in [0, pi]")
            }
            Self::TotalPowerOverflow => write!(f, "total light power must be finite"),
            Self::NonFiniteShadingPoint => write!(f, "shading point must be finite"),
            Self::InvalidNormal => write!(f, "shading normal must be finite"),
            Self::UOutOfRange => write!(f, "u must lie in [0, 1)"),
            Self::LightIndexOutOfRange { index, len } => {
                write!(f, "light index {index} is out of range for {len} lights")
            }
        }
    }
}

impl std::error::Error for LtError {}

/// Validated shading query: point plus optional unit normal.
#[derive(Clone, Copy)]
struct Query {
    p: V3,
    n: Option<V3>,
}

impl Query {
    fn new(p: V3, n: V3) -> Result<Self, LtError> {
        if !all_finite(p) {
            return Err(LtError::NonFiniteShadingPoint);
        }
        if !all_finite(n) {
            return Err(LtError::InvalidNormal);
        }
        let n = if n == [0.0; 3] {
            None
        } else {
            Some(normalize(n).ok_or(LtError::InvalidNormal)?)
        };
        Ok(Self { p, n })
    }
}

/// Conservative importance of a node for a shading query.
fn importance(bounds: &Aabb, cone: &LtCone, power: f64, q: &Query) -> f64 {
    let pc = bounds.centroid();
    let to_p = sub(q.p, pc);
    let d2_raw = dot(to_p, to_p);
    let half_diag = 0.5 * length(bounds.diagonal());
    let d2 = d2_raw.max(half_diag * half_diag);

    // Angle subtended by the bounds' sphere seen from p (pi when p is inside).
    let inside = bounds.contains_point(q.p) || d2_raw <= half_diag * half_diag;
    let (cos_p, cos_i) = if inside {
        (1.0, 1.0)
    } else {
        let d = d2_raw.sqrt();
        let theta_b = (half_diag / d).clamp(0.0, 1.0).asin();
        let wi = scale(to_p, 1.0 / d);
        let theta_w = angle_between(cone.axis, wi);
        let theta_p = (theta_w - cone.theta_o - theta_b).max(0.0);
        if theta_p > cone.theta_e {
            return 0.0;
        }
        let cos_i = match q.n {
            Some(n) => {
                let theta_i = angle_between(n, scale(wi, -1.0));
                (theta_i - theta_b).max(0.0).cos().max(0.0)
            }
            None => 1.0,
        };
        (theta_p.cos().max(0.0), cos_i)
    };
    let num = power * cos_p * cos_i;
    // NaN (e.g. `inf * 0`) must never leak into sampling.
    if num.is_nan() || num <= 0.0 {
        0.0
    } else if d2 == 0.0 {
        f64::INFINITY
    } else {
        num / d2
    }
}

/// Probability of descending into the left child.
fn left_probability(i_left: f64, i_right: f64, p_left: f64, p_right: f64) -> f64 {
    match (i_left.is_infinite(), i_right.is_infinite()) {
        (true, true) => return 0.5,
        (true, false) => return 1.0,
        (false, true) => return 0.0,
        (false, false) => {}
    }
    let sum = i_left + i_right;
    if sum > 0.0 && sum.is_finite() {
        i_left / sum
    } else if sum > 0.0 {
        let (l, r) = (0.5 * i_left, 0.5 * i_right);
        l / (l + r)
    } else if (p_left + p_right).is_finite() {
        p_left / (p_left + p_right)
    } else {
        let (l, r) = (0.5 * p_left, 0.5 * p_right);
        l / (l + r)
    }
}

/// Per-bucket SAOH accumulator.
#[derive(Clone, Copy)]
struct Bucket {
    bounds: Aabb,
    cone: LtCone,
    power: f64,
    count: usize,
}

impl Bucket {
    fn add(&mut self, prim: &LightPrim) {
        if self.count == 0 {
            self.bounds = prim.bounds;
            self.cone = prim.cone();
            self.power = prim.power;
        } else {
            self.bounds = self.bounds.union(&prim.bounds);
            self.cone = self.cone.union(&prim.cone());
            self.power += prim.power;
        }
        self.count += 1;
    }

    fn merge(&self, other: &Self) -> Self {
        let mut out = *self;
        if other.count == 0 {
            return out;
        }
        if out.count == 0 {
            return *other;
        }
        out.bounds = out.bounds.union(&other.bounds);
        out.cone = out.cone.union(&other.cone);
        out.power += other.power;
        out.count += other.count;
        out
    }

    fn cost(&self, kr: f64) -> f64 {
        self.power * self.cone.orientation_measure() * kr * self.bounds.surface_area()
    }
}

const EMPTY_BUCKET: Bucket = Bucket {
    bounds: Aabb::point([0.0; 3]),
    cone: LtCone {
        axis: [0.0, 0.0, 1.0],
        theta_o: 0.0,
        theta_e: 0.0,
    },
    power: 0.0,
    count: 0,
};

/// Many-light sampling tree.
#[derive(Clone, Debug, PartialEq)]
pub struct LightTree {
    nodes: Vec<LtNode>,
    prims: Vec<LightPrim>,
    parents: Vec<usize>,
    prim_leaf: Vec<usize>,
}

impl LightTree {
    /// Validates `lights` and builds the tree. Node 0 is the root.
    pub fn build(lights: &[LightPrim]) -> Result<Self, LtError> {
        if lights.is_empty() {
            return Err(LtError::Empty);
        }
        let prims = lights
            .iter()
            .enumerate()
            .map(|(i, l)| l.validated(i))
            .collect::<Result<Vec<_>, _>>()?;
        // Cheap early reject. Float addition is not associative, so a finite in-order
        // total does not bound the tree's reordered node sums: the bottom-up sweep below
        // checks every interior node as well.
        if !prims.iter().map(|l| l.power).sum::<f64>().is_finite() {
            return Err(LtError::TotalPowerOverflow);
        }

        let n = prims.len();
        let mut order: Vec<usize> = (0..n).collect();
        let placeholder = LtNode {
            bounds: Aabb::point([0.0; 3]),
            cone: EMPTY_BUCKET.cone,
            power: 0.0,
            child_or_prim: LtLink::Prim(0),
        };
        let mut nodes = Vec::with_capacity(2 * n - 1);
        let mut parents = Vec::with_capacity(2 * n - 1);
        let mut prim_leaf = vec![0; n];
        nodes.push(placeholder);
        parents.push(NO_PARENT);

        // Explicit stack: (start, end, node index). Left is popped first.
        let mut stack = vec![(0usize, n, 0usize)];
        while let Some((start, end, node)) = stack.pop() {
            let mut all = EMPTY_BUCKET;
            for &i in &order[start..end] {
                all.add(&prims[i]);
            }
            if end - start == 1 {
                let prim = order[start];
                prim_leaf[prim] = node;
                nodes[node] = LtNode {
                    bounds: all.bounds,
                    cone: all.cone,
                    power: all.power,
                    child_or_prim: LtLink::Prim(prim),
                };
                continue;
            }
            let mid = split_range(&prims, &mut order[start..end], &all) + start;
            let left = nodes.len();
            let right = left + 1;
            nodes.push(placeholder);
            nodes.push(placeholder);
            parents.push(node);
            parents.push(node);
            nodes[node] = LtNode {
                bounds: all.bounds,
                cone: all.cone,
                power: all.power,
                child_or_prim: LtLink::Children { left, right },
            };
            stack.push((mid, end, right));
            stack.push((start, mid, left));
        }

        // Children always follow their parent, so a reverse sweep is bottom-up. Interior
        // nodes merge their children's bounds, cones and power: each node cone then bounds
        // both child cones, and the root power is the total light power.
        for idx in (0..nodes.len()).rev() {
            if let LtLink::Children { left, right } = nodes[idx].child_or_prim {
                let (l, r) = (nodes[left], nodes[right]);
                nodes[idx].bounds = l.bounds.union(&r.bounds);
                nodes[idx].cone = l.cone.union(&r.cone);
                let power = l.power + r.power;
                if !power.is_finite() {
                    return Err(LtError::TotalPowerOverflow);
                }
                nodes[idx].power = power;
            }
        }

        Ok(Self {
            nodes,
            prims,
            parents,
            prim_leaf,
        })
    }

    /// Tree nodes. Index 0 is the root.
    pub fn nodes(&self) -> &[LtNode] {
        &self.nodes
    }

    /// Validated lights, in input order, with unit axes.
    pub fn prims(&self) -> &[LightPrim] {
        &self.prims
    }

    /// Number of lights.
    pub fn len(&self) -> usize {
        self.prims.len()
    }

    /// Always false: an empty tree cannot be built.
    pub fn is_empty(&self) -> bool {
        self.prims.is_empty()
    }

    /// Total power stored at the root.
    pub fn power(&self) -> f64 {
        self.nodes[0].power
    }

    /// Root importance for a shading point and normal (`[0, 0, 0]` for no normal).
    pub fn root_importance(
        &self,
        shading_point: [f64; 3],
        normal: [f64; 3],
    ) -> Result<f64, LtError> {
        let q = Query::new(shading_point, normal)?;
        Ok(self.node_importance(0, &q))
    }

    fn node_importance(&self, idx: usize, q: &Query) -> f64 {
        let node = &self.nodes[idx];
        importance(&node.bounds, &node.cone, node.power, q)
    }

    fn left_prob(&self, left: usize, right: usize, q: &Query) -> f64 {
        left_probability(
            self.node_importance(left, q),
            self.node_importance(right, q),
            self.nodes[left].power,
            self.nodes[right].power,
        )
    }

    /// Picks one light for `shading_point` with surface `normal` (`[0, 0, 0]` for none).
    ///
    /// Returns `Ok(None)` when the root importance is zero.
    pub fn sample(
        &self,
        shading_point: [f64; 3],
        normal: [f64; 3],
        u: f64,
    ) -> Result<Option<LightSample>, LtError> {
        if !(0.0..1.0).contains(&u) {
            return Err(LtError::UOutOfRange);
        }
        let q = Query::new(shading_point, normal)?;
        if self.node_importance(0, &q) <= 0.0 {
            return Ok(None);
        }
        let mut u = u;
        let mut pdf = 1.0;
        let mut idx = 0;
        loop {
            match self.nodes[idx].child_or_prim {
                LtLink::Prim(index) => return Ok(Some(LightSample { index, pdf })),
                LtLink::Children { left, right } => {
                    let p_left = self.left_prob(left, right, &q);
                    if u < p_left {
                        u = (u / p_left).min(ONE_MINUS_EPSILON);
                        pdf *= p_left;
                        idx = left;
                    } else {
                        let p_right = 1.0 - p_left;
                        u = ((u - p_left) / p_right).clamp(0.0, ONE_MINUS_EPSILON);
                        pdf *= p_right;
                        idx = right;
                    }
                }
            }
        }
    }

    /// Probability that [`Self::sample`] picks `light_index` for this query.
    ///
    /// Replays the sampling traversal, so the value equals the sampled pdf exactly. Returns
    /// `0.0` when the root importance is zero.
    pub fn pdf(
        &self,
        shading_point: [f64; 3],
        normal: [f64; 3],
        light_index: usize,
    ) -> Result<f64, LtError> {
        if light_index >= self.prims.len() {
            return Err(LtError::LightIndexOutOfRange {
                index: light_index,
                len: self.prims.len(),
            });
        }
        let q = Query::new(shading_point, normal)?;
        if self.node_importance(0, &q) <= 0.0 {
            return Ok(0.0);
        }
        let mut path = Vec::new();
        let mut idx = self.prim_leaf[light_index];
        while idx != 0 {
            path.push(idx);
            idx = self.parents[idx];
        }
        let mut pdf = 1.0;
        let mut parent = 0;
        for &child in path.iter().rev() {
            let LtLink::Children { left, right } = self.nodes[parent].child_or_prim else {
                return Ok(0.0);
            };
            let p_left = self.left_prob(left, right, &q);
            pdf *= if child == left { p_left } else { 1.0 - p_left };
            parent = child;
        }
        Ok(pdf)
    }
}

/// Reorders `order` and returns the split point, in `1..order.len()`.
fn split_range(prims: &[LightPrim], order: &mut [usize], all: &Bucket) -> usize {
    let mut cmin = [f64::INFINITY; 3];
    let mut cmax = [f64::NEG_INFINITY; 3];
    for &i in order.iter() {
        let c = prims[i].bounds.centroid();
        for k in 0..3 {
            cmin[k] = cmin[k].min(c[k]);
            cmax[k] = cmax[k].max(c[k]);
        }
    }
    let diag = all.bounds.diagonal();
    let max_extent = diag[0].max(diag[1]).max(diag[2]);
    let bucket_of = |i: usize, axis: usize| -> usize {
        let c = prims[i].bounds.centroid()[axis];
        let t = (c - cmin[axis]) / (cmax[axis] - cmin[axis]);
        ((t * SAOH_BUCKETS as f64) as usize).min(SAOH_BUCKETS - 1)
    };

    let mut best: Option<(f64, usize, usize)> = None;
    for axis in 0..3 {
        let extent = cmax[axis] - cmin[axis];
        if extent.is_nan() || extent <= 0.0 || diag[axis].is_nan() || diag[axis] <= 0.0 {
            continue;
        }
        let mut buckets = [EMPTY_BUCKET; SAOH_BUCKETS];
        for &i in order.iter() {
            buckets[bucket_of(i, axis)].add(&prims[i]);
        }
        let kr = max_extent / diag[axis];
        for split in 0..SAOH_BUCKETS - 1 {
            let below = buckets[..=split]
                .iter()
                .fold(EMPTY_BUCKET, |acc, b| acc.merge(b));
            let above = buckets[split + 1..]
                .iter()
                .fold(EMPTY_BUCKET, |acc, b| acc.merge(b));
            if below.count == 0 || above.count == 0 {
                continue;
            }
            let cost = below.cost(kr) + above.cost(kr);
            if !cost.is_finite() {
                continue;
            }
            if best.is_none_or(|(c, _, _)| cost < c) {
                best = Some((cost, axis, split));
            }
        }
    }

    if let Some((_, axis, split)) = best {
        let (mut lo, mut hi): (Vec<usize>, Vec<usize>) =
            order.iter().partition(|&&i| bucket_of(i, axis) <= split);
        let mid = lo.len();
        lo.append(&mut hi);
        order.copy_from_slice(&lo);
        mid
    } else {
        // Every centroid coincides: split the index-sorted list in half.
        order.sort_unstable();
        order.len() / 2
    }
}
