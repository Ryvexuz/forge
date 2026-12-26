//! Jolt Physics, as much of it as `game-physics` uses.
//!
//! The C++ is in `shim.cpp`, and every struct here is laid out as it is there.

use std::ffi::c_void;
use std::ptr::NonNull;

#[repr(C)]
struct RawWorld {
    _private: [u8; 0],
}

/// A body of a [`World`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BodyId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Motion {
    Fixed = 0,
    Kinematic = 1,
    Dynamic = 2,
}

/// Which object layer a body is in: the caller's layer, 0 to 31, and what it is.
pub fn object_layer(layer: u8, motion: Motion, sensor: bool) -> u16 {
    let moving = if motion == Motion::Fixed { 0 } else { 32 };
    let sensor = if sensor { 64 } else { 0 };
    u16::from(layer & 31) | moving | sensor
}

/// Added to an object layer: fixed ground, which holds nothing from below.
pub const GROUND: u16 = 128;

/// The bits of [`BodyDesc::dofs`]: moving along x, y, z, then turning about them.
pub const ALL_DOFS: u8 = 0b11_1111;

/// What a body is made of when it is added.
#[derive(Clone, Copy)]
pub struct BodyDesc<'a> {
    pub shape: &'a Shape,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub velocity: [f32; 3],
    pub spin: [f32; 3],
    pub friction: f32,
    pub restitution: f32,
    pub gravity: f32,
    pub linear_damping: f32,
    pub angular_damping: f32,
    /// Kilograms of a dynamic body.
    pub mass: f32,
    /// Row major, about the centre of mass; all zero goes by the shape.
    pub inertia: [f32; 9],
    pub user: u64,
    pub layer: u16,
    pub motion: Motion,
    pub dofs: u8,
    /// Sweep it against what it moves through.
    pub ccd: bool,
}

#[repr(C)]
struct RawBody {
    shape: *const c_void,
    position: [f32; 3],
    rotation: [f32; 4],
    velocity: [f32; 3],
    spin: [f32; 3],
    friction: f32,
    restitution: f32,
    gravity: f32,
    linear_damping: f32,
    angular_damping: f32,
    mass: f32,
    inertia: [f32; 9],
    user: u64,
    layer: u16,
    motion: u8,
    dofs: u8,
    ccd: u8,
}

/// Where a body is and how it moves.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct State {
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    /// The centre of mass.
    pub centre: [f32; 3],
    pub velocity: [f32; 3],
    pub spin: [f32; 3],
    /// Not zero for a body that is awake.
    pub active: u32,
}

/// Two shapes that touched in the last step, or nearly did.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Contact {
    /// What the bodies were added with.
    pub a: u64,
    pub b: u64,
    /// Which part of each shape.
    pub sub_a: u32,
    pub sub_b: u32,
    pub point: [f32; 3],
    /// From `a` towards `b`.
    pub normal: [f32; 3],
    /// How far they reach into each other: below zero, they are still apart.
    pub depth: f32,
    /// Newton seconds, estimated before solving, and only for a new contact.
    pub impulse: f32,
    /// Not zero for one that the step before did not have.
    pub added: u32,
}

/// Which bodies a query looks at.
#[derive(Debug, Clone, Copy)]
pub struct Filter<'a> {
    /// What the bodies were added with, ascending.
    pub ignore: &'a [u64],
    /// Bit `n` set means layer `n` is looked at.
    pub layers: u32,
    pub sensors: bool,
    pub fixed_only: bool,
}

#[repr(C)]
struct RawFilter {
    ignore: *const u64,
    ignored: u32,
    layers: u32,
    sensors: u32,
    fixed_only: u32,
}

impl Filter<'_> {
    fn raw(&self) -> RawFilter {
        RawFilter {
            ignore: self.ignore.as_ptr(),
            ignored: self.ignore.len() as u32,
            layers: self.layers,
            sensors: self.sensors.into(),
            fixed_only: self.fixed_only.into(),
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Hit {
    pub user: u64,
    pub point: [f32; 3],
    /// Of what was hit, towards the caster; zero for a ray that starts inside.
    pub normal: [f32; 3],
    pub distance: f32,
}

unsafe extern "C" {
    fn jb_world_new(
        threads: u32,
        max_bodies: u32,
        max_pairs: u32,
        max_contacts: u32,
        gravity: *const f32,
        velocity_steps: u32,
        position_steps: u32,
        slop: f32,
        rows: *const u32,
    ) -> *mut RawWorld;
    fn jb_world_free(world: *mut RawWorld);
    fn jb_world_step(world: *mut RawWorld, dt: f32) -> u32;
    fn jb_world_contacts(world: *const RawWorld, count: *mut u32) -> *const Contact;
    fn jb_shape_box(half: *const f32, radius: f32) -> *const c_void;
    fn jb_shape_sphere(radius: f32) -> *const c_void;
    fn jb_shape_capsule(half_height: f32, radius: f32) -> *const c_void;
    fn jb_shape_cylinder(half_height: f32, radius: f32, rounding: f32) -> *const c_void;
    fn jb_shape_hull(points: *const f32, count: u32, rounding: f32) -> *const c_void;
    fn jb_shape_mesh(
        points: *const f32,
        count: u32,
        indices: *const u32,
        triangles: u32,
    ) -> *const c_void;
    fn jb_shape_compound(
        parts: *const *const c_void,
        positions: *const f32,
        rotations: *const f32,
        count: u32,
    ) -> *const c_void;
    fn jb_shape_placed(
        shape: *const c_void,
        position: *const f32,
        rotation: *const f32,
    ) -> *const c_void;
    fn jb_shape_centred(shape: *const c_void, centre: *const f32) -> *const c_void;
    fn jb_shape_release(shape: *const c_void);
    fn jb_shape_centre(shape: *const c_void, out: *mut f32);
    fn jb_shape_volume(shape: *const c_void) -> f32;
    fn jb_shape_bounds(
        shape: *const c_void,
        position: *const f32,
        rotation: *const f32,
        out: *mut f32,
    );
    fn jb_body_add(world: *mut RawWorld, desc: *const RawBody) -> u32;
    fn jb_body_remove(world: *mut RawWorld, id: u32);
    fn jb_body_states(world: *const RawWorld, ids: *const u32, count: u32, out: *mut State);
    fn jb_body_place(world: *mut RawWorld, id: u32, position: *const f32, rotation: *const f32);
    fn jb_body_drive(
        world: *mut RawWorld,
        id: u32,
        position: *const f32,
        rotation: *const f32,
        dt: f32,
    );
    fn jb_body_set_velocity(world: *mut RawWorld, id: u32, velocity: *const f32, spin: *const f32);
    fn jb_body_set_damping(world: *mut RawWorld, id: u32, linear: f32, angular: f32);
    fn jb_body_set_dofs(world: *mut RawWorld, id: u32, dofs: u8);
    fn jb_body_mass(world: *const RawWorld, id: u32) -> f32;
    fn jb_body_impulse(
        world: *mut RawWorld,
        id: u32,
        impulse: *const f32,
        at: *const f32,
        turning: *const f32,
    );
    fn jb_body_force(
        world: *mut RawWorld,
        id: u32,
        force: *const f32,
        at: *const f32,
        torque: *const f32,
    );
    fn jb_bodies_wake(world: *mut RawWorld, ids: *const u32, count: u32);
    fn jb_bodies_sleep(world: *mut RawWorld, ids: *const u32, count: u32);
    fn jb_body_reshape(world: *mut RawWorld, id: u32, shape: *const c_void);
    fn jb_body_bounds(world: *const RawWorld, id: u32, out: *mut f32);
    fn jb_cast_ray(
        world: *const RawWorld,
        origin: *const f32,
        travel: *const f32,
        filter: *const RawFilter,
        out: *mut Hit,
    ) -> u32;
    fn jb_cast_shape(
        world: *const RawWorld,
        shape: *const c_void,
        position: *const f32,
        rotation: *const f32,
        travel: *const f32,
        filter: *const RawFilter,
        out: *mut Hit,
    ) -> u32;
    fn jb_overlap(
        world: *const RawWorld,
        shape: *const c_void,
        position: *const f32,
        rotation: *const f32,
        filter: *const RawFilter,
        out: *mut u64,
        room: u32,
    ) -> u32;
    fn jb_within(
        world: *const RawWorld,
        low: *const f32,
        high: *const f32,
        out: *mut u64,
        room: u32,
    ) -> u32;
}

/// A collision shape, for any number of bodies to share. It is never changed once made.
pub struct Shape(NonNull<c_void>);

// SAFETY: a Jolt shape is immutable after creation and counts its references atomically.
unsafe impl Send for Shape {}
// SAFETY: as above.
unsafe impl Sync for Shape {}
impl std::panic::UnwindSafe for Shape {}
impl std::panic::RefUnwindSafe for Shape {}

impl Drop for Shape {
    fn drop(&mut self) {
        // SAFETY: the pointer is a reference that this value holds.
        unsafe { jb_shape_release(self.0.as_ptr()) }
    }
}

impl std::fmt::Debug for Shape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Shape({:p})", self.0)
    }
}

impl Shape {
    fn new(made: *const c_void) -> Option<Self> {
        NonNull::new(made.cast_mut()).map(Self)
    }

    fn ptr(&self) -> *const c_void {
        self.0.as_ptr()
    }

    /// `radius` is how far the edges are rounded, within the box.
    pub fn cuboid(half: [f32; 3], radius: f32) -> Option<Self> {
        // SAFETY: three floats are read.
        Self::new(unsafe { jb_shape_box(half.as_ptr(), radius) })
    }

    pub fn sphere(radius: f32) -> Option<Self> {
        // SAFETY: plain values.
        Self::new(unsafe { jb_shape_sphere(radius) })
    }

    pub fn capsule(half_height: f32, radius: f32) -> Option<Self> {
        // SAFETY: plain values.
        Self::new(unsafe { jb_shape_capsule(half_height, radius) })
    }

    pub fn cylinder(half_height: f32, radius: f32, rounding: f32) -> Option<Self> {
        // SAFETY: plain values.
        Self::new(unsafe { jb_shape_cylinder(half_height, radius, rounding) })
    }

    pub fn hull(points: &[[f32; 3]], rounding: f32) -> Option<Self> {
        // SAFETY: `count` points are read.
        Self::new(unsafe { jb_shape_hull(points.as_ptr().cast(), points.len() as u32, rounding) })
    }

    /// Triangles without volume, for fixed bodies only. Every index must be of a point.
    pub fn mesh(points: &[[f32; 3]], triangles: &[[u32; 3]]) -> Option<Self> {
        if triangles
            .iter()
            .flatten()
            .any(|&i| i as usize >= points.len())
        {
            return None;
        }
        // SAFETY: both slices are read as far as their lengths go.
        Self::new(unsafe {
            jb_shape_mesh(
                points.as_ptr().cast(),
                points.len() as u32,
                triangles.as_ptr().cast(),
                triangles.len() as u32,
            )
        })
    }

    pub fn compound(parts: &[([f32; 3], [f32; 4], &Shape)]) -> Option<Self> {
        if parts.is_empty() {
            return None;
        }
        let shapes: Vec<*const c_void> = parts.iter().map(|p| p.2.ptr()).collect();
        let positions: Vec<[f32; 3]> = parts.iter().map(|p| p.0).collect();
        let rotations: Vec<[f32; 4]> = parts.iter().map(|p| p.1).collect();
        // SAFETY: three arrays of `count` entries each.
        Self::new(unsafe {
            jb_shape_compound(
                shapes.as_ptr(),
                positions.as_ptr().cast(),
                rotations.as_ptr().cast(),
                parts.len() as u32,
            )
        })
    }

    /// This shape, somewhere else within its body.
    pub fn placed(&self, position: [f32; 3], rotation: [f32; 4]) -> Option<Self> {
        // SAFETY: a live shape, and arrays of the lengths read.
        Self::new(unsafe { jb_shape_placed(self.ptr(), position.as_ptr(), rotation.as_ptr()) })
    }

    /// This shape with its mass at `centre`, in the shape's own space.
    pub fn centred(&self, centre: [f32; 3]) -> Option<Self> {
        // SAFETY: a live shape and three floats.
        Self::new(unsafe { jb_shape_centred(self.ptr(), centre.as_ptr()) })
    }

    /// Where its mass is.
    pub fn centre(&self) -> [f32; 3] {
        let mut out = [0.0; 3];
        // SAFETY: a live shape; three floats are written.
        unsafe { jb_shape_centre(self.ptr(), out.as_mut_ptr()) }
        out
    }

    pub fn volume(&self) -> f32 {
        // SAFETY: a live shape.
        unsafe { jb_shape_volume(self.ptr()) }
    }

    /// The lowest and highest corner of what it takes up when placed here.
    pub fn bounds(&self, position: [f32; 3], rotation: [f32; 4]) -> [[f32; 3]; 2] {
        let mut out = [[0.0; 3]; 2];
        // SAFETY: a live shape; six floats are written.
        unsafe {
            jb_shape_bounds(
                self.ptr(),
                position.as_ptr(),
                rotation.as_ptr(),
                out.as_mut_ptr().cast(),
            )
        }
        out
    }
}

/// What a [`World`] is made with. The room is all there is: past it Jolt leaves bodies and
/// contacts out.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    pub threads: u32,
    pub max_bodies: u32,
    pub max_pairs: u32,
    pub max_contacts: u32,
    pub gravity: [f32; 3],
    pub velocity_steps: u32,
    pub position_steps: u32,
    /// How far bodies may reach into each other before they are pushed apart.
    pub slop: f32,
    /// Which layers each of the 32 collides with.
    pub rows: [u32; 32],
}

/// A Jolt physics system. Bodies never fall asleep by themselves: see [`World::sleep`].
pub struct World(NonNull<RawWorld>);

// SAFETY: the system is used by one thread at a time through `&mut`, and the functions that take
// `&self` only read it.
unsafe impl Send for World {}
// SAFETY: as above.
unsafe impl Sync for World {}
impl std::panic::UnwindSafe for World {}
impl std::panic::RefUnwindSafe for World {}

impl Drop for World {
    fn drop(&mut self) {
        // SAFETY: the pointer came from `jb_world_new` and is freed once.
        unsafe { jb_world_free(self.0.as_ptr()) }
    }
}

impl World {
    pub fn new(settings: &Settings) -> Option<Self> {
        let s = settings;
        // SAFETY: the arrays are of the lengths read.
        let made = unsafe {
            jb_world_new(
                s.threads,
                s.max_bodies,
                s.max_pairs,
                s.max_contacts,
                s.gravity.as_ptr(),
                s.velocity_steps,
                s.position_steps,
                s.slop,
                s.rows.as_ptr(),
            )
        };
        NonNull::new(made).map(Self)
    }

    fn ptr(&self) -> *mut RawWorld {
        self.0.as_ptr()
    }

    /// `None` when there is no room for another.
    pub fn add(&mut self, desc: &BodyDesc<'_>) -> Option<BodyId> {
        let raw = RawBody {
            shape: desc.shape.ptr(),
            position: desc.position,
            rotation: desc.rotation,
            velocity: desc.velocity,
            spin: desc.spin,
            friction: desc.friction,
            restitution: desc.restitution,
            gravity: desc.gravity,
            linear_damping: desc.linear_damping,
            angular_damping: desc.angular_damping,
            mass: desc.mass,
            inertia: desc.inertia,
            user: desc.user,
            layer: desc.layer,
            motion: desc.motion as u8,
            dofs: desc.dofs,
            ccd: desc.ccd.into(),
        };
        // SAFETY: the shape is live, and the body keeps a reference of its own.
        let id = unsafe { jb_body_add(self.ptr(), &raw) };
        (id != u32::MAX).then_some(BodyId(id))
    }

    pub fn remove(&mut self, id: BodyId) {
        // SAFETY: an id that names nothing is passed over, here and below.
        unsafe { jb_body_remove(self.ptr(), id.0) }
    }

    /// Fills `out` with the state of each of `ids`.
    pub fn states(&self, ids: &[BodyId], out: &mut Vec<State>) {
        out.clear();
        out.resize(ids.len(), State::default());
        // SAFETY: `BodyId` is a `u32`, and there is a state for each.
        unsafe {
            jb_body_states(
                self.ptr(),
                ids.as_ptr().cast(),
                ids.len() as u32,
                out.as_mut_ptr(),
            )
        }
    }

    pub fn state(&self, id: BodyId) -> State {
        let mut out = State::default();
        // SAFETY: one id and one state.
        unsafe { jb_body_states(self.ptr(), &id.0, 1, &mut out) }
        out
    }

    /// Puts a body somewhere at once.
    pub fn place(&mut self, id: BodyId, position: [f32; 3], rotation: [f32; 4]) {
        // SAFETY: arrays of the lengths read.
        unsafe { jb_body_place(self.ptr(), id.0, position.as_ptr(), rotation.as_ptr()) }
    }

    /// Gives a kinematic body the velocity that takes it here in `dt`.
    pub fn drive(&mut self, id: BodyId, position: [f32; 3], rotation: [f32; 4], dt: f32) {
        // SAFETY: arrays of the lengths read.
        unsafe { jb_body_drive(self.ptr(), id.0, position.as_ptr(), rotation.as_ptr(), dt) }
    }

    pub fn set_velocity(&mut self, id: BodyId, velocity: [f32; 3], spin: [f32; 3]) {
        // SAFETY: arrays of the lengths read.
        unsafe { jb_body_set_velocity(self.ptr(), id.0, velocity.as_ptr(), spin.as_ptr()) }
    }

    pub fn set_damping(&mut self, id: BodyId, linear: f32, angular: f32) {
        // SAFETY: plain values.
        unsafe { jb_body_set_damping(self.ptr(), id.0, linear, angular) }
    }

    pub fn set_dofs(&mut self, id: BodyId, dofs: u8) {
        // SAFETY: plain values.
        unsafe { jb_body_set_dofs(self.ptr(), id.0, dofs) }
    }

    /// Kilograms of a dynamic body.
    pub fn mass(&self, id: BodyId) -> f32 {
        // SAFETY: plain values.
        unsafe { jb_body_mass(self.ptr(), id.0) }
    }

    /// An impulse, at the centre of mass or at a point, without waking the body.
    pub fn impulse(&mut self, id: BodyId, impulse: [f32; 3], at: Option<[f32; 3]>) {
        let at = at.as_ref().map_or(std::ptr::null(), |p| p.as_ptr());
        // SAFETY: each pointer is null or three floats.
        unsafe { jb_body_impulse(self.ptr(), id.0, impulse.as_ptr(), at, std::ptr::null()) }
    }

    pub fn turning_impulse(&mut self, id: BodyId, impulse: [f32; 3]) {
        let none = std::ptr::null();
        // SAFETY: each pointer is null or three floats.
        unsafe { jb_body_impulse(self.ptr(), id.0, none, none, impulse.as_ptr()) }
    }

    /// A force through the next step. The body must be awake.
    pub fn force(&mut self, id: BodyId, force: [f32; 3], at: Option<[f32; 3]>) {
        let at = at.as_ref().map_or(std::ptr::null(), |p| p.as_ptr());
        // SAFETY: each pointer is null or three floats.
        unsafe { jb_body_force(self.ptr(), id.0, force.as_ptr(), at, std::ptr::null()) }
    }

    /// The same for a torque.
    pub fn torque(&mut self, id: BodyId, torque: [f32; 3]) {
        let none = std::ptr::null();
        // SAFETY: each pointer is null or three floats.
        unsafe { jb_body_force(self.ptr(), id.0, none, none, torque.as_ptr()) }
    }

    pub fn wake(&mut self, ids: &[BodyId]) {
        // SAFETY: `count` ids of dynamic or kinematic bodies; `BodyId` is a `u32`.
        unsafe { jb_bodies_wake(self.ptr(), ids.as_ptr().cast(), ids.len() as u32) }
    }

    /// Puts bodies to sleep and stops them.
    pub fn sleep(&mut self, ids: &[BodyId]) {
        // SAFETY: as for `wake`.
        unsafe { jb_bodies_sleep(self.ptr(), ids.as_ptr().cast(), ids.len() as u32) }
    }

    pub fn reshape(&mut self, id: BodyId, shape: &Shape) {
        // SAFETY: a live shape.
        unsafe { jb_body_reshape(self.ptr(), id.0, shape.ptr()) }
    }

    pub fn bounds(&self, id: BodyId) -> [[f32; 3]; 2] {
        let mut out = [[0.0; 3]; 2];
        // SAFETY: six floats are written.
        unsafe { jb_body_bounds(self.ptr(), id.0, out.as_mut_ptr().cast()) }
        out
    }

    /// Advances by `dt`. The bits of what there was no room for: 0 is all well.
    pub fn step(&mut self, dt: f32) -> u32 {
        // SAFETY: the system is ours alone during the call.
        unsafe { jb_world_step(self.ptr(), dt) }
    }

    /// What touched in the last step, in no particular order.
    pub fn contacts(&self) -> &[Contact] {
        let mut count = 0;
        // SAFETY: the array lives as long as the world and changes only in `step`, which needs
        // `&mut self`.
        unsafe {
            let found = jb_world_contacts(self.ptr(), &mut count);
            std::slice::from_raw_parts(found, count as usize)
        }
    }

    /// The first thing on the way from `origin` to `origin + travel`.
    pub fn cast_ray(&self, origin: [f32; 3], travel: [f32; 3], filter: &Filter<'_>) -> Option<Hit> {
        let mut hit = Hit::default();
        let filter = filter.raw();
        // SAFETY: arrays of the lengths read; the filter borrows its list for the call.
        let found = unsafe {
            jb_cast_ray(
                self.ptr(),
                origin.as_ptr(),
                travel.as_ptr(),
                &filter,
                &mut hit,
            )
        };
        (found != 0).then_some(hit)
    }

    /// The first thing a shape meets on its way.
    pub fn cast_shape(
        &self,
        shape: &Shape,
        position: [f32; 3],
        rotation: [f32; 4],
        travel: [f32; 3],
        filter: &Filter<'_>,
    ) -> Option<Hit> {
        let mut hit = Hit::default();
        let filter = filter.raw();
        // SAFETY: a live shape and arrays of the lengths read.
        let found = unsafe {
            jb_cast_shape(
                self.ptr(),
                shape.ptr(),
                position.as_ptr(),
                rotation.as_ptr(),
                travel.as_ptr(),
                &filter,
                &mut hit,
            )
        };
        (found != 0).then_some(hit)
    }

    /// What each body was added with, for every one that a shape placed here overlaps: ascending,
    /// each once.
    pub fn overlap(
        &self,
        shape: &Shape,
        position: [f32; 3],
        rotation: [f32; 4],
        filter: &Filter<'_>,
    ) -> Vec<u64> {
        let filter = filter.raw();
        // SAFETY: a live shape, arrays of the lengths read, and `room` places to write.
        collected(|out, room| unsafe {
            jb_overlap(
                self.ptr(),
                shape.ptr(),
                position.as_ptr(),
                rotation.as_ptr(),
                &filter,
                out,
                room,
            )
        })
    }

    /// The same for every body whose bounds meet a box.
    pub fn within(&self, low: [f32; 3], high: [f32; 3]) -> Vec<u64> {
        // SAFETY: arrays of the lengths read, and `room` places to write.
        collected(|out, room| unsafe {
            jb_within(self.ptr(), low.as_ptr(), high.as_ptr(), out, room)
        })
    }
}

/// Asks again with more room until all fits.
fn collected(mut ask: impl FnMut(*mut u64, u32) -> u32) -> Vec<u64> {
    let mut found = vec![0; 64];
    loop {
        let count = ask(found.as_mut_ptr(), found.len() as u32) as usize;
        if count <= found.len() {
            found.truncate(count);
            found.sort_unstable();
            found.dedup();
            return found;
        }
        found = vec![0; count];
    }
}
