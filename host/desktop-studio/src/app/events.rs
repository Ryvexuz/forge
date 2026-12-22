//! Window host events: keyboard, pointer, pen and tab input routed to the active
//! studio.

use editor_shell::viewport_state::ViewportQualityMode;
use live_link::level::LevelEntityKind;

use crate::modes_ui::{ModeUiAction, hit_test_mode_ui_in, resolve_scratch_file};
use crate::studio_shell::StudioId;
use crate::viewport::{VIEWPORT_RECT, hit_test_tab, point_in_viewport};
use crate::win32_host::HostEvent;
use crate::{
    DesktopStudioApp, PlacementTool, VisBufferSceneSource, ZOOM_MAX, ZOOM_MIN, modes_ui,
    motor_panel, shell_context,
};

impl DesktopStudioApp {
    pub fn record_input_latency_ms(&mut self, ms: f32) {
        if ms.is_finite() && ms >= 0.0 {
            self.last_input_latency_ms = ms;
            self.max_input_latency_ms = self.max_input_latency_ms.max(ms);
            self.input_latency_samples += 1;
        }
    }

    pub fn handle_click(&mut self, x: i32, y: i32) -> Option<StudioId> {
        if (self.showing_cut()
            || self.showing_notebook()
            || self.showing_habit()
            || self.showing_material()
            || self.showing_sim_suite()
            || self.showing_daw_workspace())
            && y >= 52
        {
            return None; // These panels cover the bottom view shortcuts.
        }
        if let Some(mode) = shell_context::view_at(self.framebuffer.layout(), x, y) {
            self.select_view(mode);
            return Some(self.active_studio);
        }
        let hit = hit_test_tab(x, y)?;
        self.select_studio(hit);
        Some(hit)
    }

    /// Processes a single window host event. Returns `Ok(false)` when close is requested.
    pub(crate) fn dispatch_host_event(&mut self, ev: HostEvent) -> Result<bool, String> {
        if let Some(keep_running) = self.project_event(ev)? {
            return Ok(keep_running);
        }
        if self.showing_material() && self.material_event(ev) {
            return Ok(true);
        }
        if self.showing_habit() && self.habit_event(ev)? {
            return Ok(true);
        }
        if self.showing_notebook() && self.notebook_event(ev)? {
            return Ok(true);
        }
        if self.showing_cut() || self.showing_mix() || self.showing_daw_workspace() {
            match ev {
                HostEvent::SelectStudio(_)
                | HostEvent::FunctionKey(_)
                | HostEvent::Click { .. }
                | HostEvent::Close => {}
                HostEvent::ViewportPointerDown {
                    x,
                    y,
                    right_button: false,
                    ..
                } => {
                    self.click_mode_ui(x, y)?;
                    return Ok(true);
                }
                HostEvent::Undo | HostEvent::Redo if self.showing_cut() => {
                    self.dispatch_ui_action(if ev == HostEvent::Undo {
                        ModeUiAction::MediaCutUndo
                    } else {
                        ModeUiAction::MediaCutRedo
                    })?;
                    return Ok(true);
                }
                // The DAW v2 workspace has no mix to render here.
                HostEvent::SaveLevel if self.showing_cut() || self.showing_mix() => {
                    self.dispatch_ui_action(if self.showing_cut() {
                        ModeUiAction::MediaSaveCut
                    } else {
                        ModeUiAction::AudioRenderMix
                    })?;
                    return Ok(true);
                }
                _ => return Ok(true),
            }
        }
        if self.showing_eda() {
            let action = match ev {
                HostEvent::SelectStudio(_)
                | HostEvent::FunctionKey(_)
                | HostEvent::Click { .. }
                | HostEvent::Close => None,
                HostEvent::ViewportPointerDown {
                    x,
                    y,
                    right_button: false,
                    ..
                } => {
                    self.click_mode_ui(x, y)?;
                    return Ok(true);
                }
                HostEvent::SaveLevel => Some(ModeUiAction::EdaProject("eda_save")),
                HostEvent::LoadLevel => Some(ModeUiAction::EdaProject("eda_open")),
                HostEvent::RunPreset => Some(ModeUiAction::EdaRunDrc),
                _ => return Ok(true),
            };
            if let Some(action) = action {
                self.dispatch_ui_action(action)?;
                return Ok(true);
            }
        }
        if self.showing_study() {
            // Do not forward gestures, saves or hotkeys to the hidden terrain.
            let command = match ev {
                HostEvent::SelectStudio(_)
                | HostEvent::FunctionKey(_)
                | HostEvent::Click { .. }
                | HostEvent::Close => None,
                HostEvent::ViewportPointerDown {
                    x,
                    y,
                    right_button: false,
                    ..
                } => {
                    self.click_mode_ui(x, y)?;
                    return Ok(true);
                }
                HostEvent::SaveLevel => Some("study_save"),
                HostEvent::LoadLevel => Some("study_open"),
                HostEvent::TogglePause | HostEvent::TogglePlaytest => Some("study_play"),
                HostEvent::RunPreset => Some("study_step 1"),
                HostEvent::PackagePortableGame | HostEvent::ExportAndPlayLevel => {
                    self.mode_status = "Use Quick Save for a study project".into();
                    return Ok(true);
                }
                _ => return Ok(true),
            };
            if let Some(command) = command {
                self.dispatch_ui_action(ModeUiAction::StudyCommand(command))?;
                return Ok(true);
            }
        }
        match ev {
            HostEvent::Pen(_) | HostEvent::PointerCancel => unreachable!("routed by pen_input"),
            HostEvent::Close => return Ok(false),
            HostEvent::ViewportPointerDrag { .. }
            | HostEvent::ViewportPointerDown {
                right_button: true, ..
            }
            | HostEvent::DevSaveFile
            | HostEvent::DevJumpError
                if self.active_studio == StudioId::DevSelfHost && self.debug.is_some() =>
            {
                return Ok(true);
            }
            HostEvent::PackagePortableGame if self.model_visible => {
                self.mode_status = "Hide model before packaging the level".into();
            }
            HostEvent::ToggleAdaptive
            | HostEvent::TogglePathTraced
            | HostEvent::ToggleSculptMode
            | HostEvent::DeleteSelected
            | HostEvent::CyclePlacementTool
            | HostEvent::TransformSelected { .. }
            | HostEvent::TogglePlaytest
            | HostEvent::ExportAndPlayLevel
                if self.model_visible =>
            {
                self.mode_status = "Use Terrain to leave model preview".into();
            }
            // The runner must not forward clicks to hidden sculpt and placement tools.
            HostEvent::ViewportPointerDown { x, y, .. }
            | HostEvent::ViewportPointerDrag { x, y, .. }
                if self.showing_game() && point_in_viewport(x, y) =>
            {
                return Ok(true);
            }
            HostEvent::OrbitDelta { .. }
            | HostEvent::PanDelta { .. }
            | HostEvent::ZoomFactor(_)
                if self.showing_game() =>
            {
                return Ok(true);
            }
            HostEvent::FunctionKey(n) => self.function_key(n),
            HostEvent::SelectStudio(studio) => {
                self.select_studio(studio);
            }
            HostEvent::Click { x, y } => {
                let _ = self.handle_click(x, y);
            }
            HostEvent::ViewportPointerDown {
                x,
                y,
                right_button,
                shift,
            } => {
                self.drag_entity_undo_pushed = false;
                if !right_button && self.click_mode_ui(x, y)? {
                    self.pointer.painting = self.active_studio == StudioId::ImageTexture
                        && self
                            .mode_ui_frame()
                            .rect(modes_ui::IMG_CANVAS_RECT)
                            .contains(x, y);
                    return Ok(true);
                }
                if !self.model_visible
                    && !self.showing_fem()
                    && self.adaptive_enabled
                    && point_in_viewport(x, y)
                {
                    let (norm_x, norm_y) = viewport_norm_coords(x, y);
                    match self.placement_tool {
                        PlacementTool::PlaceCrystal if !right_button => {
                            let _ =
                                self.place_entity_at_norm(norm_x, norm_y, LevelEntityKind::Crystal);
                        }
                        PlacementTool::PlaceDrone if !right_button => {
                            let _ = self.place_entity_at_norm(
                                norm_x,
                                norm_y,
                                LevelEntityKind::PatrolDrone,
                            );
                        }
                        PlacementTool::PlaceSpawn if !right_button => {
                            let _ = self.place_entity_at_norm(
                                norm_x,
                                norm_y,
                                LevelEntityKind::PlayerSpawn,
                            );
                        }
                        PlacementTool::PlaceProp if !right_button => {
                            let _ =
                                self.place_entity_at_norm(norm_x, norm_y, LevelEntityKind::Prop);
                        }
                        PlacementTool::Sculpt => {
                            self.begin_sculpt_stroke();
                            let raise = !right_button && !shift;
                            let _ = self.apply_sculpt_brush(norm_x, norm_y, raise);
                        }
                        PlacementTool::Orbit
                            if !self.sculpt_mode && !right_button && self.playtest.is_none() =>
                        {
                            if self.viewport_inspector.quality_mode
                                == ViewportQualityMode::PathTraced
                            {
                                let _ = self.pick_viewport_object_at_norm(norm_x, norm_y)?;
                            } else {
                                let _ = self.select_entity_at_norm(norm_x, norm_y);
                            }
                        }
                        _ if self.sculpt_mode => {
                            self.begin_sculpt_stroke();
                            let raise = !right_button && !shift;
                            let _ = self.apply_sculpt_brush(norm_x, norm_y, raise);
                        }
                        _ => {}
                    }
                }
            }
            HostEvent::ViewportPointerUp => {
                self.end_sculpt_stroke();
                self.drag_entity_undo_pushed = false;
            }
            HostEvent::Undo => match self.active_studio {
                StudioId::Dcc if self.model_visible => {
                    self.dispatch_ui_action(ModeUiAction::ModelCommand("model_undo"))?
                }
                StudioId::ImageTexture => self.execute_mode_ui_action(ModeUiAction::ImageUndo)?,
                StudioId::DevSelfHost => {
                    if self.workspace.interactive.dev.undo_edit() {
                        self.mode_status = "dev edit undo".into();
                    }
                }
                StudioId::Media => {
                    if self.media_timeline_undo()? {
                        self.mode_status =
                            format!("timeline undo ({})", self.media_history.depth());
                    }
                }
                _ => {
                    let _ = self.undo();
                }
            },
            HostEvent::Redo => match self.active_studio {
                StudioId::Dcc if self.model_visible => {
                    self.dispatch_ui_action(ModeUiAction::ModelCommand("model_redo"))?
                }
                StudioId::ImageTexture => self.execute_mode_ui_action(ModeUiAction::ImageRedo)?,
                StudioId::DevSelfHost => {
                    if self.workspace.interactive.dev.redo_edit() {
                        self.mode_status = "dev edit redo".into();
                    }
                }
                StudioId::Media => {
                    if self.media_timeline_redo()? {
                        self.mode_status =
                            format!("timeline redo ({})", self.media_history.depth());
                    }
                }
                _ => {
                    let _ = self.redo();
                }
            },
            HostEvent::DeleteSelected => {
                let _ = self.delete_selected_entity();
            }
            HostEvent::SaveLevel => {
                let out_path = resolve_scratch_file("studio-level.bslevel");
                let _ = self.export_level_to_path(&out_path)?;
                self.last_level_status = format!("saved {}", out_path.display());
            }
            HostEvent::LoadLevel => {
                let out_path = resolve_scratch_file("studio-level.bslevel");
                if out_path.is_file() {
                    let _ = self.load_level_from_path(&out_path)?;
                }
            }
            HostEvent::TogglePlaytest => {
                let _ = self.toggle_playtest();
            }
            HostEvent::PlaytestMove { forward, right } => {
                let _ = self.step_playtest(forward, right, 0.16);
            }
            HostEvent::ViewportPointerDrag {
                x,
                y,
                dx,
                dy,
                right_button,
                shift,
            } => {
                if self.pointer.painting
                    && !self
                        .mode_ui_frame()
                        .rect(modes_ui::IMG_CANVAS_RECT)
                        .contains(x, y)
                {
                    return Ok(true);
                }
                if !right_button
                    && let Some(action) =
                        hit_test_mode_ui_in(self.mode_ui_frame(), self.active_studio, x, y, true)
                {
                    if matches!(action, ModeUiAction::ImagePaintDrag { .. })
                        && !self.pointer.painting
                    {
                        return Ok(true);
                    }
                    self.dispatch_ui_action(action)?;
                    return Ok(true);
                }
                if (self.sculpt_mode || self.placement_tool == PlacementTool::Sculpt)
                    && !right_button
                    && self.adaptive_enabled
                    && !self.showing_fem()
                {
                    if point_in_viewport(x, y) {
                        let (norm_x, norm_y) = viewport_norm_coords(x, y);
                        let _ = self.apply_sculpt_brush(norm_x, norm_y, !shift);
                    }
                } else if shift
                    && !self.model_visible
                    && !right_button
                    && self.placement_tool == PlacementTool::Orbit
                    && !self.sculpt_mode
                    && self.playtest.is_none()
                    && self.selected_entity_id.is_some()
                    && self.adaptive_enabled
                    && !self.showing_fem()
                {
                    if point_in_viewport(x, y) {
                        let (norm_x, norm_y) = viewport_norm_coords(x, y);
                        let push_undo = !self.drag_entity_undo_pushed;
                        if self.move_selected_entity_to_norm(norm_x, norm_y, push_undo) {
                            self.drag_entity_undo_pushed = true;
                        }
                    }
                } else if dx != 0 || dy != 0 {
                    self.orbit_yaw += dx as f32 * 0.008;
                    self.orbit_pitch = (self.orbit_pitch + dy as f32 * 0.008).clamp(-1.25, 1.25);
                    self.viewport_inspector
                        .camera
                        .orbit_immediate(dx as f32 * 0.008, dy as f32 * 0.008);
                    if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
                        self.viewport_inspector.mark_camera_moved();
                    }
                }
            }
            HostEvent::OrbitDelta { dyaw, dpitch } => {
                self.orbit_yaw += dyaw;
                self.orbit_pitch = (self.orbit_pitch + dpitch).clamp(-1.25, 1.25);
                self.viewport_inspector.camera.orbit_immediate(dyaw, dpitch);
                if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
                    self.viewport_inspector.mark_camera_moved();
                }
            }
            HostEvent::PanDelta { dx, dy } => {
                self.pan_viewport(dx, dy);
            }
            HostEvent::ZoomFactor(factor) => {
                if factor.is_finite() && factor > 0.0 {
                    self.camera_zoom = (self.camera_zoom * factor).clamp(ZOOM_MIN, ZOOM_MAX);
                    self.viewport_inspector.camera.zoom_immediate(factor);
                    if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
                        self.viewport_inspector.mark_camera_moved();
                    }
                }
            }
            HostEvent::ResetViewportCamera => {
                self.camera_pan_offset = [0.0, 0.0, 0.0];
                self.viewport_inspector.camera = Default::default();
                if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
                    self.viewport_inspector.mark_camera_moved();
                }
            }
            HostEvent::TogglePathTraced => {
                let next = self.viewport_inspector.quality_mode.next();
                self.set_viewport_quality_mode(next)?;
            }
            HostEvent::CycleViewportAov => {
                let next = self.viewport_inspector.aov_mode.next();
                self.set_viewport_aov_mode(next);
            }
            HostEvent::CycleGizmoMode => {
                let next = self.viewport_inspector.gizmo_mode.next();
                self.set_gizmo_mode(next);
            }
            HostEvent::AdjustExposureEv(delta) => {
                let ev = self.viewport_inspector.lighting.exposure_ev + delta;
                self.set_viewport_lighting(None, Some(ev), None);
            }
            HostEvent::AdjustLightingIntensity(delta) => {
                let int = self.viewport_inspector.lighting.light_intensity + delta;
                self.set_viewport_lighting(Some(int), None, None);
            }
            HostEvent::TransformSelected { dpos, drot, dscale } => {
                let _ = self.transform_selected_object(dpos, drot, dscale)?;
            }
            HostEvent::ToggleAdaptive => {
                self.adaptive_enabled = !self.adaptive_enabled;
            }
            HostEvent::CycleAdaptiveViz => {
                self.adaptive_viz = self.adaptive_viz.next();
            }
            HostEvent::ToggleSculptMode => {
                self.sculpt_mode = !self.sculpt_mode;
                self.placement_tool = if self.sculpt_mode {
                    if self.vis_scene_source == VisBufferSceneSource::ImportedMesh {
                        self.restore_terrain_to_visbuffer();
                    }
                    PlacementTool::Sculpt
                } else {
                    PlacementTool::Orbit
                };
            }
            HostEvent::CyclePlacementTool => {
                self.placement_tool = self.placement_tool.next();
                self.sculpt_mode = self.placement_tool == PlacementTool::Sculpt;
                if self.sculpt_mode && self.vis_scene_source == VisBufferSceneSource::ImportedMesh {
                    self.restore_terrain_to_visbuffer();
                }
            }
            HostEvent::ExportAndPlayLevel => {
                let _ = self.export_and_launch_level()?;
            }
            HostEvent::ToggleGpuVisBuffer => {
                if self.gpu_vis.is_some() {
                    self.use_gpu_visbuffer = !self.use_gpu_visbuffer;
                } else {
                    self.use_gpu_visbuffer = false;
                }
            }
            HostEvent::AdjustBrushRadius(delta) => {
                self.adjust_brush_radius(delta);
            }
            HostEvent::AdjustBrushStrength(delta) => {
                self.adjust_brush_strength(delta);
            }
            HostEvent::RunPreset if self.showing_motor() => {
                self.dispatch_ui_action(ModeUiAction::Motor(motor_panel::MotorAction::Run))?;
            }
            HostEvent::RunPreset => {
                let _ = self.run_active_preset()?;
            }
            HostEvent::TogglePause => {
                self.paused = !self.paused;
            }
            HostEvent::TextChar(ch) => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.insert_char(ch);
                }
            }
            HostEvent::TextBackspace => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.backspace();
                }
            }
            HostEvent::TextEnter => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.insert_newline();
                }
            }
            HostEvent::TextEscape => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.toggle_editing();
                    self.mode_status = "dev: read-only".to_string();
                }
            }
            HostEvent::TextCursorMove(delta) => {
                if self.active_studio == StudioId::DevSelfHost {
                    self.workspace.interactive.dev.move_cursor(delta);
                }
            }
            HostEvent::TextColMove(delta) => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.move_col(delta);
                }
            }
            HostEvent::TextHome => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.cursor_home();
                }
            }
            HostEvent::TextEnd => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.cursor_end();
                }
            }
            HostEvent::DevFindNext => {
                if self.active_studio == StudioId::DevSelfHost {
                    let q = if self.workspace.interactive.dev.search_query.is_empty() {
                        "fn ".to_string()
                    } else {
                        self.workspace.interactive.dev.search_query.clone()
                    };
                    if let Some(ln) = self.workspace.interactive.dev.find_next(&q) {
                        self.mode_status = format!("match '{q}' line {}", ln + 1);
                    } else {
                        self.mode_status = format!("no match for '{q}'");
                    }
                }
            }
            HostEvent::DevSaveFile => {
                if self.active_studio == StudioId::DevSelfHost {
                    self.dispatch_ui_action(ModeUiAction::DevSaveFile)?;
                }
            }
            HostEvent::DevJumpError => {
                if self.active_studio == StudioId::DevSelfHost {
                    self.execute_mode_ui_action(ModeUiAction::DevJumpError)?;
                }
            }
            HostEvent::ToggleHeroAnim => {
                self.hero_anim_playing = !self.hero_anim_playing;
                if self.hero_anim_playing && !self.hero_mesh_active {
                    let _ = self.load_hero_mesh_to_visbuffer()?;
                }
                self.mode_status = if self.hero_anim_playing {
                    "hero anim playing".to_string()
                } else {
                    "hero anim paused".to_string()
                };
            }
            HostEvent::CycleSunAngle => {
                self.cycle_sun_angle();
            }
            HostEvent::CycleBiome => {
                let _ = self.cycle_biome();
            }
            HostEvent::QuickSaveSession => self.quick_save(),
            HostEvent::QuickLoadSession if self.graph_draft.is_some() => {
                self.mode_status = "Assign or discard the graph draft first".into();
            }
            HostEvent::QuickLoadSession => self.quick_load()?,
            // Handled by `project_event` before any studio sees them.
            HostEvent::SaveProject
            | HostEvent::SaveProjectAs
            | HostEvent::OpenProject
            | HostEvent::NewProject => {}
            HostEvent::PackagePortableGame => {
                let summary = self
                    .export_portable_game_package(&resolve_scratch_file("studio_game_pkg"), None)?;
                self.mode_status = summary;
            }
            HostEvent::PenPressure {
                pressure,
                tilt_x: _,
                tilt_y: _,
                is_pen,
            } => {
                if pressure.is_finite() {
                    self.pen_pressure = pressure.clamp(0.05, 1.0);
                }
                self.pen_active = is_pen;
            }
        }
        Ok(true)
    }
}

fn viewport_norm_coords(x: i32, y: i32) -> (f32, f32) {
    let nx = ((x - VIEWPORT_RECT.0) as f32 + 0.5) / VIEWPORT_RECT.2 as f32;
    let ny = ((y - VIEWPORT_RECT.1) as f32 + 0.5) / VIEWPORT_RECT.3 as f32;
    (nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0))
}
