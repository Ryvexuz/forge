use std::path::Path;

use crate::DesktopStudioApp;
use crate::daw_io::BounceState;
use crate::daw_workspace::DawWorkspace;
use crate::path_requests::{write_bytes_atomic, write_folder_staged};

impl DesktopStudioApp {
    /// Check the entire promised set before a script writes its first file or
    /// a worker receives the song. Use the same stem order and names as export.
    pub(crate) fn check_daw_export_sources(&self, dir: &Path) -> Result<(), String> {
        let project = self
            .daw_workspace()
            .ok_or("Open DAW v2 Workspace first")?
            .project();
        let names = project
            .strips()
            .map(|(name, _)| name)
            .chain(project.aux_buses().iter().map(|bus| bus.name.as_str()));
        let stems = crate::daw_workspace::stem_names(names);
        let paths: Vec<_> = [dir.join("master.wav"), dir.join("song.daw")]
            .into_iter()
            .chain(stems.into_iter().map(|(_, name)| dir.join(name)))
            .collect();
        self.export_sources()
            .check_outputs(paths.iter().map(|path| path.as_path()))
    }

    /// The open DAW song with an up-to-date bounce, rendering it now if needed.
    fn bounced_daw_workspace(&mut self) -> Result<&mut DawWorkspace, String> {
        let ws = self.shown_daw_workspace()?;
        if ws.track_names().is_empty() {
            return Err("nothing to export: add an audio take or MIDI clip first".into());
        }
        let state = ws.poll_bounce();
        if ws.last_bounce().is_none() {
            if state == BounceState::Running {
                return Err("a bounce is running. Export again once it has finished".into());
            }
            ws.bounce()?;
        }
        Ok(ws)
    }

    pub(crate) fn shown_daw_workspace(&mut self) -> Result<&mut DawWorkspace, String> {
        if !self.showing_daw_workspace() {
            return Err("Open DAW v2 Workspace first".into());
        }
        self.daw_workspace_mut()
            .ok_or_else(|| "Open DAW v2 Workspace first".to_owned())
    }

    /// Exports the master of the open DAW song as one WAV file.
    pub(crate) fn export_daw_wav_to_path(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        self.export_sources().check_outputs([out_path])?;
        let ws = self.bounced_daw_workspace()?;
        let master = &ws.last_bounce().ok_or("missing bounced audio")?.master;
        write_bytes_atomic(out_path, master, create_missing_parents, allow_overwrite)?;
        let len = master.len();
        self.sync_daw_ui_summary();
        self.mode_status = format!("Exported master WAV ({len}B)");
        Ok(())
    }

    /// Exports master, stems and `song.daw` of the open DAW song to a new folder.
    pub(crate) fn export_daw_stems_to_folder(
        &mut self,
        dir: &Path,
        create_missing_parents: bool,
    ) -> Result<(), String> {
        let ws = self.bounced_daw_workspace()?;
        let export = write_folder_staged(dir, create_missing_parents, |staged| {
            ws.export_bounce_wavs(staged, true)
        })?;
        self.sync_daw_ui_summary();
        self.mode_status = format!(
            "Exported {} WAV files to {}",
            export.stem_paths.len() + 1,
            dir.display()
        );
        Ok(())
    }

    /// Saves the open DAW song, which then belongs to `path`.
    pub(crate) fn save_daw_song_to_path(
        &mut self,
        path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        self.export_sources().check_outputs([path])?;
        let ws = self.shown_daw_workspace()?;
        let bytes = ws.save_daw_bytes()?;
        write_bytes_atomic(path, &bytes, create_missing_parents, allow_overwrite)?;
        // The name is ours now. Writing the same song again records the file
        // in the workspace and clears its unsaved mark.
        let len = ws.save_daw_file(path)?;
        self.sync_daw_ui_summary();
        self.mode_status = format!("Saved song ({len}B)");
        Ok(())
    }
}
