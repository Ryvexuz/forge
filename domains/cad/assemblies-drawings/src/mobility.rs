//! Assembly mobility and constraint-redundancy analysis.
//!
//! A [`Mechanism`] is a set of rigid [`Body`]s connected by lower-pair
//! [`Joint`]s. [`Mechanism::analyze`] reports two mobility figures:
//!
//! * the spatial Grübler–Kutzbach count `M = 6(n - 1) - Σ(6 - f_i)`, where
//!   every grounded body is merged into a single ground link (so `n` is the
//!   number of ungrounded bodies plus one), and
//! * the first-order (instantaneous) mobility from the rank of the constraint
//!   Jacobian at the given pose.
//!
//! The Jacobian unknowns are the twists `[ω; v]` of every ungrounded body,
//! six per body, in ascending body-id order. Each joint contributes `6 - f`
//! rows: one per constraint wrench reciprocal to the joint's permitted
//! twists. A constraint force along `d` through the joint origin `p` is the
//! wrench `(f = d, m = p × d)` and a constraint couple about `d` is
//! `(f = 0, m = d)`. The row applied to the relative twist `T_b - T_a` is
//! `[m; f]`, so `row · T = f · v + m · ω` (the reciprocal product).
//!
//! [`Mechanism::constraint_jacobian`] uses the world origin as the velocity
//! reference point. The rank and null-space analysis splits the ungrounded
//! bodies into connected components (bodies linked directly by joints),
//! which share no unknowns or rows, and works on each in its own analysis
//! frame: velocities are referred to the centroid `p_ref` of the
//! joint origins and lengths are measured in units of `L`, the power of two
//! nearest below the largest joint-origin distance from `p_ref` on any axis
//! (`L = 1` when that distance is at most 1, so sub-unit rounding noise is
//! never magnified). So each joint contributes moment arms
//! `(p - p_ref) / L` with every component in `[-2, 2]`, and the unknowns are
//! `[L ω; v_ref]`. A shift of the reference point and a column scaling both
//! leave the rank unchanged. They keep the moment rows comparable to the
//! unit force and couple rows wherever the mechanism sits and whatever its
//! size.
//!
//! [`Mechanism::free_motions`] (again per component) does not map the analysis-frame vectors
//! one by one: dividing `ω'` by `L` would magnify their `O(ε)` rounding in
//! `v_ref` by `L`, and shifting by `ω × p_ref` would swamp small differences
//! between them. It builds the world-origin basis from the structure of
//! the null space instead:
//!
//! * the pure translations (`ω = 0`) are the null space of the force block
//!   `J_v`, whose unit entries are the same in every frame;
//! * the rotation directions are an orthonormal basis of the `ω` rows of
//!   the analysis-frame null space;
//! * each rotation's linear part is solved from the world-origin Jacobian
//!   (moment arms scaled by a power of two), orthogonal to the
//!   translations; a one-sided Jacobi SVD of those linear parts grades the
//!   rotations by scale, each linear part is re-solved from its final
//!   direction, and Gram–Schmidt in world units, largest linear part first,
//!   makes the rotational vectors orthonormal without cancellation.
//!
//! The numeric rank comes from a column-pivoted Householder QR of `Jᵀ` with a
//! relative tolerance of `1e-10 · ‖J‖_F`. `Jᵀ` is scaled by its largest
//! entry first and every norm is overflow-safe, so huge but finite entries
//! cannot overflow the factorization. The trailing columns of the full
//! orthogonal factor span the null space of `J`.
//!
//! Joint axis conventions (the axis is normalized internally):
//!
//! | kind        | `f` | axis meaning                                      |
//! |-------------|-----|---------------------------------------------------|
//! | Revolute    | 1   | rotation axis through `origin`                    |
//! | Prismatic   | 1   | sliding direction                                 |
//! | Cylindrical | 2   | rotation and sliding axis through `origin`        |
//! | Spherical   | 3   | unused except for validation                      |
//! | Planar      | 3   | plane normal; the plane passes through `origin`   |
//! | Fixed       | 0   | unused except for validation                      |
//! | Universal   | 2   | shaft direction: rotations perpendicular to it    |
//!
//! Results do not depend on body or joint insertion order: bodies are kept
//! sorted by id, each joint is stored with `a < b`, and joints are sorted by a
//! total order on their data before the Jacobian is assembled.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

/// Identifier of a rigid body in a [`Mechanism`].
pub type BodyId = u64;

/// Relative rank tolerance: singular values below `RANK_RTOL · ‖J‖_F` count
/// as zero, where `J` is assembled in the analysis frame (see the module
/// docs).
pub const RANK_RTOL: f64 = 1e-10;

/// Axes shorter than this are rejected as zero-length.
const MIN_AXIS_NORM: f64 = 1e-12;

/// A free rotation `ω` whose moment `m_i · ω` is at most this fraction of
/// `|m_i|` in every constraint row `i` is returned with `v = 0`: its
/// computed linear part is rounding residue. Each row is judged against its
/// own moment, so a far joint never hides the genuine velocity of a near
/// one.
const ZERO_VELOCITY_RTOL: f64 = 1e-13;

/// Sweep limit for the one-sided Jacobi SVD (it converges in far fewer).
const MAX_JACOBI_SWEEPS: usize = 64;

/// Errors produced by mobility analysis.
#[derive(Debug, Clone, PartialEq)]
pub enum MobilityError {
    /// The mechanism has no bodies.
    EmptyMechanism,
    /// No body in the mechanism is grounded.
    NoGroundedBody,
    /// A body with this id was already added.
    DuplicateBody(BodyId),
    /// A joint refers to a body that was never added.
    UnknownBody(BodyId),
    /// A joint connects a body to itself.
    SelfJoint(BodyId),
    /// A joint axis is zero-length or contains NaN/infinite components.
    InvalidAxis,
    /// A joint origin contains NaN/infinite components.
    InvalidOrigin,
    /// The joint geometry produced a non-finite Jacobian entry (for example
    /// an origin so large that `p × d` overflows, or joint origins whose
    /// offsets from their centroid overflow).
    NonFiniteJacobian,
}

impl fmt::Display for MobilityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyMechanism => write!(f, "mechanism has no bodies"),
            Self::NoGroundedBody => write!(f, "mechanism has no grounded body"),
            Self::DuplicateBody(id) => write!(f, "body {id} was already added"),
            Self::UnknownBody(id) => write!(f, "joint refers to unknown body {id}"),
            Self::SelfJoint(id) => write!(f, "joint connects body {id} to itself"),
            Self::InvalidAxis => write!(f, "joint axis is zero-length or non-finite"),
            Self::InvalidOrigin => write!(f, "joint origin is non-finite"),
            Self::NonFiniteJacobian => {
                write!(f, "constraint Jacobian contains non-finite entries")
            }
        }
    }
}

impl std::error::Error for MobilityError {}

/// A rigid body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Body {
    /// Unique body id.
    pub id: BodyId,
    /// Whether the body is fixed to the world. All grounded bodies form one
    /// ground link.
    pub grounded: bool,
}

impl Body {
    /// Create a body.
    pub fn new(id: BodyId, grounded: bool) -> Self {
        Self { id, grounded }
    }
}

/// Lower-pair joint kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JointKind {
    /// One rotation about the axis.
    Revolute,
    /// One translation along the axis.
    Prismatic,
    /// Rotation about and translation along the axis.
    Cylindrical,
    /// Three rotations about the origin.
    Spherical,
    /// Rotation about the plane normal and two in-plane translations.
    Planar,
    /// No relative motion.
    Fixed,
    /// Two rotations about the origin, perpendicular to the shaft axis.
    Universal,
}

impl JointKind {
    /// Relative degrees of freedom `f` permitted by the joint.
    pub fn freedoms(self) -> usize {
        match self {
            Self::Fixed => 0,
            Self::Revolute | Self::Prismatic => 1,
            Self::Cylindrical | Self::Universal => 2,
            Self::Spherical | Self::Planar => 3,
        }
    }

    /// Number of independent constraints `6 - f` the joint imposes.
    pub fn constraints(self) -> usize {
        6 - self.freedoms()
    }
}

/// A joint between bodies `a` and `b` at a given pose.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Joint {
    /// Joint kind.
    pub kind: JointKind,
    /// First body.
    pub a: BodyId,
    /// Second body.
    pub b: BodyId,
    /// Joint origin in world coordinates.
    pub origin: [f64; 3],
    /// Joint axis in world coordinates (any non-zero length).
    pub axis: [f64; 3],
}

impl Joint {
    /// Create a joint.
    pub fn new(kind: JointKind, a: BodyId, b: BodyId, origin: [f64; 3], axis: [f64; 3]) -> Self {
        Self {
            kind,
            a,
            b,
            origin,
            axis,
        }
    }
}

/// Result of [`Mechanism::analyze`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MobilityReport {
    /// Spatial Grübler–Kutzbach mobility `6(n - 1) - Σ(6 - f_i)`.
    pub gruebler_dof: i64,
    /// Instantaneous mobility: `coordinates - rank`.
    pub jacobian_dof: usize,
    /// Number of dependent constraint rows: `constraint_rows - rank`.
    pub redundant_constraints: usize,
    /// Numeric rank of the constraint Jacobian.
    pub rank: usize,
    /// True when at least one constraint is redundant.
    pub overconstrained: bool,
    /// Ungrounded bodies that can still move, in ascending id order.
    pub underconstrained_bodies: Vec<BodyId>,
    /// Number of Jacobian rows, `Σ(6 - f_i)`.
    pub constraint_rows: usize,
    /// Number of Jacobian columns, `6 × ungrounded bodies`.
    pub coordinates: usize,
}

/// Dense constraint Jacobian, row-major.
#[derive(Debug, Clone, PartialEq)]
pub struct ConstraintJacobian {
    /// Ungrounded bodies in column order; body `k` owns columns `6k..6k+6`
    /// laid out as `[ωx, ωy, ωz, vx, vy, vz]`.
    pub bodies: Vec<BodyId>,
    /// One row per constraint wrench, each of length `6 × bodies.len()`.
    pub rows: Vec<Vec<f64>>,
}

impl ConstraintJacobian {
    /// Number of columns.
    pub fn cols(&self) -> usize {
        6 * self.bodies.len()
    }

    /// Frobenius norm, computed without intermediate overflow. Returns
    /// `inf` only when the norm itself exceeds `f64::MAX`.
    pub fn norm(&self) -> f64 {
        scaled_norm(self.rows.iter().flatten().copied())
    }

    /// `J v` for a stacked twist vector of length [`Self::cols`]. Returns
    /// `None` if the length does not match.
    pub fn apply(&self, v: &[f64]) -> Option<Vec<f64>> {
        if v.len() != self.cols() {
            return None;
        }
        Some(
            self.rows
                .iter()
                .map(|r| r.iter().zip(v).map(|(a, b)| a * b).sum())
                .collect(),
        )
    }
}

/// One basis vector of the free-motion space: the twist `[ω; v]` of every
/// ungrounded body, keyed by body id.
pub type FreeMotion = BTreeMap<BodyId, [f64; 6]>;

/// Bodies and joints at a fixed pose.
#[derive(Debug, Clone, Default)]
pub struct Mechanism {
    bodies: BTreeMap<BodyId, Body>,
    joints: Vec<Joint>,
}

impl Mechanism {
    /// Create an empty mechanism.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a body. Fails if the id is already present.
    pub fn add_body(&mut self, body: Body) -> Result<(), MobilityError> {
        if self.bodies.contains_key(&body.id) {
            return Err(MobilityError::DuplicateBody(body.id));
        }
        self.bodies.insert(body.id, body);
        Ok(())
    }

    /// Add a joint between two existing bodies. The axis is normalized and
    /// the endpoints are stored in ascending id order.
    pub fn add_joint(&mut self, joint: Joint) -> Result<(), MobilityError> {
        if joint.a == joint.b {
            return Err(MobilityError::SelfJoint(joint.a));
        }
        for id in [joint.a, joint.b] {
            if !self.bodies.contains_key(&id) {
                return Err(MobilityError::UnknownBody(id));
            }
        }
        if joint.origin.iter().any(|c| !c.is_finite()) {
            return Err(MobilityError::InvalidOrigin);
        }
        let axis = normalize(joint.axis).ok_or(MobilityError::InvalidAxis)?;
        let (a, b) = if joint.a < joint.b {
            (joint.a, joint.b)
        } else {
            (joint.b, joint.a)
        };
        self.joints.push(Joint {
            kind: joint.kind,
            a,
            b,
            origin: joint.origin,
            axis,
        });
        Ok(())
    }

    /// Bodies in ascending id order.
    pub fn bodies(&self) -> impl Iterator<Item = &Body> {
        self.bodies.values()
    }

    /// Joints in canonical order (normalized axis, `a < b`, sorted).
    pub fn canonical_joints(&self) -> Vec<Joint> {
        let mut joints = self.joints.clone();
        joints.sort_by(joint_order);
        joints
    }

    fn validate(&self) -> Result<(), MobilityError> {
        if self.bodies.is_empty() {
            return Err(MobilityError::EmptyMechanism);
        }
        if !self.bodies.values().any(|b| b.grounded) {
            return Err(MobilityError::NoGroundedBody);
        }
        Ok(())
    }

    /// Ungrounded body ids in ascending order (the Jacobian body order).
    fn free_bodies(&self) -> Vec<BodyId> {
        self.bodies
            .values()
            .filter(|b| !b.grounded)
            .map(|b| b.id)
            .collect()
    }

    /// Assemble the constraint Jacobian at the current pose, with twists
    /// referred to the world origin.
    pub fn constraint_jacobian(&self) -> Result<ConstraintJacobian, MobilityError> {
        self.validate()?;
        assemble(&self.canonical_joints(), &self.free_bodies(), [0.0; 3], 1.0)
    }

    /// The connected components of the ungrounded bodies, where two bodies
    /// are connected when a joint links them directly. Joints to ground
    /// belong to the component of their free body; joints between two
    /// grounded bodies belong to none (their rows are zero). Components are
    /// ordered by their smallest body id and keep `joints`' order.
    fn components(&self, joints: &[Joint]) -> Vec<Component> {
        let free = self.free_bodies();
        let index: BTreeMap<BodyId, usize> =
            free.iter().enumerate().map(|(k, &id)| (id, k)).collect();
        let mut parent: Vec<usize> = (0..free.len()).collect();
        fn root(parent: &mut [usize], mut k: usize) -> usize {
            while parent[k] != k {
                parent[k] = parent[parent[k]];
                k = parent[k];
            }
            k
        }
        for j in joints {
            if let (Some(&x), Some(&y)) = (index.get(&j.a), index.get(&j.b)) {
                let (rx, ry) = (root(&mut parent, x), root(&mut parent, y));
                parent[rx.max(ry)] = rx.min(ry);
            }
        }
        let mut slot = BTreeMap::new();
        let mut comps: Vec<Component> = Vec::new();
        for (k, &id) in free.iter().enumerate() {
            let r = root(&mut parent, k);
            let c = *slot.entry(r).or_insert_with(|| {
                comps.push(Component::default());
                comps.len() - 1
            });
            comps[c].bodies.push(id);
        }
        for j in joints {
            let end = index.get(&j.a).or_else(|| index.get(&j.b));
            if let Some(&k) = end {
                let r = root(&mut parent, k);
                comps[slot[&r]].joints.push(*j);
            }
        }
        comps
    }

    /// The world-origin Jacobian (which must be finite, so that
    /// [`Self::constraint_jacobian`] and [`Self::free_motions`] agree on
    /// which mechanisms are valid), and the rank and null space of every
    /// connected component in its own analysis frame.
    ///
    /// Components share no unknowns and no rows, so the rank is the sum of
    /// their ranks and the null space is the direct sum of theirs. Analyzing
    /// each one on its own keeps a far or large component from setting the
    /// length unit, and with it the rounding level, of a near or small one.
    fn decompose(&self) -> Result<Decomposition, MobilityError> {
        self.validate()?;
        let joints = self.canonical_joints();
        let jac = assemble(&joints, &self.free_bodies(), [0.0; 3], 1.0)?;
        let mut parts = Vec::new();
        for component in self.components(&joints) {
            let (reference, length) = analysis_frame(&component.joints)?;
            let local = assemble(&component.joints, &component.bodies, reference, length)?;
            let (rank, null) = rank_and_null_space(&local);
            parts.push(Part {
                component,
                rank,
                null,
            });
        }
        Ok(Decomposition { jac, parts })
    }

    /// Run the Grübler and Jacobian mobility analysis.
    pub fn analyze(&self) -> Result<MobilityReport, MobilityError> {
        let Decomposition { jac, parts } = self.decompose()?;
        let coordinates = jac.cols();
        let constraint_rows = jac.rows.len();
        let gruebler_dof = to_i64(coordinates) - to_i64(constraint_rows);
        let rank: usize = parts.iter().map(|p| p.rank).sum();

        let mut underconstrained_bodies: Vec<BodyId> = parts
            .iter()
            .flat_map(|p| {
                p.component
                    .bodies
                    .iter()
                    .enumerate()
                    .filter(|(k, _)| {
                        // The analysis-frame basis is orthonormal; a body's
                        // block is non-zero exactly when its world-origin
                        // twist is.
                        let block = scaled_norm(
                            p.null
                                .iter()
                                .flat_map(|v| v[6 * k..6 * k + 6].iter().copied()),
                        );
                        block > 1e-8
                    })
                    .map(|(_, &id)| id)
            })
            .collect();
        underconstrained_bodies.sort_unstable();

        let redundant_constraints = constraint_rows - rank;
        Ok(MobilityReport {
            gruebler_dof,
            jacobian_dof: coordinates - rank,
            redundant_constraints,
            rank,
            overconstrained: redundant_constraints > 0,
            underconstrained_bodies,
            constraint_rows,
            coordinates,
        })
    }

    /// Orthonormal basis of the instantaneous free motions (the null space of
    /// the constraint Jacobian). Each basis vector maps every ungrounded body
    /// to its twist `[ωx, ωy, ωz, vx, vy, vz]`; the twist's linear part is
    /// the velocity of the body point at the world origin.
    ///
    /// Vectors are grouped by connected component (ordered by smallest body
    /// id); bodies outside a vector's component have a zero twist.
    pub fn free_motions(&self) -> Result<Vec<FreeMotion>, MobilityError> {
        let Decomposition { jac, parts } = self.decompose()?;
        let mut motions = Vec::new();
        for part in &parts {
            let bodies = &part.component.bodies;
            for v in world_basis(&part.component.joints, bodies, &part.null)? {
                let mut fm: FreeMotion = jac.bodies.iter().map(|&id| (id, [0.0; 6])).collect();
                for (&id, t) in bodies.iter().zip(v.as_chunks::<6>().0) {
                    fm.insert(id, *t);
                }
                motions.push(fm);
            }
        }
        Ok(motions)
    }
}

/// Ungrounded bodies linked by joints, with every joint that constrains one
/// of them (in canonical order).
#[derive(Debug, Default)]
struct Component {
    bodies: Vec<BodyId>,
    joints: Vec<Joint>,
}

/// A component with the rank and null-space basis of its Jacobian in its
/// analysis frame.
struct Part {
    component: Component,
    rank: usize,
    null: Vec<Vec<f64>>,
}

/// The world-origin Jacobian of the whole mechanism and its components.
struct Decomposition {
    jac: ConstraintJacobian,
    parts: Vec<Part>,
}

/// Assemble the Jacobian of `joints` over the unknown twists of the `free`
/// bodies (ascending ids), with twists referred to the point `reference`
/// and lengths measured in units of `length`. A joint with no free end
/// gives zero rows.
fn assemble(
    joints: &[Joint],
    free: &[BodyId],
    reference: [f64; 3],
    length: f64,
) -> Result<ConstraintJacobian, MobilityError> {
    let column_of: BTreeMap<BodyId, usize> = free
        .iter()
        .enumerate()
        .map(|(k, &id)| (id, 6 * k))
        .collect();
    let cols = 6 * free.len();

    let mut rows = Vec::new();
    for joint in joints {
        for wrench in constraint_wrenches(joint, reference, length) {
            let mut row = vec![0.0; cols];
            if let Some(&c) = column_of.get(&joint.b) {
                row[c..c + 6].copy_from_slice(&wrench);
            }
            if let Some(&c) = column_of.get(&joint.a) {
                for (dst, w) in row[c..c + 6].iter_mut().zip(wrench) {
                    *dst = -w;
                }
            }
            rows.push(row);
        }
    }
    if rows.iter().flatten().any(|x| !x.is_finite()) {
        return Err(MobilityError::NonFiniteJacobian);
    }
    Ok(ConstraintJacobian {
        bodies: free.to_vec(),
        rows,
    })
}

/// Orthonormal world-origin basis of one connected component's null space,
/// spanned by the analysis-frame basis `null` (twists `[L ω; v_ref]` of the
/// component's `bodies`).
///
/// The null space splits into pure translations `[0; t]` with
/// `J_v t = 0`, and one rotation per direction `ω` of the projection of
/// the null space onto the `ω` coordinates, paired with the linear part
/// `v = -J_v⁺ J_ω ω` that is orthogonal to the translations. Both are
/// computed in world units, so no `O(ε)` analysis-frame rounding is
/// rescaled by `L` or shifted by `ω × p_ref`:
///
/// * the translations are trailing columns of the orthogonal factor of
///   a pivoted QR of `J_vᵀ` (unit force directions in every frame);
/// * the rotation directions `W` come from a pivoted QR of the `ω` rows
///   of `null`, which are `O(1)` there;
/// * the linear parts `A = -J_v⁺ J_ω W` are solved from the world
///   Jacobian with its moment arms divided by a power of two `σ`, which
///   makes the world twists `[W; σ A]`.
///
/// A one-sided Jacobi SVD `A V = U Σ` grades the directions `W V` by the
/// size of their linear parts, so that rotations about far axes (large
/// `|a_j|`) and about near ones (small `|a_j|`) no longer mix. The rotation
/// also rounds each column by `ε` times the largest one, so each linear part
/// is then solved again from its own final direction: `[w_j; σ a_j]` is a
/// null vector to working precision whatever its scale. A direction whose
/// moment `m_i · w_j` is within rounding of `0` in every row (relative to
/// that row's own moment) has `a_j = 0` exactly.
///
/// The direction errors of `O(ε)` that the re-solve turns into components
/// along the far rotations are removed by modified Gram–Schmidt in world
/// units, in decreasing order of `|a_j|` after the translations: each
/// vector is only corrected by earlier vectors whose `ω` is smaller, so the
/// relative accuracy of tiny far-rotation `ω` and the exact `ω = 0` of the
/// translations are kept. Within one component this holds while the
/// pollution `ε σ` of a near rotation stays below about `1 / ε`, i.e. for
/// components spanning up to roughly `1e20` units; beyond that a near
/// rotation chained to a far joint needs its `ω` exact to `ε / σ`, which a
/// dense absolute-coordinate basis cannot provide.
fn world_basis(
    joints: &[Joint],
    bodies: &[BodyId],
    null: &[Vec<f64>],
) -> Result<Vec<Vec<f64>>, MobilityError> {
    let dof = null.len();
    // Moment arms `p / σ` have components below 2, so `J_s` and every
    // product with a unit vector stay finite.
    let extent = joints
        .iter()
        .flat_map(|j| j.origin)
        .fold(0.0_f64, |acc, c| acc.max(c.abs()));
    let sigma = power_of_two_below(extent);
    let jac = assemble(joints, bodies, [0.0; 3], sigma)?;
    let n3 = 3 * bodies.len();
    let omega_rows: Vec<Vec<f64>> = jac.rows.iter().map(|r| half(r, 0)).collect();
    let moment_norms: Vec<f64> = omega_rows
        .iter()
        .map(|r| scaled_norm(r.iter().copied()))
        .collect();
    let force_rows: Vec<Vec<f64>> = jac.rows.iter().map(|r| half(r, 3)).collect();

    // Forces have unit entries: no prescaling needed.
    let tol = RANK_RTOL * scaled_norm(force_rows.iter().flatten().copied());
    let forces = pivoted_qr(force_rows, n3, tol, usize::MAX);
    let translations_of_jv = n3 - forces.steps;
    // In exact arithmetic `translations_of_jv <= dof <= translations_of_jv + n3`;
    // clamp so that rounding can never change the basis size.
    let rotations = (dof - translations_of_jv.min(dof)).min(n3);
    let translations = dof - rotations;
    let solve_rank = forces.steps.min(n3 - translations);
    let linear_part = |wj: &[f64]| -> Vec<f64> {
        let b: Vec<f64> = omega_rows.iter().map(|row| dot_n(row, wj)).collect();
        let noise = b
            .iter()
            .zip(&moment_norms)
            .all(|(bi, mi)| bi.abs() <= ZERO_VELOCITY_RTOL * mi);
        if noise {
            vec![0.0; n3]
        } else {
            forces.solve_rows(&b, solve_rank)
        }
    };

    let omega_cols: Vec<Vec<f64>> = null.iter().map(|v| half(v, 0)).collect();
    let dirs = pivoted_qr(omega_cols, n3, -1.0, rotations);
    let mut w: Vec<Vec<f64>> = (0..rotations).map(|c| column(&dirs.q, c)).collect();
    let mut a: Vec<Vec<f64>> = w.iter().map(|wj| linear_part(wj)).collect();
    jacobi_orthogonalize(&mut a, &mut w);
    let mut graded: Vec<(f64, Vec<f64>)> = w
        .iter()
        .map(|wj| {
            let aj = linear_part(wj);
            (scaled_norm(aj.iter().copied()), world_twist(wj, &aj, sigma))
        })
        .collect();
    // Stable, so equal scales keep the Jacobi order.
    graded.sort_by(|x, y| y.0.total_cmp(&x.0));

    let zero = vec![0.0; n3];
    let mut basis: Vec<Vec<f64>> = (n3 - translations..n3)
        .map(|c| interleave(&zero, &column(&forces.q, c)))
        .collect();
    for (_, mut t) in graded {
        // Twice is enough (Kahan–Parlett): the corrections are tiny.
        for _ in 0..2 {
            for prev in &basis {
                let c = dot_n(&t, prev);
                for (x, p) in t.iter_mut().zip(prev) {
                    *x -= c * p;
                }
            }
        }
        normalize_in_place(&mut t);
        basis.push(t);
    }
    // Rotations first, then translations.
    basis.rotate_left(translations);
    for v in &mut basis {
        apply_sign_convention(v);
    }
    Ok(basis)
}

fn to_i64(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn normalize(v: [f64; 3]) -> Option<[f64; 3]> {
    if v.iter().any(|c| !c.is_finite()) {
        return None;
    }
    // Scale first so huge finite components do not overflow the norm.
    let m = v.iter().fold(0.0_f64, |acc, c| acc.max(c.abs()));
    if m == 0.0 {
        return None;
    }
    let s = [v[0] / m, v[1] / m, v[2] / m];
    let n = dot(s, s).sqrt();
    if n * m <= MIN_AXIS_NORM {
        return None;
    }
    Some([s[0] / n, s[1] / n, s[2] / n])
}

/// Euclidean norm without intermediate overflow or underflow: the entries are
/// divided by the largest magnitude before squaring. NaN propagates.
fn scaled_norm<I>(xs: I) -> f64
where
    I: Iterator<Item = f64> + Clone,
{
    let mut m = 0.0_f64;
    for x in xs.clone() {
        if x.is_nan() {
            return f64::NAN;
        }
        m = m.max(x.abs());
    }
    if m == 0.0 || m.is_infinite() {
        return m;
    }
    m * xs.map(|x| (x / m) * (x / m)).sum::<f64>().sqrt()
}

/// Mean of the joint origins (the world origin when there are no joints).
///
/// Each axis is averaged in units of its largest origin magnitude `m`, so the
/// partial sums stay within `±n` and cannot overflow. The result is clamped
/// to `[-m, m]`: the mean of finite origins lies in that range, and rounding
/// of `(Σ o_k / m) / n · m` must not push it past `f64::MAX`.
fn centroid(joints: &[Joint]) -> [f64; 3] {
    let mut c = [0.0; 3];
    if joints.is_empty() {
        return c;
    }
    let n = joints.len() as f64;
    for (k, ck) in c.iter_mut().enumerate() {
        let m = joints
            .iter()
            .fold(0.0_f64, |acc, j| acc.max(j.origin[k].abs()));
        if m == 0.0 || !m.is_finite() {
            // Zero, or non-finite input that `analysis_frame` rejects.
            *ck = m;
            continue;
        }
        let s: f64 = joints.iter().map(|j| j.origin[k] / m).sum();
        *ck = ((s / n) * m).clamp(-m, m);
    }
    c
}

/// Analysis frame: the joint-origin centroid and the power-of-two length
/// unit `L` with `L <= max|p - centroid| < 2L`, never below `1`.
///
/// `L` is clamped to `1` for mechanisms that span at most one unit: their
/// shifted moment arms already lie in `[-1, 1]`, and a smaller `L` would
/// magnify rounding noise in the origins into spurious moment rows (and
/// the rank decision with them). Fails if an offset overflows.
fn analysis_frame(joints: &[Joint]) -> Result<([f64; 3], f64), MobilityError> {
    let reference = centroid(joints);
    let mut extent = 0.0_f64;
    for j in joints {
        for (o, r) in j.origin.iter().zip(reference) {
            let d = o - r;
            if !d.is_finite() {
                return Err(MobilityError::NonFiniteJacobian);
            }
            extent = extent.max(d.abs());
        }
    }
    Ok((reference, power_of_two_below(extent)))
}

/// `2^floor(log2 x)` for finite `x > 1`, else `1`.
///
/// A power of two, so dividing by it is exact. Keeping only the exponent
/// bits of the finite, normal `x` gives exactly `2^floor(log2 x) <= 2^1023`;
/// `log2()` would round up to `1024` near `f64::MAX` and overflow to
/// infinity.
fn power_of_two_below(x: f64) -> f64 {
    if x > 1.0 {
        f64::from_bits(x.to_bits() & 0x7ff0_0000_0000_0000)
    } else {
        1.0
    }
}

/// The `ω` (`offset = 0`) or `v` (`offset = 3`) half of every body's twist
/// in a stacked twist vector or Jacobian row.
fn half(v: &[f64], offset: usize) -> Vec<f64> {
    v.as_chunks::<6>()
        .0
        .iter()
        .flat_map(|t| t[offset..offset + 3].iter().copied())
        .collect()
}

/// Stack per-body `ω` and `v` halves back into `[ω; v]` twists.
fn interleave(omega: &[f64], v: &[f64]) -> Vec<f64> {
    omega
        .as_chunks::<3>()
        .0
        .iter()
        .zip(v.as_chunks::<3>().0)
        .flat_map(|(w, t)| w.iter().chain(t).copied())
        .collect()
}

/// Column `c` of a matrix stored as rows.
fn column(rows: &[Vec<f64>], c: usize) -> Vec<f64> {
    rows.iter().map(|row| row[c]).collect()
}

fn dot_n(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Unit world twist `[ω; σ v]` (normalized) for a unit `ω` and `v` with
/// `|v| <= ~1`, without overflowing `σ v` or underflowing `ω / (σ |v|)`.
fn world_twist(omega: &[f64], v: &[f64], sigma: f64) -> Vec<f64> {
    let c = scaled_norm(v.iter().copied());
    let mut t = if c <= 1.0 / sigma {
        // `σ |v| <= 1`: no overflow, and `ω` keeps full precision.
        let sv: Vec<f64> = v.iter().map(|x| x * sigma).collect();
        interleave(omega, &sv)
    } else {
        // Divide by `σ |v| > 1` instead: `|ω| / c <= σ` stays finite.
        let w: Vec<f64> = omega.iter().map(|x| x / c / sigma).collect();
        let u: Vec<f64> = v.iter().map(|x| x / c).collect();
        interleave(&w, &u)
    };
    normalize_in_place(&mut t);
    t
}

/// One-sided (Hestenes) Jacobi SVD: rotate the columns `a` until they are
/// mutually orthogonal to working precision relative to their own norms,
/// applying the same plane rotations to the companion columns `w`.
///
/// The orthogonality is relative, so a tiny column stays accurate next to
/// a huge one. Rotations preserve the orthonormality of `w`.
fn jacobi_orthogonalize(a: &mut [Vec<f64>], w: &mut [Vec<f64>]) {
    let k = a.len();
    for _ in 0..MAX_JACOBI_SWEEPS {
        let mut rotated = false;
        for i in 0..k {
            for j in i + 1..k {
                let alpha = scaled_norm(a[i].iter().copied());
                let beta = scaled_norm(a[j].iter().copied());
                if alpha == 0.0 || beta == 0.0 {
                    continue;
                }
                // Cosine of the angle between the columns.
                let gamma = a[i]
                    .iter()
                    .zip(&a[j])
                    .map(|(x, y)| (x / alpha) * (y / beta))
                    .sum::<f64>();
                if gamma.abs() <= 8.0 * f64::EPSILON {
                    continue;
                }
                // Rotation angle that zeroes `a_i · a_j`:
                // cot(2θ) = (β² - α²) / (2 a_i · a_j).
                let zeta = (beta / alpha - alpha / beta) / (2.0 * gamma);
                let t = zeta.signum() / (zeta.abs() + zeta.hypot(1.0));
                if t == 0.0 {
                    // Norm ratio beyond the f64 range: the rotation is
                    // below rounding.
                    continue;
                }
                rotated = true;
                let cs = 1.0 / t.hypot(1.0);
                let sn = cs * t;
                for cols in [&mut *a, &mut *w] {
                    let (lo, hi) = cols.split_at_mut(j);
                    for (x, y) in lo[i].iter_mut().zip(hi[0].iter_mut()) {
                        let (p, q) = (*x, *y);
                        *x = cs * p - sn * q;
                        *y = sn * p + cs * q;
                    }
                }
            }
        }
        if !rotated {
            break;
        }
    }
}

/// Scale `v` to unit Euclidean norm (left unchanged if it is zero).
fn normalize_in_place(v: &mut [f64]) {
    let n = scaled_norm(v.iter().copied());
    if n > 0.0 {
        for x in v {
            *x /= n;
        }
    }
}

/// Make the largest-magnitude entry (first on ties) positive.
fn apply_sign_convention(v: &mut [f64]) {
    if v.is_empty() {
        return;
    }
    let k = argmax_abs(v);
    if v[k] < 0.0 {
        for t in v.iter_mut() {
            *t = -*t;
        }
    }
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Index of the smallest-magnitude entry (first on ties).
fn argmin_abs(v: &[f64]) -> usize {
    let mut k = 0;
    for (i, x) in v.iter().enumerate() {
        if x.abs() < v[k].abs() {
            k = i;
        }
    }
    k
}

/// Index of the largest-magnitude entry (first on ties).
fn argmax_abs(v: &[f64]) -> usize {
    let mut k = 0;
    for (i, x) in v.iter().enumerate() {
        if x.abs() > v[k].abs() {
            k = i;
        }
    }
    k
}

/// Deterministic orthonormal frame `(s, u, w)` around a unit axis `s`.
fn frame(s: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    // Pick the coordinate axis least aligned with `s` (first one on ties).
    let k = argmin_abs(&s);
    let mut e = [0.0; 3];
    e[k] = 1.0;
    let c = cross(s, e);
    let n = dot(c, c).sqrt();
    let u = [c[0] / n, c[1] / n, c[2] / n];
    let w = cross(s, u);
    (u, w)
}

/// Constraint wrench rows `[m; f]` of a canonical joint, with moments taken
/// about `reference` and lengths in units of `length`.
fn constraint_wrenches(joint: &Joint, reference: [f64; 3], length: f64) -> Vec<[f64; 6]> {
    let p = [
        (joint.origin[0] - reference[0]) / length,
        (joint.origin[1] - reference[1]) / length,
        (joint.origin[2] - reference[2]) / length,
    ];
    let s = joint.axis;
    let (u, w) = frame(s);
    let force = |d: [f64; 3]| {
        let m = cross(p, d);
        [m[0], m[1], m[2], d[0], d[1], d[2]]
    };
    let couple = |d: [f64; 3]| [d[0], d[1], d[2], 0.0, 0.0, 0.0];
    match joint.kind {
        JointKind::Revolute => vec![force(s), force(u), force(w), couple(u), couple(w)],
        JointKind::Prismatic => vec![force(u), force(w), couple(s), couple(u), couple(w)],
        JointKind::Cylindrical => vec![force(u), force(w), couple(u), couple(w)],
        JointKind::Spherical => vec![force(s), force(u), force(w)],
        JointKind::Planar => vec![force(s), couple(u), couple(w)],
        JointKind::Fixed => vec![
            force(s),
            force(u),
            force(w),
            couple(s),
            couple(u),
            couple(w),
        ],
        JointKind::Universal => vec![force(s), force(u), force(w), couple(s)],
    }
}

fn cmp_f64s(a: &[f64], b: &[f64]) -> Ordering {
    a.iter()
        .zip(b)
        .map(|(x, y)| x.total_cmp(y))
        .find(|o| o.is_ne())
        .unwrap_or(Ordering::Equal)
}

fn joint_order(x: &Joint, y: &Joint) -> Ordering {
    (x.a, x.b, x.kind)
        .cmp(&(y.a, y.b, y.kind))
        .then_with(|| cmp_f64s(&x.origin, &y.origin))
        .then_with(|| cmp_f64s(&x.axis, &y.axis))
}

/// Numeric rank of `J` and an orthonormal basis of its null space.
///
/// Runs a column-pivoted Householder QR on `A = Jᵀ` (size `n × m`, with `n`
/// coordinates and `m` constraint rows): `A P = Q R`. The leading `rank`
/// columns of `Q` span the row space of `J`; the remaining `n - rank`
/// columns span its null space.
///
/// `A` is divided by its largest-magnitude entry first. Rank and null space
/// are invariant under that scaling, and with every entry in `[-1, 1]` none
/// of the norms, Householder vectors or reflections can overflow.
fn rank_and_null_space(jac: &ConstraintJacobian) -> (usize, Vec<Vec<f64>>) {
    let n = jac.cols();
    // a[i][j] = J[j][i], stored column-major as Vec of columns for pivoting.
    let mut cols: Vec<Vec<f64>> = jac.rows.clone();
    let scale = cols
        .iter()
        .flatten()
        .fold(0.0_f64, |acc, x| acc.max(x.abs()));
    if scale > 0.0 {
        for x in cols.iter_mut().flatten() {
            *x /= scale;
        }
    }
    let tol = RANK_RTOL * scaled_norm(cols.iter().flatten().copied());
    let qr = pivoted_qr(cols, n, tol, usize::MAX);
    let rank = qr.steps;
    let null = (rank..n)
        .map(|c| {
            let mut v = column(&qr.q, c);
            apply_sign_convention(&mut v);
            v
        })
        .collect();
    (rank, null)
}

/// Column-pivoted Householder QR `A P = Q R` of the `len × cols.len()`
/// matrix with columns `cols`, stopped after `max_steps` reflections or
/// once every remaining trailing column norm is at most `tol`.
struct PivotedQr {
    /// The full `len × len` orthogonal factor `Q`, stored as rows.
    q: Vec<Vec<f64>>,
    /// The columns of `R` in pivot order: `r[c][i]` is `R[i][c]` for
    /// `i < steps`.
    r: Vec<Vec<f64>>,
    /// `perm[c]` is the original index of pivot column `c`.
    perm: Vec<usize>,
    /// Number of reflections applied (the numeric rank when stopped by
    /// `tol`).
    steps: usize,
}

impl PivotedQr {
    /// Minimal-norm `x` in the span of the leading `rank <= steps` columns
    /// of `Q` with `Aᵀ x = -b` on the `rank` pivot rows of `Aᵀ`.
    ///
    /// Row `perm[c]` of `Aᵀ` is `(Q R e_c)ᵀ`, so with `x = Q₁ y` the pivot
    /// equations are the lower-triangular system `R₁₁ᵀ y = -b_perm`.
    fn solve_rows(&self, b: &[f64], rank: usize) -> Vec<f64> {
        let mut y = vec![0.0; rank];
        for c in 0..rank {
            let rc = &self.r[c];
            let s: f64 = rc[..c].iter().zip(&y).map(|(r, y)| r * y).sum();
            y[c] = (-b[self.perm[c]] - s) / rc[c];
        }
        self.q
            .iter()
            .map(|row| row[..rank].iter().zip(&y).map(|(q, y)| q * y).sum())
            .collect()
    }
}

fn pivoted_qr(mut cols: Vec<Vec<f64>>, len: usize, tol: f64, max_steps: usize) -> PivotedQr {
    let mut perm: Vec<usize> = (0..cols.len()).collect();
    // q is len × len, stored as rows.
    let mut q: Vec<Vec<f64>> = (0..len)
        .map(|i| (0..len).map(|j| if i == j { 1.0 } else { 0.0 }).collect())
        .collect();

    let mut steps = 0;
    for j in 0..len.min(cols.len()).min(max_steps) {
        // Pivot: the remaining column with the largest trailing norm.
        let mut best = j;
        let mut best_norm = -1.0;
        for (c, col) in cols.iter().enumerate().skip(j) {
            let norm = scaled_norm(col[j..].iter().copied());
            if norm > best_norm {
                best_norm = norm;
                best = c;
            }
        }
        if best_norm <= tol {
            break;
        }
        cols.swap(j, best);
        perm.swap(j, best);

        // Householder reflector `H = I - τ u uᵀ` with `u[0] = 1` mapping
        // cols[j][j..] to `β e_0` (LAPACK `dlarfg`). It is the identity when
        // the column is already `α e_0`, and `u = x / (α - β)` keeps
        // axis-aligned columns exact (no `1 / √2` normalization).
        let x = &cols[j][j..];
        let alpha = x[0];
        if scaled_norm(x[1..].iter().copied()) > 0.0 {
            let beta = if alpha >= 0.0 { -best_norm } else { best_norm };
            let scale = alpha - beta;
            let mut u: Vec<f64> = x.iter().map(|t| t / scale).collect();
            u[0] = 1.0;
            let tau = (beta - alpha) / beta;
            for col in cols.iter_mut().skip(j) {
                let d = tau * dot_n(&col[j..], &u);
                for (a, b) in col[j..].iter_mut().zip(&u) {
                    *a -= d * b;
                }
            }
            for row in &mut q {
                let d = tau * dot_n(&row[j..], &u);
                for (a, b) in row[j..].iter_mut().zip(&u) {
                    *a -= d * b;
                }
            }
        }
        steps += 1;
    }
    PivotedQr {
        q,
        r: cols,
        perm,
        steps,
    }
}
