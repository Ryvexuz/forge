//! FABRIK (Forward And Backward Reaching Inverse Kinematics) chain solver
//! with optional per-joint cone constraints and pole-vector plane alignment.

use std::f64::consts::PI;
use std::fmt;

const EPS: f64 = 1e-12;
const REACH_EPS: f64 = 1e-12;
const STAGNATION_EPS: f64 = 1e-15;

/// Errors returned by [`IkChain`] construction, configuration, and solving.
#[derive(Debug, Clone, PartialEq)]
pub enum IkError {
    /// A chain requires at least two joints (one segment).
    TooFewJoints { count: usize },
    /// A joint position contains a NaN or infinite coordinate.
    NonFiniteJoint { index: usize },
    /// A segment length is non-finite (e.g. coordinate overflow).
    NonFiniteSegment { index: usize },
    /// Two consecutive joints are coincident (zero-length segment).
    ZeroLengthSegment { index: usize },
    /// The target position contains a NaN or infinite coordinate, or overflows distance.
    NonFiniteTarget,
    /// The pole position contains a NaN or infinite coordinate.
    NonFinitePole,
    /// Solver tolerance must be finite and strictly positive.
    InvalidTolerance { tolerance: f64 },
    /// Maximum iteration count must be at least 1.
    InvalidMaxIterations,
    /// A cone limit angle must be finite and within `(0, pi]`.
    InvalidConeLimit { index: usize, angle: f64 },
    /// The cone limits slice length does not match the number of joints.
    ConeLimitLengthMismatch { expected: usize, actual: usize },
    /// Joint index is out of bounds for this chain.
    JointIndexOutOfBounds { index: usize, len: usize },
}

impl fmt::Display for IkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewJoints { count } => {
                write!(f, "IK chain requires at least 2 joints, got {count}")
            }
            Self::NonFiniteJoint { index } => {
                write!(f, "joint {index} has non-finite coordinates")
            }
            Self::NonFiniteSegment { index } => {
                write!(f, "segment {index} has non-finite length")
            }
            Self::ZeroLengthSegment { index } => {
                write!(f, "segment {index} has zero length")
            }
            Self::NonFiniteTarget => write!(f, "target position has non-finite coordinates"),
            Self::NonFinitePole => write!(f, "pole position has non-finite coordinates"),
            Self::InvalidTolerance { tolerance } => {
                write!(f, "tolerance must be finite and > 0, got {tolerance}")
            }
            Self::InvalidMaxIterations => write!(f, "max_iterations must be > 0"),
            Self::InvalidConeLimit { index, angle } => {
                write!(
                    f,
                    "cone limit at joint {index} must be in (0, pi], got {angle}"
                )
            }
            Self::ConeLimitLengthMismatch { expected, actual } => {
                write!(
                    f,
                    "cone_limits length mismatch: expected {expected}, got {actual}"
                )
            }
            Self::JointIndexOutOfBounds { index, len } => {
                write!(
                    f,
                    "joint index {index} out of bounds for chain of length {len}"
                )
            }
        }
    }
}

impl std::error::Error for IkError {}

/// Options configuring a FABRIK solve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FabrikOptions {
    /// Convergence threshold on end-effector distance to target (must be finite and `> 0`).
    pub tolerance: f64,
    /// Maximum number of forward/backward FABRIK iterations (must be `> 0`).
    pub max_iterations: usize,
    /// Optional world-space pole position. When set, interior joints are rotated about the
    /// root-to-effector axis to bend toward the pole plane.
    pub pole: Option<[f64; 3]>,
}

impl Default for FabrikOptions {
    fn default() -> Self {
        Self {
            tolerance: 1e-6,
            max_iterations: 64,
            pole: None,
        }
    }
}

impl FabrikOptions {
    /// Creates a new [`FabrikOptions`] instance.
    #[must_use]
    pub const fn new(tolerance: f64, max_iterations: usize, pole: Option<[f64; 3]>) -> Self {
        Self {
            tolerance,
            max_iterations,
            pole,
        }
    }
}

/// Output of a FABRIK solve.
#[derive(Debug, Clone, PartialEq)]
pub struct IkSolution {
    /// Solved joint positions from root (`[0]`) to end-effector (`[n - 1]`).
    pub joints: Vec<[f64; 3]>,
    /// Number of iterations performed (`0` if target is already within tolerance).
    pub iterations: usize,
    /// Final Euclidean distance from the end-effector to the target.
    pub residual: f64,
    /// Whether `residual <= tolerance`.
    pub reached: bool,
}

/// An open kinematic chain for FABRIK inverse kinematics.
#[derive(Debug, Clone, PartialEq)]
pub struct IkChain {
    joints: Vec<[f64; 3]>,
    lengths: Vec<f64>,
    cone_limits: Vec<Option<f64>>,
}

impl IkChain {
    /// Constructs a validated IK chain from world-space joint positions `[root, ..., effector]`.
    pub fn new(joints: Vec<[f64; 3]>) -> Result<Self, IkError> {
        if joints.len() < 2 {
            return Err(IkError::TooFewJoints {
                count: joints.len(),
            });
        }
        for (index, &joint) in joints.iter().enumerate() {
            if !is_finite_vec(joint) {
                return Err(IkError::NonFiniteJoint { index });
            }
        }
        let mut lengths = Vec::with_capacity(joints.len() - 1);
        let mut total = 0.0_f64;
        for i in 0..joints.len() - 1 {
            let len = dist(joints[i], joints[i + 1]);
            if !len.is_finite() {
                return Err(IkError::NonFiniteSegment { index: i });
            }
            if len <= EPS {
                return Err(IkError::ZeroLengthSegment { index: i });
            }
            total += len;
            if !total.is_finite() {
                return Err(IkError::NonFiniteSegment { index: i });
            }
            lengths.push(len);
        }
        let cone_limits = vec![None; joints.len()];
        Ok(Self {
            joints,
            lengths,
            cone_limits,
        })
    }

    /// Sets per-joint cone half-angle limits (in radians, each within `(0, pi]`).
    ///
    /// For an interior joint `i` (`1 <= i < n - 1`), `cone_limits[i]` bounds the angle between
    /// the parent bone direction `(p[i] - p[i - 1])` and the child bone direction
    /// `(p[i + 1] - p[i])`. For the root joint `0`, `cone_limits[0]` bounds the first bone
    /// direction relative to its initial rest direction.
    pub fn with_cone_limits(mut self, cone_limits: Vec<Option<f64>>) -> Result<Self, IkError> {
        if cone_limits.len() != self.joints.len() {
            return Err(IkError::ConeLimitLengthMismatch {
                expected: self.joints.len(),
                actual: cone_limits.len(),
            });
        }
        for (index, &limit) in cone_limits.iter().enumerate() {
            if let Some(angle) = limit {
                validate_cone_angle(index, angle)?;
            }
        }
        self.cone_limits = cone_limits;
        Ok(self)
    }

    /// Sets or clears the cone half-angle limit (in radians, `(0, pi]`) at `joint_index`.
    pub fn set_cone_limit(
        &mut self,
        joint_index: usize,
        limit: Option<f64>,
    ) -> Result<(), IkError> {
        if joint_index >= self.joints.len() {
            return Err(IkError::JointIndexOutOfBounds {
                index: joint_index,
                len: self.joints.len(),
            });
        }
        if let Some(angle) = limit {
            validate_cone_angle(joint_index, angle)?;
        }
        self.cone_limits[joint_index] = limit;
        Ok(())
    }

    /// Returns the rest/initial joint positions.
    #[must_use]
    pub fn joints(&self) -> &[[f64; 3]] {
        &self.joints
    }

    /// Returns the derived bone segment lengths (`joints().len() - 1`).
    #[must_use]
    pub fn lengths(&self) -> &[f64] {
        &self.lengths
    }

    /// Returns the per-joint optional cone half-angle limits in radians.
    #[must_use]
    pub fn cone_limits(&self) -> &[Option<f64>] {
        &self.cone_limits
    }

    /// Returns the sum of all segment lengths.
    #[must_use]
    pub fn total_length(&self) -> f64 {
        self.lengths.iter().copied().sum()
    }

    /// Returns the minimum geometrically reachable distance from the root (ignoring cone limits).
    #[must_use]
    pub fn min_reach(&self) -> f64 {
        let total = self.total_length();
        let max_seg = self.lengths.iter().copied().fold(0.0_f64, f64::max);
        (2.0 * max_seg - total).max(0.0)
    }

    /// Returns `true` if `target` lies within the geometric reach shell `[min_reach, total_length]`
    /// around the root joint (ignoring cone constraints). Returns `false` for non-finite targets.
    #[must_use]
    pub fn is_reachable(&self, target: [f64; 3]) -> bool {
        if !is_finite_vec(target) {
            return false;
        }
        let d = dist(self.joints[0], target);
        if !d.is_finite() {
            return false;
        }
        d <= self.total_length() + REACH_EPS && d + REACH_EPS >= self.min_reach()
    }

    /// Solves the chain for `target` using FABRIK with optional cone limits and pole alignment.
    pub fn solve(&self, target: [f64; 3], opts: &FabrikOptions) -> Result<IkSolution, IkError> {
        validate_solve_inputs(self.joints[0], target, opts)?;

        let n = self.joints.len();
        let root = self.joints[0];
        let initial_residual = dist(self.joints[n - 1], target);
        if !initial_residual.is_finite() {
            return Err(IkError::NonFiniteTarget);
        }

        // Target already at current effector position (within tolerance): 0 iterations.
        if initial_residual <= opts.tolerance {
            return Ok(IkSolution {
                joints: self.joints.clone(),
                iterations: 0,
                residual: initial_residual,
                reached: true,
            });
        }

        let mut rest_dirs = Vec::with_capacity(n - 1);
        for i in 0..n - 1 {
            let dir = normalize(sub(self.joints[i + 1], self.joints[i])).unwrap_or([1.0, 0.0, 0.0]);
            rest_dirs.push(dir);
        }

        let total_len = self.total_length();
        let dist_root_target = dist(root, target);

        // Unreachable outer target (or exact full extension): stretch straight toward target
        // whenever the root cone constraint allows it (interior bend angles are all 0).
        if dist_root_target >= total_len {
            let target_dir = normalize(sub(target, root)).unwrap_or(rest_dirs[0]);
            let root_cone_allows = match self.cone_limits[0] {
                Some(limit) => angle_between(rest_dirs[0], target_dir) <= limit + EPS,
                None => true,
            };
            if root_cone_allows {
                let mut stretched = Vec::with_capacity(n);
                stretched.push(root);
                for &seg_len in &self.lengths {
                    let prev = *stretched.last().unwrap_or(&root);
                    stretched.push(add(prev, scale(target_dir, seg_len)));
                }
                let residual = dist(stretched[n - 1], target);
                return Ok(IkSolution {
                    joints: stretched,
                    iterations: 1,
                    residual,
                    reached: residual <= opts.tolerance,
                });
            }
        }

        let mut work = self.joints.clone();

        // Break exact collinearity when the target lies strictly inside outer reach so
        // interior joints can bend out of the 1D line deterministically.
        if n >= 3 && dist_root_target < total_len && is_collinear(&work, target, rest_dirs[0]) {
            let bend_dir = choose_collinear_bend_dir(root, rest_dirs[0], opts.pole);
            let min_len = self.lengths.iter().copied().fold(f64::INFINITY, f64::min);
            for (i, joint) in work.iter_mut().enumerate().take(n - 1).skip(1) {
                let phase = (PI * (i as f64) / ((n - 1) as f64)).sin();
                let offset = 0.25 * min_len * phase;
                *joint = add(*joint, scale(bend_dir, offset));
            }
        }

        let mut prev = work.clone();
        let mut iterations = 0;
        let mut residual = initial_residual;
        let mut reached = false;

        for iter in 1..=opts.max_iterations {
            prev.copy_from_slice(&work);

            // Forward pass: pull from end-effector toward root.
            work[n - 1] = target;
            for i in (0..n - 1).rev() {
                let raw_back = normalize(sub(work[i], work[i + 1]))
                    .or_else(|| normalize(sub(prev[i], prev[i + 1])))
                    .unwrap_or_else(|| neg(rest_dirs[i]));
                let dir = if i + 2 < n {
                    if let Some(limit) = self.cone_limits[i + 1] {
                        let child_dir =
                            normalize(sub(work[i + 2], work[i + 1])).unwrap_or(rest_dirs[i + 1]);
                        project_onto_cone(neg(child_dir), raw_back, limit)
                    } else {
                        raw_back
                    }
                } else {
                    raw_back
                };
                work[i] = add(work[i + 1], scale(dir, self.lengths[i]));
            }

            // Backward pass: pin root and pull toward end-effector, strictly enforcing
            // segment lengths and per-joint cone constraints.
            work[0] = root;
            for i in 0..n - 1 {
                let raw_fwd = normalize(sub(work[i + 1], work[i]))
                    .or_else(|| normalize(sub(prev[i + 1], prev[i])))
                    .unwrap_or(rest_dirs[i]);
                let dir = if i == 0 {
                    if let Some(limit) = self.cone_limits[0] {
                        project_onto_cone(rest_dirs[0], raw_fwd, limit)
                    } else {
                        raw_fwd
                    }
                } else if let Some(limit) = self.cone_limits[i] {
                    let parent_dir =
                        normalize(sub(work[i], work[i - 1])).unwrap_or(rest_dirs[i - 1]);
                    project_onto_cone(parent_dir, raw_fwd, limit)
                } else {
                    raw_fwd
                };
                work[i + 1] = add(work[i], scale(dir, self.lengths[i]));
            }

            // Optional pole-vector plane alignment: rigidly rotate interior joints around
            // the root-to-effector axis so they bend toward the pole while preserving
            // root position, effector position, segment lengths, and interior cone angles.
            if let Some(pole) = opts.pole
                && n >= 3
            {
                apply_pole_alignment(&mut work, pole, self.cone_limits[0], rest_dirs[0]);
            }

            iterations = iter;
            residual = dist(work[n - 1], target);
            if residual <= opts.tolerance {
                reached = true;
                break;
            }

            let max_move = work
                .iter()
                .zip(prev.iter())
                .map(|(&a, &b)| dist(a, b))
                .fold(0.0_f64, f64::max);
            if max_move <= STAGNATION_EPS {
                break;
            }
        }

        Ok(IkSolution {
            joints: work,
            iterations,
            residual,
            reached,
        })
    }
}

fn validate_cone_angle(index: usize, angle: f64) -> Result<(), IkError> {
    if !angle.is_finite() || angle <= 0.0 || angle > PI {
        return Err(IkError::InvalidConeLimit { index, angle });
    }
    Ok(())
}

fn validate_solve_inputs(
    root: [f64; 3],
    target: [f64; 3],
    opts: &FabrikOptions,
) -> Result<(), IkError> {
    if !is_finite_vec(target) || !dist(root, target).is_finite() {
        return Err(IkError::NonFiniteTarget);
    }
    if !opts.tolerance.is_finite() || opts.tolerance <= 0.0 {
        return Err(IkError::InvalidTolerance {
            tolerance: opts.tolerance,
        });
    }
    if opts.max_iterations == 0 {
        return Err(IkError::InvalidMaxIterations);
    }
    if let Some(pole) = opts.pole
        && !is_finite_vec(pole)
    {
        return Err(IkError::NonFinitePole);
    }
    Ok(())
}

fn is_collinear(joints: &[[f64; 3]], target: [f64; 3], line_dir: [f64; 3]) -> bool {
    let root = joints[0];
    let check_point = |pt: [f64; 3]| -> bool {
        let v = sub(pt, root);
        let v_sq = norm_sq(v);
        let perp_sq = norm_sq(cross(v, line_dir));
        perp_sq <= 1e-18 * v_sq.max(1.0)
    };
    joints[2..].iter().copied().all(check_point) && check_point(target)
}

fn choose_collinear_bend_dir(
    root: [f64; 3],
    line_dir: [f64; 3],
    pole: Option<[f64; 3]>,
) -> [f64; 3] {
    if let Some(pole_pos) = pole {
        let pv = sub(pole_pos, root);
        let pv_perp = sub(pv, scale(line_dir, dot(pv, line_dir)));
        if let Some(unit) = normalize(pv_perp) {
            return unit;
        }
    }
    deterministic_perp(line_dir)
}

fn apply_pole_alignment(
    joints: &mut [[f64; 3]],
    pole: [f64; 3],
    root_cone_limit: Option<f64>,
    rest_root_dir: [f64; 3],
) {
    let n = joints.len();
    let root = joints[0];
    let eff = joints[n - 1];
    let Some(axis) = normalize(sub(eff, root)) else {
        return;
    };

    let pole_vec = sub(pole, root);
    let pole_perp = sub(pole_vec, scale(axis, dot(pole_vec, axis)));
    let Some(desired_perp) = normalize(pole_perp) else {
        return;
    };

    // Aggregate perpendicular offset of interior joints; fall back to the joint farthest
    // from the root-to-effector axis if offsets cancel (e.g., an S-shaped configuration).
    let mut sum_perp = [0.0, 0.0, 0.0];
    let mut best_perp = [0.0, 0.0, 0.0];
    let mut best_norm_sq = 0.0_f64;
    for &joint in &joints[1..n - 1] {
        let v = sub(joint, root);
        let perp = sub(v, scale(axis, dot(v, axis)));
        sum_perp = add(sum_perp, perp);
        let p_sq = norm_sq(perp);
        if p_sq > best_norm_sq {
            best_norm_sq = p_sq;
            best_perp = perp;
        }
    }

    let current_perp = match normalize(sum_perp) {
        Some(u) => u,
        None => match normalize(best_perp) {
            Some(u) => u,
            None => return,
        },
    };

    let cos_phi = dot(current_perp, desired_perp).clamp(-1.0, 1.0);
    let sin_phi = dot(axis, cross(current_perp, desired_perp));
    let mut phi = sin_phi.atan2(cos_phi);
    if phi.abs() <= EPS {
        return;
    }

    // If a root cone limit is active, clamp the rotation fraction so the first segment
    // remains within the root cone.
    if let Some(limit) = root_cone_limit {
        let Some(dir0) = normalize(sub(joints[1], root)) else {
            return;
        };
        let rotated_dir0 = rotate_around_axis(dir0, axis, phi);
        if angle_between(rest_root_dir, rotated_dir0) > limit + EPS {
            let mut lo = 0.0_f64;
            let mut hi = 1.0_f64;
            for _ in 0..52 {
                let mid = 0.5 * (lo + hi);
                let cand = rotate_around_axis(dir0, axis, mid * phi);
                if angle_between(rest_root_dir, cand) <= limit {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            phi *= lo;
            if phi.abs() <= EPS {
                return;
            }
        }
    }

    for joint in &mut joints[1..n - 1] {
        let rel = sub(*joint, root);
        let rotated = rotate_around_axis(rel, axis, phi);
        *joint = add(root, rotated);
    }
}

fn project_onto_cone(axis: [f64; 3], dir: [f64; 3], max_angle: f64) -> [f64; 3] {
    let angle = angle_between(axis, dir);
    if angle <= max_angle {
        return dir;
    }
    let cos_theta = dot(axis, dir).clamp(-1.0, 1.0);
    let perp = sub(dir, scale(axis, cos_theta));
    let tangent = normalize(perp).unwrap_or_else(|| deterministic_perp(axis));
    let projected = add(
        scale(axis, max_angle.cos()),
        scale(tangent, max_angle.sin()),
    );
    normalize(projected).unwrap_or(axis)
}

fn angle_between(u: [f64; 3], v: [f64; 3]) -> f64 {
    norm(cross(u, v)).atan2(dot(u, v))
}

fn rotate_around_axis(v: [f64; 3], unit_axis: [f64; 3], angle: f64) -> [f64; 3] {
    let (s, c) = angle.sin_cos();
    let k_cross_v = cross(unit_axis, v);
    let k_dot_v = dot(unit_axis, v);
    add(
        add(scale(v, c), scale(k_cross_v, s)),
        scale(unit_axis, k_dot_v * (1.0 - c)),
    )
}

fn deterministic_perp(unit_axis: [f64; 3]) -> [f64; 3] {
    let ax = unit_axis[0].abs();
    let ay = unit_axis[1].abs();
    let az = unit_axis[2].abs();
    let basis = if ax <= ay && ax <= az {
        [1.0, 0.0, 0.0]
    } else if ay <= az {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    normalize(cross(unit_axis, basis)).unwrap_or([0.0, 1.0, 0.0])
}

#[inline]
fn is_finite_vec(v: [f64; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale(v: [f64; 3], s: f64) -> [f64; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
fn neg(v: [f64; 3]) -> [f64; 3] {
    [-v[0], -v[1], -v[2]]
}

#[inline]
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn norm_sq(v: [f64; 3]) -> f64 {
    dot(v, v)
}

#[inline]
fn norm(v: [f64; 3]) -> f64 {
    norm_sq(v).sqrt()
}

#[inline]
fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    norm(sub(a, b))
}

#[inline]
fn normalize(v: [f64; 3]) -> Option<[f64; 3]> {
    let len = norm(v);
    if len > EPS && len.is_finite() {
        Some([v[0] / len, v[1] / len, v[2] / len])
    } else {
        None
    }
}
