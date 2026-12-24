use std::path::Path;

use crate::DesktopStudioApp;
use crate::path_requests::{check_parent_folder, check_writable_target, write_bytes_atomic};

/// Length of an MP4 export, the same reel as the Media panel's MP4 button.
const MEDIA_MP4_FRAMES: usize = 30;

impl DesktopStudioApp {
    /// Records the Media reel as an MP4.
    pub(crate) fn export_media_mp4_to_path(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        let len = self.export_chosen_mp4(
            out_path,
            MEDIA_MP4_FRAMES,
            create_missing_parents,
            allow_overwrite,
        )?;
        self.mode_status = format!("MP4 exported ({len}B)");
        Ok(())
    }

    /// Exports the Media timeline as a CMX 3600 edit list.
    pub(crate) fn export_media_edl_to_path(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        let (_, len) = self.write_media_edl(out_path, create_missing_parents, allow_overwrite)?;
        self.mode_status = format!("EDL exported ({len}B)");
        Ok(())
    }

    pub(crate) fn export_media_edl_to_scratch(&mut self) -> Result<(), String> {
        let out_path = crate::modes_ui::resolve_scratch_file("media-master.edl");
        let (uri, len) = self.write_media_edl(&out_path, true, true)?;
        self.mode_status = format!("EDL {uri} ({len}B)");
        Ok(())
    }

    fn write_media_edl(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(String, usize), String> {
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        let fps = self.media_workspace().map_or(
            crate::media_workspace::MediaWorkspaceConfig::LIVE.fps,
            |ws| ws.config().fps,
        );
        let media = &mut self.workspace.interactive.media;
        let bound = self.media_import.bindings(&media.clips);
        let edl = media.encode_bound_edl(fps, &bound)?;
        write_bytes_atomic(
            out_path,
            edl.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        let uri = media.publish_edl(&mut self.workspace.context.doc, &edl);
        self.workspace.context.selected_uri = Some(uri.clone());
        Ok((uri, edl.len()))
    }
}
