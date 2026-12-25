use std::path::{Path, PathBuf};
use std::process::Command;

use live_link::level::PlayableLevel;

use crate::DesktopStudioApp;
use crate::path_requests::{check_parent_folder, check_writable_target, write_bytes_atomic};

impl DesktopStudioApp {
    pub fn export_playable_level(&self, name: &str) -> PlayableLevel {
        let mut lvl = PlayableLevel::new(name);
        lvl.biome = self.active_biome;
        (lvl.terrain_world_size, lvl.terrain_height_scale) = self.level_dimensions();
        lvl.terrain_world_size_z = self.level_world_size_z();
        lvl.player_spawn = self.level_spawn();
        lvl.sculpt_stamps = self.sculpt_stamps.clone();
        lvl.entities = self.placed_entities.clone();
        lvl.heightfield = self.loaded_heightfield.clone();
        lvl
    }

    /// An explicit destination becomes the saved level after publication.
    pub fn export_level_to_path(&self, path: &Path) -> Result<PlayableLevel, String> {
        self.export_level_to_path_with_options(path, true, true)
    }

    pub(crate) fn export_level_to_path_with_options(
        &self,
        path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<PlayableLevel, String> {
        let level = self.write_level_copy(path, create_missing_parents, allow_overwrite)?;
        self.mark_level_saved_at(path, &level);
        Ok(level)
    }

    pub(crate) fn save_quick_level(&mut self, path: &Path) -> Result<(), String> {
        let level = self.write_level_copy(path, true, true)?;
        self.last_level_status = format!("saved {}", path.display());
        if !self.adopt_quick_level(path, &level) {
            self.mode_status = "Saved a scratch copy. Named level unchanged".into();
        }
        Ok(())
    }

    fn write_level_copy(
        &self,
        path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<PlayableLevel, String> {
        if self.showing_habit() {
            return Err("Use Save Copy for Habit levels".into());
        }
        check_parent_folder(path, create_missing_parents)?;
        check_writable_target(path)?;
        let level = self.export_playable_level(self.level_name());
        let text = level.to_text().map_err(|e| e.to_string())?;
        write_bytes_atomic(
            path,
            text.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        Ok(level)
    }

    pub fn export_and_launch_level(&mut self) -> Result<PathBuf, String> {
        let game = std::env::current_exe().ok().and_then(|exe| {
            let name = if cfg!(windows) {
                "broadsword-game.exe"
            } else {
                "broadsword-game"
            };
            Some(exe.parent()?.join(name))
        });
        self.launch_level_copy(
            &foundation::native::resolve_scratch_dir(None),
            game.as_deref(),
        )
    }

    /// Play always writes a transient copy. Neither writing that copy nor
    /// successfully spawning the game is a request to adopt a saved level.
    fn launch_level_copy(
        &mut self,
        scratch: &Path,
        game: Option<&Path>,
    ) -> Result<PathBuf, String> {
        // Keep the Ctrl+S slot intact on both success and failure. A user
        // can also have explicitly loaded the previous play copy as a level.
        let mut path = scratch.join("studio-play.bslevel");
        if self.is_level_destination(&path) {
            path = scratch.join("studio-play-copy.bslevel");
        }
        self.write_level_copy(&path, true, true)?;
        let launch = game
            .filter(|exe| exe.is_file())
            .ok_or_else(|| "broadsword-game unavailable".to_string())
            .and_then(|exe| {
                Command::new(exe)
                    .arg("--level")
                    .arg(&path)
                    .spawn()
                    .map(|_| exe)
                    .map_err(|error| error.to_string())
            });
        match launch {
            Ok(exe) => {
                self.last_level_status = format!("launched {}", exe.display());
                Ok(path)
            }
            Err(error) => {
                self.last_level_status = format!(
                    "Launch failed ({error}). Saved a play copy at {}",
                    path.display()
                );
                Err(self.last_level_status.clone())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StudioDoc;
    use std::fs;

    #[test]
    fn failed_launch_keeps_real_play_copy_and_named_level_dirty() {
        let dir = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "unavailable-game",
        );
        let named = dir.join("named.bslevel");
        let quick = dir.join("studio-level.bslevel");
        let copy = dir.join("studio-play.bslevel");
        let invalid = dir.join("invalid.exe");
        // The first attempt has no launcher. The second reaches the OS with
        // an empty non-executable file in this test's private directory.
        fs::write(&invalid, []).unwrap();
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.export_level_to_path(&named).unwrap();
        app.save_quick_level(&quick).unwrap();
        let original = fs::read(&named).unwrap();
        app.camera_zoom = 0.65;
        for launcher in [None, Some(invalid.as_path())] {
            assert!(app.apply_sculpt_brush(0.5, 0.5, true));
            let error = app.launch_level_copy(&dir, launcher).unwrap_err();
            assert!(error.contains("Launch failed"), "{error}");
            assert_eq!(error, app.last_level_status);
            assert!(error.contains(&copy.display().to_string()));
            assert_eq!(fs::read(&named).unwrap(), original);
            assert_eq!(fs::read(&quick).unwrap(), original);
            let actual = PlayableLevel::load_from_path(&copy).unwrap();
            assert_eq!(
                actual.to_text().unwrap(),
                app.export_playable_level("studio_authored")
                    .to_text()
                    .unwrap()
            );
            assert!(app.dirty_documents().contains(&StudioDoc::Terrain));
            assert!(app.undo_sculpt());
            assert!(!app.dirty_documents().contains(&StudioDoc::Terrain));
            fs::remove_file(&copy).unwrap();
        }
        app.export_level_to_path(&copy).unwrap();
        assert!(app.apply_sculpt_brush(0.5, 0.5, true));
        let error = app.launch_level_copy(&dir, None).unwrap_err();
        assert!(error.contains("studio-play-copy.bslevel"), "{error}");
        assert_eq!(fs::read(&copy).unwrap(), original);
        assert_eq!(fs::read(&quick).unwrap(), original);
        assert!(app.dirty_documents().contains(&StudioDoc::Terrain));
        fs::remove_dir_all(dir).unwrap();
    }
}
