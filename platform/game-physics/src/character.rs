//! A walking character: an upright capsule that physics does not move by
//! itself. It climbs slopes and steps, rides platforms and pushes bodies.

use crate::shape::{finite, pose, vec3, vector};
use crate::types::{CharacterSpec, CharacterState, Error, Id};
use crate::world::{Kind, World};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use rapier3d::control::{CharacterAutostep, CharacterLength, KinematicCharacterController};
use rapier3d::parry::query::ShapeCastOptions;
use rapier3d::parry::shape::Capsule;
use rapier3d::prelude::*;

/// The gap kept between the capsule and the world, in metres.
const SKIN: f32 = 0.01;

pub(crate) struct Character {
    spec: CharacterSpec,
    walk: Vec3,
    jump: Option<f32>,
    /// Speed up (or down) from jumping and falling.
    rise: f32,
    pub(crate) state: CharacterState,
}

impl Character {
    /// Forgets what it stood on, if that was `ground`.
    pub(crate) fn lose_ground(&mut self, ground: Id) {
        if self.state.ground == Some(ground) {
            self.state.ground = None;
        }
    }

    /// Starts over after being moved: nothing underfoot and no fall under way.
    pub(crate) fn land_afresh(&mut self) {
        self.rise = 0.0;
        self.jump = None;
        self.state.grounded = false;
        self.state.ground = None;
        self.state.velocity = Vec3::ZERO;
    }
}

impl World {
    /// Adds a character standing at `position`.
    pub fn add_character(
        &mut self,
        id: Id,
        spec: &CharacterSpec,
        position: Vec3,
    ) -> Result<(), Error> {
        if self.entities.contains_key(&id) {
            return Err(Error::Exists(id));
        }
        let ok = spec.radius > 0.0
            && spec.radius.is_finite()
            && spec.height >= 2.0 * spec.radius
            && spec.height.is_finite()
            && spec.step_height >= 0.0
            && spec.snap_distance >= 0.0
            && spec.mass > 0.0
            && spec.max_slope >= 0.0
            && finite(spec.offset)
            && finite(position);
        if !ok {
            return Err(Error::Invalid("character"));
        }
        let body =
            RigidBodyBuilder::kinematic_position_based().pose(pose(position, Quat::IDENTITY));
        let collider = ColliderBuilder::capsule_y(spec.height / 2.0 - spec.radius, spec.radius)
            .translation(vector(spec.offset));
        self.insert(id, Kind::Character, spec.layer, Vec3::ONE, body, collider);
        self.characters.insert(
            id,
            Character {
                spec: *spec,
                walk: Vec3::ZERO,
                jump: None,
                rise: 0.0,
                state: CharacterState {
                    position,
                    velocity: Vec3::ZERO,
                    grounded: false,
                    ground: None,
                },
            },
        );
        Ok(())
    }

    /// Sets the horizontal velocity the character tries to walk at, until told
    /// otherwise. The vertical part is ignored.
    pub fn walk(&mut self, id: Id, velocity: Vec3) -> Result<(), Error> {
        if !finite(velocity) {
            return Err(Error::Invalid("velocity"));
        }
        let character = self.characters.get_mut(&id).ok_or(Error::Unknown(id))?;
        character.walk = Vec3::new(velocity.x, 0.0, velocity.z);
        Ok(())
    }

    /// Leaves the ground at `speed` metres per second, if standing on it at the
    /// next step.
    pub fn jump(&mut self, id: Id, speed: f32) -> Result<(), Error> {
        if !(speed.is_finite() && speed > 0.0) {
            return Err(Error::Invalid("jump speed"));
        }
        let character = self.characters.get_mut(&id).ok_or(Error::Unknown(id))?;
        character.jump = Some(speed);
        Ok(())
    }

    pub fn character(&self, id: Id) -> Option<CharacterState> {
        let mut state = self.characters.get(&id)?.state;
        state.position = self.body(id)?.transform.translation;
        Some(state)
    }

    pub(crate) fn step_characters(&mut self, dt: f32) {
        let ids: Vec<Id> = self.characters.keys().copied().collect();
        for id in ids {
            self.step_character(id, dt);
        }
    }

    fn step_character(&mut self, id: Id, dt: f32) {
        let (Some(character), Some(entity)) = (self.characters.get(&id), self.entities.get(&id))
        else {
            return;
        };
        let (spec, walk, jump, before) = (
            character.spec,
            character.walk,
            character.jump,
            character.state,
        );
        let own = entity.body;
        let Some(start) = self.rapier.bodies.get(own).map(|b| *b.position()) else {
            return;
        };

        let jump = jump.filter(|_| before.grounded);
        let rise = match jump {
            Some(speed) => speed,
            None => {
                let held = if before.grounded {
                    character.rise.max(0.0)
                } else {
                    character.rise
                };
                held + self.config.gravity.y * dt
            }
        };

        // How far the ground underfoot carries the character this step.
        let foot = start.translation + vector(spec.offset) - Vector::Y * (spec.height / 2.0);
        let ground = before
            .ground
            .filter(|_| jump.is_none())
            .and_then(|g| self.entities.get(&g));
        let carried = ground.map_or(Vector::ZERO, |ground| {
            let Some(body) = self.rapier.bodies.get(ground.body) else {
                return Vector::ZERO;
            };
            match ground.kind {
                Kind::Kinematic => {
                    let now = *body.position();
                    let next = *body.next_position();
                    next * now.inverse_transform_point(foot) - foot
                }
                Kind::Dynamic => body.velocity_at_point(foot) * dt,
                _ => Vector::ZERO,
            }
        });
        let ground_collider = ground.map(|g| g.collider);

        let shape = Capsule::new_y(spec.height / 2.0 - spec.radius, spec.radius);
        let groups = self.groups(spec.layer);
        let filter = QueryFilter::default()
            .exclude_rigid_body(own)
            .exclude_sensors()
            .groups(groups);
        let controller = KinematicCharacterController {
            offset: CharacterLength::Absolute(SKIN),
            autostep: Some(CharacterAutostep {
                max_height: CharacterLength::Absolute(spec.step_height),
                min_width: CharacterLength::Absolute(0.1),
                include_dynamic_bodies: false,
            }),
            max_slope_climb_angle: spec.max_slope,
            min_slope_slide_angle: spec.max_slope,
            snap_to_ground: (rise <= 0.0 && spec.snap_distance > 0.0)
                .then_some(CharacterLength::Absolute(spec.snap_distance)),
            ..KinematicCharacterController::default()
        };

        // Its own movement, against the world as it is now.
        let shape_at = Pose::from_parts(start.translation + vector(spec.offset), start.rotation);
        let desired = vector(walk) * dt + Vector::Y * (rise * dt);
        let mut collisions = Vec::new();
        let movement = controller.move_shape(
            dt,
            &self.rapier.query_pipeline_with_filter(filter),
            &shape,
            &shape_at,
            desired,
            |c| collisions.push(c),
        );
        if !collisions.is_empty() {
            let mut queries = self.rapier.broad_phase.as_query_pipeline_mut(
                self.rapier.narrow_phase.query_dispatcher(),
                &mut self.rapier.bodies,
                &mut self.rapier.colliders,
                filter,
            );
            controller.solve_character_collision_impulses(
                dt,
                &mut queries,
                &shape,
                spec.mass,
                &collisions,
            );
        }
        let mut moved = movement.translation;

        // What it now stands on, before the ground moves.
        let ground = movement.grounded.then(|| {
            let mut at = shape_at;
            at.translation += moved;
            let options = ShapeCastOptions {
                max_time_of_impact: 4.0 * SKIN + spec.snap_distance.min(0.1),
                target_distance: 0.0,
                stop_at_penetration: false,
                compute_impact_geometry_on_penetration: true,
            };
            self.rapier
                .query_pipeline_with_filter(filter)
                .cast_shape(&at, -Vector::Y, &shape, options)
                .and_then(|(handle, _)| self.owners.get(&handle).copied())
        });
        let ground = ground.flatten();

        // Then ride along, ignoring the ground that is doing the carrying.
        if carried != Vector::ZERO {
            let mut at = shape_at;
            at.translation += moved;
            let not_ground = |handle, _: &Collider| Some(handle) != ground_collider;
            let carry = KinematicCharacterController {
                offset: CharacterLength::Absolute(SKIN),
                autostep: None,
                snap_to_ground: None,
                ..controller
            };
            moved += carry
                .move_shape(
                    dt,
                    &self
                        .rapier
                        .query_pipeline_with_filter(filter.predicate(&not_ground)),
                    &shape,
                    &at,
                    carried,
                    |_| {},
                )
                .translation;
        }

        if let Some(body) = self.rapier.bodies.get_mut(own) {
            let mut next = start;
            next.translation += moved;
            body.set_next_kinematic_position(next);
        }
        let Some(character) = self.characters.get_mut(&id) else {
            return;
        };
        // Landing ends a fall, and a ceiling ends a jump.
        let blocked = rise > 0.0 && movement.translation.y < desired.y - SKIN;
        character.rise = if blocked || (movement.grounded && rise < 0.0) {
            0.0
        } else {
            rise
        };
        character.jump = None;
        character.state = CharacterState {
            position: vec3(start.translation + moved),
            velocity: vec3(moved / dt),
            grounded: movement.grounded && jump.is_none(),
            ground,
        };
    }
}
