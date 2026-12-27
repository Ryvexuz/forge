//! Paths of the level that go somewhere else while a game runs, with what is on them.
//!
//! What a path has put into the level hangs on nothing, so that a long road is loaded piece by
//! piece. So it is told here where to go. What has the shape of the ground cannot follow.

use std::collections::{BTreeMap, BTreeSet};

use foundation::transform::Transform;
use game_script::space::{place, unplace};
use game_script::{EntityId, GameHost as _, LogLevel};

use super::super::entities::Entity;
use super::super::state::World;

/// The paths that are not where the level has them.
#[derive(Debug, Default)]
pub(in super::super) struct MovedPaths {
    /// Where their things have followed them to.
    at: BTreeMap<EntityId, Transform>,
    /// Those that a player has read about.
    told: BTreeSet<EntityId>,
    /// The same for copies of prefabs.
    floating: BTreeSet<String>,
}

/// Whether two places are the same but for rounding.
fn same(a: Transform, b: Transform) -> bool {
    let all = |at: Transform| {
        let (t, r, s) = (at.translation, at.rotation, at.scale);
        [t.x, t.y, t.z, r.w, r.x, r.y, r.z, s.x, s.y, s.z]
    };
    let far = all(a).into_iter().zip(all(b));
    far.into_iter().all(|(a, b)| (a - b).abs() <= 1e-4)
}

impl World {
    /// Why something has to stay where the level has it, if its path has put anything on the ground.
    pub(in super::super) fn stuck(&self, id: EntityId) -> Option<String> {
        let owned = self.level.laid.owned.get(&id)?;
        if owned.things.is_empty() && !owned.grounded {
            return None;
        }
        let why = if owned.grounded {
            "lies on the ground"
        } else if self.level.document.world.parts.is_some() {
            "is loaded in parts"
        } else {
            return None;
        };
        let name = self.name(id).unwrap_or_default();
        Some(format!(
            "\"{name}\" cannot be moved: what its path has put into the level {why} and would stay \
             behind"
        ))
    }

    /// Says once that the road of a new copy does not lie on the ground, if it was made for that.
    pub(in super::super) fn say_floating(&mut self, prefab: &str) {
        if self.level.laid.floating.contains(prefab)
            && self.moved_paths.floating.insert(prefab.to_owned())
        {
            let text = format!(
                "a copy of prefab `{prefab}` has its road, and what stands along it, where the path \
                 is: only paths of the level itself lie on the ground"
            );
            self.log(LogLevel::Warning, &text);
        }
    }

    /// Roads and rows go where their paths went in this step.
    pub(in super::super) fn follow_paths(&mut self) {
        if self.level.laid.owned.is_empty() || !self.party.side.server {
            return;
        }
        let level = self.level.clone();
        for (&id, owned) in &level.laid.owned {
            let Some(now) = self.entities.get(id).map(Entity::world) else {
                continue;
            };
            let known = self.moved_paths.at.get(&id).unwrap_or(&owned.place);
            if same(*known, now) {
                continue;
            }
            self.moved_paths.at.insert(id, now);
            if let Some(why) = self.stuck(id) {
                // Something else than a script has moved it: what it hangs on, or a cutscene.
                if self.moved_paths.told.insert(id) {
                    self.log(LogLevel::Warning, &why);
                }
                continue;
            }
            for (thing, at) in &owned.things {
                if self.entities.get(*thing).is_none() {
                    continue;
                }
                let to = place(now, unplace(owned.place, *at));
                if let Err(error) = self.set_transform(*thing, to) {
                    self.complain(&format!("entity {thing} cannot follow its path: {error}"));
                }
            }
        }
    }
}
