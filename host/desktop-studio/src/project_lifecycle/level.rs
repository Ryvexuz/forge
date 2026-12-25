//! Saved terrain and entity state for the default level view.

use foundation::path::Canonical as _;
use crate::DesktopStudioApp;
use live_link::level::PlayableLevel;
use std::path::{Path, PathBuf};

pub(super) struct SavedLevel {
    destination: Option<PathBuf>,
    level: PlayableLevel,
}

fn level_path(path: &Path) -> PathBuf {
    path.canonical().unwrap_or_else(|_| path.to_owned())
}

impl DesktopStudioApp {
    /// The startup baseline also covers demos. Keep a CLI level's existing
    /// destination when startup finishes after loading the file.
    pub(crate) fn mark_level_saved(&self) {
        let level = self.export_playable_level(self.level_name());
        let mut saved = self.project.level.borrow_mut();
        let destination = saved.take().and_then(|saved| saved.destination);
        *saved = Some(SavedLevel { destination, level });
    }

    pub(crate) fn mark_level_saved_at(&self, path: &Path, level: &PlayableLevel) {
        *self.project.level.borrow_mut() = Some(SavedLevel {
            destination: Some(level_path(path)),
            level: level.clone(),
        });
        *self.daw_io.sources.current() = self.export_sources();
    }

    pub(crate) fn level_destination(&self) -> Option<PathBuf> {
        self.project.level.borrow().as_ref()?.destination.clone()
    }

    pub(crate) fn has_level_destination(&self) -> bool {
        self.level_destination().is_some()
    }

    pub(crate) fn is_level_destination(&self, path: &Path) -> bool {
        self.project
            .level
            .borrow()
            .as_ref()
            .and_then(|saved| saved.destination.as_ref())
            .is_some_and(|target| *target == level_path(path))
    }

    /// A first quick save or load can adopt the scratch slot. Later copies
    /// must leave the baseline of a different named level intact.
    pub(crate) fn adopt_quick_level(&self, path: &Path, level: &PlayableLevel) -> bool {
        if self.has_level_destination() && !self.is_level_destination(path) {
            return false;
        }
        self.mark_level_saved_at(path, level);
        true
    }

    fn has_level(&self) -> bool {
        self.level_source.is_some()
            || !self.sculpt_stamps.is_empty()
            || !self.placed_entities.is_empty()
            || self.loaded_heightfield.is_some()
    }

    pub(super) fn level_dirty(&self) -> bool {
        let saved = self.project.level.borrow();
        let Some(saved) = saved.as_ref() else {
            return self.has_level();
        };
        let level = &saved.level;
        self.sculpt_stamps != level.sculpt_stamps
            || self.placed_entities != level.entities
            || self.loaded_heightfield != level.heightfield
            || self.level_name() != level.name
            || self.level_dimensions() != (level.terrain_world_size, level.terrain_height_scale)
            || self.level_world_size_z() != level.terrain_world_size_z
            || self.level_spawn() != level.player_spawn
            // Without an authored level, the biome is a project setting only.
            || (self.active_biome != level.biome && (saved.destination.is_some() || self.has_level()))
    }

    pub(crate) fn level_omission_notice(&self) -> Option<&'static str> {
        if self.level_dirty() {
            Some(
                "Save the level separately as .bslevel. The session stores the biome. Level terrain, dimensions, stamps, spawn and entities are excluded",
            )
        } else if self.has_level() || self.has_level_destination() {
            Some(
                "The session stores the biome. Level terrain, dimensions, stamps, spawn and entities require a separate .bslevel file",
            )
        } else {
            None
        }
    }
}
