//! Triangles that many bodies share.

use std::collections::BTreeMap;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use foundation::vec::Vec3;
use rapier3d::parry::shape::{Shape as Solid, SharedShape};

use crate::shape;
use crate::types::Error;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Triangles {
    pub vertices: Vec<Vec3>,
    pub indices: Vec<[u32; 3]>,
}

/// What makes the triangles of a [`Mesh`]. Whoever checks a shape may catch a panic in it.
pub trait Make: Fn() -> Triangles + Send + Sync + RefUnwindSafe + UnwindSafe {}

impl<F: Fn() -> Triangles + Send + Sync + RefUnwindSafe + UnwindSafe> Make for F {}

enum Source {
    Kept(Arc<Triangles>),
    /// Made when someone needs them, and shared by those who do at the same time.
    Made {
        make: Box<dyn Make>,
        last: Mutex<Weak<Triangles>>,
    },
}

/// A surface made of triangles. Bodies of the same size share what physics needs of it.
///
/// Preparing a large one takes a while. [`Mesh::prepare`] can do that on another thread, before
/// the body is added.
pub struct Mesh {
    source: Source,
    ends: OnceLock<Option<[Vec3; 2]>>,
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
        Self::of(Source::Kept(Arc::new(Triangles { vertices, indices })))
    }

    /// A surface that takes no memory until something collides with it. `make` has to give the
    /// same triangles every time.
    pub fn made(make: impl Make + 'static) -> Self {
        Self::of(Source::Made {
            make: Box::new(make),
            last: Mutex::default(),
        })
    }

    fn of(source: Source) -> Self {
        Self {
            source,
            ends: OnceLock::new(),
            built: Mutex::default(),
        }
    }

    /// The least and the most of its corners along each axis, unless it has none.
    pub fn ends(&self) -> Option<[Vec3; 2]> {
        *self.ends.get_or_init(|| {
            let triangles = self.triangles();
            let corners = triangles.vertices.iter();
            corners.fold(None, |ends, &v| {
                let [low, high] = ends.unwrap_or([v; 2]);
                Some([low.min(v), high.max(v)])
            })
        })
    }

    pub fn triangles(&self) -> Arc<Triangles> {
        match &self.source {
            Source::Kept(triangles) => triangles.clone(),
            Source::Made { make, last } => {
                let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
                last.upgrade().unwrap_or_else(|| {
                    let new = Arc::new(make());
                    *last = Arc::downgrade(&new);
                    new
                })
            }
        }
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
        let triangles = self.triangles();
        let new = shape::surface(&triangles.vertices, &triangles.indices, scale)?;
        let mut built = known();
        built.retain(|_, shape| shape.strong_count() > 0);
        built.insert(key, Arc::downgrade(&new.0));
        Ok(new)
    }
}

impl std::fmt::Debug for Mesh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Mesh({} triangles)", self.triangles().indices.len())
    }
}

impl PartialEq for Mesh {
    fn eq(&self, other: &Self) -> bool {
        self.triangles() == other.triangles()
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

    #[test]
    fn triangles_are_made_once_for_all_who_need_them_together() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let made = Arc::new(AtomicUsize::new(0));
        let count = made.clone();
        let triangles = || Triangles {
            vertices: vec![Vec3::ZERO, Vec3::X, Vec3::Z],
            indices: vec![[0, 2, 1]],
        };
        let mesh = Mesh::made(move || {
            count.fetch_add(1, Ordering::Relaxed);
            triangles()
        });
        assert_eq!(made.load(Ordering::Relaxed), 0, "nobody asked for them");
        let first = mesh.triangles();
        assert!(Arc::ptr_eq(&first, &mesh.triangles()));
        assert_eq!(made.load(Ordering::Relaxed), 1);
        assert_eq!(mesh.ends(), Some([Vec3::ZERO, Vec3::X + Vec3::Z]));
        drop(first);
        assert!(mesh.ends().is_some());
        let body = mesh.at(Vec3::ONE).unwrap();
        let again = mesh.at(Vec3::ONE).unwrap();
        assert!(Arc::ptr_eq(&body.0, &again.0));
        assert_eq!(made.load(Ordering::Relaxed), 2, "once more for the body");
        let kept = triangles();
        assert_eq!(mesh, Mesh::new(kept.vertices, kept.indices));
    }
}
