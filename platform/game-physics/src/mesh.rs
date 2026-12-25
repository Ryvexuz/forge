//! Triangles that many bodies share.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use foundation::vec::Vec3;
use rapier3d::parry::shape::{Shape as Solid, SharedShape};

use crate::shape;
use crate::types::Error;

/// A surface made of triangles. Bodies of the same size share what physics needs of it.
///
/// Preparing a large one takes a while. [`Mesh::prepare`] can do that on another thread, before
/// the body is added.
pub struct Mesh {
    vertices: Vec<Vec3>,
    indices: Vec<[u32; 3]>,
    /// By the bits of the scale.
    built: Mutex<BTreeMap<[u32; 3], Weak<dyn Solid>>>,
}

/// Keeps a prepared size of a [`Mesh`] until a body uses it.
#[derive(Clone)]
pub struct Prepared {
    _shape: SharedShape,
}

impl Mesh {
    pub fn new(vertices: Vec<Vec3>, indices: Vec<[u32; 3]>) -> Self {
        Self {
            vertices,
            indices,
            built: Mutex::default(),
        }
    }

    pub fn vertices(&self) -> &[Vec3] {
        &self.vertices
    }

    pub fn indices(&self) -> &[[u32; 3]] {
        &self.indices
    }

    /// Makes adding a body of this `scale` quick for as long as the result is kept.
    pub fn prepare(&self, scale: Vec3) -> Result<Prepared, Error> {
        let _shape = self.at(scale)?;
        Ok(Prepared { _shape })
    }

    pub(crate) fn at(&self, scale: Vec3) -> Result<SharedShape, Error> {
        let key = scale.to_array().map(f32::to_bits);
        let known = || self.built.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(shape) = known().get(&key).and_then(Weak::upgrade) {
            return Ok(SharedShape(shape));
        }
        // Without the lock, so that nobody waits for a size they do not need.
        let new = shape::surface(&self.vertices, &self.indices, scale)?;
        let mut built = known();
        built.retain(|_, shape| shape.strong_count() > 0);
        built.insert(key, Arc::downgrade(&new.0));
        Ok(new)
    }
}

impl std::fmt::Debug for Mesh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Mesh({} triangles)", self.indices.len())
    }
}

impl PartialEq for Mesh {
    fn eq(&self, other: &Self) -> bool {
        self.vertices == other.vertices && self.indices == other.indices
    }
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Prepared")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_of_one_size_share_a_shape_that_goes_with_the_last() {
        let corners = [Vec3::ZERO, Vec3::X, Vec3::Z].to_vec();
        let mesh = Mesh::new(corners, vec![[0, 2, 1]]);
        let first = mesh.at(Vec3::ONE).unwrap();
        let again = mesh.at(Vec3::ONE).unwrap();
        assert!(Arc::ptr_eq(&first.0, &again.0));
        let large = mesh.at(Vec3::ONE * 2.0).unwrap();
        assert!(!Arc::ptr_eq(&first.0, &large.0));
        drop((first, again));
        mesh.at(Vec3::ONE * 3.0).unwrap();
        assert_eq!(mesh.built.lock().unwrap().len(), 2, "the first one is gone");
    }
}
