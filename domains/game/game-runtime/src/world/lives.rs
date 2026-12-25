//! How long things have left that scripts spawned with a `lifetime`.
//!
//! It passes with the steps, so not in a pause and not while the part of the world is put away.

use std::collections::BTreeMap;

use game_script::EntityId;

use super::state::{STEP, World};

/// Steps left, by entity.
#[derive(Debug, Default)]
pub(super) struct Lives(BTreeMap<EntityId, u32>);

impl Lives {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn forget(&mut self, id: EntityId) {
        self.0.remove(&id);
    }

    pub fn left(&self, id: EntityId) -> Option<u32> {
        self.0.get(&id).copied()
    }

    pub fn leave(&mut self, id: EntityId, steps: u32) {
        self.0.insert(id, steps);
    }

    pub fn give(&mut self, id: EntityId, seconds: f32) {
        // The largest number of steps is years away.
        let steps = (f64::from(seconds) / STEP).round().max(1.0) as u32;
        self.leave(id, steps);
    }
}

impl World {
    /// One step passes. Returns whose time is over.
    pub(super) fn grow_old(&mut self) -> Vec<EntityId> {
        let mut over = Vec::new();
        self.lives.0.retain(|id, left| {
            *left = left.saturating_sub(1);
            if *left == 0 {
                over.push(*id);
            }
            *left > 0
        });
        over
    }
}
