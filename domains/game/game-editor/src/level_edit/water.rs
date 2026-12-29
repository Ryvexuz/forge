//! The sea, lakes and rivers of the level while it is edited.

use std::sync::{Arc, PoisonError};

use foundation::transform::Transform;
use foundation::vec::DVec3;
use game_runtime::world::ShownWater;
use live_link::level_document::{ComponentKind, Path, Water};
use live_link::water::Basin;

use super::{Has, LevelEditor};

/// The surfaces that were shown last.
#[derive(Debug, Default)]
pub(super) struct ShownBasins {
    /// [`LevelEditor::moment`] that they are of.
    moment: Option<u64>,
    all: Vec<Known>,
}

#[derive(Clone, Debug)]
struct Known {
    id: u64,
    path: Option<Path>,
    place: Transform,
    basin: Arc<Basin>,
}

impl LevelEditor {
    pub fn water(&self, id: u64) -> Option<&Water> {
        self.component(id, ComponentKind::Water, |c| c.water.as_ref())
    }

    /// All water of the level where it is. The same surface comes again for as long as nothing about
    /// it changed.
    pub fn basins(&self) -> Vec<(u64, Arc<Basin>)> {
        let mut known = (self.basins_shown.lock()).unwrap_or_else(PoisonError::into_inner);
        if known.moment != Some(self.moment) {
            let old = std::mem::take(&mut known.all);
            let roll = self.roll();
            let waters = roll.with(Has::WATER);
            let waters = waters.filter_map(|one| Some((one.id, self.water(one.id)?)));
            known.all = waters
                .map(|(id, water)| self.basin(id, water, &old))
                .collect();
            known.moment = Some(self.moment);
        }
        let all = known.all.iter();
        all.map(|known| (known.id, known.basin.clone())).collect()
    }

    fn basin(&self, id: u64, water: &Water, old: &[Known]) -> Known {
        // Only rivers have one that matters.
        let path = self.path(id).filter(|_| water.is_river());
        let place = self.stands(id);
        let is_same = |known: &&Known| {
            known.id == id
                && known.path.as_ref() == path
                && known.place == place
                && known.basin.water == *water
        };
        if let Some(same) = old.iter().find(is_same) {
            return same.clone();
        }
        Known {
            id,
            path: path.cloned(),
            place,
            basin: Arc::new(Basin::new(water, path, place)),
        }
    }

    /// The water for a picture. Nothing moves in it while the level is edited.
    pub(super) fn waters(&self) -> Vec<ShownWater> {
        let seen = self.basins().into_iter();
        let seen = seen.filter(|(id, _)| !self.is_unseen(*id));
        seen.map(|(_, basin)| ShownWater { basin, time: 0.0 })
            .collect()
    }

    /// The sides of a lake.
    pub(super) fn shores(&self, id: u64) -> Vec<[DVec3; 2]> {
        let Some(water) = self.water(id) else {
            return Vec::new();
        };
        let basin = Basin::new(water, None, self.stands(id));
        let Some((middle, right, half)) = basin.lake() else {
            return Vec::new();
        };
        let corner = |x: f64, z: f64| {
            let (x, z) = (x * half[0], z * half[1]);
            middle
                + DVec3::new(
                    right[0] * x - right[1] * z,
                    0.0,
                    right[1] * x + right[0] * z,
                )
        };
        let corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
        let corners = corners.map(|(x, z)| corner(x, z));
        (0..4).map(|k| [corners[k], corners[(k + 1) % 4]]).collect()
    }
}
