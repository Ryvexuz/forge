//! What makes something that a script shatters visibly come apart.
//!
//! Pieces fit together exactly, so without a push a wall would stand there as if nothing had
//! happened. They get a small one outwards, the same for the same thing in every game.

use foundation::vec::Vec3;
use game_physics::World as Physics;
use game_script::EntityId;

use super::{Blast, Breaking};

/// Metres per second in the middle. Pieces at the edge get about half of it.
const SPEED: f32 = 2.0;

/// Where a push comes from, and how far it reaches.
#[derive(Clone, Copy, Debug)]
pub(super) struct Burst {
    at: Vec3,
    radius: f32,
}

impl Burst {
    /// From the middle of a box, and from behind it if the box is flat: a wall would only be
    /// pressed together along itself. It bulges to the side where its thinnest axis points.
    fn new(low: Vec3, high: Vec3) -> Self {
        let half = (high - low) * 0.5;
        let [x, y, z] = half.to_array();
        let thin = x.min(y).min(z);
        let axis = match () {
            () if thin == z => Vec3::Z,
            () if thin == x => Vec3::X,
            () => Vec3::Y,
        };
        let reach = half.length();
        let behind = 0.5 * (x.max(y).max(z) - thin);
        Self {
            at: (low + high) * 0.5 - axis * behind,
            radius: 3.0 * reach,
        }
    }
}

impl Breaking {
    /// How the main part of an entity will be pushed when its pieces are loose.
    pub(super) fn plan_burst(&mut self, id: EntityId, physics: &Physics) {
        let Some(broken) = self.broken.get(&id) else {
            return;
        };
        let Some(pieces) = &broken.whole.model.pieces else {
            return;
        };
        let mut parts = self.destruction.clusters(physics);
        let Some(main) = parts.find(|part| Some(part.body) == broken.main) else {
            return;
        };
        let (mut low, mut high) = (Vec3::ONE * f32::INFINITY, Vec3::ONE * f32::NEG_INFINITY);
        for &piece in main.pieces {
            let hulls = pieces.cut.shape.pieces[piece].hulls.iter();
            for &point in hulls.flatten() {
                (low, high) = (low.min(point), high.max(point));
            }
        }
        if low.x > high.x {
            return;
        }
        let mut burst = Burst::new(low, high);
        burst.at = main.transform.translation + main.transform.rotation.rotate_vec(burst.at);
        self.bursts.insert(id, burst);
    }

    /// Pushes what came apart in this step.
    pub(super) fn burst(&mut self, physics: &mut Physics) -> Result<(), String> {
        for (id, Burst { at, radius }) in std::mem::take(&mut self.bursts) {
            let thrown = self.destruction.throw(physics, id, at, radius, SPEED);
            thrown.map_err(|e| format!("the pieces of entity {id}: {e}"))?;
            self.thrown(id, at, radius, SPEED);
        }
        Ok(())
    }

    /// Others are to throw the pieces of an entity as well.
    pub(super) fn thrown(&mut self, id: EntityId, at: Vec3, radius: f32, speed: f32) {
        let count = self.blasts.get(&id).map_or(0, |last| last.count) + 1;
        let blast = Blast {
            count,
            at,
            radius,
            speed,
        };
        self.blasts.insert(id, blast);
        self.fresh.insert(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_things_are_pushed_from_behind_and_others_from_the_middle() {
        let wall = Burst::new(Vec3::new(-2.0, 0.0, -0.1), Vec3::new(2.0, 3.0, 0.1));
        assert!((wall.at - Vec3::new(0.0, 1.5, -0.95)).length() < 1e-5);
        assert!(wall.radius > 7.0);
        let cube = Burst::new(Vec3::ZERO, Vec3::ONE);
        assert_eq!(cube.at, Vec3::ONE * 0.5);
        let shelf = Burst::new(Vec3::ZERO, Vec3::new(1.0, 0.1, 1.0));
        assert!((shelf.at - Vec3::new(0.5, -0.175, 0.5)).length() < 1e-5);
    }
}
