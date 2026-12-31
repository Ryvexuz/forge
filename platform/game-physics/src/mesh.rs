//! Triangles that many bodies share.

use std::panic::{RefUnwindSafe, UnwindSafe};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use bodies::shape::ShapeError;
use bodies::surface::Mesh as Surface;
use foundation::vec::Vec3;

use crate::shape::finite;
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

/// A surface made of triangles. All bodies share what physics needs of it, whatever their size.
///
/// Preparing a large one takes a while. [`Mesh::prepare`] can do that on another thread, before
/// the body is added.
pub struct Mesh {
    source: Source,
    ends: OnceLock<Option<[Vec3; 2]>>,
    built: Mutex<Weak<Surface>>,
}

/// Keeps a prepared [`Mesh`] until a body uses it.
#[derive(Clone)]
pub struct Prepared {
    _surface: Arc<Surface>,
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
        if !finite(scale) || scale.x == 0.0 || scale.y == 0.0 || scale.z == 0.0 {
            return Err(Error::Invalid("shape size"));
        }
        let _surface = self.surface()?;
        Ok(Prepared { _surface })
    }

    /// At its own size.
    pub(crate) fn surface(&self) -> Result<Arc<Surface>, Error> {
        let known = || self.built.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(surface) = known().upgrade() {
            return Ok(surface);
        }
        // Without the lock, so that nobody who asks for the triangles has to wait.
        let triangles = self.triangles();
        let new = surface(&triangles.vertices, &triangles.indices)?;
        *known() = Arc::downgrade(&new);
        Ok(new)
    }
}

/// What the engine needs of some triangles. They hold things on both sides, also when they go all around
/// something: that can be a rock or a room, whose things are inside. Whatever starts across the
/// surface goes to the side where its middle is, and what starts inside stays there.
pub(crate) fn surface(vertices: &[Vec3], indices: &[[u32; 3]]) -> Result<Arc<Surface>, Error> {
    let known = |&i: &u32| (i as usize) < vertices.len();
    if !indices.iter().flatten().all(known) {
        return Err(Error::Invalid("triangle index"));
    }
    let built = Surface::two_sided(vertices, indices, &[]);
    built.map(Arc::new).map_err(|error| match error {
        ShapeError::NotFinite => Error::Invalid("shape vertex"),
        _ => Error::Invalid("triangle mesh"),
    })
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
    fn all_bodies_share_a_surface_that_goes_with_the_last() {
        let corners = [Vec3::ZERO, Vec3::X, Vec3::Z].to_vec();
        let mesh = Mesh::new(corners, vec![[0, 2, 1]]);
        let first = mesh.surface().unwrap();
        let again = mesh.surface().unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        let large = mesh.prepare(Vec3::ONE * 2.0).unwrap();
        assert!(Arc::ptr_eq(&first, &large._surface));
        drop((first, again));
        assert!(mesh.built.lock().unwrap().upgrade().is_some());
        drop(large);
        assert!(mesh.built.lock().unwrap().upgrade().is_none());
        assert!(mesh.prepare(Vec3::new(1.0, 0.0, 1.0)).is_err());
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
        let body = mesh.surface().unwrap();
        let again = mesh.surface().unwrap();
        assert!(Arc::ptr_eq(&body, &again));
        assert_eq!(made.load(Ordering::Relaxed), 2, "once more for the body");
        let kept = triangles();
        assert_eq!(mesh, Mesh::new(kept.vertices, kept.indices));
    }
}
