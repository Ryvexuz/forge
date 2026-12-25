//! Studio UI action dispatch: every [`ModeUiAction`] verb, panel hit testing and
//! the image-document dab the paint actions share.

mod commands;
mod engineering;
mod layers;
mod look;
mod media;

use std::path::Path;

use editor_shell::hotkey::Chord;
use editor_shell::viewport_state::ViewportQualityMode;

use crate::app::script_dispatch::MSH_STUDY_VERB;
use crate::background_actions::BackgroundAction;
use crate::cad_workspace::OcctBrepPreset;
use crate::command_palette::PaletteOutcome;
use crate::daw_workspace::DawAction;
use crate::dcc_lookdev::LookdevMeshInput;
use crate::document_undo::{
    AudioPatternEdit, CadPanelEdit, DocumentKind, EdaEdit, SimEdit, UndoDispatchOutcome,
};
use crate::eda_board_doc::EdaBoardDocument;
use crate::jobs_panel::JobsPanelTab;
use crate::live_viewport::LiveViewportEngine;
use crate::live_viewport::captured_env::CapturedEnvironment;
use crate::live_viewport::user_scene::UserMaterial;
use crate::modes_ui::{
    CadPartAction, EdaBoardAction, JobsPanelAction, ModeUiAction, ViewportAction, ViewportMaterial,
    hit_test_document_button, hit_test_mode_ui_in, jobs_panel_rows, resolve_forge_and_repo_roots,
    resolve_scratch_file,
};
use crate::msh_study;
use crate::path_requests::{AuthoringPathKind, PathKind, PathRequestKind};
use crate::project_lifecycle::StudioDoc;
use crate::studio_shell::{
    self, EdaStudioState, StudioAction, StudioId, StudioMode, apply_studio_action,
};
use crate::{
    DesktopStudioApp, VisBufferSceneSource, audio_mix, bridge_support::is_windows_reserved_name,
    capability_pipeline, daw_workspace, dev_jobs, eda_project, geo_real_import, habit_editor,
    media_cut, modes_ui, motor_panel, pen_input, script_lexer, sim_notebook, sim_suite_panel,
    study_panel,
};

impl DesktopStudioApp {
    /// Opens the typed path prompt with a suggestion in the project's folder,
    /// or in the scratch folder while the project is untitled.
    fn request_path(&mut self, kind: PathRequestKind) -> Result<(), String> {
        if let PathRequestKind::Authoring(kind) = kind {
            return self.request_authoring_path(kind);
        }
        if self.showing_habit() {
            return Err("leave Level Editor before choosing files".into());
        }
        if kind == PathRequestKind::ProjectOpen && self.graph_draft.is_some() {
            return Err("assign or discard the graph draft first".into());
        }
        let name = self.studio_file_name(kind);
        self.suggest_path(kind, name)
    }

    /// Opens the path prompt for the document of an authoring studio. Says at
    /// once when there is no document to write.
    fn request_authoring_path(&mut self, kind: AuthoringPathKind) -> Result<(), String> {
        use AuthoringPathKind as A;
        const NO_PART: &str = "No CAD part is open. Use NEW PART first";
        const NO_BOARD: &str = "No board is open. Use NEW BOARD or OPEN BOARD first";
        const NO_SONG: &str = "No song is open. Use DAW V2 or OPEN first";
        if self.showing_habit() {
            return Err("leave Level Editor before choosing files".into());
        }
        let part_id = self
            .active_cad_part()
            .map(|part| part.part_id().to_owned())
            .ok_or(NO_PART);
        let board = self
            .eda_board_doc()
            .map(|board| board.name.replace(['/', '\\'], "_"));
        let name = match kind {
            A::ExportCadPartStep => format!("{}.step", part_id?),
            A::ExportCadPartDxf => format!("{}.dxf", part_id?),
            A::SaveEdaBoard => format!("{}.bspcb2", board.ok_or(NO_BOARD)?),
            // Without a board document the grid board is exported.
            A::ExportEdaGerber => format!("{}-gerber", board.as_deref().unwrap_or("grid-board")),
            A::SaveDawSong | A::ExportDawWav | A::ExportDawStems => {
                if !self.showing_daw_workspace() {
                    return Err(NO_SONG.into());
                }
                let song = self.daw_workspace().and_then(|ws| ws.path());
                match kind {
                    A::SaveDawSong => song
                        .and_then(Path::file_name)
                        .map_or("song.daw".into(), |name| name.to_string_lossy().into()),
                    A::ExportDawWav => "master.wav".into(),
                    _ => "stems".into(),
                }
            }
            A::ExportMediaMp4 => "reel_master.mp4".into(),
            A::ExportMediaEdl => "media-master.edl".into(),
            A::SaveModel => {
                if self.model.is_none() {
                    return Err("No model is open. Use NEW BUILDING or OPEN first".into());
                }
                "building.model".into()
            }
            A::ExportGamePackage => "game-package".into(),
            A::ImportDawWav | A::OpenDawSong => {
                // The song they fill belongs to the DAW workspace.
                self.open_daw_workspace()?;
                String::new()
            }
            A::ImportGeoOverlay => {
                if self.imported_geo_dataset.is_none() {
                    return Err("Import a GeoTIFF DEM first before adding an overlay".into());
                }
                String::new()
            }
            A::ImportFootage
            | A::ImportPicture
            | A::OpenEdaBoard
            | A::OpenModel
            | A::ImportEnvironment
            | A::ImportMshMesh => String::new(),
        };
        self.suggest_path(kind, name)
    }

    /// Checks the mesh at `path`, then asks in the palette how it is held and
    /// loaded. The study runs from there.
    pub(crate) fn set_up_msh_study(&mut self, path: &Path) -> Result<(), String> {
        let text = path
            .to_str()
            .ok_or("this mesh path is not valid Unicode and cannot be used in a command")?;
        let mesh = msh_study::select_msh_file(path).map_err(|e| e.to_string())?;
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let mut name: String = stem
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .take(msh_study::MAX_NAME_LEN)
            .collect();
        if is_windows_reserved_name(&name) {
            name.insert_str(0, "mesh_");
        }
        let path = quote_argument(text)
            .ok_or("this mesh path mixes both kinds of quotes; rename the file to study it")?;
        let args = format!("{name} {path} steel unit=mm fix=x_min x_max=0:0:-1000");
        self.ask_for_arguments(MSH_STUDY_VERB, &args)?;
        let status = format!(
            "{} | {} tets, {} DOFs. Check the assumed unit, supports and loads, then Enter",
            msh_study::STRESS_WARNING,
            mesh.tets,
            mesh.dofs
        );
        self.command_palette.bind_mesh(mesh)?;
        self.mode_status = status;
        Ok(())
    }

    fn suggest_path(&mut self, kind: impl Into<PathKind>, name: String) -> Result<(), String> {
        let folder = match self.project_path() {
            Some(project) => project.parent().map(Path::to_path_buf).unwrap_or_default(),
            None => {
                let scratch = resolve_scratch_file("");
                std::fs::create_dir_all(&scratch)
                    .map_err(|e| format!("{}: {e}", scratch.display()))?;
                scratch
            }
        };
        self.jobs_panel.close();
        self.command_palette.close();
        // Joining an empty name leaves a trailing separator to type after.
        let suggestion = if folder.as_os_str().is_empty() {
            name
        } else {
            folder.join(name).display().to_string()
        };
        self.open_path_request(kind, suggestion);
        Ok(())
    }

    fn studio_file_name(&self, kind: PathRequestKind) -> String {
        let solid = self.workspace.interactive.cad.solid_name();
        match kind {
            PathRequestKind::ProjectSaveAs => {
                self.project_path().map_or_else(String::new, |project| {
                    project
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                })
            }
            PathRequestKind::ExportCadStep => format!("{solid}.step"),
            PathRequestKind::ExportCadStl => format!("{solid}.stl"),
            PathRequestKind::ExportCadGcode => format!("{solid}.nc"),
            PathRequestKind::ExportGeoSvg => {
                if let Some(dataset) = self.imported_geo_dataset.as_ref() {
                    format!("{}_map.svg", dataset.name)
                } else {
                    format!("{}_map.svg", self.workspace.interactive.geo.preset_name())
                }
            }
            PathRequestKind::ExportImagePng => "hero_albedo.png".into(),
            PathRequestKind::ExportDccHeroGlb => "hero.glb".into(),
            PathRequestKind::ExportPlayableLevel => "studio-level.bslevel".into(),
            PathRequestKind::ProjectOpen
            | PathRequestKind::ImportDem
            | PathRequestKind::ImportObj
            | PathRequestKind::ImportGlb
            | PathRequestKind::Authoring(_) => String::new(),
        }
    }

    /// Runs `action` if it belongs to the shell. These work over every studio
    /// and editor, so the editors' own guards do not apply.
    fn shell_ui_action(&mut self, action: ModeUiAction) -> Option<Result<(), String>> {
        Some(match action {
            ModeUiAction::ToggleCommandPalette => {
                self.toggle_command_palette();
                Ok(())
            }
            ModeUiAction::JobsPanel(action) => self.jobs_panel_action(action),
            ModeUiAction::RequestPath(kind) => self.request_path(kind),
            ModeUiAction::RequestAuthoringPath(kind) => self.request_authoring_path(kind),
            ModeUiAction::RunOnDocument => self.run_on_document(),
            ModeUiAction::Viewport(action) => self.viewport_action(action),
            ModeUiAction::BackgroundJobs(on) => {
                self.set_background_jobs(on);
                Ok(())
            }
            // As Ctrl+Z and Ctrl+Y do there. Other studios have their own guards.
            ModeUiAction::DocumentUndo | ModeUiAction::DocumentRedo
                if self.showing_daw_workspace() || self.showing_mix() =>
            {
                self.step_document_history(action == ModeUiAction::DocumentRedo);
                Ok(())
            }
            _ => return None,
        })
    }

    /// Executes a mode-specific interactive UI action cleanly with `core_copies == 0`.
    pub fn execute_mode_ui_action(&mut self, action: ModeUiAction) -> Result<(), String> {
        if !matches!(action, ModeUiAction::ImagePaintDrag { .. }) {
            self.flush_pending_paint()?;
        }
        if let Some(result) = self.shell_ui_action(action) {
            return result;
        }
        if self.showing_habit() && !matches!(action, ModeUiAction::Habit(_)) {
            return Err("Return to Preview or switch Studio first".into());
        }
        if self.showing_notebook() && !matches!(action, ModeUiAction::Notebook(_)) {
            return Err("Return to FEM or switch Studio first".into());
        }
        if self.showing_cut() {
            return self.cut_action(action);
        }
        if self.cut_editor.is_some()
            && matches!(
                action,
                ModeUiAction::MediaTogglePlay
                    | ModeUiAction::MediaNextClip
                    | ModeUiAction::MediaTrimSelected(_)
                    | ModeUiAction::MediaSplitClip
                    | ModeUiAction::MediaAdjustGain(_)
                    | ModeUiAction::MediaScrub(_)
                    | ModeUiAction::MediaExportEdl
                    | ModeUiAction::MediaExportMp4
            )
        {
            return Err("Close the cut before editing the timeline".into());
        }
        if self.showing_mix() {
            return self.mix_action(action);
        }
        if self.showing_daw_workspace() && !matches!(action, ModeUiAction::AudioDaw(_)) {
            return Err("Close DAW v2 Workspace or switch Studio first".into());
        }
        if self.mix.is_some()
            && matches!(
                action,
                ModeUiAction::AudioToggleMute(_)
                    | ModeUiAction::AudioAdjustSelectedGain(_)
                    | ModeUiAction::AudioSelectNextTrack
                    | ModeUiAction::AudioAdjustBpm(_)
                    | ModeUiAction::AudioTogglePlay
                    | ModeUiAction::AudioCycleMasterFx
                    | ModeUiAction::AudioToggleStereo
                    | ModeUiAction::AudioToggleStep { .. }
                    | ModeUiAction::AudioPublishWav
            )
        {
            return Err("Return to Audio Studio to edit the mix".into());
        }
        if matches!(
            action,
            ModeUiAction::EdaToggleLayer
                | ModeUiAction::EdaToggleCell { .. }
                | ModeUiAction::EdaClearTraces
                | ModeUiAction::EdaRunDrc
                | ModeUiAction::EdaExportGerber
        ) {
            if !self.showing_eda() {
                return Err("Switch to EDA before editing the board".into());
            }
            eda_project::validate(&self.workspace.interactive.eda)?;
        }
        if self.showing_study() && !matches!(action, ModeUiAction::StudyCommand(_)) {
            return Err("Leave Study first".into());
        }
        if self.proc_graph.authored {
            let needs_source_guard = match action {
                ModeUiAction::ImageCommitAssetDb
                | ModeUiAction::ImageSyncToHabit
                | ModeUiAction::ImageApplyToHero3d
                | ModeUiAction::ImageExportPng => true,
                ModeUiAction::ImageToggleLayerMode => {
                    self.workspace.interactive.image_doc_has_pending_sync()
                }
                ModeUiAction::ImagePaintStart { .. }
                | ModeUiAction::ImagePaintDrag { .. }
                | ModeUiAction::ImageUndo
                | ModeUiAction::ImageRedo => !self.workspace.interactive.image_doc_active(),
                _ => false,
            };
            if needs_source_guard {
                if matches!(action, ModeUiAction::ImagePaintDrag { .. })
                    && self.workspace.interactive.paint.has_pending_commit()
                {
                    self.workspace
                        .interactive
                        .paint
                        .check_source_for_stroke_drag(&self.workspace.context.doc.db)?;
                } else {
                    self.workspace
                        .interactive
                        .paint
                        .check_source(&self.workspace.context.doc.db)?;
                }
            }
        }
        match action {
            ModeUiAction::ToggleCommandPalette
            | ModeUiAction::JobsPanel(_)
            | ModeUiAction::RequestPath(_)
            | ModeUiAction::RequestAuthoringPath(_)
            | ModeUiAction::RunOnDocument
            | ModeUiAction::Viewport(_)
            | ModeUiAction::BackgroundJobs(_) => unreachable!("handled by shell_ui_action"),
            ModeUiAction::Habit(action) => self.habit_action_tracked(action)?,
            ModeUiAction::StudyCommand(command) => {
                self.study_ui_command(command)?;
            }
            ModeUiAction::ModelCommand(command) => {
                self.model_command(command)?;
            }
            ModeUiAction::DccStageScrubNext => {
                let _ = self.dcc_stage_scrub_next()?;
            }
            ModeUiAction::DccStageToggleFootIk => {
                let _ = self.dcc_stage_toggle_foot_ik()?;
            }
            ModeUiAction::DccStageInspectUsd => {
                let _ = self.dcc_stage_inspect_default_usd()?;
            }
            ModeUiAction::DccStageRenderLookdev => {
                let _ = self.dcc_stage_render_lookdev_to_scratch()?;
            }
            ModeUiAction::DocumentUndo | ModeUiAction::DocumentRedo => {
                self.step_document_history(action == ModeUiAction::DocumentRedo);
            }
            ModeUiAction::CadPart(action) => self.cad_part_action(action)?,
            ModeUiAction::CadCycleSolid => self.ui_cad_cycle_solid()?,
            ModeUiAction::CadAdjustFillet(delta) => self.ui_cad_adjust_fillet(delta)?,
            ModeUiAction::CadExportStep => {
                let _ = self.export_cad_step_to_scratch()?;
            }
            ModeUiAction::CadExportStl => {
                let _ = self.export_cad_stl_to_scratch()?;
            }
            ModeUiAction::CadExportGcode => {
                let _ = self.export_cad_gcode_to_scratch()?;
            }
            ModeUiAction::CadImportVisBuffer => {
                self.load_parametric_cad_to_visbuffer()?;
            }
            ModeUiAction::ReturnToTerrain => {
                self.restore_terrain_to_visbuffer();
            }
            ModeUiAction::GeoCyclePreset => {
                let name = apply_studio_action(&mut self.workspace, StudioAction::GeoCyclePreset)?;
                self.mode_status = format!("preset: {name}");
            }
            ModeUiAction::GeoAdjustElevation(delta) => {
                self.workspace.interactive.geo.adjust_elevation(delta);
                self.mode_status = format!(
                    "elev scale: {:.1}m",
                    self.workspace.interactive.geo.elevation_scale
                );
            }
            ModeUiAction::GeoApplyDemToTerrain => {
                let _ = self.apply_geo_dem_to_terrain()?;
            }
            ModeUiAction::GeoExportSvg => {
                if self.imported_geo_dataset.is_some() {
                    self.request_path(PathRequestKind::ExportGeoSvg)?;
                } else {
                    let _ = self.export_geo_svg_to_scratch()?;
                }
            }
            ModeUiAction::GeoCycleBiome => {
                let _ = self.cycle_biome();
            }
            ModeUiAction::GeoPackageGame => self.package_game_from_ui()?,
            ModeUiAction::GeoImportRealDem => {
                let cfg = geo_real_import::default_fixture_config_auto().ok_or_else(|| {
                    "no real GeoTIFF fixture found in domains/geo/gis-core/test_data".to_string()
                })?;
                let _ = self.import_real_geo_and_export_map(&cfg)?;
            }
            ModeUiAction::GeoPrintSetup => {
                self.open_geo_print_setup_prompt();
            }
            ModeUiAction::ImagePaintStart { u, v } => self.ui_image_paint_start(u, v)?,
            ModeUiAction::ImagePaintDrag { u, v } => self.ui_image_paint_drag(u, v)?,
            ModeUiAction::ImageCycleColor => self.ui_image_cycle_color(),
            ModeUiAction::ImageUndo => self.ui_image_undo()?,
            ModeUiAction::ImageRedo => self.ui_image_redo()?,
            ModeUiAction::ImageAdjustRadius(delta) => self.ui_image_adjust_radius(delta),
            ModeUiAction::ImageToggleEraser => self.ui_image_toggle_eraser(),
            ModeUiAction::ImageCommitAssetDb => self.ui_image_commit_asset_db()?,
            ModeUiAction::ImageExportPng => self.ui_image_export_png()?,
            ModeUiAction::ImageToggleGamePreview => self.ui_image_toggle_game_preview(),
            ModeUiAction::ImageApplyToHero3d => self.ui_image_apply_to_hero3d()?,
            ModeUiAction::ImageApplyProcGraph => {
                let _ = self.apply_procedural_nodegraph_to_canvas()?;
            }
            ModeUiAction::ImageCycleProcSolid => {
                let _ = self.cycle_procedural_nodegraph_solid()?;
            }
            ModeUiAction::ImageProcUndo => {
                let _ = self.undo_procedural_nodegraph()?;
            }
            ModeUiAction::ImageProcRedo => {
                let _ = self.redo_procedural_nodegraph()?;
            }
            ModeUiAction::ImageToggleLayerMode => self.ui_image_toggle_layer_mode()?,
            ModeUiAction::ImageLayerAdd => self.ui_image_layer_add()?,
            ModeUiAction::ImageLayerPrev => self.ui_image_layer_prev()?,
            ModeUiAction::ImageLayerNext => self.ui_image_layer_next()?,
            ModeUiAction::ImageLayerSelect(index) => self.ui_image_layer_select(index)?,
            ModeUiAction::ImageLayerToggleVisible => self.ui_image_layer_toggle_visible()?,
            ModeUiAction::ImageCyclePbrChannel => self.ui_image_cycle_pbr_channel(),
            ModeUiAction::ImageSetPbrChannel(channel) => self.ui_image_set_pbr_channel(channel),
            ModeUiAction::ImageSyncToHabit => self.ui_image_sync_to_habit()?,
            ModeUiAction::DevScanWorkspace => {
                let _ = self.scan_dev_workspace()?;
            }
            ModeUiAction::DevBuildDebug
            | ModeUiAction::DevDiff
            | ModeUiAction::DevBookmark
            | ModeUiAction::DevReopen
            | ModeUiAction::DevGoToDefinition
            | ModeUiAction::DevSafeRename => self.dev_session_action(action)?,
            ModeUiAction::DevPrevCrate => {
                if let Some((forge_root, _)) = resolve_forge_and_repo_roots() {
                    let dev = &mut self.workspace.interactive.dev;
                    if !dev.crates.is_empty() {
                        let next = if dev.selected_crate_idx == 0 {
                            dev.crates.len() - 1
                        } else {
                            dev.selected_crate_idx - 1
                        };
                        dev.select_crate(next, &forge_root);
                    }
                }
            }
            ModeUiAction::DevNextCrate => {
                if let Some((forge_root, _)) = resolve_forge_and_repo_roots() {
                    let dev = &mut self.workspace.interactive.dev;
                    if !dev.crates.is_empty() {
                        let next = (dev.selected_crate_idx + 1) % dev.crates.len();
                        dev.select_crate(next, &forge_root);
                    }
                }
            }
            ModeUiAction::DevPrevFile => {
                if let Some((forge_root, _)) = resolve_forge_and_repo_roots() {
                    let dev = &mut self.workspace.interactive.dev;
                    if !dev.files.is_empty() {
                        let next = if dev.selected_file_idx == 0 {
                            dev.files.len() - 1
                        } else {
                            dev.selected_file_idx - 1
                        };
                        dev.select_file(next, &forge_root);
                    }
                }
            }
            ModeUiAction::DevNextFile => {
                if let Some((forge_root, _)) = resolve_forge_and_repo_roots() {
                    let dev = &mut self.workspace.interactive.dev;
                    if !dev.files.is_empty() {
                        let next = (dev.selected_file_idx + 1) % dev.files.len();
                        dev.select_file(next, &forge_root);
                    }
                }
            }
            ModeUiAction::DevJumpNextSymbol => {
                if let Some((line_idx, sym)) = self.workspace.interactive.dev.jump_next_symbol() {
                    self.mode_status = format!("sym: {sym} L{}", line_idx + 1);
                } else {
                    self.mode_status = "no rust symbol in file".to_string();
                }
            }
            ModeUiAction::DevJumpError => {
                let Some((forge_root, _)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate projects/forge root for error jump".to_string());
                };
                match self
                    .workspace
                    .interactive
                    .dev
                    .jump_to_first_error(&forge_root)
                {
                    Ok((path, line, col)) => {
                        self.mode_status = format!("jump {path}:{line}:{col}");
                    }
                    Err(msg) => {
                        self.mode_status = msg;
                    }
                }
            }
            ModeUiAction::DevRunCheck => {
                let Some((_, repo_root)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate repository root for check".to_string());
                };
                if self.workspace.interactive.dev.crates.is_empty() {
                    let _ = self.scan_dev_workspace()?;
                }
                self.start_dev_cargo(repo_root, dev_jobs::DevCargoKind::Check)?;
            }
            ModeUiAction::DevRunTest => {
                let Some((_, repo_root)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate repository root for test".to_string());
                };
                if self.workspace.interactive.dev.crates.is_empty() {
                    let _ = self.scan_dev_workspace()?;
                }
                self.start_dev_cargo(repo_root, dev_jobs::DevCargoKind::Test)?;
            }
            ModeUiAction::DevRunClippy => {
                let Some((_, repo_root)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate repository root for clippy".to_string());
                };
                if self.workspace.interactive.dev.crates.is_empty() {
                    let _ = self.scan_dev_workspace()?;
                }
                self.start_dev_cargo(repo_root, dev_jobs::DevCargoKind::Clippy)?;
            }
            ModeUiAction::DevDeadCode => {
                let Some((_, repo_root)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate repository root for dead code".to_string());
                };
                // Reported lines come from disk, so the editor must match it.
                self.workspace.interactive.dev.require_clean_buffers()?;
                if self.workspace.interactive.dev.crates.is_empty() {
                    let _ = self.scan_dev_workspace()?;
                }
                self.start_dev_cargo(repo_root, dev_jobs::DevCargoKind::DeadCode)?;
            }
            ModeUiAction::DevToggleEdit => {
                self.workspace.interactive.dev.toggle_editing();
                self.mode_status = if self.workspace.interactive.dev.editing {
                    "dev: editing (Ctrl+S save)".to_string()
                } else {
                    "dev: read-only".to_string()
                };
            }
            ModeUiAction::DevToggleLog => {
                self.workspace.interactive.dev.toggle_output_view();
                self.mode_status = if self.workspace.interactive.dev.show_output {
                    "dev: build/test log".to_string()
                } else {
                    "dev: source editor".to_string()
                };
            }
            ModeUiAction::DevCursorUp => {
                self.workspace.interactive.dev.move_cursor(-1);
            }
            ModeUiAction::DevCursorDown => {
                self.workspace.interactive.dev.move_cursor(1);
            }
            ModeUiAction::DevSaveFile => {
                let Some((forge_root, _)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate projects/forge root for save".to_string());
                };
                let saved = self
                    .workspace
                    .interactive
                    .dev
                    .save_current_file(&forge_root)?;
                let name = saved.file_name().and_then(|s| s.to_str()).unwrap_or("file");
                self.mode_status = format!("saved {name}");
            }
            ModeUiAction::AudioOpenMix
            | ModeUiAction::AudioRenderMix
            | ModeUiAction::AudioCloseMix => return self.mix_action(action),
            ModeUiAction::AudioDaw(sub) => self.ui_audio_daw(sub)?,
            ModeUiAction::AudioTogglePlay => self.ui_audio_toggle_play(),
            ModeUiAction::AudioAdjustBpm(delta) => self.ui_audio_adjust_bpm(delta)?,
            ModeUiAction::AudioToggleMute(track) => self.ui_audio_toggle_mute(track)?,
            ModeUiAction::AudioSelectNextTrack => self.ui_audio_select_next_track()?,
            ModeUiAction::AudioAdjustSelectedGain(delta) => {
                self.ui_audio_adjust_selected_gain(delta)?
            }
            ModeUiAction::AudioCycleMasterFx => self.ui_audio_cycle_master_fx()?,
            ModeUiAction::AudioToggleStereo => self.ui_audio_toggle_stereo()?,
            ModeUiAction::AudioToggleStep { track, step } => {
                self.ui_audio_toggle_step(track, step)?
            }
            ModeUiAction::AudioPublishWav => self.ui_audio_publish_wav()?,
            ModeUiAction::MediaOpenCut
            | ModeUiAction::MediaCloseCut
            | ModeUiAction::MediaSelectShot(_)
            | ModeUiAction::MediaAdjustDissolve(_)
            | ModeUiAction::MediaCutUndo
            | ModeUiAction::MediaCutRedo
            | ModeUiAction::MediaSaveCut
            | ModeUiAction::MediaRenderCut => return self.cut_action(action),
            ModeUiAction::MediaTogglePlay => self.ui_media_toggle_play(),
            ModeUiAction::MediaNextClip => self.ui_media_next_clip(),
            ModeUiAction::MediaTrimSelected(delta) => self.ui_media_trim_selected(delta)?,
            ModeUiAction::MediaSplitClip => self.ui_media_split_clip()?,
            ModeUiAction::MediaAdjustGain(delta) => self.ui_media_adjust_gain(delta)?,
            ModeUiAction::MediaScrub(norm) => self.ui_media_scrub(norm),
            ModeUiAction::MediaExportEdl => self.export_media_edl_to_scratch()?,
            ModeUiAction::MediaExportMp4 => self.export_mp4_from_ui()?,
            ModeUiAction::EdaBoard(action) => self.eda_board_action(action)?,
            // A board opened from a file starts a new history.
            ModeUiAction::EdaProject(command) if command.starts_with("eda_route") => {
                self.with_eda_history(|app| app.eda_command(command))?;
            }
            ModeUiAction::EdaProject(command) => {
                self.eda_command(command)?;
            }
            ModeUiAction::EdaToggleLayer => self.ui_eda_toggle_layer()?,
            ModeUiAction::EdaToggleCell { gx, gy } => {
                self.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx, gy })?;
                self.mode_status = format!("trace ({gx},{gy})");
            }
            ModeUiAction::EdaRunDrc => {
                let v =
                    capability_pipeline::execute_real_eda_drc(&mut self.workspace.interactive.eda)?;
                self.mode_status = format!("DRC: {v} violations (eda-pcb)");
            }
            ModeUiAction::EdaClearTraces => {
                self.eda_apply_undoable_edit(EdaEdit::ClearTraces)?;
                self.mode_status = "EDA traces cleared".to_string();
            }
            ModeUiAction::EdaExportGerber => {
                self.eda_command("eda_export")?;
            }
            ModeUiAction::Notebook(command) => self.notebook_action(command)?,
            ModeUiAction::Motor(command) => self.ui_motor(command)?,
            ModeUiAction::SimSuite(action) => self.ui_sim_suite(action)?,
            ModeUiAction::SimCyclePreset => self.ui_sim_cycle_preset()?,
            ModeUiAction::SimToggleFootprint => self.ui_sim_toggle_footprint()?,
            ModeUiAction::SimCheckMesh => self.solve_beam_from_ui(true)?,
            ModeUiAction::SimAdjustLoad(delta) => self.ui_sim_adjust_load(delta)?,
            ModeUiAction::SimAdjustStiffness(delta) => self.ui_sim_adjust_stiffness(delta)?,
            ModeUiAction::SimSolveAndPublish => self.solve_beam_from_ui(false)?,
        }
        Ok(())
    }

    // A failed save must not unwind the window loop and strand other drafts.
    // Keep the programmatic action fallible for scripts and callers.
    pub(crate) fn dispatch_ui_action(&mut self, action: ModeUiAction) -> Result<(), String> {
        if let Some(result) = self.shell_ui_action(action) {
            if let Err(message) = result {
                let what = match action {
                    ModeUiAction::RunOnDocument => "Document run failed",
                    ModeUiAction::RequestPath(_) | ModeUiAction::RequestAuthoringPath(_) => {
                        "File request failed"
                    }
                    ModeUiAction::Viewport(_) => "Viewport failed",
                    _ => "Jobs panel failed",
                };
                self.show_ui_error(what, &message);
            }
            return Ok(());
        }
        // A window action starts a review. Explicit programmatic callers
        // keep the direct execution API.
        let result = if action == ModeUiAction::DevSafeRename {
            self.begin_dev_rename()
        } else {
            self.execute_mode_ui_action(action)
        };
        match result {
            Err(message)
                if self.graph_draft.is_some()
                    && matches!(
                        action,
                        ModeUiAction::ImageApplyProcGraph
                            | ModeUiAction::ImageCycleProcSolid
                            | ModeUiAction::ImageProcUndo
                            | ModeUiAction::ImageProcRedo
                    ) =>
            {
                self.mode_status = message;
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::Habit(_)) => {
                self.mode_status = format!("Level error: {message}");
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::Notebook(_)) => {
                self.mode_status = format!("Notebook error: {message}");
                Ok(())
            }
            Err(message) if self.showing_cut() || action == ModeUiAction::MediaOpenCut => {
                self.mode_status = format!("Cut error: {message}");
                Ok(())
            }
            Err(message) if self.showing_mix() || action == ModeUiAction::AudioOpenMix => {
                self.mode_status = format!("Mix error: {message}");
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::AudioDaw(_)) => {
                self.mode_status = format!("DAW error: {message}");
                Ok(())
            }
            Err(message) if self.showing_eda() => {
                self.mode_status = format!("Board error: {message}");
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::CadPart(_)) => {
                self.mode_status = format!("Part error: {message}");
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::Motor(_)) => {
                self.mode_status = format!("Motor error: {message}");
                Ok(())
            }
            Err(message)
                if matches!(
                    action,
                    ModeUiAction::ModelCommand(_)
                        | ModeUiAction::StudyCommand(_)
                        | ModeUiAction::DccStageScrubNext
                        | ModeUiAction::DccStageToggleFootIk
                        | ModeUiAction::DccStageInspectUsd
                        | ModeUiAction::DccStageRenderLookdev
                ) =>
            {
                self.mode_status = message;
                Ok(())
            }
            // The same words as when the background job fails.
            Err(message) if let Some(background) = background_action_for(action) => {
                self.show_ui_error(&format!("{} failed", background.label()), &message);
                Ok(())
            }
            Err(message) if action == ModeUiAction::DevSaveFile => {
                self.mode_status = format!("Save failed: {message}");
                self.workspace.interactive.dev.save_error = Some(self.mode_status.clone());
                Ok(())
            }
            Err(message) if self.active_studio == StudioId::DevSelfHost => {
                self.mode_status = format!("Dev error: {message}");
                Ok(())
            }
            result => result,
        }
    }

    pub fn click_mode_ui(&mut self, x: i32, y: i32) -> Result<bool, String> {
        if self.dev_rename_event(crate::win32_host::HostEvent::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        }) {
            return Ok(true);
        }
        if self.material_click(x, y) {
            return Ok(true);
        }
        if self.active_studio == StudioId::DevSelfHost && self.debug.is_some() {
            self.click_debug_panel(x, y);
            return Ok(true);
        }
        let action = if self.showing_habit() {
            self.habit
                .as_deref()
                .and_then(|editor| habit_editor::hit(editor, x, y))
                .map(ModeUiAction::Habit)
        } else if self.showing_game() && habit_editor::ENTRY.contains(x, y) {
            Some(ModeUiAction::Habit(habit_editor::Action::Enter))
        } else if self.showing_notebook() {
            sim_notebook::hit(x, y).map(ModeUiAction::Notebook)
        } else if self.showing_cut() {
            media_cut::hit(x, y)
        } else if self.showing_mix() {
            audio_mix::AudioMix::hit(x, y)
        } else if self.showing_daw_workspace() {
            daw_workspace::hit(x, y).map(ModeUiAction::AudioDaw)
        } else if self.showing_study() {
            study_panel::StudyPanel::hit(x, y).map(ModeUiAction::StudyCommand)
        } else if self.showing_sim_suite() {
            sim_suite_panel::hit(x, y).map(ModeUiAction::SimSuite)
        } else if self.showing_motor() {
            // The FILES button above the diagram stays in reach.
            motor_panel::hit(x, y).map(ModeUiAction::Motor).or_else(|| {
                hit_test_document_button(self.mode_ui_frame(), self.active_studio, x, y)
            })
        } else {
            hit_test_mode_ui_in(self.mode_ui_frame(), self.active_studio, x, y, false).filter(
                |act| {
                    !((self.showing_game() || !self.workspace.interactive.image_doc_active())
                        && matches!(
                            act,
                            ModeUiAction::ImageLayerAdd
                                | ModeUiAction::ImageLayerPrev
                                | ModeUiAction::ImageLayerNext
                                | ModeUiAction::ImageLayerToggleVisible
                                | ModeUiAction::ImageCyclePbrChannel
                                | ModeUiAction::ImageSyncToHabit
                        ))
                },
            )
        };
        if let Some(action) = action {
            self.dispatch_ui_action(action)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

/// The background job that a button starts.
const fn background_action_for(action: ModeUiAction) -> Option<BackgroundAction> {
    Some(match action {
        ModeUiAction::MediaExportMp4 => BackgroundAction::ExportMp4,
        ModeUiAction::GeoPackageGame => BackgroundAction::PackageGame,
        ModeUiAction::SimSolveAndPublish | ModeUiAction::SimCheckMesh => BackgroundAction::SolveFem,
        _ => return None,
    })
}

/// `text` as one quoted script argument. `None` if no quoting reads back as
/// `text`.
fn quote_argument(text: &str) -> Option<String> {
    ['\'', '"'].into_iter().find_map(|quote| {
        let line = format!("{quote}{text}{quote}");
        let read = script_lexer::tokenize(&line).ok()?;
        (read == [text]).then_some(line)
    })
}

/// `prefix1`, `prefix2` and so on, whichever is not taken yet.
fn unused_name(prefix: &str, taken: impl Fn(&str) -> bool) -> String {
    (1..)
        .map(|n| format!("{prefix}{n}"))
        .find(|name| !taken(name))
        .expect("names never run out")
}
