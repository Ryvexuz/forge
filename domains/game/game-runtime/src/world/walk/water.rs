//! Ground that is too deep under water to walk on. Walkers go around it.

use std::collections::BTreeMap;
use std::ops::Range;

use foundation::transform::Transform;
use live_link::water::Basin;
use navigation::{MAX_COORDINATE, Volume};

use super::super::state::World;
use super::Change;

/// Metres of water that walkers still wade through.
const WADE: f64 = 1.0;
/// Volumes of water have numbers of their own from here on, above those of all entities.
const FIRST: u64 = 1 << 61;
/// Steps that water has stayed where it is before the ground is looked at again.
const RESTS: u32 = 30;

/// The volumes of all water that is there.
#[derive(Debug, Default)]
pub(super) struct Flooded {
    all: BTreeMap<u64, Lies>,
    next: u64,
}

#[derive(Debug)]
struct Lies {
    /// Where it was a step ago, for how many steps, and whether the ground knows.
    at: Transform,
    still: u32,
    known: bool,
    volumes: Vec<Volume>,
    ids: Range<u64>,
}

/// The places in the water where nobody can walk.
fn volumes(basin: &Basin) -> Vec<Volume> {
    let deep = f64::from(basin.water.deep);
    if deep <= WADE {
        return Vec::new();
    }
    let most = f64::from(MAX_COORDINATE);
    let usable = |v: f64| v.clamp(-most, most) as f32;
    let volume = |outline: [[f64; 2]; 4], height: f64| Volume {
        outline: outline.map(|corner| corner.map(usable)).to_vec(),
        min_y: usable(height - deep),
        max_y: usable(height - WADE),
        area: None,
    };
    let height = basin.middle().y;
    if let Some((middle, right, half)) = basin.lake() {
        let back = [-right[1], right[0]];
        let outline = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]].map(|[x, z]| {
            let (x, z) = (x * half[0], z * half[1]);
            [
                middle.x + right[0] * x + back[0] * z,
                middle.z + right[1] * x + back[1] * z,
            ]
        });
        return vec![volume(outline, height)];
    }
    if basin.water.is_river() {
        return basin
            .steps()
            .map(|(outline, [low, _])| volume(outline, low))
            .collect();
    }
    let outline = [[-most, -most], [most, -most], [most, most], [-most, most]];
    vec![volume(outline, height)]
}

impl Flooded {
    /// What has to change for these waters. With `soon`, also for those that have only just come to
    /// where they are.
    pub fn follow<'a>(
        &mut self,
        waters: impl Iterator<Item = (u64, &'a Basin, Transform)>,
        soon: bool,
    ) -> Vec<Change> {
        let mut changes = Vec::new();
        let mut there = BTreeMap::new();
        for (id, basin, at) in waters {
            let old = self.all.remove(&id);
            let mut lies = old.unwrap_or_else(|| Lies {
                at,
                still: RESTS,
                known: false,
                volumes: Vec::new(),
                ids: 0..0,
            });
            if lies.at != at {
                (lies.at, lies.still, lies.known) = (at, 0, false);
            }
            lies.still = lies.still.saturating_add(1);
            if soon || !lies.known && lies.still >= RESTS {
                lies.known = true;
                let new = volumes(basin);
                if new != lies.volumes {
                    changes.extend(lies.ids.map(|id| Change::Volume(id, None)));
                    let first = FIRST + self.next;
                    self.next += new.len() as u64;
                    lies.ids = first..first + new.len() as u64;
                    let ids = lies.ids.clone().zip(&new);
                    changes.extend(ids.map(|(id, new)| Change::Volume(id, Some(new.clone()))));
                    lies.volumes = new;
                }
            }
            there.insert(id, lies);
        }
        for gone in std::mem::replace(&mut self.all, there).into_values() {
            changes.extend(gone.ids.map(|id| Change::Volume(id, None)));
        }
        changes
    }
}

impl World {
    /// Tells the surfaces where the water is.
    pub(super) fn walk_flood(&mut self, soon: bool) {
        if self.walk.off() {
            return;
        }
        let waters = self.waters.basins();
        let waters = waters.map(|(id, basin, at)| (id, &**basin, at));
        for change in self.walk.flooded.follow(waters, soon) {
            // Taken at once is the water as the level has it.
            if soon {
                self.walk_change(change);
            } else {
                self.walk_played(change);
            }
        }
    }
}
