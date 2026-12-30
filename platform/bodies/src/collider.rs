//! Colliders: a shape on a body, and how it behaves when it touches something.

use crate::math::{Aabb, Vec3};
use crate::shape::{Mass, Shape};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ColliderId {
    pub(crate) index: u32,
    pub(crate) generation: u32,
}

impl ColliderId {
    pub fn index(self) -> usize {
        self.index as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Material {
    /// Two that touch use the average of theirs.
    pub friction: f32,
    /// From 0 to 1. Two that touch use the average of theirs.
    pub bounce: f32,
    /// How much spheres and capsules are slowed when they roll, as a part of their radius.
    pub rolling: f32,
    /// How fast its surface runs, in its own space: a conveyor belt.
    pub belt: Vec3,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            friction: 0.5,
            bounce: 0.0,
            rolling: 0.0,
            belt: Vec3::ZERO,
        }
    }
}

/// Two collide if each is in what the other looks for, or never if they share a group that is not
/// zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Filter {
    pub is: u32,
    pub meets: u32,
    pub group: u32,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            is: 1,
            meets: u32::MAX,
            group: 0,
        }
    }
}

impl Filter {
    #[inline]
    pub fn lets(&self, other: &Self) -> bool {
        self.is & other.meets != 0
            && other.is & self.meets != 0
            && (self.group == 0 || self.group != other.group)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Collider {
    /// In the space of the body.
    pub shape: Shape,
    /// What it adds to the mass of its body, in the same space.
    pub mass: Mass,
    pub material: Material,
    /// See [`crate::world::NewCollider::materials`].
    pub materials: Vec<Material>,
    pub filter: Filter,
    pub body: u32,
    pub generation: u32,
    /// Tells what is inside of it and blocks nothing.
    pub sensor: bool,
    /// Its leaf in one of the trees.
    pub leaf: u32,
    /// The box in the tree, larger than the shape by `margin`.
    pub fat: Aabb,
    pub margin: f32,
    pub user: u64,
}
