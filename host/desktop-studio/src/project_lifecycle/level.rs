//! Saved terrain and entity state for the default level view.

use crate::DesktopStudioApp;
use live_link::{LevelEntity, SculptStamp};

pub(super) type SavedLevel = (Vec<SculptStamp>, Vec<LevelEntity>);

impl DesktopStudioApp {
    /// The default-view terrain now matches a level file on disk.
    pub(crate) fn mark_level_saved(&self) {
        *self.project.level.borrow_mut() =
            Some((self.sculpt_stamps.clone(), self.placed_entities.clone()));
    }

    pub(super) fn level_dirty(&self) -> bool {
        let level = self.project.level.borrow();
        let (stamps, entities) = level
            .as_ref()
            .map_or((&[][..], &[][..]), |(s, e)| (&s[..], &e[..]));
        self.sculpt_stamps != stamps || self.placed_entities != entities
    }
}
