//! Sparse morph targets, piecewise-linear in-betweens, multiplicative corrective shapes,
//! and deterministic symmetry mirroring over `[f32; 3]` vertex arrays.
//!
//! Pure in-memory computation with `f64` accumulation for numerical stability, zero
//! external scene/sculpt dependencies, and fail-closed validation on all inputs.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

/// Minimum allowed primary morph target weight.
const MIN_WEIGHT: f32 = -1.0;
/// Maximum allowed primary morph target weight.
const MAX_WEIGHT: f32 = 2.0;

/// Errors returned by blend-shape construction, evaluation, and mirroring operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlendShapeError {
    /// Base mesh (or corrective driver list) is empty.
    Empty,
    /// A coordinate, delta, threshold, or accumulated output is non-finite (`NaN` or `±Inf`).
    NonFinite,
    /// Sparse vertex indices are out of bounds or not strictly increasing.
    InvalidIndices,
    /// Two correlated slices have mismatched lengths.
    LengthMismatch,
    /// A target, corrective, or weight entry duplicates an existing name.
    DuplicateName,
    /// A referenced target name (weight, corrective driver, or mirror source) was not found.
    UnknownTarget,
    /// A morph weight is non-finite or outside the allowed range `[-1.0, 2.0]`.
    WeightOutOfRange,
    /// An in-between weight is non-finite, outside `(0.0, 1.0)`, or not strictly increasing.
    InvalidInbetween,
    /// Mirroring failed due to an invalid axis (`axis > 2`), negative tolerance,
    /// unpaired vertex, or non-bijective vertex pairing.
    MirrorFailed,
}

impl fmt::Display for BlendShapeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(
                f,
                "blend shapes: base mesh or driver list must not be empty"
            ),
            Self::NonFinite => write!(f, "blend shapes: non-finite coordinate, delta, or result"),
            Self::InvalidIndices => {
                write!(
                    f,
                    "blend shapes: vertex indices must be in bounds and strictly increasing"
                )
            }
            Self::LengthMismatch => write!(f, "blend shapes: mismatched slice lengths"),
            Self::DuplicateName => write!(f, "blend shapes: duplicate target or weight name"),
            Self::UnknownTarget => write!(f, "blend shapes: unknown target name"),
            Self::WeightOutOfRange => {
                write!(
                    f,
                    "blend shapes: weight must be finite and within [{MIN_WEIGHT}, {MAX_WEIGHT}]"
                )
            }
            Self::InvalidInbetween => {
                write!(
                    f,
                    "blend shapes: in-between weights must be finite, in (0, 1), and strictly increasing"
                )
            }
            Self::MirrorFailed => {
                write!(
                    f,
                    "blend shapes: mirror failed (axis > 2, negative tolerance, or unpaired vertex)"
                )
            }
        }
    }
}

impl std::error::Error for BlendShapeError {}

/// Sparse morph target storing per-vertex displacement deltas and optional piecewise-linear
/// in-between shapes.
///
/// Invariants enforced on insertion into a [`BlendShapeSet`]:
/// - `indices` are strictly increasing and within `0..base.len()`.
/// - `deltas.len() == indices.len()`.
/// - Every in-between weight is finite, strictly inside `(0.0, 1.0)`, and strictly increasing,
///   and each in-between delta vector has length `indices.len()`.
/// - All delta components are finite.
#[derive(Debug, Clone, PartialEq)]
pub struct MorphTarget {
    /// Unique identifier for this morph target.
    pub name: String,
    /// Strictly increasing vertex indices affected by this target.
    pub indices: Vec<u32>,
    /// Per-vertex displacement deltas at weight `1.0`, parallel to `indices`.
    pub deltas: Vec<[f32; 3]>,
    /// Sorted intermediate shapes `(weight, deltas)` with `weight` in `(0.0, 1.0)`.
    pub inbetweens: Vec<(f32, Vec<[f32; 3]>)>,
}

impl MorphTarget {
    /// Builds a sparse [`MorphTarget`] from dense `base` and `target` vertex arrays,
    /// dropping any vertex whose Euclidean delta length is `<= epsilon`.
    ///
    /// Fails closed on length mismatch, empty base, non-finite inputs/epsilon, or delta
    /// overflow outside finite `f32` range.
    pub fn from_dense(
        name: impl Into<String>,
        base: &[[f32; 3]],
        target: &[[f32; 3]],
        epsilon: f32,
    ) -> Result<Self, BlendShapeError> {
        if base.len() != target.len() {
            return Err(BlendShapeError::LengthMismatch);
        }
        if base.is_empty() {
            return Err(BlendShapeError::Empty);
        }
        if u32::try_from(base.len() - 1).is_err() {
            return Err(BlendShapeError::InvalidIndices);
        }
        if !epsilon.is_finite() {
            return Err(BlendShapeError::NonFinite);
        }

        let eps = f64::from(epsilon);
        let mut indices = Vec::new();
        let mut deltas = Vec::new();

        for (i, (&b, &t)) in base.iter().zip(target.iter()).enumerate() {
            if !is_finite_vec3(b) || !is_finite_vec3(t) {
                return Err(BlendShapeError::NonFinite);
            }
            let dx = f64::from(t[0]) - f64::from(b[0]);
            let dy = f64::from(t[1]) - f64::from(b[1]);
            let dz = f64::from(t[2]) - f64::from(b[2]);
            let len = (dx * dx + dy * dy + dz * dz).sqrt();
            if !len.is_finite() {
                return Err(BlendShapeError::NonFinite);
            }
            if len <= eps {
                continue;
            }
            let delta = [dx as f32, dy as f32, dz as f32];
            if !is_finite_vec3(delta) {
                return Err(BlendShapeError::NonFinite);
            }
            indices.push(i as u32);
            deltas.push(delta);
        }

        Ok(Self {
            name: name.into(),
            indices,
            deltas,
            inbetweens: Vec::new(),
        })
    }
}

/// Multiplicative corrective blend shape driven by the product of its primary driver weights.
#[derive(Debug, Clone, PartialEq)]
pub struct Corrective {
    /// Unique identifier for this corrective shape.
    pub name: String,
    /// Names of primary morph targets whose weights are multiplied together.
    pub drivers: Vec<String>,
    /// Sparse morph target applied with the product of the driver weights.
    pub target: MorphTarget,
}

/// Validated collection of base vertex positions, sparse primary morph targets, and
/// multiplicative corrective shapes.
#[derive(Debug, Clone, PartialEq)]
pub struct BlendShapeSet {
    base: Vec<[f32; 3]>,
    targets: Vec<MorphTarget>,
    correctives: Vec<Corrective>,
}

impl BlendShapeSet {
    /// Creates a new [`BlendShapeSet`] from base mesh vertex positions.
    ///
    /// Rejects empty base arrays and any non-finite vertex coordinate.
    pub fn new(base: Vec<[f32; 3]>) -> Result<Self, BlendShapeError> {
        if base.is_empty() {
            return Err(BlendShapeError::Empty);
        }
        if u32::try_from(base.len() - 1).is_err() {
            return Err(BlendShapeError::InvalidIndices);
        }
        for &v in &base {
            if !is_finite_vec3(v) {
                return Err(BlendShapeError::NonFinite);
            }
        }
        Ok(Self {
            base,
            targets: Vec::new(),
            correctives: Vec::new(),
        })
    }

    /// Returns the base vertex positions.
    pub fn base(&self) -> &[[f32; 3]] {
        &self.base
    }

    /// Validates and registers a primary [`MorphTarget`].
    pub fn add_target(&mut self, target: MorphTarget) -> Result<(), BlendShapeError> {
        if self.has_name(&target.name) {
            return Err(BlendShapeError::DuplicateName);
        }
        validate_morph_target(&target, self.base.len())?;
        self.targets.push(target);
        Ok(())
    }

    /// Validates and registers a [`Corrective`] shape.
    ///
    /// All driver names must reference previously added primary targets.
    pub fn add_corrective(&mut self, corrective: Corrective) -> Result<(), BlendShapeError> {
        if self.has_name(&corrective.name) {
            return Err(BlendShapeError::DuplicateName);
        }
        if corrective.drivers.is_empty() {
            return Err(BlendShapeError::Empty);
        }
        for driver in &corrective.drivers {
            if !self.targets.iter().any(|t| t.name == *driver) {
                return Err(BlendShapeError::UnknownTarget);
            }
        }
        validate_morph_target(&corrective.target, self.base.len())?;
        self.correctives.push(corrective);
        Ok(())
    }

    /// Evaluates the deformed mesh for the given `(target_name, weight)` pairs.
    ///
    /// Primary targets are accumulated in insertion order followed by correctives in
    /// insertion order, using `f64` accumulation for numerical stability. Every weight
    /// must be finite and within `[-1.0, 2.0]`.
    pub fn evaluate(&self, weights: &[(&str, f32)]) -> Result<Vec<[f32; 3]>, BlendShapeError> {
        let mut name_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
        for (i, t) in self.targets.iter().enumerate() {
            name_to_idx.insert(t.name.as_str(), i);
        }

        let mut target_weights = vec![0.0_f64; self.targets.len()];
        let mut seen = vec![false; self.targets.len()];

        for &(name, w) in weights {
            if !w.is_finite() || !(MIN_WEIGHT..=MAX_WEIGHT).contains(&w) {
                return Err(BlendShapeError::WeightOutOfRange);
            }
            let &idx = name_to_idx
                .get(name)
                .ok_or(BlendShapeError::UnknownTarget)?;
            if seen[idx] {
                return Err(BlendShapeError::DuplicateName);
            }
            seen[idx] = true;
            target_weights[idx] = f64::from(w);
        }

        let mut accum: Vec<[f64; 3]> = self
            .base
            .iter()
            .map(|&v| [f64::from(v[0]), f64::from(v[1]), f64::from(v[2])])
            .collect();

        for (target, &w) in self.targets.iter().zip(&target_weights) {
            if w != 0.0 {
                apply_morph_target(&mut accum, target, w);
            }
        }

        for corrective in &self.correctives {
            let mut cw = 1.0_f64;
            for driver in &corrective.drivers {
                let &idx = name_to_idx
                    .get(driver.as_str())
                    .ok_or(BlendShapeError::UnknownTarget)?;
                cw *= target_weights[idx];
            }
            if !cw.is_finite() {
                return Err(BlendShapeError::NonFinite);
            }
            if cw != 0.0 {
                apply_morph_target(&mut accum, &corrective.target, cw);
            }
        }

        let mut out = Vec::with_capacity(accum.len());
        for v in accum {
            let p = [v[0] as f32, v[1] as f32, v[2] as f32];
            if !is_finite_vec3(p) {
                return Err(BlendShapeError::NonFinite);
            }
            out.push(p);
        }
        Ok(out)
    }

    /// Returns the primary target names in insertion order.
    pub fn target_names(&self) -> Vec<&str> {
        self.targets.iter().map(|t| t.name.as_str()).collect()
    }

    /// Returns the corrective shape names in insertion order.
    pub fn corrective_names(&self) -> Vec<&str> {
        self.correctives.iter().map(|c| c.name.as_str()).collect()
    }

    /// Mirrors an existing primary morph target across coordinate plane `axis` (`0 = X`,
    /// `1 = Y`, `2 = Z`), pairing base vertices by mirrored position via a deterministic
    /// sorted search within Euclidean `tolerance`.
    ///
    /// Also mirrors any in-between shapes on the source target. Returns a new standalone
    /// [`MorphTarget`] named `new_name` without mutating `self`.
    pub fn mirror(
        &self,
        target: &str,
        axis: usize,
        new_name: &str,
        tolerance: f32,
    ) -> Result<MorphTarget, BlendShapeError> {
        if axis > 2 {
            return Err(BlendShapeError::MirrorFailed);
        }
        if !tolerance.is_finite() {
            return Err(BlendShapeError::NonFinite);
        }
        if tolerance < 0.0 {
            return Err(BlendShapeError::MirrorFailed);
        }

        let src = self
            .targets
            .iter()
            .find(|t| t.name == target)
            .ok_or(BlendShapeError::UnknownTarget)?;

        let partners = build_mirror_partners(&self.base, axis, tolerance)?;

        let mut paired: Vec<(u32, usize)> = Vec::with_capacity(src.indices.len());
        for (entry_pos, &idx) in src.indices.iter().enumerate() {
            let partner_idx = partners[idx as usize];
            paired.push((partner_idx, entry_pos));
        }

        paired.sort_unstable_by_key(|&(partner_idx, _)| partner_idx);

        // Ensure strict monotonicity (no two distinct source vertices collapsed to one partner).
        for pair in paired.windows(2) {
            if pair[0].0 == pair[1].0 {
                return Err(BlendShapeError::MirrorFailed);
            }
        }

        let mut indices = Vec::with_capacity(paired.len());
        let mut deltas = Vec::with_capacity(paired.len());
        for &(partner_idx, entry_pos) in &paired {
            indices.push(partner_idx);
            deltas.push(flip_axis(src.deltas[entry_pos], axis));
        }

        let mut inbetweens = Vec::with_capacity(src.inbetweens.len());
        for (w, ib_deltas) in &src.inbetweens {
            let mut mirrored_ib = Vec::with_capacity(paired.len());
            for &(_, entry_pos) in &paired {
                mirrored_ib.push(flip_axis(ib_deltas[entry_pos], axis));
            }
            inbetweens.push((*w, mirrored_ib));
        }

        Ok(MorphTarget {
            name: new_name.to_owned(),
            indices,
            deltas,
            inbetweens,
        })
    }

    fn has_name(&self, name: &str) -> bool {
        self.targets.iter().any(|t| t.name == name)
            || self.correctives.iter().any(|c| c.name == name)
    }
}

fn is_finite_vec3(v: [f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

fn normalize_zero_f32(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

fn normalize_zero_f64(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

fn cmp_f64_norm(a: f64, b: f64) -> Ordering {
    normalize_zero_f64(a).total_cmp(&normalize_zero_f64(b))
}

fn flip_axis(mut v: [f32; 3], axis: usize) -> [f32; 3] {
    v[axis] = normalize_zero_f32(-v[axis]);
    v
}

fn validate_morph_target(target: &MorphTarget, vertex_count: usize) -> Result<(), BlendShapeError> {
    if target.indices.len() != target.deltas.len() {
        return Err(BlendShapeError::LengthMismatch);
    }

    let mut prev_idx: Option<u32> = None;
    for &idx in &target.indices {
        if (idx as usize) >= vertex_count {
            return Err(BlendShapeError::InvalidIndices);
        }
        if let Some(prev) = prev_idx
            && idx <= prev
        {
            return Err(BlendShapeError::InvalidIndices);
        }
        prev_idx = Some(idx);
    }

    for &d in &target.deltas {
        if !is_finite_vec3(d) {
            return Err(BlendShapeError::NonFinite);
        }
    }

    let mut prev_w: Option<f32> = None;
    for (w, ib_deltas) in &target.inbetweens {
        if !w.is_finite() || *w <= 0.0 || *w >= 1.0 {
            return Err(BlendShapeError::InvalidInbetween);
        }
        if let Some(pw) = prev_w
            && *w <= pw
        {
            return Err(BlendShapeError::InvalidInbetween);
        }
        prev_w = Some(*w);

        if ib_deltas.len() != target.indices.len() {
            return Err(BlendShapeError::LengthMismatch);
        }
        for &d in ib_deltas {
            if !is_finite_vec3(d) {
                return Err(BlendShapeError::NonFinite);
            }
        }
    }

    Ok(())
}

/// Applies a validated [`MorphTarget`] at weight `w` onto `accum` in `f64`, using
/// piecewise-linear interpolation between bracketing shapes when in-betweens exist.
fn apply_morph_target(accum: &mut [[f64; 3]], target: &MorphTarget, w: f64) {
    if target.inbetweens.is_empty() {
        add_scaled(accum, &target.indices, &target.deltas, w);
        return;
    }

    let ib = &target.inbetweens;
    let first_w = f64::from(ib[0].0);

    if w == first_w {
        add_exact(accum, &target.indices, &ib[0].1);
        return;
    }
    if w < first_w {
        let t = w / first_w;
        add_scaled(accum, &target.indices, &ib[0].1, t);
        return;
    }

    for seg in ib.windows(2) {
        let wa = f64::from(seg[0].0);
        let wb = f64::from(seg[1].0);
        if w == wb {
            add_exact(accum, &target.indices, &seg[1].1);
            return;
        }
        if w < wb {
            let t = (w - wa) / (wb - wa);
            add_lerped(accum, &target.indices, &seg[0].1, &seg[1].1, t);
            return;
        }
    }

    let last = &ib[ib.len() - 1];
    let last_w = f64::from(last.0);
    if w == 1.0 {
        add_exact(accum, &target.indices, &target.deltas);
        return;
    }

    let t = (w - last_w) / (1.0 - last_w);
    add_lerped(accum, &target.indices, &last.1, &target.deltas, t);
}

fn add_exact(accum: &mut [[f64; 3]], indices: &[u32], deltas: &[[f32; 3]]) {
    for (&idx, &d) in indices.iter().zip(deltas) {
        let slot = &mut accum[idx as usize];
        slot[0] += f64::from(d[0]);
        slot[1] += f64::from(d[1]);
        slot[2] += f64::from(d[2]);
    }
}

fn add_scaled(accum: &mut [[f64; 3]], indices: &[u32], deltas: &[[f32; 3]], scale: f64) {
    for (&idx, &d) in indices.iter().zip(deltas) {
        let slot = &mut accum[idx as usize];
        slot[0] += scale * f64::from(d[0]);
        slot[1] += scale * f64::from(d[1]);
        slot[2] += scale * f64::from(d[2]);
    }
}

fn add_lerped(accum: &mut [[f64; 3]], indices: &[u32], da: &[[f32; 3]], db: &[[f32; 3]], t: f64) {
    for ((&idx, &a), &b) in indices.iter().zip(da).zip(db) {
        let slot = &mut accum[idx as usize];
        let a0 = f64::from(a[0]);
        let a1 = f64::from(a[1]);
        let a2 = f64::from(a[2]);
        slot[0] += a0 + t * (f64::from(b[0]) - a0);
        slot[1] += a1 + t * (f64::from(b[1]) - a1);
        slot[2] += a2 + t * (f64::from(b[2]) - a2);
    }
}

/// Builds a deterministic vertex mirror pairing across `axis` using a sorted primary-axis
/// search within Euclidean `tolerance`. Fails closed if any vertex has no partner.
fn build_mirror_partners(
    base: &[[f32; 3]],
    axis: usize,
    tolerance: f32,
) -> Result<Vec<u32>, BlendShapeError> {
    let c1 = (axis + 1) % 3;
    let c2 = (axis + 2) % 3;

    let mut order: Vec<usize> = (0..base.len()).collect();
    order.sort_by(|&a, &b| {
        let pa = base[a];
        let pb = base[b];
        cmp_f64_norm(f64::from(pa[axis]), f64::from(pb[axis]))
            .then_with(|| cmp_f64_norm(f64::from(pa[c1]), f64::from(pb[c1])))
            .then_with(|| cmp_f64_norm(f64::from(pa[c2]), f64::from(pb[c2])))
            .then_with(|| a.cmp(&b))
    });

    let tol = f64::from(tolerance);
    let mut partners = Vec::with_capacity(base.len());

    for &p in base {
        let mut q = [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])];
        q[axis] = normalize_zero_f64(-q[axis]);

        let lo = q[axis] - tol;
        let hi = q[axis] + tol;

        let start =
            order.partition_point(|&idx| normalize_zero_f64(f64::from(base[idx][axis])) < lo);

        let mut best: Option<(usize, f64)> = None;
        for &cand_idx in &order[start..] {
            let cand_axis = normalize_zero_f64(f64::from(base[cand_idx][axis]));
            if cand_axis > hi {
                break;
            }
            let cand = base[cand_idx];
            let dx = f64::from(cand[0]) - q[0];
            let dy = f64::from(cand[1]) - q[1];
            let dz = f64::from(cand[2]) - q[2];
            let dist = (dx * dx + dy * dy + dz * dz).sqrt();
            if dist <= tol {
                let replace = match best {
                    None => true,
                    Some((best_idx, best_dist)) => {
                        dist < best_dist || (dist == best_dist && cand_idx < best_idx)
                    }
                };
                if replace {
                    best = Some((cand_idx, dist));
                }
            }
        }

        let (partner_idx, _) = best.ok_or(BlendShapeError::MirrorFailed)?;
        partners.push(partner_idx as u32);
    }

    Ok(partners)
}
