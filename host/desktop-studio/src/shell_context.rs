//! Live shell routing. The nine Studio presets stay addressable while the
//! Image and Media panels also host Engine and Edit on the current document.
use crate::{
    DesktopStudioApp,
    game_preview::GamePreview,
    modes_ui::{ModeUiFrame, UiRect},
    studio_shell::{MediaStudioState, StudioId, StudioMode, StudioTheme},
    win32_host::HostEvent,
};
use timeline::{
    edit::Edit,
    time::{TICKS_PER_SECOND, Time},
};

/// Footer view buttons at the 1280×720 reference layout (see [`view_hitboxes`]).
pub const VIEWS: [(StudioMode, &str, &str, UiRect); 4] = [
    (
        StudioMode::Model,
        "MODEL",
        "switch_model",
        UiRect::new(860, 679, 72, 24),
    ),
    (
        StudioMode::Paint,
        "PAINT",
        "switch_paint",
        UiRect::new(938, 679, 72, 24),
    ),
    (
        StudioMode::Engine,
        "ENGINE",
        "switch_engine",
        UiRect::new(1016, 679, 72, 24),
    ),
    (
        StudioMode::Edit,
        "EDIT",
        "switch_edit",
        UiRect::new(1094, 679, 72, 24),
    ),
];

/// Bottom legend (`StudioDockLayout::bottom_legend`) at the 1280×720 reference layout.
pub const REFERENCE_LEGEND: UiRect = UiRect::new(0, 672, 1280, 48);

/// The MODEL / PAINT / ENGINE / EDIT footer buttons placed in `layout`'s bottom legend.
///
/// The row keeps its reference spacing from the legend's right edge and top, so it is
/// identical to [`VIEWS`] at 1280×720 and follows the legend when the window or splits change.
pub fn view_hitboxes(
    layout: &crate::ui_compositor::StudioDockLayout,
) -> [(StudioMode, &'static str, &'static str, UiRect); 4] {
    let legend = layout.bottom_legend;
    let right = REFERENCE_LEGEND.x + REFERENCE_LEGEND.w;
    VIEWS.map(|(mode, label, action, r)| {
        let x = legend.x + legend.w - (right - r.x);
        let y = legend.y + (r.y - REFERENCE_LEGEND.y);
        let h = r.h.min(legend.y + legend.h - y);
        (mode, label, action, UiRect::new(x, y, r.w, h))
    })
}

/// The view whose footer button contains `(x, y)` in `layout`.
pub fn view_at(
    layout: &crate::ui_compositor::StudioDockLayout,
    x: i32,
    y: i32,
) -> Option<StudioMode> {
    view_hitboxes(layout)
        .into_iter()
        .find(|(.., rect)| rect.contains(x, y))
        .map(|(mode, ..)| mode)
}

/// The view a function key selects under `keymap` (F1–F4 by default), resolved through the same
/// action names as the footer buttons.
pub fn view_for_function_key(keymap: &crate::studio_shell::Keymap, n: u8) -> Option<StudioMode> {
    let binding = keymap.resolve(&format!("F{n}")).ok()??;
    VIEWS
        .iter()
        .find(|(_, _, action, _)| *action == binding)
        .map(|&(mode, ..)| mode)
}

/// Maps a shortcut action identifier (e.g. `"switch_edit"`) to its target [`StudioMode`].
pub fn mode_for_shortcut_action(action: &str) -> Option<StudioMode> {
    match action {
        "switch_model" => Some(StudioMode::Model),
        "switch_paint" => Some(StudioMode::Paint),
        "switch_engine" => Some(StudioMode::Engine),
        "switch_edit" => Some(StudioMode::Edit),
        "switch_cad" => Some(StudioMode::Cad),
        "switch_media" => Some(StudioMode::Media),
        "switch_audio" => Some(StudioMode::Audio),
        "switch_sim" => Some(StudioMode::Sim),
        "switch_dev" => Some(StudioMode::Dev),
        "switch_eda" => Some(StudioMode::Eda),
        "switch_geo" => Some(StudioMode::Geo),
        _ => None,
    }
}

impl DesktopStudioApp {
    /// Resolves `chord` through the active keymap and dispatches the bound studio action.
    ///
    /// Returns `Ok(true)` if `chord` resolved to a known action and executed it,
    /// `Ok(false)` if `chord` is unbound or maps to an unrecognised action, and `Err(...)`
    /// if `chord` cannot be parsed or the dispatched action fails.
    pub fn dispatch_shortcut(&mut self, chord: &str) -> Result<bool, String> {
        self.sync_shell_appearance();
        let Some(action) = self.resolve_shortcut(chord).map_err(|e| e.to_string())? else {
            return Ok(false);
        };
        self.dispatch_shortcut_action(&action)
    }

    /// Dispatches a named shortcut action directly against live studio state.
    pub fn dispatch_shortcut_action(&mut self, action: &str) -> Result<bool, String> {
        if let Some(mode) = mode_for_shortcut_action(action) {
            self.select_view(mode);
            return Ok(true);
        }
        match action {
            "undo" => {
                self.handle_event(HostEvent::Undo)?;
                Ok(true)
            }
            "redo" => {
                self.handle_event(HostEvent::Redo)?;
                Ok(true)
            }
            "save_workspace" | "project_save" => {
                self.handle_event(HostEvent::SaveProject)?;
                Ok(true)
            }
            "project_save_as" => {
                self.handle_event(HostEvent::SaveProjectAs)?;
                Ok(true)
            }
            "project_open" => {
                self.handle_event(HostEvent::OpenProject)?;
                Ok(true)
            }
            "project_new" => {
                self.handle_event(HostEvent::NewProject)?;
                Ok(true)
            }
            "save_level" => {
                self.handle_event(HostEvent::SaveLevel)?;
                Ok(true)
            }
            "load_level" => {
                self.handle_event(HostEvent::LoadLevel)?;
                Ok(true)
            }
            "toggle_pause" => {
                self.handle_event(HostEvent::TogglePause)?;
                Ok(true)
            }
            "run_preset" => {
                self.handle_event(HostEvent::RunPreset)?;
                Ok(true)
            }
            "toggle_sculpt" => {
                self.handle_event(HostEvent::ToggleSculptMode)?;
                Ok(true)
            }
            "toggle_adaptive" => {
                self.handle_event(HostEvent::ToggleAdaptive)?;
                Ok(true)
            }
            "cycle_adaptive_viz" => {
                self.handle_event(HostEvent::CycleAdaptiveViz)?;
                Ok(true)
            }
            "cycle_placement_tool" => {
                self.handle_event(HostEvent::CyclePlacementTool)?;
                Ok(true)
            }
            "toggle_playtest" | "play_in_editor" => {
                self.handle_event(HostEvent::TogglePlaytest)?;
                Ok(true)
            }
            "delete_selected" => {
                self.handle_event(HostEvent::DeleteSelected)?;
                Ok(true)
            }
            "cycle_sun_angle" => {
                self.handle_event(HostEvent::CycleSunAngle)?;
                Ok(true)
            }
            "cycle_biome" => {
                self.handle_event(HostEvent::CycleBiome)?;
                Ok(true)
            }
            "reset_camera" => {
                self.handle_event(HostEvent::ResetViewportCamera)?;
                Ok(true)
            }
            "theme_dark" => {
                self.set_theme(StudioTheme::DarkForge);
                Ok(true)
            }
            "theme_daylight" => {
                self.set_theme(StudioTheme::DaylightCad);
                Ok(true)
            }
            "theme_high_contrast" => {
                self.set_theme(StudioTheme::HighContrast);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub(crate) fn function_key(&mut self, n: u8) {
        if let Err(err) = self.dispatch_shortcut(&format!("F{n}")) {
            self.mode_status = err;
        }
    }

    /// Where the mode-panel hitboxes sit in the current dock layout.
    pub(crate) fn mode_ui_frame(&self) -> ModeUiFrame {
        ModeUiFrame::from_layout(self.framebuffer.layout())
    }

    pub(crate) fn select_view(&mut self, mode: StudioMode) {
        self.workspace.switch_mode(mode);
        self.sync_active_studio_from_workspace_mode();
    }

    pub(crate) fn sync_active_studio_from_workspace_mode(&mut self) {
        self.sync_shell_appearance_from_workspace();
        let mode = self.workspace.active_mode;
        if self.provider_mode(self.active_studio) != mode {
            self.cancel_contact();
        }
        let studio = match mode {
            StudioMode::Engine => {
                let preview = self
                    .game_preview
                    .get_or_insert_with(|| Box::new(GamePreview::new()));
                if !preview.enabled() {
                    self.mode_status.clear();
                    preview.set_enabled(true);
                }
                StudioId::ImageTexture
            }
            StudioMode::Paint => {
                if let Some(preview) = self.game_preview.as_mut()
                    && preview.enabled()
                {
                    self.mode_status.clear();
                    preview.set_enabled(false);
                }
                StudioId::ImageTexture
            }
            StudioMode::Edit => StudioId::Media,
            _ => {
                self.presets
                    .iter()
                    .find(|p| p.default_mode == mode)
                    .expect("registered Studio mode")
                    .id
            }
        };
        if self.active_studio != studio {
            self.active_studio = studio;
            self.mode_status.clear();
            if studio == StudioId::Media {
                self.evaluate_live_timeline();
            }
            if studio == StudioId::DevSelfHost && self.workspace.interactive.dev.crates.is_empty() {
                let was_clean = self.dev_workspace_clean();
                match self.scan_dev_workspace() {
                    Ok(_) => self.rebaseline_dev_workspace_if(was_clean),
                    Err(error) => self.mode_status = error,
                }
            }
            if studio == StudioId::SimAnalysis
                && let Err(error) = crate::capability_pipeline::providers::simulation::preview_solid(
                    &mut self.workspace.interactive.sim,
                )
            {
                self.mode_status = error;
            }
        }
    }

    pub(crate) fn provider_mode(&self, studio: StudioId) -> StudioMode {
        // Startup reaches this before the first frame, and it is the only
        // step there that does, so the saved theme and shortcuts load here.
        self.queue_user_settings_attach();
        match studio {
            StudioId::ImageTexture if self.game_preview().is_some_and(GamePreview::enabled) => {
                StudioMode::Engine
            }
            _ => {
                self.presets
                    .iter()
                    .find(|p| p.id == studio)
                    .expect("valid studio preset")
                    .default_mode
            }
        }
    }

    // Image operations are available alongside the runner. Committing a dab
    // must not unmount Engine or select the hidden Paint provider.
    pub(crate) fn activate_paint_tools(&mut self) {
        if self.workspace.active_mode != StudioMode::Engine {
            self.select_view(StudioMode::Paint);
        }
    }
}

// An EDL edit and a driver edit may occur together (split), or independently
// (gain, trim, direct timeline edit). Track their order in a single history.
// Only clip contents and selection swap. Leave transport and exports intact.
#[derive(Default)]
pub(crate) struct MediaHistory {
    undo: Vec<MediaChange>,
    redo: Vec<MediaChange>,
}

struct MediaChange {
    driver: bool,
    clips: Option<MediaStudioState>,
}

impl DesktopStudioApp {
    pub(crate) fn record_media_edit(
        &mut self,
        driver: Option<Edit>,
        mut next: Option<MediaStudioState>,
    ) -> Result<(), String> {
        let changes_driver = driver.is_some();
        if let Some(edit) = driver {
            self.timeline_undo
                .apply(&mut self.timeline_view.timeline, edit)
                .map_err(|e| format!("timeline edit failed: {e:?}"))?;
        }
        if let Some(media) = next.as_mut() {
            media.swap_edit_list(&mut self.workspace.interactive.media);
        }
        self.media_history.redo.clear();
        self.media_history.undo.push(MediaChange {
            driver: changes_driver,
            clips: next,
        });
        self.evaluate_live_timeline();
        Ok(())
    }

    pub(crate) fn move_media_history(&mut self, redo: bool) -> Result<bool, String> {
        let MediaHistory { undo, redo: future } = &mut self.media_history;
        let (from, to) = if redo { (future, undo) } else { (undo, future) };
        let Some(change) = from.last_mut() else {
            return Ok(false);
        };
        if change.driver {
            let driver = &mut self.timeline_view.timeline;
            let changed = if redo {
                self.timeline_undo.redo(driver)
            } else {
                self.timeline_undo.undo(driver)
            }
            .map_err(|e| format!("timeline history failed: {e:?}"))?;
            if !changed {
                return Err("timeline history is out of sync".into());
            }
        }
        if let Some(clips) = change.clips.as_mut() {
            clips.swap_edit_list(&mut self.workspace.interactive.media);
        }
        to.push(from.pop().expect("history entry"));
        self.evaluate_live_timeline();
        Ok(true)
    }

    pub(crate) fn split_media_clip(&mut self) -> Result<bool, String> {
        let mut next = self.workspace.interactive.media.clone();
        if !next.split_selected_at_playhead() {
            return Ok(false);
        }
        // The EDL can snap to the selected clip's midpoint. Use that actual
        // cut (and its audio/video track), even when the cursor lies elsewhere.
        let right = &next.clips[next.selected_clip_idx + 1];
        let at = Time((right.start_sec as f64 * TICKS_PER_SECOND as f64).round() as i64);
        let track = if right.track == 0 { 2 } else { 1 };
        let driver = self
            .timeline_view
            .timeline
            .tracks
            .get(track)
            .ok_or("missing media driver")?;
        let edit = driver
            .clips
            .iter()
            .position(|c| at.0 > c.start.0 && at.0 < c.start.0 + c.len.0)
            .map(|clip| Edit::SplitClip { track, clip, at });
        self.record_media_edit(edit, Some(next))?;
        Ok(true)
    }

    pub(crate) fn adjust_media_clip(
        &mut self,
        update: impl FnOnce(&mut MediaStudioState),
    ) -> Result<(), String> {
        let mut next = self.workspace.interactive.media.clone();
        update(&mut next);
        if next.clips != self.workspace.interactive.media.clips {
            self.record_media_edit(None, Some(next))?;
        }
        Ok(())
    }
}

impl MediaHistory {
    pub(crate) fn depth(&self) -> usize {
        self.undo.len()
    }
}
