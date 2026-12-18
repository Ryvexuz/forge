//! Uniform pressure on exterior triangles of a linear tet mesh, as [`TractionFace`] loads.
//!
//! Imported surface groups keep their file winding, so a normal taken from the triangle's
//! node order can point either way. Here each face's normal is instead oriented by its sole
//! owning tet: it points toward that tet's opposite vertex, i.e. into the body.

use super::TractionFace;
use crate::mesh::{MeshError, TetMesh, Vec3};
use std::collections::HashMap;
use std::fmt;

/// Reasons [`pressure_traction_faces`] rejects its input.
#[derive(Debug, Clone, PartialEq)]
pub enum PressureLoadError {
    /// The mesh fails [`TetMesh::validate`].
    Mesh(MeshError),
    /// The pressure is NaN or infinite.
    NonFinitePressure,
    /// `faces[face]` references a node index `>= mesh.nodes.len()`.
    IndexOutOfRange { face: usize, node: usize },
    /// `faces[face]` repeats a node, or its area or normal is zero or not finite.
    DegenerateFace { face: usize },
    /// `faces[face]` has the same node set as `faces[first]` (in any order or winding).
    DuplicateFace { face: usize, first: usize },
    /// `faces[face]` is not a face of exactly one tet: `owners` is 0 for a triangle that is
    /// no tet face and 2 for an interior face.
    InvalidOwnership { face: usize, owners: usize },
    /// The load on `faces[face]` (pressure times area) is not finite.
    NonFiniteLoad { face: usize },
}

impl fmt::Display for PressureLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mesh(e) => write!(f, "invalid mesh: {e}"),
            Self::NonFinitePressure => write!(f, "pressure is not finite"),
            Self::IndexOutOfRange { face, node } => {
                write!(f, "face {face} references out-of-range node {node}")
            }
            Self::DegenerateFace { face } => {
                write!(f, "face {face} is degenerate (repeated node or zero area)")
            }
            Self::DuplicateFace { face, first } => {
                write!(f, "face {face} duplicates face {first}")
            }
            Self::InvalidOwnership { face, owners } => write!(
                f,
                "face {face} is owned by {owners} tets (an exterior face has exactly one)"
            ),
            Self::NonFiniteLoad { face } => write!(f, "load on face {face} is not finite"),
        }
    }
}

impl std::error::Error for PressureLoadError {}

/// Converts a uniform pressure `pressure_pa` (Pa, positive pushes into the body) on the
/// exterior triangles `faces` of `mesh` into [`TractionFace`] loads for
/// [`super::solve_tet3d_elasticity_general`].
///
/// Each returned face keeps the caller's node order and carries the traction
/// `pressure_pa * n`, where `n` is the unit normal of the undeformed triangle oriented
/// toward the opposite vertex of the face's sole owning tet. The result does not depend on
/// the winding of `faces`. A negative pressure (suction) pulls outward.
///
/// The mesh must pass [`TetMesh::validate`]. Every face must reference valid, distinct
/// nodes, have a finite non-zero area, belong to exactly one tet and appear once
/// (independent of node order).
pub fn pressure_traction_faces(
    mesh: &TetMesh,
    faces: &[[usize; 3]],
    pressure_pa: f64,
) -> Result<Vec<TractionFace>, PressureLoadError> {
    mesh.validate().map_err(PressureLoadError::Mesh)?;
    if !pressure_pa.is_finite() {
        return Err(PressureLoadError::NonFinitePressure);
    }

    // Sorted node set -> (face index, owner count, opposite vertex of the last owner).
    let mut selected: HashMap<[usize; 3], (usize, usize, usize)> =
        HashMap::with_capacity(faces.len());
    for (face, &nodes) in faces.iter().enumerate() {
        if let Some(&node) = nodes.iter().find(|&&n| n >= mesh.nodes.len()) {
            return Err(PressureLoadError::IndexOutOfRange { face, node });
        }
        let mut key = nodes;
        key.sort_unstable();
        if key[0] == key[1] || key[1] == key[2] {
            return Err(PressureLoadError::DegenerateFace { face });
        }
        if let Some(&(first, _, _)) = selected.get(&key) {
            return Err(PressureLoadError::DuplicateFace { face, first });
        }
        selected.insert(key, (face, 0, usize::MAX));
    }

    for &[a, b, c, d] in &mesh.tets {
        for (tri, opposite) in [
            ([a, b, c], d),
            ([a, b, d], c),
            ([a, c, d], b),
            ([b, c, d], a),
        ] {
            let mut key = tri;
            key.sort_unstable();
            if let Some(entry) = selected.get_mut(&key) {
                entry.1 += 1;
                entry.2 = opposite;
            }
        }
    }

    let mut out = Vec::with_capacity(faces.len());
    for (face, &nodes) in faces.iter().enumerate() {
        let mut key = nodes;
        key.sort_unstable();
        let (_, owners, opposite) = selected[&key];
        if owners != 1 {
            return Err(PressureLoadError::InvalidOwnership { face, owners });
        }
        let [p0, p1, p2] = nodes.map(|n| mesh.nodes[n]);
        let cross = (p1 - p0).cross(p2 - p0);
        let len = cross.length();
        if !len.is_finite() || len <= 0.0 {
            return Err(PressureLoadError::DegenerateFace { face });
        }
        let mut normal = cross / len;
        let toward_opposite = normal.dot(mesh.nodes[opposite] - p0);
        if !toward_opposite.is_finite() || toward_opposite == 0.0 {
            return Err(PressureLoadError::DegenerateFace { face });
        }
        if toward_opposite < 0.0 {
            normal = -normal;
        }
        let traction_pa: Vec3 = normal * pressure_pa;
        // The solver applies `traction * area / 3` per node; keep that finite too.
        if !traction_pa.is_finite() || !(pressure_pa * 0.5 * len).is_finite() {
            return Err(PressureLoadError::NonFiniteLoad { face });
        }
        out.push(TractionFace { nodes, traction_pa });
    }
    Ok(out)
}
