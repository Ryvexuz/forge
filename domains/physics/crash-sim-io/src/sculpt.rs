//! One sculpt stroke on a [`crate::mesh::Editor`], as a single undo step.
//!
//! This is the Stage 5 follow-up in `docs/STAGE5.md`. It does not retessellate, split
//! faces, or run by itself. The solver, the `.track` lap timer and every existing scene
//! stay on their old path until something calls [`apply`].
//!
//! A stroke moves vertices inside a sphere. The weight is 1 at the centre and 0 on the
//! boundary ([`falloff`]). [`Brush::Inflate`] moves along the average outward unit normal.
//! [`Brush::Stroke`] moves along one tangent. [`Brush::Smooth`] moves toward the average
//! of the neighbouring vertices, using the positions from before the stroke, once.
//!
//! [`Stroke::mirror_z`] copies a displacement from a vertex at z > 0 onto the vertex at
//! (x, y, −z), with the z component flipped. A vertex on z = 0 keeps x and y and drops z.
//! Pairing is exact `f64` bits, not a tolerance weld. The negative-z side is not brushed
//! on its own: it only follows its partner.

use crate::mesh::Editor;
use crash_sim_core::vec3::Vec3;
use std::collections::{BTreeMap, BTreeSet};

/// How the brush moves a vertex that sits at the centre of the sphere.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Brush {
    /// `distance` metres along the average outward unit normal. Negative pushes inward.
    Inflate { distance: f64 },
    /// The same displacement (m) for every vertex, before falloff. Not a unit vector:
    /// its length is the strength.
    Stroke { tangent: Vec3 },
    /// Fraction of the way toward the neighbour average at the centre. In (0, 1].
    Smooth { amount: f64 },
}

/// One stroke. [`apply`] either commits it as one undo step or leaves the editor alone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stroke {
    pub center: Vec3,
    pub radius: f64,
    pub brush: Brush,
    /// Mirror displacements across z = 0. See the module docs.
    pub mirror_z: bool,
}

/// Smoothstep weight: 1 at `dist` <= 0, 0 at `dist` >= `radius`, with zero slope at both
/// ends. A non-finite input or a radius that is not > 0 weighs 0. [`apply`] refuses those
/// radii itself; this function is the curve the stroke uses.
pub fn falloff(dist: f64, radius: f64) -> f64 {
    if !(dist.is_finite() && radius.is_finite()) || radius <= 0.0 || dist >= radius {
        return 0.0;
    }
    if dist <= 0.0 {
        return 1.0;
    }
    let u = 1.0 - dist / radius;
    u * u * (3.0 - 2.0 * u)
}

/// Apply `stroke` to `editor`. On `Ok`, the mesh, the follow offsets and one undo entry
/// have changed, and the selection and the face loops have not. On `Err`, nothing has.
pub fn apply(editor: &mut Editor, stroke: &Stroke) -> Result<(), String> {
    let mesh = editor.mesh();
    if mesh.pos.is_empty() || mesh.faces.is_empty() {
        return Err("a sculpt stroke needs vertices and faces".into());
    }
    let center = stroke.center;
    if !(center.x.is_finite() && center.y.is_finite() && center.z.is_finite()) {
        return Err("brush centre is not finite".into());
    }
    if !(stroke.radius.is_finite() && stroke.radius > 0.0) {
        return Err(format!(
            "brush radius {} must be a finite number > 0",
            stroke.radius
        ));
    }
    match stroke.brush {
        Brush::Inflate { distance } => {
            if !(distance.is_finite() && distance != 0.0) {
                return Err(format!(
                    "inflate distance {distance} must be a finite non-zero number"
                ));
            }
        }
        Brush::Stroke { tangent } => {
            if !(tangent.x.is_finite() && tangent.y.is_finite() && tangent.z.is_finite()) {
                return Err("stroke tangent is not finite".into());
            }
            if tangent == Vec3::ZERO {
                return Err("stroke tangent must not be zero".into());
            }
        }
        Brush::Smooth { amount } => {
            if !(amount.is_finite() && amount > 0.0 && amount <= 1.0) {
                return Err(format!(
                    "smooth amount {amount} must be a finite number in (0, 1]"
                ));
            }
        }
    }
    for (i, p) in mesh.pos.iter().enumerate() {
        if !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite()) {
            return Err(format!("vertex {i} is not finite"));
        }
    }

    let mirror = if stroke.mirror_z {
        Some(mirror_index(&mesh.pos)?)
    } else {
        None
    };
    let normals = if matches!(stroke.brush, Brush::Inflate { .. }) {
        Some(vertex_normals(mesh)?)
    } else {
        None
    };
    let neighbors = if matches!(stroke.brush, Brush::Smooth { .. }) {
        Some(vertex_neighbors(mesh)?)
    } else {
        None
    };

    let n = mesh.pos.len();
    let mut delta = vec![Vec3::ZERO; n];
    for i in 0..n {
        if stroke.mirror_z && mesh.pos[i].z < 0.0 {
            continue;
        }
        let w = falloff((mesh.pos[i] - center).length(), stroke.radius);
        if w == 0.0 {
            continue;
        }
        delta[i] = brush_delta(
            mesh,
            stroke.brush,
            i,
            w,
            normals.as_deref(),
            neighbors.as_deref(),
        )?;
        if stroke.mirror_z && mesh.pos[i].z == 0.0 {
            delta[i].z = 0.0;
        }
    }
    if let Some(index) = mirror.as_ref() {
        for i in 0..n {
            if mesh.pos[i].z <= 0.0 || delta[i] == Vec3::ZERO {
                continue;
            }
            let j = index[i].ok_or_else(|| format!("vertex {i} has no mirror across z = 0"))?;
            delta[j] = Vec3::new(delta[i].x, delta[i].y, -delta[i].z);
        }
    }
    if delta.iter().all(|d| *d == Vec3::ZERO) {
        return Err("the brush hits no vertex".into());
    }
    editor.displace(&delta)
}

fn brush_delta(
    mesh: &crate::mesh::Mesh,
    brush: Brush,
    vertex: usize,
    weight: f64,
    normals: Option<&[Option<Vec3>]>,
    neighbors: Option<&[Vec<u32>]>,
) -> Result<Vec3, String> {
    match brush {
        Brush::Inflate { distance } => {
            let n = normals
                .and_then(|all| all.get(vertex).copied().flatten())
                .ok_or_else(|| format!("vertex {vertex} has no outward normal"))?;
            Ok(n * (distance * weight))
        }
        Brush::Stroke { tangent } => Ok(tangent * weight),
        Brush::Smooth { amount } => {
            let nb = neighbors
                .and_then(|all| all.get(vertex))
                .ok_or_else(|| format!("vertex {vertex} has no neighbours"))?;
            if nb.is_empty() {
                return Err(format!("vertex {vertex} has no neighbours"));
            }
            let mut avg = Vec3::ZERO;
            for &j in nb {
                avg += mesh.pos[j as usize];
            }
            avg *= 1.0 / nb.len() as f64;
            Ok((avg - mesh.pos[vertex]) * (amount * weight))
        }
    }
}

/// Partner index for a vertex at z > 0, when that exact reflected position exists.
/// A vertex on z = 0 maps to itself. A vertex at z < 0 stays `None`: the stroke
/// fills it from the partner. A missing partner stays `None` until that vertex moves.
fn mirror_index(pos: &[Vec3]) -> Result<Vec<Option<usize>>, String> {
    let mut map: BTreeMap<(u64, u64, u64), usize> = BTreeMap::new();
    for (i, p) in pos.iter().enumerate() {
        let key = (p.x.to_bits(), p.y.to_bits(), p.z.to_bits());
        if let Some(prev) = map.insert(key, i) {
            return Err(format!("vertices {prev} and {i} are at the same position"));
        }
    }
    let mut partners = vec![None; pos.len()];
    for (i, p) in pos.iter().enumerate() {
        if p.z == 0.0 {
            partners[i] = Some(i);
            continue;
        }
        if p.z < 0.0 {
            continue;
        }
        let key = (p.x.to_bits(), p.y.to_bits(), (-p.z).to_bits());
        if let Some(&j) = map.get(&key) {
            if pos[j].z < 0.0 {
                partners[i] = Some(j);
            }
        }
    }
    Ok(partners)
}

fn vertex_normals(mesh: &crate::mesh::Mesh) -> Result<Vec<Option<Vec3>>, String> {
    let mut sum = vec![Vec3::ZERO; mesh.pos.len()];
    let mut seen = vec![false; mesh.pos.len()];
    for (fi, face) in mesh.faces.iter().enumerate() {
        let n = mesh
            .face_normal(fi)
            .ok_or_else(|| format!("face {fi} has no area"))?;
        for &v in face {
            let i = v as usize;
            if i >= mesh.pos.len() {
                return Err(format!("face {fi} names a missing vertex {v}"));
            }
            sum[i] += n;
            seen[i] = true;
        }
    }
    Ok(sum
        .into_iter()
        .zip(seen)
        .map(|(s, was)| if was { s.try_normalize_scaled() } else { None })
        .collect())
}

fn vertex_neighbors(mesh: &crate::mesh::Mesh) -> Result<Vec<Vec<u32>>, String> {
    let mut sets = vec![BTreeSet::new(); mesh.pos.len()];
    for (fi, face) in mesh.faces.iter().enumerate() {
        if face.len() < 2 {
            return Err(format!("face {fi} has no edge"));
        }
        for e in 0..face.len() {
            let a = face[e];
            let b = face[(e + 1) % face.len()];
            if a as usize >= mesh.pos.len() || b as usize >= mesh.pos.len() {
                return Err(format!("face {fi} names a missing vertex"));
            }
            if a != b {
                sets[a as usize].insert(b);
                sets[b as usize].insert(a);
            }
        }
    }
    Ok(sets.into_iter().map(|s| s.into_iter().collect()).collect())
}
