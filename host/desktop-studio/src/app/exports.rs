//! Deliverable exports: CAD, geo, image and DCC files, playable levels and the
//! deliverables bundle.

use std::path::{Path, PathBuf};
use std::process::Command;

use adaptive_geom::{ParametricSolidKind, SourceMesh};
use live_link::level::{LevelEntityKind, PlayableLevel};
use live_link::{export_binary_stl_bytes, export_glb_textured_bytes};
use mediaio::export_rgba_png_bytes;

use crate::app::frame::build_dcc_hero_mesh;
use crate::app::package::StudioCliInputs;
use crate::daw_io::BounceState;
use crate::daw_workspace::DawWorkspace;
use crate::modes_ui::resolve_scratch_file;
use crate::path_requests::{
    check_parent_folder, check_writable_target, write_bytes_atomic, write_file_staged,
    write_folder_staged,
};
use crate::sculpt::{TERRAIN_HEIGHT_SCALE, TERRAIN_WORLD_SIZE, sample_terrain_height};
use crate::studio_shell::{self, StudioId, StudioMode};
use crate::{DesktopStudioApp, cad_workspace, capability_pipeline, geo_real_import};

/// Length of an MP4 export, the same reel as the Media panel's MP4 button.
const MEDIA_MP4_FRAMES: usize = 30;

/// Exports of the authored documents to a path chosen in the path prompt.
/// File exports replace an existing file only with `allow_overwrite`. Folder
/// exports never replace anything.
impl DesktopStudioApp {
    /// The open CAD part, evaluated first if its project was opened without OCCT.
    fn open_cad_part_for_export(&mut self) -> Result<&cad_workspace::CadWorkspace, String> {
        const NO_PART: &str = "no CAD part is open";
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let deferred = self.active_cad_part().ok_or(NO_PART)?.as_deferred();
        if let Some(live) = deferred.map(|part| part.upgrade_to_live()).transpose()? {
            self.set_cad_workspace(live);
        }
        self.cad_workspace().ok_or_else(|| NO_PART.to_owned())
    }

    /// Exports the open CAD part, not the panel's preset solid, as STEP AP214.
    pub(crate) fn export_cad_part_step_to_path(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        let step = self.open_cad_part_for_export()?.export_step_ap214()?;
        write_bytes_atomic(
            out_path,
            &step.step_bytes,
            create_missing_parents,
            allow_overwrite,
        )?;
        self.last_step_export_path = Some(out_path.to_path_buf());
        self.mode_status = format!(
            "STEP {} ({}B, {} faces)",
            step.part_id,
            step.step_bytes.len(),
            step.counts.faces
        );
        Ok(())
    }

    /// Exports top, front and right views of the open CAD part as DXF R12.
    pub(crate) fn export_cad_part_dxf_to_path(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        let dxf = self.open_cad_part_for_export()?.export_dxf_r12(
            &[
                assemblies_drawings::ViewKind::Top,
                assemblies_drawings::ViewKind::Front,
                assemblies_drawings::ViewKind::Right,
            ],
            &assemblies_drawings::OcctProjectionOptions::default(),
        )?;
        write_bytes_atomic(
            out_path,
            dxf.dxf_text.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.mode_status = format!("DXF {} ({}B)", dxf.part_id, dxf.dxf_text.len());
        Ok(())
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

    /// Records the Media reel as an MP4.
    pub(crate) fn export_media_mp4_to_path(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        let len = write_file_staged(
            out_path,
            create_missing_parents,
            allow_overwrite,
            |staged| self.export_media_mp4(staged, MEDIA_MP4_FRAMES),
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
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        let (uri, edl) = self
            .workspace
            .interactive
            .media
            .export_edl_and_publish(&mut self.workspace.context.doc)?;
        write_bytes_atomic(
            out_path,
            edl.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.workspace.context.selected_uri = Some(uri);
        self.mode_status = format!("EDL exported ({}B)", edl.len());
        Ok(())
    }

    /// Exports the verified fabrication bundle of the open `.bspcb2` board, or
    /// the review bundle of the grid board when no board document is open.
    pub(crate) fn export_eda_gerber_to_folder(
        &mut self,
        dir: &Path,
        create_missing_parents: bool,
    ) -> Result<(), String> {
        let command = if self.eda_board_doc().is_some() {
            "eda_doc_export"
        } else {
            "eda_export"
        };
        write_folder_staged(dir, create_missing_parents, |staged| {
            self.eda_command(&format!("{command} {}", staged.display()))
        })?;
        self.mode_status = format!("Exported Gerber files to {}", dir.display());
        Ok(())
    }

    /// Saves the open board document as `.bspcb2`.
    pub(crate) fn save_eda_board_to_path(
        &mut self,
        path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        let board = self
            .eda_board_doc()
            .ok_or("No active .bspcb2 board document")?;
        let name = board.name.clone();
        let text = board.encode_bspcb2()?;
        write_bytes_atomic(
            path,
            text.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.mark_eda_doc_saved();
        self.mode_status = format!("Saved board {name}");
        Ok(())
    }

    /// Saves the shown editable model, which then belongs to `path`.
    pub(crate) fn save_model_to_path(
        &mut self,
        path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(), String> {
        // Reports why there is no model to save, for example a hidden one.
        self.model_command("query model")?;
        let text = self.model.as_ref().ok_or("no editable model")?.serialize();
        write_bytes_atomic(
            path,
            text.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.model_saved = Some((path.to_path_buf(), text));
        self.mode_status = format!("Saved {}", path.display());
        Ok(())
    }

    /// Exports a verified portable game package to a new folder.
    pub(crate) fn export_game_package_to_folder(
        &mut self,
        dir: &Path,
        create_missing_parents: bool,
    ) -> Result<(), String> {
        write_folder_staged(dir, create_missing_parents, |staged| {
            self.export_portable_game_package(staged, None)
        })?;
        self.mode_status = format!("Exported game to {}", dir.display());
        Ok(())
    }
}

impl DesktopStudioApp {
    /// Exports the active CAD solid to STEP AP214 at a chosen path and publishes to `LiveDocument`.
    pub fn export_cad_step_to_path(
        &mut self,
        out_path: &Path,
    ) -> Result<(PathBuf, String), String> {
        self.export_cad_step_to_path_with_options(out_path, true, true)
    }

    pub(crate) fn export_cad_step_to_path_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        self.workspace.switch_mode(StudioMode::Cad);
        let res = capability_pipeline::execute_real_cad_solid(
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
            live_link::MaterialSpec::aluminum_6061(),
        )?;
        let uri = format!("cad://exports/{}.step", res.part_id);
        write_bytes_atomic(
            out_path,
            res.step_text.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        let out_path = out_path.to_path_buf();
        self.workspace.context.selected_uri = Some(uri.clone());
        self.last_step_export_path = Some(out_path.clone());
        self.mode_status = format!(
            "STEP {} ({}B, {} faces)",
            uri,
            res.step_text.len(),
            res.face_count
        );
        Ok((out_path, res.step_text))
    }

    /// Exports the active CAD solid to STEP AP214 via real `brep-kernel`, converts physical bounds
    /// through `SpatialFrame::cad_brep()` -> `SpatialFrame::rigid_body()`, writes to scratch, and publishes to `LiveDocument`.
    pub fn export_cad_step_to_scratch(&mut self) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        self.workspace.switch_mode(StudioMode::Cad);
        let res = capability_pipeline::execute_real_cad_solid(
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
            live_link::MaterialSpec::aluminum_6061(),
        )?;
        let uri = format!("cad://exports/{}.step", res.part_id);
        self.workspace.context.selected_uri = Some(uri.clone());
        let out_path = write_scratch_text(&format!("{}.step", res.part_id), &res.step_text)?;
        self.last_step_export_path = Some(out_path.clone());
        self.mode_status = format!(
            "STEP {} ({}B, {} faces)",
            uri,
            res.step_text.len(),
            res.face_count
        );
        Ok((out_path, res.step_text))
    }

    /// Exports the active CAD parametric solid to a binary `.stl` file at a chosen path and `AssetDb`.
    pub fn export_cad_stl_to_path(&mut self, out_path: &Path) -> Result<(PathBuf, usize), String> {
        self.export_cad_stl_to_path_with_options(out_path, true, true)
    }

    pub(crate) fn export_cad_stl_to_path_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(PathBuf, usize), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        let cad = &mut self.workspace.interactive.cad;
        let kind = match cad.solid_kind_idx % 3 {
            0 => ParametricSolidKind::FilletedBracket,
            1 => ParametricSolidKind::FlangedPlate,
            _ => ParametricSolidKind::ChamferedBlock,
        };
        let mesh = SourceMesh::parametric_solid(kind, cad.dims_m, cad.fillet_r_m, 6)?;
        let tri_count = mesh.indices.len();
        let solid_name = cad.solid_name();
        let stl = export_binary_stl_bytes(solid_name, &mesh.positions, &mesh.indices)?;
        write_bytes_atomic(out_path, &stl, create_missing_parents, allow_overwrite)?;
        let byte_len = stl.len();
        cad.last_stl_bytes = byte_len;
        cad.last_tri_count = tri_count;

        let uri = format!("cad://mfg/{solid_name}.stl");
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("format".into(), "binary_stl".into());
        meta.insert("tris".into(), tri_count.to_string());
        self.workspace
            .context
            .doc
            .db
            .upsert(&uri, asset_db::AssetKind::Generic, stl, meta);
        self.workspace.context.selected_uri = Some(uri.clone());
        self.mode_status = format!("STL {} ({byte_len}B)", uri);
        Ok((out_path.to_path_buf(), byte_len))
    }

    /// Exports the active CAD parametric solid to a binary `.stl` file inside scratch and `AssetDb`.
    pub fn export_cad_stl_to_scratch(&mut self) -> Result<(PathBuf, usize), String> {
        let solid_name = self.workspace.interactive.cad.solid_name().to_owned();
        let out_path = resolve_scratch_file(&format!("{solid_name}.stl"));
        self.export_cad_stl_to_path(&out_path)
    }

    /// Exports the active CAD parametric solid as backplot-verified 2.5D RS-274 CNC G-code
    /// to a chosen path and `AssetDb`.
    pub fn export_cad_gcode_to_path(
        &mut self,
        out_path: &Path,
    ) -> Result<(PathBuf, String), String> {
        self.export_cad_gcode_to_path_with_options(out_path, true, true)
    }

    pub(crate) fn export_cad_gcode_to_path_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        let (uri, gcode, backplot) = capability_pipeline::execute_real_cad_gcode(
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
        )?;
        write_bytes_atomic(
            out_path,
            gcode.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.workspace.context.selected_uri = Some(uri.clone());
        self.mode_status = format!(
            "GCODE {} ({}B, {} cuts, gouges={})",
            uri,
            gcode.len(),
            backplot.cut_move_count,
            backplot.gouge_count
        );
        Ok((out_path.to_path_buf(), gcode))
    }

    /// Exports the active CAD parametric solid as backplot-verified 2.5D RS-274 CNC G-code
    /// via `domains/cad/cam` into scratch and `AssetDb`.
    pub fn export_cad_gcode_to_scratch(&mut self) -> Result<(PathBuf, String), String> {
        let part_name = self.workspace.interactive.cad.solid_name().to_owned();
        let out_path = resolve_scratch_file(&format!("{part_name}.nc"));
        self.export_cad_gcode_to_path(&out_path)
    }

    /// Additive OCCT B-rep mode: exports STEP AP214 for an explicit
    /// [`cad_workspace::OcctBrepPreset`] into scratch and `LiveDocument`, and installs the
    /// matching live [`cad_workspace::CadWorkspace`] so the exported part persists in saved
    /// project sessions.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_step_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let res = capability_pipeline::execute_occt_brep_cad_solid(
            preset,
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
            live_link::MaterialSpec::aluminum_6061(),
        )?;
        let ws = cad_workspace::CadWorkspace::from_occt_brep_preset(
            preset,
            &self.workspace.interactive.cad,
        )?;
        let out_path = write_scratch_text(&format!("{}.step", res.part_id), &res.step_text)?;
        self.set_cad_workspace(ws);
        self.workspace.switch_mode(StudioMode::Cad);
        let uri = format!("cad://exports/{}.step", res.part_id);
        self.workspace.context.selected_uri = Some(uri.clone());
        self.last_step_export_path = Some(out_path.clone());
        self.mode_status = format!(
            "OCCT STEP {} ({}B, {} faces)",
            uri,
            res.step_text.len(),
            res.face_count
        );
        Ok((out_path, res.step_text))
    }

    /// Additive OCCT B-rep mode: exports binary STL for an explicit
    /// [`cad_workspace::OcctBrepPreset`] with explicit [`cad_workspace::StlExportOptions`]
    /// into scratch and `AssetDb`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_stl_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
        opts: cad_workspace::StlExportOptions,
    ) -> Result<(PathBuf, usize), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad = &mut self.workspace.interactive.cad;
        let cad_ws = cad_workspace::CadWorkspace::from_occt_brep_preset(preset, cad)?;
        let stl_art = cad_ws.export_stl_with_options(opts)?;
        let tri_count = stl_art.triangle_count;
        let solid_name = stl_art.part_id;
        let stl = stl_art.stl_bytes;
        let byte_len = stl.len();
        cad.last_stl_bytes = byte_len;
        cad.last_tri_count = tri_count;
        cad.last_vert_count = stl_art.vertex_count;

        let uri = format!("cad://mfg/{solid_name}.stl");
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("format".into(), "binary_stl".into());
        meta.insert("engine".into(), "brep-kernel::occt_native".into());
        meta.insert("unit".into(), stl_art.coord_frame.unit_tag().into());
        meta.insert("up_axis".into(), stl_art.coord_frame.up_axis_tag().into());
        meta.insert("verts".into(), stl_art.vertex_count.to_string());
        meta.insert("tris".into(), tri_count.to_string());
        meta.insert(
            "signed_volume_mm3".into(),
            format!("{:.6}", stl_art.signed_volume_mm3),
        );
        self.workspace
            .context
            .doc
            .db
            .upsert(&uri, asset_db::AssetKind::Generic, stl.clone(), meta);
        self.workspace.context.selected_uri = Some(uri.clone());
        let out_path = write_scratch_bytes(&format!("{solid_name}.stl"), &stl)?;
        self.mode_status = format!("OCCT STL {} ({byte_len}B)", uri);
        Ok((out_path, byte_len))
    }

    /// Additive OCCT B-rep mode: exports an orthographic DXF R12 engineering drawing for an
    /// explicit [`cad_workspace::OcctBrepPreset`] into scratch and `AssetDb`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_dxf_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad_ws = cad_workspace::CadWorkspace::from_occt_brep_preset(
            preset,
            &self.workspace.interactive.cad,
        )?;
        let dxf_art = cad_ws.export_dxf_r12(
            &[
                assemblies_drawings::ViewKind::Top,
                assemblies_drawings::ViewKind::Front,
                assemblies_drawings::ViewKind::Right,
            ],
            &assemblies_drawings::OcctProjectionOptions::default(),
        )?;
        let solid_name = dxf_art.part_id;
        let uri = format!("cad://drawings/{solid_name}.dxf");
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("format".into(), "DXF-R12".into());
        meta.insert("engine".into(), "assemblies-drawings".into());
        meta.insert("unit".into(), "mm".into());
        meta.insert("views".into(), dxf_art.sheet.views.len().to_string());
        self.workspace.context.doc.db.upsert(
            &uri,
            asset_db::AssetKind::Generic,
            dxf_art.dxf_text.as_bytes().to_vec(),
            meta,
        );
        self.workspace.context.selected_uri = Some(uri.clone());
        let out_path = write_scratch_text(&format!("{solid_name}.dxf"), &dxf_art.dxf_text)?;
        self.mode_status = format!("OCCT DXF {} ({}B)", uri, dxf_art.dxf_text.len());
        Ok((out_path, dxf_art.dxf_text))
    }

    /// Additive OCCT B-rep mode: exports backplot-verified RS-274 CNC G-code for an explicit
    /// [`cad_workspace::OcctBrepPreset`] into scratch and `AssetDb`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_gcode_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
        cam_mode: cad_workspace::CamPlanMode,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let (uri, gcode, backplot) = capability_pipeline::execute_occt_brep_cad_gcode(
            preset,
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
            cam_mode,
        )?;
        let part_name = preset.name();
        let out_path = write_scratch_text(&format!("{part_name}.nc"), &gcode)?;
        self.workspace.context.selected_uri = Some(uri.clone());
        self.mode_status = format!(
            "OCCT GCODE {} ({}B, {} cuts, gouges={})",
            uri,
            gcode.len(),
            backplot.cut_move_count,
            backplot.gouge_count
        );
        Ok((out_path, gcode))
    }

    /// Additive OCCT B-rep mode: generates and publishes all five single-truth deliverables
    /// (VisBuffer, STL, STEP AP214, DXF R12, CAM G-code + backplot) from ONE `CadWorkspace`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_bundle_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
        stl_opts: cad_workspace::StlExportOptions,
        cam_mode: cad_workspace::CamPlanMode,
    ) -> Result<cad_workspace::CadAllDeliverables, String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad = &mut self.workspace.interactive.cad;
        let cad_ws = cad_workspace::CadWorkspace::from_occt_brep_preset(preset, cad)?;
        let cam_opts = cad_ws.recommended_cam_options()?;
        let deliverables = cad_ws.generate_all_deliverables_with_options(
            &[
                assemblies_drawings::ViewKind::Top,
                assemblies_drawings::ViewKind::Front,
                assemblies_drawings::ViewKind::Right,
            ],
            &assemblies_drawings::OcctProjectionOptions::default(),
            &cam_opts,
            stl_opts,
            cam_mode,
        )?;
        cad_ws.publish_deliverables(
            &deliverables,
            &mut self.workspace.context.doc,
            live_link::MaterialSpec::aluminum_6061(),
        )?;
        cad.apply_real_brep_metrics(
            deliverables.counts.faces as usize,
            deliverables.stl.vertex_count,
            deliverables.stl.triangle_count,
            deliverables.step.step_text.len(),
        );
        cad.last_stl_bytes = deliverables.stl.stl_bytes.len();
        cad.last_gcode_bytes = deliverables.cam.plan.gcode.len();
        self.workspace.switch_mode(StudioMode::Cad);

        let part_id = &deliverables.part_id;
        let step_path =
            write_scratch_text(&format!("{part_id}.step"), &deliverables.step.step_text)?;
        let _ = write_scratch_bytes(&format!("{part_id}.stl"), &deliverables.stl.stl_bytes)?;
        let _ = write_scratch_text(&format!("{part_id}.dxf"), &deliverables.dxf.dxf_text)?;
        let _ = write_scratch_text(&format!("{part_id}.nc"), &deliverables.cam.plan.gcode)?;
        self.last_step_export_path = Some(step_path);
        let uri = format!("cad://exports/{part_id}.step");
        self.workspace.context.selected_uri = Some(uri.clone());
        self.mode_status = format!(
            "OCCT BUNDLE {part_id} ({} faces, {} tris, gouges={})",
            deliverables.counts.faces,
            deliverables.stl.triangle_count,
            deliverables.cam.backplot.gouge_count
        );
        Ok(deliverables)
    }

    /// Exports the active Geo DEM preset as a print-ready contour `.svg` sheet to a chosen path.
    pub fn export_geo_svg_to_path(&mut self, out_path: &Path) -> Result<(PathBuf, String), String> {
        self.export_geo_svg_to_path_with_options(out_path, true, true)
    }

    pub(crate) fn export_geo_svg_to_path_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(PathBuf, String), String> {
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        let geo_res = capability_pipeline::execute_real_geo_deliverable(
            &mut self.workspace.interactive.geo,
            &mut self.workspace.context.doc,
        )?;
        write_bytes_atomic(
            out_path,
            geo_res.svg_text.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.workspace.context.selected_uri = Some(geo_res.svg_uri.clone());
        self.mode_status = format!(
            "SVG {} ({}B, UTM Z{})",
            geo_res.svg_uri,
            geo_res.svg_text.len(),
            geo_res.utm_zone
        );
        Ok((out_path.to_path_buf(), geo_res.svg_text))
    }

    /// Exports the active Geo DEM preset via `domains/geo/gis-core` as a print-ready contour `.svg`
    /// sheet into scratch and `AssetDb`.
    pub fn export_geo_svg_to_scratch(&mut self) -> Result<(PathBuf, String), String> {
        let preset = self.workspace.interactive.geo.preset_name().to_owned();
        let out_path = resolve_scratch_file(&format!("{preset}_map.svg"));
        self.export_geo_svg_to_path(&out_path)
    }

    /// Imports a real GeoTIFF DEM from a user-chosen path into Studio terrain and `AssetDb`.
    pub fn import_dem_from_path(
        &mut self,
        path: &Path,
    ) -> Result<geo_real_import::GeoRealImportSummary, String> {
        let config = geo_real_import::GeoImportConfig::new(path, Vec::new());
        self.import_real_geo_and_export_map(&config)
    }

    /// Imports a real GeoTIFF DEM + OSM/GeoJSON vector dataset via `gis_core::facade`,
    /// renders print-ready SVG + PNG cartography via `vector2d`, hands off the real DEM
    /// heightfield into `game-runtime` and the studio terrain, and publishes `AssetDb` records.
    pub fn import_real_geo_and_export_map(
        &mut self,
        config: &geo_real_import::GeoImportConfig,
    ) -> Result<geo_real_import::GeoRealImportSummary, String> {
        let (_dataset, map, handoff, summary) = geo_real_import::run_geo_real_pipeline(
            config,
            &geo_real_import::PrintMapOptions::default(),
            &mut self.workspace.context.doc,
        )?;
        self.apply_playable_level(&handoff.level)?;
        self.workspace.interactive.geo.loaded_dem_name = summary.name.clone();
        self.workspace.interactive.geo.last_dem_dims = summary.dims;
        self.workspace.interactive.geo.last_svg_bytes = summary.svg_bytes;
        self.workspace.context.selected_uri = Some(summary.svg_uri.clone());
        let _ = write_scratch_text(&format!("{}_print.svg", summary.name), &map.svg_text);
        let _ = write_scratch_bytes(&format!("{}_print.png", summary.name), &map.png_bytes);
        if let Err(err) = self.sync_remembered_geo_terrain_doc() {
            self.mode_status = format!(
                "REAL GEO {} imported, but could not stage terrain reference for save: {err}",
                summary.name
            );
            return Err(err);
        }
        self.mode_status = format!(
            "REAL GEO {} ({}x{}, {} ovl, err {:.3}m)",
            summary.name,
            summary.dims.0,
            summary.dims.1,
            summary.overlay_features,
            summary.max_terrain_err_m
        );
        Ok(summary)
    }

    /// Exports the active ImageTexture paint canvas as a standalone PNG to a chosen path and `AssetDb`.
    pub fn export_image_png_to_path(
        &mut self,
        out_path: &Path,
    ) -> Result<(PathBuf, usize), String> {
        self.export_image_png_to_path_with_options(out_path, true, true)
    }

    pub(crate) fn export_image_png_to_path_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(PathBuf, usize), String> {
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        self.flush_pending_paint()?;
        if self.workspace.interactive.image_doc_active() {
            self.workspace
                .interactive
                .paint
                .check_source(&self.workspace.context.doc.db)?;
            let synced = self
                .workspace
                .interactive
                .sync_image_doc_to_habit_canvas_returning_changed()?;
            if synced {
                let _ = self
                    .workspace
                    .interactive
                    .paint
                    .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                self.refresh_active_hero();
            }
        }
        self.activate_paint_tools();
        let png = self
            .workspace
            .interactive
            .paint
            .export_png_and_publish(&mut self.workspace.context.doc.db)?;
        write_bytes_atomic(out_path, &png, create_missing_parents, allow_overwrite)?;
        let byte_len = png.len();
        self.workspace.context.selected_uri =
            Some("textures://hero/painted_albedo.png".to_string());
        self.mode_status = format!(
            "PNG exported {} ({byte_len}B)",
            studio_shell::interactive::EXPORTED_PNG
        );
        Ok((out_path.to_path_buf(), byte_len))
    }

    /// Exports the active ImageTexture paint canvas as a standalone PNG inside scratch and `AssetDb`.
    pub fn export_image_png_to_scratch(&mut self) -> Result<(PathBuf, usize), String> {
        let out_path = resolve_scratch_file("hero_albedo.png");
        self.export_image_png_to_path(&out_path)
    }

    /// Exports a procedural stylized hero character rig assembly as binary glTF 2.0 (`.glb`),
    /// embedding the live painted `TexturePaintCanvas` albedo PNG texture.
    pub fn export_dcc_hero_glb(&mut self, out_path: &Path) -> Result<usize, String> {
        self.export_dcc_hero_glb_with_options(out_path, true, true)
    }

    pub(crate) fn export_dcc_hero_glb_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<usize, String> {
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        self.flush_pending_paint()?;
        let paint = &mut self.workspace.interactive.paint;
        let mut meta = paint.export_binding(&mut self.workspace.context.doc.db)?;
        let (mesh, uvs) = build_dcc_hero_mesh(paint, self.hero_anim_phase, None);
        let png = export_rgba_png_bytes(
            paint.width as u32,
            paint.height as u32,
            paint.pixels.as_flattened(),
        )?;
        let tri_count = mesh.indices.len();
        let glb = export_glb_textured_bytes(
            "hero_character",
            &mesh.positions,
            &mesh.normals,
            &mesh.colors,
            &uvs,
            &mesh.indices,
            Some(&png),
        )?;
        let len = glb.len();
        write_bytes_atomic(out_path, &glb, create_missing_parents, allow_overwrite)?;
        meta.insert("format".into(), "glb_2_0_textured".into());
        meta.insert("tris".into(), tri_count.to_string());
        self.workspace.context.doc.db.upsert(
            "dcc://hero/character_rig.glb",
            asset_db::AssetKind::Mesh,
            glb,
            meta,
        );
        Ok(len)
    }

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

fn write_scratch_bytes(filename: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let out_path = resolve_scratch_file(filename);
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create scratch output dir: {e}"))?;
    }
    std::fs::write(&out_path, bytes)
        .map_err(|e| format!("failed to write {}: {e}", out_path.display()))?;
    Ok(out_path)
}

pub(crate) fn write_scratch_text(filename: &str, contents: &str) -> Result<PathBuf, String> {
    write_scratch_bytes(filename, contents.as_bytes())
}

/// Exports end-user studio deliverables across `4.5-cad`, `4.6-media`, `4.7-audio`, `4.10-eda`, and `4.11-geo`.
pub fn export_deliverables_bundle(out_dir: &Path) -> Result<String, String> {
    export_deliverables_bundle_with_session(out_dir, None)
}

/// Exports the deliverables of a saved project. Without a session the bundle
/// uses the built-in demo canvas.
pub fn export_deliverables_bundle_with_session(
    out_dir: &Path,
    session: Option<&Path>,
) -> Result<String, String> {
    let mut app = DesktopStudioApp::new();
    app.load_cli_inputs(StudioCliInputs {
        session,
        ..Default::default()
    })?;

    let dcc_dir = out_dir.join("4.3-dcc");
    let img_dir = out_dir.join("4.4-image");
    let cad_dir = out_dir.join("4.5-cad");
    let media_dir = out_dir.join("4.6-media");
    let audio_dir = out_dir.join("4.7-audio");
    let eda_dir = out_dir.join("4.10-eda");
    let geo_dir = out_dir.join("4.11-geo");
    for d in [
        &dcc_dir, &img_dir, &cad_dir, &media_dir, &audio_dir, &eda_dir, &geo_dir,
    ] {
        std::fs::create_dir_all(d)
            .map_err(|e| format!("failed to create deliverables dir {}: {e}", d.display()))?;
    }

    // 4.4 Image/Texture: painted hero albedo PNG (authored first so 4.3 GLB embeds it).
    // A saved project exports its own canvas, never the demo strokes.
    app.select_studio(StudioId::ImageTexture);
    if session.is_none() {
        app.workspace.interactive.paint.begin_stroke();
        app.workspace.interactive.paint.paint_dab(0.42, 0.48);
        app.workspace.interactive.paint.cycle_color();
        app.workspace.interactive.paint.begin_stroke();
        app.workspace.interactive.paint.paint_dab(0.58, 0.52);
    }
    let png_bytes = app
        .workspace
        .interactive
        .paint
        .export_png_and_publish(&mut app.workspace.context.doc.db)?;
    std::fs::write(img_dir.join("hero_albedo.png"), &png_bytes).map_err(|e| e.to_string())?;

    // 4.3 DCC: stylized hero character rig binary glTF 2.0 with embedded painted albedo
    app.select_studio(StudioId::Dcc);
    let glb_len = app.export_dcc_hero_glb(&dcc_dir.join("hero_character.glb"))?;

    // 4.5 CAD: real brep-kernel STEP AP214 + binary STL + cam RS-274 G-code (+ backplot verification)
    app.select_studio(StudioId::Cad);
    let cad_cam = capability_pipeline::execute_real_cad_cam_bundle(
        &mut app.workspace.interactive.cad,
        &mut app.workspace.context.doc,
        live_link::MaterialSpec::aluminum_6061(),
    )?;
    let part_id = &cad_cam.cad.part_id;
    let step_txt = &cad_cam.cad.step_text;
    let stl_bytes = &cad_cam.stl_bytes;
    let nc_txt = &cad_cam.gcode_text;
    let step_path = cad_dir.join(format!("{part_id}.step"));
    let stl_path = cad_dir.join(format!("{part_id}.stl"));
    let nc_path = cad_dir.join(format!("{part_id}.nc"));
    std::fs::write(&step_path, step_txt.as_bytes()).map_err(|e| e.to_string())?;
    std::fs::write(&stl_path, stl_bytes).map_err(|e| e.to_string())?;
    std::fs::write(&nc_path, nc_txt.as_bytes()).map_err(|e| e.to_string())?;

    // 4.7 Audio: real audio-dsp multi-node MixerGraph stereo WAV soundtrack
    app.select_studio(StudioId::Audio);
    let audio_res = capability_pipeline::execute_real_audio_dsp_wav(
        &mut app.workspace.interactive.audio,
        &mut app.workspace.context.doc.db,
    )?;
    let wav_bytes = &audio_res.wav_bytes;
    let wav_path = audio_dir.join("track_01_master.wav");
    std::fs::write(&wav_path, wav_bytes).map_err(|e| e.to_string())?;

    // 4.6 Media: EDL + real muxed H.264/AAC MP4
    app.select_studio(StudioId::Media);
    let (_, edl_txt) = app
        .workspace
        .interactive
        .media
        .export_edl_and_publish(&mut app.workspace.context.doc)?;
    std::fs::write(media_dir.join("master.edl"), edl_txt.as_bytes()).map_err(|e| e.to_string())?;
    let mp4_path = media_dir.join("reel_master.mp4");
    let mp4_len = app.export_media_mp4(&mp4_path, 30)?;

    // 4.10 EDA: real eda-pcb DRC + RS-274X Gerber + Excellon drill
    app.select_studio(StudioId::Eda);
    let (_, gbr_txt, drl_txt) = capability_pipeline::execute_real_eda_gerber(
        &mut app.workspace.interactive.eda,
        &mut app.workspace.context.doc,
    )?;
    std::fs::write(eda_dir.join("ctrl_board.gbr"), gbr_txt.as_bytes())
        .map_err(|e| e.to_string())?;
    std::fs::write(eda_dir.join("ctrl_board.drl"), drl_txt.as_bytes())
        .map_err(|e| e.to_string())?;

    // 4.11 Geo: real gis-core DemGrid + WGS84/UTM provenance + contour SVG + BSLEVEL heightfield
    app.select_studio(StudioId::Geo);
    let geo_res = capability_pipeline::execute_real_geo_deliverable(
        &mut app.workspace.interactive.geo,
        &mut app.workspace.context.doc,
    )?;
    let level = &geo_res.level;
    let svg_txt = &geo_res.svg_text;
    std::fs::write(
        geo_dir.join(format!("{}_map.svg", level.name)),
        svg_txt.as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    level
        .save_to_path(&geo_dir.join("geo_terrain.bslevel"))
        .map_err(|e| e.to_string())?;

    app.verify_invariants()?;
    Ok(format!(
        "deliverables: glb={}B png={}B step={}B stl={}B nc={}B cam_cuts={} cam_gouges={} wav={}B dsp_nodes={} edl={}B mp4={}B gbr={}B drl={}B svg={}B utm_zone={} core_copies={}",
        glb_len,
        png_bytes.len(),
        step_txt.len(),
        stl_bytes.len(),
        nc_txt.len(),
        cad_cam.backplot.cut_move_count,
        cad_cam.backplot.gouge_count,
        wav_bytes.len(),
        audio_res.graph_eval_order.len(),
        edl_txt.len(),
        mp4_len,
        gbr_txt.len(),
        drl_txt.len(),
        svg_txt.len(),
        geo_res.utm_zone,
        app.workspace.context.core_copies
    ))
}
