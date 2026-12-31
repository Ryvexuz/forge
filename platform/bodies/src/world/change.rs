//! Adding, removing and changing bodies and colliders.

use super::*;
use crate::axle::Axle;
use crate::contact::flag as contact;
use crate::manifold::Cache;
use crate::math::{atan2, invert_or_zero, near_one, outside, some, unit, usable, usable_vec};
use crate::solver::at_most;
use crate::tuning::{MASSES, MOST_FORCE, MOST_GIVEN};

impl World {
    pub fn add_body(&mut self, new: &NewBody) -> Result<BodyId, Error> {
        check_pose(&new.pose)?;
        need(usable_vec(new.velocity), "velocity")?;
        need(usable_vec(new.spin), "spin")?;
        need(usable(new.gravity_scale), "gravity scale")?;
        none_below_zero([new.linear_damping, new.angular_damping], "damping")?;
        none_below_zero([new.sleep_speed, new.sleep_after], "sleep")?;
        need(new.locked & !flag::LOCKED == 0, "locked axes")?;
        let pose = whole(&new.pose);
        let mut flags = new.locked;
        set(&mut flags, flag::DYNAMIC, new.kind == Kind::Dynamic);
        set(&mut flags, flag::MAY_SLEEP, new.may_sleep);
        set(&mut flags, flag::BULLET, new.bullet);
        let old = self.free_bodies.last();
        let generation = old.map_or(1, |&i| self.bodies[i as usize].generation + 1);
        let moves = new.kind != Kind::Static;
        let body = Body {
            kind: new.kind,
            flags,
            generation,
            awake: NONE,
            island: NONE,
            pose,
            centre: pose.at,
            local_centre: Vec3::ZERO,
            velocity: if moves { new.velocity } else { Vec3::ZERO },
            spin: if moves { new.spin } else { Vec3::ZERO },
            force: Vec3::ZERO,
            torque: Vec3::ZERO,
            inverse_mass: 0.0,
            local_inertia: Mat3::ZERO,
            local_inverse_inertia: Mat3::ZERO,
            inverse_inertia: Mat3::ZERO,
            gravity_scale: new.gravity_scale,
            linear_damping: new.linear_damping,
            angular_damping: new.angular_damping,
            last_centre: pose.at,
            last_turn: pose.turn,
            inner: 0.0,
            roam: 0.0,
            outer: 0.0,
            sleep_speed: new.sleep_speed,
            sleep_after: new.sleep_after,
            still: 0.0,
            colliders: Vec::new(),
            contacts: Vec::new(),
            joints: Vec::new(),
            user: new.user,
            axle: Default::default(),
            whole_turns: 0,
        };
        let index = place(&mut self.bodies, &mut self.free_bodies, body)?;
        self.enter(index);
        Ok(self.body_id(index))
    }

    /// Adds many bodies at once with what they are made of, such as the pieces of something that breaks. That
    /// is less work than one after the other. If one of them cannot be used, none is added.
    pub fn add_bodies(&mut self, all: &[(NewBody, &[NewCollider])]) -> Result<Vec<BodyId>, Error> {
        let mut added = Vec::with_capacity(all.len());
        let mut parts = Vec::with_capacity(all.len());
        self.bodies.reserve(all.len());
        self.colliders.reserve(all.len());
        let done = all.iter().try_for_each(|(new, colliders)| {
            let id = self.add_body(new)?;
            added.push(id);
            for part in *colliders {
                let mass = self.look_at(id.index, part)?;
                parts.push(self.put(id.index, part, mass)?.index);
            }
            self.weigh_body(id.index);
            Ok(())
        });
        if let Err(error) = done {
            for id in added.into_iter().rev() {
                self.remove_body(id)?;
            }
            return Err(error);
        }
        self.show_many(&parts);
        Ok(added)
    }

    /// Removes a body with its colliders and joints. What rested on it wakes.
    pub fn remove_body(&mut self, id: BodyId) -> Result<(), Error> {
        let index = self.find_body(id)?;
        self.drop_joints(index);
        self.pass_none(index);
        while let Some(&collider) = self.bodies[index as usize].colliders.last() {
            self.take_collider(collider);
        }
        self.leave(index);
        let body = &mut self.bodies[index as usize];
        body.generation += 1;
        // A place whose numbers are used up is never given away again.
        if body.generation < u32::MAX - 1 {
            self.free_bodies.push(index);
        }
        Ok(())
    }

    pub fn add_collider(&mut self, body: BodyId, new: &NewCollider) -> Result<ColliderId, Error> {
        let owner = self.find_body(body)?;
        let mass = self.look_at(owner, new)?;
        let id = self.put(owner, new, mass)?;
        self.show(id.index);
        self.weigh_body(owner);
        self.wake_body(owner);
        Ok(id)
    }

    /// Adds the parts of a body at once, which is less work than one after the other. If one of them
    /// cannot be used, none is added.
    pub fn add_colliders(&mut self, body: BodyId, parts: &[NewCollider]) -> Result<(), Error> {
        let owner = self.find_body(body)?;
        let masses = parts.iter().map(|part| self.look_at(owner, part));
        let masses: Vec<Mass> = masses.collect::<Result<_, _>>()?;
        let mut new = Vec::with_capacity(parts.len());
        for (part, mass) in parts.iter().zip(masses) {
            new.push(self.put(owner, part, mass)?.index);
        }
        self.show_many(&new);
        self.weigh_body(owner);
        self.wake_body(owner);
        Ok(())
    }

    /// Whether a collider can be put on a body, and what it weighs.
    fn look_at(&self, owner: u32, new: &NewCollider) -> Result<Mass, Error> {
        check_material(&new.material)?;
        new.materials.iter().try_for_each(check_material)?;
        self.look_at_shape(owner, &new.shape, new.weight)
    }

    fn look_at_shape(&self, owner: u32, shape: &Shape, weight: Weight) -> Result<Mass, Error> {
        shape.check()?;
        let dynamic = self.bodies[owner as usize].kind == Kind::Dynamic;
        need(!(dynamic && is_surface(shape)), SURFACE_MOVES)?;
        weigh(shape, weight)
    }

    /// Makes a collider. It still has to be shown.
    fn put(&mut self, owner: u32, new: &NewCollider, mass: Mass) -> Result<ColliderId, Error> {
        let old = self.free_colliders.last();
        let generation = old.map_or(1, |&i| self.colliders[i as usize].generation + 1);
        let collider = Collider {
            shape: new.shape.clone(),
            mass,
            material: new.material,
            materials: new.materials.clone(),
            filter: new.filter,
            body: owner,
            generation,
            sensor: new.sensor,
            leaf: NONE,
            fat: Aabb::EMPTY,
            margin: 0.0,
            user: new.user,
        };
        let index = place(&mut self.colliders, &mut self.free_colliders, collider)?;
        self.bodies[owner as usize].colliders.push(index);
        Ok(self.collider_id(index))
    }

    /// Takes a collider off its body, which then weighs less. What rested on it wakes.
    pub fn remove_collider(&mut self, id: ColliderId) -> Result<(), Error> {
        let index = self.find_collider(id)?;
        let owner = self.colliders[index as usize].body;
        self.take_collider(index);
        self.weigh_body(owner);
        self.wake_body(owner);
        Ok(())
    }

    fn take_collider(&mut self, index: u32) {
        let owner = self.colliders[index as usize].body;
        self.drop_contacts(owner, |contact| contact.colliders.contains(&index));
        self.hide(index);
        self.bodies[owner as usize]
            .colliders
            .retain(|&c| c != index);
        let collider = &mut self.colliders[index as usize];
        collider.generation += 1;
        if collider.generation < u32::MAX - 1 {
            self.free_colliders.push(index);
        }
    }

    /// Puts a body somewhere else at once, without touching what lies between. What hangs on it by joints
    /// is there as well when the next step begins, unless it was put elsewhere or is held by something else.
    pub fn set_pose(&mut self, id: BodyId, pose: Pose) -> Result<(), Error> {
        let index = self.find_body(id)?;
        check_pose(&pose)?;
        self.set_down(index, pose);
        if !self.bodies[index as usize].joints.is_empty() {
            self.jumped.push(id);
        }
        Ok(())
    }

    pub(super) fn set_down(&mut self, index: u32, pose: Pose) {
        self.wake_touching(index);
        self.wake_body(index);
        let body = &mut self.bodies[index as usize];
        body.flags &= !flag::CARRIED;
        body.pose = whole(&pose);
        body.centre = body.pose.point(body.local_centre);
        body.last_centre = body.centre;
        body.last_turn = body.pose.turn;
        body.inverse_inertia = outside(body.pose.turn, &body.local_inverse_inertia);
        self.looked_at.extend(&body.contacts);
        self.show_again(index);
    }

    /// Sets the speed of the centre of mass and the rate of turning. A kinematic body keeps them.
    pub fn set_velocity(&mut self, id: BodyId, velocity: Vec3, spin: Vec3) -> Result<(), Error> {
        let index = self.find_body(id)?;
        need(usable_vec(velocity), "velocity")?;
        need(usable_vec(spin), "spin")?;
        let body = &self.bodies[index as usize];
        need(body.kind != Kind::Static, "velocity of something static")?;
        if body.kind == Kind::Kinematic && (velocity, spin) != (body.velocity, body.spin) {
            self.wake_touching(index);
        }
        self.wake_body(index);
        let body = &mut self.bodies[index as usize];
        body.flags &= !(flag::CARRIED | flag::WENT);
        (body.velocity, body.spin) = (velocity, spin);
        Ok(())
    }

    /// Lets a kinematic body go somewhere in the next step, pushing and taking along what it meets. It
    /// is exactly there afterwards, and stands still unless it is told to go on.
    pub fn carry(&mut self, id: BodyId, to: Pose) -> Result<(), Error> {
        let index = self.find_body(id)?;
        check_pose(&to)?;
        let body = &mut self.bodies[index as usize];
        need(
            body.kind == Kind::Kinematic,
            "way of something that is not kinematic",
        )?;
        body.flags |= flag::CARRIED;
        self.going.push((id, whole(&to)));
        Ok(())
    }

    /// Gives those that are carried in this step of `dt` seconds the speed they need.
    pub(super) fn set_off(&mut self, dt: f32) {
        // Whoever arrived stops, unless it goes on.
        for i in 0..self.went.len() {
            let index = self.went[i].index;
            let told = |body: &&Body| body.flags & (flag::CARRIED | flag::WENT) == flag::WENT;
            if self.body(self.went[i]).filter(told).is_some() {
                self.drift(index, Vec3::ZERO, Vec3::ZERO);
            }
        }
        self.went.clear();
        let bodies = &self.bodies;
        self.going.retain(|(id, _)| {
            let body = &bodies[id.index()];
            let there = body.generation == id.generation && body.kind == Kind::Kinematic;
            there && body.flags & flag::CARRIED != 0
        });
        for i in 0..self.going.len() {
            let (id, to) = self.going[i];
            let from = self.bodies[id.index()].pose;
            let velocity = (to.at - from.at) * (1.0 / dt);
            let spin = rate(from.turn, to.turn, dt);
            if self.jumps(id.index, velocity, spin) {
                self.set_down(id.index, to);
                self.bodies[id.index()].flags |= flag::CARRIED;
                self.jumped.push(id);
                self.drift(id.index, Vec3::ZERO, Vec3::ZERO);
            } else {
                self.drift(id.index, velocity, spin);
            }
        }
    }

    /// Changes how a kinematic body moves. One that rests and goes nowhere is left alone.
    fn drift(&mut self, index: u32, velocity: Vec3, spin: Vec3) {
        let body = &self.bodies[index as usize];
        if (velocity, spin) != (body.velocity, body.spin) {
            self.wake_touching(index);
            self.wake_body(index);
            self.jerk(index, velocity);
            let body = &mut self.bodies[index as usize];
            (body.velocity, body.spin) = (velocity, spin);
        }
    }

    /// Puts those that were carried exactly where they had to go.
    pub(super) fn arrive(&mut self) {
        for (id, to) in self.going.drain(..) {
            let body = &mut self.bodies[id.index()];
            body.pose = to;
            body.centre = to.point(body.local_centre);
            body.flags = body.flags & !flag::CARRIED | flag::WENT;
            self.went.push(id);
        }
    }

    pub fn set_kind(&mut self, id: BodyId, kind: Kind) -> Result<(), Error> {
        let index = self.find_body(id)?;
        let body = &self.bodies[index as usize];
        let moved = (body.velocity, body.spin);
        if body.kind == kind {
            return Ok(());
        }
        let surface = |&c: &u32| is_surface(&self.colliders[c as usize].shape);
        let has_surface = body.colliders.iter().any(surface);
        need(!(kind == Kind::Dynamic && has_surface), SURFACE_MOVES)?;
        self.wake_touching(index);
        // Whom it collides with depends on what it is.
        self.drop_contacts(index, |_| true);
        self.hide_all(index);
        for i in 0..self.bodies[index as usize].joints.len() {
            self.let_go_joint(self.bodies[index as usize].joints[i]);
        }
        self.leave(index);
        let body = &mut self.bodies[index as usize];
        body.kind = kind;
        // Whoever was carried would be stopped in the next step as one that arrived, whatever it is now.
        body.flags &= !(flag::CARRIED | flag::WENT);
        set(&mut body.flags, flag::DYNAMIC, kind == Kind::Dynamic);
        if kind != Kind::Static {
            (body.velocity, body.spin) = moved;
        }
        self.weigh_body(index);
        self.enter(index);
        self.show_all(index);
        for i in 0..self.bodies[index as usize].joints.len() {
            self.tie(self.bodies[index as usize].joints[i]);
        }
        Ok(())
    }

    /// Which axes of the world it may not move along or turn about, as in [`NewBody::locked`].
    pub fn set_locked(&mut self, id: BodyId, locked: u32) -> Result<(), Error> {
        let index = self.find_body(id)?;
        need(locked & !flag::LOCKED == 0, "locked axes")?;
        let body = &mut self.bodies[index as usize];
        body.flags = body.flags & !flag::LOCKED | locked;
        if !body.joints.is_empty() {
            self.graph.touch_joints();
        }
        self.weigh_body(index);
        self.wake_body(index);
        Ok(())
    }

    /// Whether it may sleep, and when. It does not wake it unless it may no longer sleep.
    pub fn set_sleep(
        &mut self,
        id: BodyId,
        may: bool,
        speed: f32,
        after: f32,
    ) -> Result<(), Error> {
        let index = self.find_body(id)?;
        none_below_zero([speed, after], "sleep")?;
        let body = &mut self.bodies[index as usize];
        (body.sleep_speed, body.sleep_after) = (speed, after);
        set(&mut body.flags, flag::MAY_SLEEP, may);
        if !may {
            self.wake_body(index);
        }
        Ok(())
    }

    /// How much the air brakes it. It does not wake it.
    pub fn set_damping(&mut self, id: BodyId, linear: f32, angular: f32) -> Result<(), Error> {
        let index = self.find_body(id)?;
        none_below_zero([linear, angular], "damping")?;
        let body = &mut self.bodies[index as usize];
        (body.linear_damping, body.angular_damping) = (linear, angular);
        Ok(())
    }

    pub fn set_gravity_scale(&mut self, id: BodyId, scale: f32) -> Result<(), Error> {
        let index = self.find_body(id)?;
        need(usable(scale), "gravity scale")?;
        self.bodies[index as usize].gravity_scale = scale;
        self.wake_body(index);
        Ok(())
    }

    /// Whether it is swept against what moves too.
    pub fn set_bullet(&mut self, id: BodyId, bullet: bool) -> Result<(), Error> {
        let index = self.find_body(id)?;
        set(&mut self.bodies[index as usize].flags, flag::BULLET, bullet);
        Ok(())
    }

    pub fn set_user(&mut self, id: BodyId, user: u64) -> Result<(), Error> {
        let index = self.find_body(id)?;
        self.bodies[index as usize].user = user;
        Ok(())
    }

    /// Changes what the triangles of a mesh or ground are made of, see [`NewCollider::materials`].
    pub fn set_materials(&mut self, id: ColliderId, materials: Vec<Material>) -> Result<(), Error> {
        let index = self.find_collider(id)?;
        materials.iter().try_for_each(check_material)?;
        self.colliders[index as usize].materials = materials;
        self.rub_anew(index);
        Ok(())
    }

    pub fn set_material(&mut self, id: ColliderId, material: Material) -> Result<(), Error> {
        let index = self.find_collider(id)?;
        check_material(&material)?;
        self.colliders[index as usize].material = material;
        self.rub_anew(index);
        Ok(())
    }

    fn rub_anew(&mut self, index: u32) {
        let owner = self.colliders[index as usize].body;
        // Contacts that are kept would go on with the old one.
        self.forget_contacts(owner);
        self.wake_touching(owner);
        self.wake_body(owner);
    }

    /// Whom it collides with from now on.
    pub fn set_filter(&mut self, id: ColliderId, filter: Filter) -> Result<(), Error> {
        let index = self.find_collider(id)?;
        let owner = self.colliders[index as usize].body;
        self.drop_contacts(owner, |contact| contact.colliders.contains(&index));
        self.hide(index);
        self.colliders[index as usize].filter = filter;
        self.show(index);
        self.wake_body(owner);
        Ok(())
    }

    /// Gives a collider another shape and weight where it is: somebody ducks, something grows. It is still
    /// the same collider. As long as one hull follows another, one capsule another or one ball another it
    /// goes on touching what it touched; else those contacts end, and begin again where they still are.
    ///
    /// What the new shape is inside of now pushes it out: as fast as any other overlap if it goes on touching
    /// that, and slowly if it did not touch it before.
    pub fn set_shape(&mut self, id: ColliderId, shape: Shape, weight: Weight) -> Result<(), Error> {
        let index = self.find_collider(id)?;
        let owner = self.colliders[index as usize].body;
        let mass = self.look_at_shape(owner, &shape, weight)?;
        self.wake_touching(owner);
        if shape.rank() == self.colliders[index as usize].shape.rank() && !is_surface(&shape) {
            for &contact in &self.bodies[owner as usize].contacts {
                let contact = &mut self.contacts[contact as usize];
                if contact.colliders.contains(&index) {
                    // What it says about edges and corners is about those of the old shape.
                    contact.cache = Cache::Nothing;
                    contact.flags &= !contact::KNOWN;
                }
            }
        } else {
            self.drop_contacts(owner, |contact| contact.colliders.contains(&index));
        }
        self.hide(index);
        let collider = &mut self.colliders[index as usize];
        (collider.shape, collider.mass) = (shape, mass);
        self.show(index);
        self.weigh_body(owner);
        self.wake_body(owner);
        // Those near it may sleep and touch it now.
        (self.looked_at).extend(&self.bodies[owner as usize].contacts);
        Ok(())
    }

    pub fn set_weight(&mut self, id: ColliderId, weight: Weight) -> Result<(), Error> {
        let index = self.find_collider(id)?;
        let collider = &mut self.colliders[index as usize];
        collider.mass = weigh(&collider.shape, weight)?;
        let owner = collider.body;
        self.weigh_body(owner);
        self.wake_body(owner);
        Ok(())
    }

    /// Pushes a dynamic body all through the next step, in newtons, at a point of the world or else at
    /// the centre of mass.
    pub fn add_force(&mut self, id: BodyId, force: Vec3, at: Option<Vec3>) -> Result<(), Error> {
        let body = self.pushed(id, force, at)?;
        body.force += force;
        if let Some(at) = at {
            body.torque += (at - body.centre).cross(force);
        }
        Ok(())
    }

    /// Pushes a dynamic body at its centre of mass and turns it, all through the next step, by
    /// something that always does so, such as water or the springs of a wheel. Unlike
    /// [`World::add_force`] it neither wakes it nor keeps it awake. A body that sleeps keeps what it
    /// was given last, for the step in which something wakes it.
    pub fn press(&mut self, id: BodyId, force: Vec3, torque: Vec3) -> Result<(), Error> {
        let index = self.find_body(id)?;
        need(is_push(force) && is_push(torque), "push")?;
        let body = &mut self.bodies[index as usize];
        let dynamic = body.kind == Kind::Dynamic;
        need(dynamic, "push of something that is not dynamic")?;
        if body.is_awake() {
            body.force += force;
            body.torque += torque;
            self.pressing.push((id, force, torque));
        }
        Ok(())
    }

    /// Turns a dynamic body all through the next step, in newton metres.
    pub fn add_torque(&mut self, id: BodyId, torque: Vec3) -> Result<(), Error> {
        self.pushed(id, torque, None)?.torque += torque;
        Ok(())
    }

    /// Pushes a dynamic body at once, in newton seconds, at a point of the world or else at the centre
    /// of mass.
    pub fn push(&mut self, id: BodyId, impulse: Vec3, at: Option<Vec3>) -> Result<(), Error> {
        let body = self.pushed(id, impulse, at)?;
        let faster = body.velocity + impulse * body.inverse_mass;
        body.velocity = at_most(faster, MOST_GIVEN);
        if let Some(at) = at {
            let turn = (at - body.centre).cross(impulse);
            let faster = body.spin + body.inverse_inertia.mul_vec3(turn);
            body.spin = at_most(faster, MOST_GIVEN);
        }
        Ok(())
    }

    /// Turns a dynamic body at once, in newton metre seconds.
    pub fn turn(&mut self, id: BodyId, impulse: Vec3) -> Result<(), Error> {
        let body = self.pushed(id, impulse, None)?;
        let faster = body.spin + body.inverse_inertia.mul_vec3(impulse);
        body.spin = at_most(faster, MOST_GIVEN);
        Ok(())
    }

    /// A dynamic body that is about to be pushed, awake.
    fn pushed(&mut self, id: BodyId, by: Vec3, at: Option<Vec3>) -> Result<&mut Body, Error> {
        let index = self.find_body(id)?;
        need(is_push(by), "push")?;
        need(at.is_none_or(usable_vec), "point of a push")?;
        let dynamic = self.bodies[index as usize].kind == Kind::Dynamic;
        need(dynamic, "push of something that is not dynamic")?;
        self.wake_body(index);
        Ok(&mut self.bodies[index as usize])
    }

    /// Adds up what the colliders weigh.
    fn weigh_body(&mut self, index: u32) {
        let body = &mut self.bodies[index as usize];
        // What never moves has no use for any of this, and can be a level of thousands of parts.
        let weighed: &[u32] = if body.kind == Kind::Static {
            &[]
        } else {
            &body.colliders
        };
        let parts = weighed.iter().map(|&c| &self.colliders[c as usize]);
        let (mut mass, mut centre) = (0.0, Vec3::ZERO);
        if body.kind == Kind::Dynamic {
            for part in parts.clone() {
                mass += part.mass.mass;
                centre += part.mass.centre * part.mass.mass;
            }
        }
        let had_mass = body.inverse_mass > 0.0;
        body.inverse_mass = if mass > 0.0 { 1.0 / mass } else { 0.0 };
        let old_centre = std::mem::replace(&mut body.local_centre, centre * body.inverse_mass);
        body.local_inertia = Mat3::ZERO;
        (body.inner, body.outer) = (f32::INFINITY, 0.0);
        for part in parts {
            let (inner, outer) = part.shape.inner_and_outer(body.local_centre);
            body.inner = body.inner.min(inner);
            body.outer = body.outer.max(outer);
            if mass > 0.0 {
                let away = part.mass.centre - body.local_centre;
                let inertia = add(&part.mass.inertia, &at_distance(part.mass.mass, away));
                body.local_inertia = add(&body.local_inertia, &inertia);
            }
        }
        if weighed.is_empty() {
            body.inner = 0.0;
        }
        let shapes = weighed.iter().map(|&c| &self.colliders[c as usize].shape);
        body.axle = Axle::of(shapes, body.local_centre);
        body.flags &= !(flag::HAS_AXLE | flag::LEANS);
        body.flags |= body.axle.flags();
        let may_turn = body.flags & TURNS != TURNS;
        body.local_inverse_inertia = if may_turn {
            invert_or_zero(&body.local_inertia)
        } else {
            Mat3::ZERO
        };
        body.inverse_inertia = outside(body.pose.turn, &body.local_inverse_inertia);
        let turns = body.local_inverse_inertia != Mat3::ZERO;
        let tumbles = turns && uneven(&body.local_inertia);
        set(&mut body.flags, flag::GYROSCOPIC, tumbles);
        let small = body.outer > 0.0 && body.outer <= crate::tuning::SMALL;
        set(&mut body.flags, flag::SMALL, small);
        let old = std::mem::replace(&mut body.centre, body.pose.point(body.local_centre));
        body.last_centre = body.centre;
        if had_mass {
            // The same movement, told of another point.
            let there = body.velocity + body.spin.cross(body.centre - old);
            body.velocity = at_most(there, MOST_GIVEN);
        }
        // Points are kept by how far they are from the centre.
        if body.local_centre != old_centre {
            self.forget_contacts(index);
        }
    }
}

/// The locks that together leave nothing to turn about.
const TURNS: u32 = 0b11_1000;

fn set(flags: &mut u32, bit: u32, on: bool) {
    *flags = if on { *flags | bit } else { *flags & !bit };
}

fn check_pose(pose: &Pose) -> Result<(), Error> {
    let turn = pose.turn.norm_sq();
    need(usable_vec(pose.at), "position")?;
    need((1e-12..=1e12).contains(&turn), "rotation")
}

/// With a turn of length one. One that came out of a world goes back in bit for bit.
fn whole(pose: &Pose) -> Pose {
    let is_one = (pose.turn.norm_sq() - 1.0).abs() < 1e-6;
    let turn = if is_one { pose.turn } else { unit(pose.turn) };
    Pose::new(pose.at, turn)
}

/// How fast something turns that gets from one turn to another in `dt` seconds.
fn rate(from: Quat, to: Quat, dt: f32) -> Vec3 {
    let turn = to * from.conjugate();
    let side = if turn.w < 0.0 { -1.0 } else { 1.0 };
    let axis = Vec3::new(turn.x, turn.y, turn.z) * side;
    let sine = axis.length();
    if from == to || sine == 0.0 {
        return Vec3::ZERO;
    }
    axis * (2.0 * atan2(sine, turn.w * side) / (sine * dt))
}

fn is_push(by: Vec3) -> bool {
    [by.x, by.y, by.z].iter().all(|v| v.abs() <= MOST_FORCE)
}

fn none_below_zero(all: [f32; 2], what: &'static str) -> Result<(), Error> {
    need(all.into_iter().all(some), what)
}

/// They have no volume, so nothing would say how they move.
const SURFACE_MOVES: &str = "surface on a body that forces move";

fn is_surface(shape: &Shape) -> bool {
    matches!(shape, Shape::Mesh { .. } | Shape::Height(_))
}

fn check_material(material: &Material) -> Result<(), Error> {
    none_below_zero([material.friction, material.rolling], "friction")?;
    need((0.0..=1.0).contains(&material.bounce), "bounce")?;
    need(usable_vec(material.belt), "belt")
}

fn weigh(shape: &Shape, weight: Weight) -> Result<Mass, Error> {
    let mass = match weight {
        Weight::Density(density) => {
            need((0.0..=MASSES[1]).contains(&density), "density")?;
            shape.mass(density)
        }
        Weight::Mass(mass) => {
            need((0.0..=MASSES[1]).contains(&mass), "mass")?;
            let solid = shape.mass(1.0).mass;
            need(
                solid > 0.0 || mass == 0.0,
                "mass of something without a volume",
            )?;
            shape.mass(if mass > 0.0 { mass / solid } else { 0.0 })
        }
        Weight::Exact(mass) => mass,
    };
    let [least, most] = MASSES;
    let fine = mass.mass == 0.0 || (least..=most).contains(&mass.mass);
    need(fine && usable_vec(mass.centre), "mass")?;
    need(is_inertia(&mass.inertia), "inertia").map(|()| mass)
}

/// Whether something can be as hard to turn as that: about no axis less than not at all, or a twist would turn
/// it the other way.
fn is_inertia(m: &Mat3) -> bool {
    /// Rounding, where the diagonal adds up to one.
    const NEAR: f32 = 1e-4;
    let sum = m.cols[0].x + m.cols[1].y + m.cols[2].z;
    let [a, b, c] = m.cols.map(|v| v * near_one(sum));
    let alike = [a.y - b.x, a.z - c.x, b.z - c.y];
    let least = [
        [a.x, b.y, c.z].into_iter().fold(f32::INFINITY, f32::min),
        a.x * b.y - a.y * a.y,
        b.y * c.z - b.z * b.z,
        c.z * a.x - c.x * c.x,
        a.dot(b.cross(c)),
    ];
    sum <= f32::MAX && alike.iter().all(|v| v.abs() <= NEAR) && least.iter().all(|&v| v >= -NEAR)
}

fn add(a: &Mat3, b: &Mat3) -> Mat3 {
    Mat3 {
        cols: std::array::from_fn(|i| a.cols[i] + b.cols[i]),
    }
}

/// The inertia of a point that far from the axes.
fn at_distance(mass: f32, away: Vec3) -> Mat3 {
    let whole = Mat3::from_diagonal(Vec3::splat(away.length_sq()));
    let parts = [away.x, away.y, away.z];
    Mat3 {
        cols: std::array::from_fn(|i| (whole.cols[i] - away * parts[i]) * mass),
    }
}

/// Whether the three moments differ by more than a fifth or so, after Box3D. Below that nobody sees
/// how a spinning body tumbles by itself, and it is work for the solver.
fn uneven(inertia: &Mat3) -> bool {
    let [a, b, c] = inertia.cols;
    let mean = (a.x + b.y + c.z) / 3.0;
    let off = b.x * b.x + c.x * c.x + c.y * c.y;
    let along = [a.x, b.y, c.z].map(|v| (v - mean) * (v - mean));
    let apart = along[0] + along[1] + along[2] + 2.0 * off;
    2.0 * apart > 3.0 * 0.04 * mean * mean
}
