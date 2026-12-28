//! The built tiles of the surfaces, kept with the compressed pictures of the project.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use navigation::TileStore;
use picture_blocks::{Store, Sum};

use super::super::game::{Game, GameOptions};
use super::super::project::Project;
use super::super::show::store_of;

/// The most steps that a level in parts is played for its surfaces to come.
const MOST_STEPS: u32 = 2000;
/// After so many steps without a new tile there are no more to come.
const DONE: u32 = 10;

/// The tiles of one project. All that were to be kept are written by the time this is dropped, for
/// a program may end right after.
#[derive(Debug)]
pub struct Tiles(Arc<Store>);

impl Tiles {
    pub fn of(root: &Path) -> Arc<Self> {
        Arc::new(Self(Arc::new(store_of(root))))
    }

    /// The files of all tiles that were asked for, once they are written.
    pub fn files(&self) -> Vec<PathBuf> {
        self.0.finish();
        self.0.wanted().0
    }

    fn sum(name: &[u8; 32]) -> Sum {
        Sum::of_all(&[b"walkable tile", name])
    }
}

/// Builds the surfaces of every level of a project and returns the files of their tiles, for a
/// game that takes them with it. A level in parts, or with large ground, has those around its
/// start.
pub(in crate::world) fn of_all_levels(project: &Project) -> Result<Vec<PathBuf>, String> {
    let mut files = BTreeSet::new();
    for name in project.levels.keys() {
        let mut one = project.clone();
        one.first.clone_from(name);
        let named = |error| format!("level `{name}`: {error}");
        let mut game = Game::new(one, GameOptions::default()).map_err(named)?;
        let level = &game.world().level;
        if level.document.world.parts.is_some() || level.land.is_some() {
            let (mut before, mut still) = (None, 0);
            for _ in 0..MOST_STEPS {
                let now = game.world().walk.built();
                still = if before == Some(now) { still + 1 } else { 0 };
                if still == DONE {
                    break;
                }
                before = Some(now);
                game.step().map_err(named)?;
            }
        }
        if let Some(tiles) = game.world().walk.kept() {
            files.extend(tiles.files());
        }
    }
    Ok(files.into_iter().collect())
}

impl TileStore for Tiles {
    fn find(&self, name: &[u8; 32]) -> Option<Vec<u8>> {
        self.0.find(Self::sum(name))
    }

    fn keep(&self, name: &[u8; 32], file: Vec<u8>) {
        self.0.write_down(Self::sum(name), file);
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        self.0.finish();
    }
}
