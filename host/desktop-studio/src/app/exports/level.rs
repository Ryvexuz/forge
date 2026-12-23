use std::path::{Path, PathBuf};
use std::process::Command;

use live_link::level::{LevelEntityKind, PlayableLevel};

use crate::DesktopStudioApp;
use crate::modes_ui::resolve_scratch_file;
use crate::path_requests::{check_parent_folder, check_writable_target, write_bytes_atomic};
use crate::sculpt::{TERRAIN_HEIGHT_SCALE, TERRAIN_WORLD_SIZE, sample_terrain_height};

impl DesktopStudioApp {
    pub fn export_playable_level(&self, name: &str) -> PlayableLevel {
        let mut lvl = PlayableLevel::new(name);
        lvl.biome = self.active_biome;
        lvl.terrain_world_size = TERRAIN_WORLD_SIZE;
        lvl.terrain_height_scale = TERRAIN_HEIGHT_SCALE;
        lvl.player_spawn = self
            .placed_entities
            .iter()
            .find(|e| e.kind == LevelEntityKind::PlayerSpawn)
            .map(|e| e.pos)
            .unwrap_or([
                0.0,
                sample_terrain_height(&self.sculpt_positions, 0.0, 0.0),
                0.0,
            ]);
        lvl.sculpt_stamps = self.sculpt_stamps.clone();
        lvl.entities = self.placed_entities.clone();
        lvl.heightfield = self.loaded_heightfield.clone();
        lvl
    }

    pub fn export_level_to_path(&self, path: &Path) -> Result<PlayableLevel, String> {
        self.export_level_to_path_with_options(path, true, true)
    }

    pub(crate) fn export_level_to_path_with_options(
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
        let level = self.export_playable_level("studio_authored");
        let text = level.to_text().map_err(|e| e.to_string())?;
        write_bytes_atomic(
            path,
            text.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.mark_level_saved();
        Ok(level)
    }

    pub fn export_and_launch_level(&mut self) -> Result<PathBuf, String> {
        let out_path = resolve_scratch_file("studio-level.bslevel");
        let _ = self.export_level_to_path(&out_path)?;
        if let Ok(cur_exe) = std::env::current_exe()
            && let Some(dir) = cur_exe.parent()
        {
            let game_name = if cfg!(windows) {
                "broadsword-game.exe"
            } else {
                "broadsword-game"
            };
            let game_exe = dir.join(game_name);
            if game_exe.is_file() {
                match Command::new(&game_exe)
                    .arg("--level")
                    .arg(&out_path)
                    .spawn()
                {
                    Ok(_) => {
                        self.last_level_status = format!("launched {}", game_exe.display());
                        return Ok(out_path);
                    }
                    Err(e) => {
                        self.last_level_status =
                            format!("saved {}, spawn err: {e}", out_path.display());
                        return Ok(out_path);
                    }
                }
            }
        }
        self.last_level_status = format!("exported {}", out_path.display());
        Ok(out_path)
    }
}
