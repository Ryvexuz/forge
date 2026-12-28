//! What the ground is like from place to place.

use crate::types::{BodySpec, BodyType, Error, Shape};
use foundation::vec::Vec3;
use rapier3d::prelude::{
    ActiveHooks, ColliderBuilder, ColliderHandle, ContactModificationContext, PhysicsHooks,
};
use std::collections::HashMap;
use std::sync::Arc;

/// Tyres hold this well on what has the usual friction, which is where their own grip counts as it
/// is.
const USUAL_FRICTION: f32 = 0.5;

/// How ground answers to what touches it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surface {
    /// As [`BodySpec::friction`].
    pub friction: f32,
    /// As [`BodySpec::bounce`].
    pub bounce: f32,
    /// What the grip of tyres is multiplied with.
    pub grip: f32,
}

impl Default for Surface {
    fn default() -> Self {
        let usual = BodySpec::new(Shape::Sphere { radius: 1.0 }, BodyType::Static, Vec3::ZERO);
        Self {
            friction: usual.friction,
            bounce: usual.bounce,
            grip: grip_on(usual.friction),
        }
    }
}

/// How well tyres hold on something that says nothing but its friction.
pub(crate) fn grip_on(friction: f32) -> f32 {
    friction / USUAL_FRICTION
}

impl Surface {
    pub(crate) fn check(&self) -> Result<(), Error> {
        let sound = |value: f32| value.is_finite() && value >= 0.0;
        if sound(self.friction) && sound(self.grip) && (0.0..=1.0).contains(&self.bounce) {
            Ok(())
        } else {
            Err(Error::Invalid("ground surface"))
        }
    }

    fn toward(self, other: Self, part: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * part;
        Self {
            friction: mix(self.friction, other.friction),
            bounce: mix(self.bounce, other.bounce),
            grip: mix(self.grip, other.grip),
        }
    }
}

/// The surfaces of a tile. Copies share everything.
#[derive(Clone)]
pub(crate) enum Cover {
    Even(Surface),
    /// Points from edge to edge, row by row.
    Grid {
        columns: usize,
        points: Arc<[Surface]>,
    },
}

impl Cover {
    pub fn new(columns: usize, points: Vec<Surface>) -> Result<Self, Error> {
        let rows = points.len().checked_div(columns).unwrap_or(0);
        if columns < 2 || rows < 2 || rows * columns != points.len() {
            return Err(Error::Invalid("ground surfaces"));
        }
        points.iter().try_for_each(Surface::check)?;
        let first = points[0];
        Ok(if points.iter().all(|point| *point == first) {
            Self::Even(first)
        } else {
            let points = points.into();
            Self::Grid { columns, points }
        })
    }

    /// The points of a tile that is not the same everywhere, and how many there are in a row.
    pub fn grid(&self) -> Option<(usize, &[Surface])> {
        match self {
            Self::Even(_) => None,
            Self::Grid { columns, points } => Some((*columns, points)),
        }
    }

    /// What all of it is like, or what a body of it is like where nothing says otherwise.
    pub fn base(&self) -> Surface {
        match self {
            Self::Even(surface) => *surface,
            Self::Grid { .. } => Surface::default(),
        }
    }

    /// Says to Rapier what it has to know about the collider. Only a tile that is not the same
    /// everywhere is asked about at each contact.
    pub fn onto(&self, collider: ColliderBuilder) -> ColliderBuilder {
        match self {
            Self::Even(surface) => collider
                .friction(surface.friction)
                .restitution(surface.bounce),
            Self::Grid { .. } => collider.active_hooks(ActiveHooks::MODIFY_SOLVER_CONTACTS),
        }
    }

    /// At a place given as parts of the tile, 0 to 1 along x and z.
    fn at(&self, part: [f32; 2]) -> Surface {
        match self {
            Self::Even(surface) => *surface,
            Self::Grid { columns, points } => {
                let sides = [*columns, points.len() / columns];
                let [(i, u), (j, v)] = [0, 1].map(|axis| {
                    let cells = sides[axis] - 1;
                    let along = (part[axis] * cells as f32).clamp(0.0, cells as f32);
                    let cell = (along as usize).min(cells - 1);
                    (cell, along - cell as f32)
                });
                let row = |j: usize| {
                    let first = j * columns + i;
                    points[first].toward(points[first + 1], u)
                };
                row(j).toward(row(j + 1), v)
            }
        }
    }
}

/// A cover where its tile lies.
pub(crate) struct Laid {
    pub cover: Cover,
    /// The middle of the tile.
    pub middle: Vec3,
    pub size: [f32; 2],
}

impl Laid {
    pub fn at(&self, x: f32, z: f32) -> Surface {
        let [wide, deep] = self.size;
        self.cover.at([
            (x - self.middle.x) / wide + 0.5,
            (z - self.middle.z) / deep + 0.5,
        ])
    }
}

/// Every tile of ground, by its collider. Only ever looked up.
pub(crate) type Covers = HashMap<ColliderHandle, Laid>;

/// Tells Rapier what the ground is like right where something touches it.
pub(crate) struct Touches<'a>(pub &'a Covers);

impl PhysicsHooks for Touches<'_> {
    fn modify_solver_contacts(&self, context: &mut ContactModificationContext) {
        let pair = [context.collider1, context.collider2];
        let found = pair.map(|collider| self.0.get(&collider));
        let (laid, other) = match found {
            [Some(laid), _] => (laid, pair[1]),
            [None, Some(laid)] => (laid, pair[0]),
            [None, None] => return,
        };
        let Some(other) = context.colliders.get(other) else {
            return;
        };
        let (friction, bounce) = (other.friction(), other.restitution());
        let Some(touch) = context.rigid_mut() else {
            return;
        };
        let count = touch.solver_contacts.len();
        if count == 0 {
            return;
        }
        let (x, z) = (touch.solver_contacts.iter()).fold((0.0, 0.0), |(x, z), contact| {
            (x + contact.anchor1.x, z + contact.anchor1.z)
        });
        let surface = laid.at(x / count as f32, z / count as f32);
        // As Rapier does it by itself for two bodies.
        *touch.friction = (surface.friction + friction) * 0.5;
        *touch.restitution = (surface.bounce + bounce) * 0.5;
    }
}
