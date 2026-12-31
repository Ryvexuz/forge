//! Pairs of colliders whose boxes overlap, for as long as they do.

use crate::manifold::{Cache, Manifold};
use crate::math::{Aabb, Pose, Quat, Vec3};

/// Bits of [`Contact::flags`].
pub mod flag {
    /// It has points that hold.
    pub const TOUCHING: u32 = 1;
    /// Its boxes no longer overlap, so it goes at the end of the step.
    pub const APART: u32 = 1 << 1;
    pub const BEGAN: u32 = 1 << 2;
    pub const ENDED: u32 = 1 << 3;
    /// One of the colliders is a sensor.
    pub const SENSOR: u32 = 1 << 4;
    /// The first shape is a surface.
    pub const SURFACE: u32 = 1 << 5;
    /// `then` and `turns` say where the bodies were when the points were found.
    pub const KNOWN: u32 = 1 << 6;
    /// This step uses the points of an earlier one, so only their gaps are new: see
    /// [`crate::refresh::follow`]. With several threads the solver finds those, and until then the old ones are there.
    pub const RECYCLED: u32 = 1 << 7;
    /// One of the bodies cannot be pushed.
    pub const FIXED: u32 = 1 << 8;
    /// `rested` says what it carried when one of its bodies began to rest beside others that move.
    pub const RESTED: u32 = 1 << 9;
    /// One of the shapes rocks, see [`crate::shape::Shape::rocks`]. Only right with [`KNOWN`].
    pub const ROCKS: u32 = 1 << 10;
    /// Its points are those of a little later, see `Soon` in [`crate::refresh`].
    pub const AHEAD: u32 = 1 << 11;
}

/// Contacts are many and lie scattered, so what is needed together shares lines of the cache: the
/// first two have what the solver reads once and where the bodies were, the third what is needed when points are
/// found anew, and the last three are the [`Manifold`]. The order below is the one in memory. As long as a contact is
/// kept, nobody but the solver looks at more than the first two, and it writes only the last two.
#[derive(Debug, Clone, PartialEq)]
#[repr(C, align(64))]
pub struct Contact {
    /// First the one whose shape ranks higher, or the lower index of two that rank the same.
    pub colliders: [u32; 2],
    pub bodies: [u32; 2],
    pub flags: u32,
    pub friction: f32,
    pub bounce: f32,
    pub rolling: f32,
    /// How fast the surface of the first runs over that of the second, in the world.
    pub belt: Vec3,
    /// Where it is in the constraint graph, if it is.
    pub colour: u32,
    /// Instead of `manifold` and `cache`, if the first shape is a surface.
    pub surface: Option<Box<SurfaceContact>>,
    pub place: u32,
    /// What [`crate::solver::brief`] says of it.
    pub brief: u32,
    /// The second body in the first when the points were found, and how both were turned.
    pub then: Pose,
    pub turns: [Quat; 2],
    /// How much of its overlap it was put in with and has not left yet, in metres: see [`crate::refresh`].
    pub placed: f32,
    pub cache: Cache,
    /// See [`flag::RESTED`]. Newton seconds of a step, on the second body.
    pub rested: Vec3,
    /// Its place in the `contacts` of its bodies.
    pub in_body: [u32; 2],
    /// Of two convex shapes. `count` is zero when they do not touch.
    pub manifold: Manifold,
}

const _: () = assert!(size_of::<Contact>() == 6 * 64);
const _: () = assert!(std::mem::offset_of!(Contact, cache) == 2 * 64);
const _: () = assert!(std::mem::offset_of!(Contact, manifold) == 3 * 64);

/// What a contact with triangles has more of.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SurfaceContact {
    pub manifolds: Vec<Manifold>,
    /// Which of the collider's materials there are under the points of all manifolds, and at how many
    /// of the points. Empty if the surface does not tell them apart.
    pub materials: Vec<(u16, f32)>,
    /// For each triangle that was near.
    pub caches: Vec<(u32, Cache)>,
    /// The box, in the space of the surface, that `caches` has all triangles of.
    pub around: Option<Aabb>,
    /// From where the middle of the shape is taken to be, which for what rolls is a little ahead, to where it
    /// is, in the space of the surface.
    pub back: Vec3,
}

impl SurfaceContact {
    /// Forgets everything, but keeps the memory.
    pub fn clear(&mut self) {
        self.manifolds.clear();
        self.materials.clear();
        self.caches.clear();
        self.around = None;
    }
}

impl Contact {
    pub fn is_touching(&self) -> bool {
        self.flags & flag::TOUCHING != 0
    }

    /// Whether it touches and is not just noticed by a sensor.
    pub fn is_solid(&self) -> bool {
        self.flags & (flag::TOUCHING | flag::SENSOR) == flag::TOUCHING
    }

    /// Newton seconds that all substeps of the last step pushed the second body with.
    pub fn load(&self, substeps: u32) -> Vec3 {
        let mut load = Vec3::ZERO;
        for manifold in self.manifolds() {
            let push: f32 = manifold.pushes.total.iter().sum();
            load += manifold.normal * push + manifold.pushes.friction * substeps as f32;
        }
        load
    }

    pub fn manifolds(&self) -> &[Manifold] {
        match &self.surface {
            Some(surface) => &surface.manifolds,
            None if self.manifold.count > 0 => std::slice::from_ref(&self.manifold),
            None => &[],
        }
    }

    pub fn manifolds_mut(&mut self) -> &mut [Manifold] {
        match &mut self.surface {
            Some(surface) => &mut surface.manifolds,
            None if self.manifold.count > 0 => std::slice::from_mut(&mut self.manifold),
            None => &mut [],
        }
    }
}
