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

/// What the engine needs of some triangles. If they go all around something they hold things on the
/// outside, which also gets out what is in there. A single sheet holds them on both sides.
pub(crate) fn surface(vertices: &[Vec3], indices: &[[u32; 3]]) -> Result<Arc<Surface>, Error> {
    let known = |&i: &u32| (i as usize) < vertices.len();
    if !indices.iter().flatten().all(known) {
        return Err(Error::Invalid("triangle index"));
    }
    let built = if goes_around(vertices, indices) {
        Surface::new(vertices, indices)
    } else {
        Surface::two_sided(vertices, indices, &[])
    };
    built.map(Arc::new).map_err(|error| match error {
        ShapeError::NotFinite => Error::Invalid("shape vertex"),
        _ => Error::Invalid("triangle mesh"),
    })
}

/// Whether triangles close around one or more volumes, with their fronts to the outside.
fn goes_around(vertices: &[Vec3], indices: &[[u32; 3]]) -> bool {
    // Corners that lie together are one. Zero has two signs.
    let place = |i: u32| {
        (vertices[i as usize] + Vec3::ZERO)
            .to_array()
            .map(f32::to_bits)
    };
    let mut order: Vec<u32> = (0..vertices.len() as u32).collect();
    order.sort_unstable_by_key(|&i| place(i));
    let mut first = vec![0; vertices.len()];
    for (at, &i) in order.iter().enumerate() {
        let before = order[at.saturating_sub(1)];
        let same = place(before) == place(i);
        first[i as usize] = if same { first[before as usize] } else { i };
        if at == 0 {
            first[i as usize] = i;
        }
    }
    // Every edge has to be gone along as often one way as the other.
    let mut edges = Vec::with_capacity(3 * indices.len());
    let mut leads: Vec<u32> = (0..vertices.len() as u32).collect();
    for corners in indices {
        let [a, b, c] = corners.map(|i| first[i as usize]);
        if a == b || b == c || c == a {
            continue;
        }
        for (from, to) in [(a, b), (b, c), (c, a)] {
            let way = if from < to { 1 } else { -1 };
            edges.push((from.min(to), from.max(to), way));
            let [one, other] = [from, to].map(|i| lead(&mut leads, i));
            leads[one.max(other) as usize] = one.min(other);
        }
    }
    edges.sort_unstable();
    let mut pairs = edges.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1));
    if edges.is_empty() || !pairs.all(|one| one.iter().map(|edge| edge.2).sum::<i32>() == 0) {
        return false;
    }
    // Each piece that hangs together by itself has to have an inside.
    let mut volumes = vec![0.0f64; vertices.len()];
    for corners in indices {
        let piece = lead(&mut leads, first[corners[0] as usize]);
        let from = vertices[piece as usize];
        let [a, b, c] = corners.map(|i| vertices[i as usize] - from);
        volumes[piece as usize] += f64::from(a.dot(b.cross(c)));
    }
    volumes.iter().all(|&volume| volume >= 0.0) && volumes.iter().any(|&volume| volume > 0.0)
}

/// The lowest corner that hangs together with this one.
fn lead(leads: &mut [u32], mut i: u32) -> u32 {
    while leads[i as usize] != i {
        leads[i as usize] = leads[leads[i as usize] as usize];
        i = leads[i as usize];
    }
    i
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
    fn only_what_goes_around_something_has_an_inside() {
        let corner = |i: u32| Vec3::new((i & 1) as f32, (i >> 1 & 1) as f32, (i >> 2) as f32);
        let faces = [
            [0, 4, 6, 2],
            [1, 3, 7, 5],
            [0, 1, 5, 4],
            [2, 6, 7, 3],
            [0, 2, 3, 1],
            [4, 5, 7, 6],
        ];
        // Every face with corners of its own, as they come from a renderer.
        let vertices: Vec<Vec3> = faces.iter().flatten().map(|&i| corner(i)).collect();
        let face = |f: u32| [0, 1, 2, 0, 2, 3].map(|i| 4 * f + i);
        let all: Vec<u32> = (0..6).flat_map(face).collect();
        let cube: Vec<[u32; 3]> = all.chunks(3).map(|c| [c[0], c[1], c[2]]).collect();
        assert!(goes_around(&vertices, &cube));
        assert_eq!(surface(&vertices, &cube).unwrap().triangles(), 12);
        assert!(!goes_around(&vertices, &cube[1..]), "it is open");
        assert_eq!(surface(&vertices, &cube[1..]).unwrap().triangles(), 22);
        let inside_out: Vec<[u32; 3]> = cube.iter().map(|&[a, b, c]| [a, c, b]).collect();
        assert!(!goes_around(&vertices, &inside_out));
        // One that is right does not make up for one that is not.
        let far = vertices.iter().map(|&v| v * 0.5 + Vec3::X * 5.0);
        let both: Vec<Vec3> = vertices.iter().copied().chain(far).collect();
        let moved = inside_out.iter().map(|t| t.map(|i| i + 24));
        let two: Vec<[u32; 3]> = cube.iter().copied().chain(moved).collect();
        assert!(!goes_around(&both, &two));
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
