//! Path dispatch for authoring tools.

use crate::{
    DesktopStudioApp,
    path_requests::{
        AuthoringPathKind, check_new_folder_target, check_parent_folder, check_writable_target,
        validate_read_target,
    },
};
use std::path::Path;

/// Frames of a reel exported in the background from the path prompt, the same
/// as when the prompt waits for it.
const PROMPT_MP4_FRAMES: usize = 30;

impl DesktopStudioApp {
    pub(super) fn execute_authoring_path(
        &mut self,
        kind: AuthoringPathKind,
        path: &Path,
        allow_overwrite: bool,
        create_missing_parents: bool,
    ) -> Result<(), String> {
        use AuthoringPathKind as A;
        let (parents, overwrite) = (create_missing_parents, allow_overwrite);
        // Refuse an unusable target before rendering anything for it.
        if kind.is_write() {
            check_parent_folder(path, parents)?;
            if kind.is_folder() {
                check_new_folder_target(path)?;
            } else {
                check_writable_target(path)?;
            }
        } else {
            validate_read_target(kind, path)?;
        }
        match kind {
            A::ImportDawWav => self.import_daw_wav(path).map(drop),
            A::ExportDawWav => self.export_daw_wav_to_path(path, parents, overwrite),
            A::ExportDawStems => self.export_daw_stems_to_folder(path, parents),
            A::OpenDawSong => self.open_daw_song(path),
            A::SaveDawSong => self.save_daw_song_to_path(path, parents, overwrite),
            A::ImportFootage => self.import_footage(path),
            A::ImportPicture => self.import_picture(path),
            A::ExportMediaMp4
                if self.background_ui_actions() && self.can_export_mp4_in_background() =>
            {
                self.start_mp4_export_with_options(path, PROMPT_MP4_FRAMES, parents, overwrite)
                    .map(drop)
            }
            A::ExportMediaMp4 => self.export_media_mp4_to_path(path, parents, overwrite),
            A::ExportMediaEdl => self.export_media_edl_to_path(path, parents, overwrite),
            A::ExportEdaGerber => self.export_eda_gerber_to_folder(path, parents),
            A::OpenEdaBoard => self.open_eda_board(path),
            A::SaveEdaBoard => self.save_eda_board_to_path(path, parents, overwrite),
            A::ExportCadPartStep => self.export_cad_part_step_to_path(path, parents, overwrite),
            A::ExportCadPartDxf => self.export_cad_part_dxf_to_path(path, parents, overwrite),
            A::OpenModel => self
                .model_command(&format!("model_open {}", path.display()))
                .map(drop),
            A::SaveModel => self.save_model_to_path(path, parents, overwrite),
            A::ExportGamePackage if self.background_ui_actions() => self
                .start_game_package_to_folder(path, parents, None)
                .map(drop),
            A::ExportGamePackage => self.export_game_package_to_folder(path, parents),
            A::ImportEnvironment => self.load_viewport_environment(path),
            A::ImportMshMesh => self.set_up_msh_study(path),
        }
    }
}
