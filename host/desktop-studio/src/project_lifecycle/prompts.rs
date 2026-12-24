//! Project confirmations, typed path requests and Studio file actions.

use super::file_label;
use crate::{
    DesktopStudioApp,
    background_actions::MeshFormat,
    eda_board_doc::EdaBoardDocument,
    image_import,
    modes_ui::{PATH_BROWSE_BTN, UiRect, draw_button},
    path_requests::{
        PathKind, PathRequestKind, PathRequestOptions, PathRequestOutcome, PathRequestPhase,
        check_parent_folder, check_writable_target, normalize_request_path, target_exists,
        validate_read_target,
    },
    viewport::{StudioFramebuffer, rgb},
    win32_host::HostEvent,
};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
enum PromptKind {
    ConfirmNew,
    GeoPrintSetup,
}

#[derive(Clone, Debug)]
pub(super) struct Prompt {
    kind: PromptKind,
    text: String,
    error: Option<String>,
    /// Unsaved documents named by a discard confirmation, listed once when
    /// it opens rather than on every frame.
    unsaved: String,
}

/// Keep the visual target and the event target together. A second press at
/// the editing position must never approve an overwrite or discard.
struct PromptLayout {
    top: i32,
    confirm: UiRect,
    cancel: UiRect,
}

impl PromptLayout {
    const STANDARD: Self = Self::at(230);

    const fn at(top: i32) -> Self {
        Self {
            top,
            confirm: UiRect::new(330, top + 170, 260, 40),
            cancel: UiRect::new(610, top + 170, 200, 40),
        }
    }

    fn for_path(phase: &PathRequestPhase) -> Self {
        match phase {
            PathRequestPhase::Editing => Self::STANDARD,
            PathRequestPhase::ConfirmOverwrite { .. }
            | PathRequestPhase::ConfirmDiscardUnsaved { .. } => Self::at(280),
        }
    }

    fn button_event(&self, event: HostEvent) -> HostEvent {
        // The mouse also sends Click before the down. Handle just the down,
        // shared with pen taps, so one contact can only submit once.
        match event {
            HostEvent::ViewportPointerDown {
                x,
                y,
                right_button: false,
                ..
            } => {
                if self.confirm.contains(x, y) {
                    HostEvent::TextEnter
                } else if self.cancel.contains(x, y) {
                    HostEvent::TextEscape
                } else {
                    event
                }
            }
            _ => event,
        }
    }

    fn draw_header(&self, fb: &mut StudioFramebuffer, header: &str, title: &str) {
        fb.fill_rounded_rect(300, self.top, 680, 230, 12, rgb(25, 34, 49));
        fb.stroke_rounded_rect(300, self.top, 680, 230, 12, rgb(42, 50, 68));
        fb.draw_text(330, self.top + 24, 1, header, rgb(255, 188, 63));
        fb.draw_text(330, self.top + 52, 2, title, rgb(237, 242, 250));
    }

    fn draw_buttons(&self, fb: &mut StudioFramebuffer, label: &str) {
        draw_button(fb, self.confirm, label, rgb(255, 188, 63), true);
        draw_button(fb, self.cancel, "CANCEL  [ESC]", rgb(173, 195, 221), false);
    }
}

impl DesktopStudioApp {
    /// Title, typed text and error of the open project or typed path prompt.
    pub fn project_prompt(&self) -> Option<(&'static str, &str, Option<&str>)> {
        if let Some(prompt) = self.project.prompt.as_ref() {
            let title = match prompt.kind {
                PromptKind::ConfirmNew => "Discard unsaved changes",
                PromptKind::GeoPrintSetup => "Print Map Sheet Setup",
            };
            return Some((title, prompt.text.as_str(), prompt.error.as_deref()));
        }
        self.path_requests.prompt_snapshot()
    }

    pub(crate) fn project_prompt_active(&self) -> bool {
        self.project.prompt.is_some() || self.path_requests.is_active()
    }

    /// Opens the in-app typed path prompt for a project, export, or import request.
    pub fn open_path_request(
        &mut self,
        kind: impl Into<PathKind>,
        initial_text: impl Into<String>,
    ) {
        self.open_path_request_with_options(kind, initial_text, PathRequestOptions::default());
    }

    /// Opens the in-app typed path prompt with explicit path validation options.
    pub fn open_path_request_with_options(
        &mut self,
        kind: impl Into<PathKind>,
        initial_text: impl Into<String>,
        options: PathRequestOptions,
    ) {
        self.cancel_contact();
        self.project.prompt = None;
        self.close_file_browser();
        self.path_requests
            .open_with_options(kind, initial_text, options);
    }

    /// Cancels any active typed path request without modifying files on disk.
    pub fn cancel_path_request(&mut self) -> bool {
        self.close_file_browser();
        if self.path_requests.cancel() {
            // A pen press belongs to the prompt until it lifts or the prompt
            // is dismissed. Never hand a stale drag to the underlying canvas.
            self.cancel_contact();
            self.mode_status = "Cancelled".into();
            true
        } else {
            false
        }
    }

    /// Submits the active typed path request.
    ///
    /// For write requests targeting an existing file, the first submission
    /// transitions into `ConfirmOverwrite` without modifying the file.
    /// Submitting again confirms the overwrite. Folder requests refuse a
    /// folder with content instead, so there is nothing to confirm.
    pub fn submit_path_request(&mut self) -> Result<PathRequestOutcome, String> {
        let Some(req) = self.path_requests.active().cloned() else {
            return Err("No active path request".into());
        };
        self.cancel_contact();
        let kind = PathKind::from(req.kind);
        match req.phase {
            PathRequestPhase::Editing => {
                let path = match normalize_request_path(kind, &req.text) {
                    Ok(path) => path,
                    Err(err) => {
                        self.path_requests.fail_to_editing(err.clone());
                        self.mode_status = err.clone();
                        return Err(err);
                    }
                };
                if kind.is_write() {
                    if let Err(err) = check_parent_folder(&path, req.options.create_missing_parents)
                    {
                        self.path_requests.fail_to_editing(err.clone());
                        self.mode_status = err.clone();
                        return Err(err);
                    }
                    if !kind.is_folder() {
                        let companion_png = (kind == PathRequestKind::ExportGeoSvg
                            && self.has_imported_geo_dataset())
                        .then(|| path.with_extension("png"));
                        if let Some(ref png_path) = companion_png
                            && png_path.is_dir()
                        {
                            let err =
                                format!("Target path is a directory: {}", png_path.display());
                            self.path_requests.fail_to_editing(err.clone());
                            self.mode_status = err.clone();
                            return Err(err);
                        }
                        let existing_target = if target_exists(&path) {
                            Some(path.clone())
                        } else {
                            companion_png.filter(|png_path| target_exists(png_path))
                        };
                        if let Some(conflict) = existing_target {
                            if conflict.is_dir() {
                                let err =
                                    format!("Target path is a directory: {}", conflict.display());
                                self.path_requests.fail_to_editing(err.clone());
                                self.mode_status = err.clone();
                                return Err(err);
                            }
                            self.path_requests
                                .enter_overwrite_confirmation(path.clone());
                            self.mode_status =
                                format!("Confirm overwrite of {}", file_label(&conflict));
                            return Ok(PathRequestOutcome::NeedsOverwriteConfirmation {
                                kind,
                                path,
                            });
                        }
                    }
                    match self.execute_path_request(
                        kind,
                        &path,
                        false,
                        req.options.create_missing_parents,
                    ) {
                        Ok(written) => {
                            self.path_requests
                                .finish_completed(kind, written.clone(), false);
                            Ok(PathRequestOutcome::Completed {
                                kind,
                                path: written,
                                overwrote_existing: false,
                            })
                        }
                        Err(err) => {
                            self.path_requests.fail_to_editing(err.clone());
                            self.mode_status = err.clone();
                            Err(err)
                        }
                    }
                } else {
                    if let Err(err) = validate_read_target(kind, &path) {
                        self.path_requests.fail_to_editing(err.clone());
                        self.mode_status = err.clone();
                        return Err(err);
                    }
                    if kind == PathRequestKind::ProjectOpen && self.project_is_dirty() {
                        let unsaved = self.unsaved_documents().join(", ");
                        self.path_requests
                            .enter_discard_confirmation(path.clone(), unsaved.clone());
                        return Ok(PathRequestOutcome::NeedsDiscardConfirmation { path, unsaved });
                    }
                    match self.execute_path_request(kind, &path, false, false) {
                        Ok(opened) => {
                            self.path_requests
                                .finish_completed(kind, opened.clone(), false);
                            Ok(PathRequestOutcome::Completed {
                                kind,
                                path: opened,
                                overwrote_existing: false,
                            })
                        }
                        Err(err) => {
                            self.path_requests.fail_to_editing(err.clone());
                            self.mode_status = err.clone();
                            Err(err)
                        }
                    }
                }
            }
            PathRequestPhase::ConfirmOverwrite { target } => {
                match self.execute_path_request(
                    kind,
                    &target,
                    true,
                    req.options.create_missing_parents,
                ) {
                    Ok(written) => {
                        self.path_requests
                            .finish_completed(kind, written.clone(), true);
                        Ok(PathRequestOutcome::Completed {
                            kind,
                            path: written,
                            overwrote_existing: true,
                        })
                    }
                    Err(err) => {
                        self.path_requests.fail_to_editing(err.clone());
                        self.mode_status = err.clone();
                        Err(err)
                    }
                }
            }
            PathRequestPhase::ConfirmDiscardUnsaved { target, .. } => {
                match self.open_project_discarding(&target) {
                    Ok(()) => {
                        self.path_requests.finish_completed(
                            PathRequestKind::ProjectOpen.into(),
                            target.clone(),
                            false,
                        );
                        Ok(PathRequestOutcome::Completed {
                            kind: PathRequestKind::ProjectOpen.into(),
                            path: target,
                            overwrote_existing: false,
                        })
                    }
                    Err(err) => {
                        self.path_requests.fail_to_editing(err.clone());
                        self.mode_status = err.clone();
                        Err(err)
                    }
                }
            }
        }
    }

    /// Explicitly confirms a pending overwrite and writes the target file.
    pub fn confirm_path_overwrite(&mut self) -> Result<PathBuf, String> {
        if !self.path_requests.is_confirming_overwrite() {
            return Err("No pending overwrite to confirm".into());
        }
        match self.submit_path_request()? {
            PathRequestOutcome::Completed { path, .. } => Ok(path),
            _ => Err("Overwrite confirmation did not complete".into()),
        }
    }

    fn execute_path_request(
        &mut self,
        kind: PathKind,
        path: &Path,
        allow_overwrite: bool,
        create_missing_parents: bool,
    ) -> Result<PathBuf, String> {
        match kind {
            PathKind::Studio(kind) => {
                self.execute_studio_path(kind, path, allow_overwrite, create_missing_parents)
            }
            PathKind::Authoring(kind) => self
                .execute_authoring_path(kind, path, allow_overwrite, create_missing_parents)
                .map(|()| path.to_path_buf()),
        }
    }

    /// Opens a `.daw` song in the DAW workspace. Edits saved neither in the
    /// song's file nor in the project are not replaced.
    pub(super) fn open_daw_song(&mut self, path: &Path) -> Result<(), String> {
        self.require_audio_for_daw()?;
        self.load_daw_song(path)?;
        self.mode_status = format!("Opened song {}", file_label(path));
        Ok(())
    }

    /// Binds the selected Media clip to `path`.
    pub(super) fn import_footage(&mut self, path: &Path) -> Result<(), String> {
        let media = &self.workspace.interactive.media;
        let clip = media
            .clips
            .get(media.selected_clip_idx)
            .ok_or("Select a Media clip first")?
            .id;
        self.bind_media_clip(clip, path).map(drop)
    }

    pub(super) fn import_picture(&mut self, path: &Path) -> Result<(), String> {
        let layer = self
            .import_image_file(path, &image_import::default_decode_limits())
            .map_err(|e| e.to_string())?;
        self.mode_status = format!(
            "Imported {} ({}x{})",
            layer.layer_name, layer.width, layer.height
        );
        Ok(())
    }

    /// Opens a `.bspcb2` board. A board saved neither in its file nor in the
    /// project is not replaced.
    pub(crate) fn open_eda_board(&mut self, path: &Path) -> Result<(), String> {
        if self.eda_doc_dirty() && self.eda_dirty() {
            return Err("Save the board before opening another".into());
        }
        let board = EdaBoardDocument::open(path)?;
        self.mode_status = format!("Opened board {}", board.name);
        self.replace_eda_board_doc(Some(board), true);
        self.mark_eda_doc_saved();
        Ok(())
    }

    fn execute_studio_path(
        &mut self,
        kind: PathRequestKind,
        path: &Path,
        allow_overwrite: bool,
        create_missing_parents: bool,
    ) -> Result<PathBuf, String> {
        if let PathRequestKind::Authoring(kind) = kind {
            return self
                .execute_authoring_path(kind, path, allow_overwrite, create_missing_parents)
                .map(|()| path.to_path_buf());
        }
        if kind.is_write() {
            check_parent_folder(path, create_missing_parents)?;
            check_writable_target(path)?;
            if !allow_overwrite && target_exists(path) {
                return Err(format!(
                    "Target exists — refusing to overwrite {}",
                    path.display()
                ));
            }
            match kind {
                PathRequestKind::ProjectSaveAs => {
                    self.save_project_via_prompt(path, allow_overwrite, create_missing_parents)
                }
                PathRequestKind::ExportCadStep => self
                    .export_cad_step_to_path_with_options(
                        path,
                        create_missing_parents,
                        allow_overwrite,
                    )
                    .map(|(p, _)| p),
                PathRequestKind::ExportCadStl => self
                    .export_cad_stl_to_path_with_options(
                        path,
                        create_missing_parents,
                        allow_overwrite,
                    )
                    .map(|(p, _)| p),
                PathRequestKind::ExportCadGcode => self
                    .export_cad_gcode_to_path_with_options(
                        path,
                        create_missing_parents,
                        allow_overwrite,
                    )
                    .map(|(p, _)| p),
                PathRequestKind::ExportGeoSvg => self
                    .export_geo_svg_to_path_with_options(
                        path,
                        create_missing_parents,
                        allow_overwrite,
                    )
                    .map(|(p, _)| p),
                PathRequestKind::ExportImagePng => self
                    .export_image_png_to_path_with_options(
                        path,
                        create_missing_parents,
                        allow_overwrite,
                    )
                    .map(|(p, _)| p),
                PathRequestKind::ExportDccHeroGlb => {
                    self.export_dcc_hero_glb_with_options(
                        path,
                        create_missing_parents,
                        allow_overwrite,
                    )?;
                    self.mode_status = format!("Exported GLB {}", file_label(path));
                    Ok(path.to_path_buf())
                }
                PathRequestKind::ExportPlayableLevel => {
                    let _ = self.export_level_to_path_with_options(
                        path,
                        create_missing_parents,
                        allow_overwrite,
                    )?;
                    self.mode_status = format!("Exported level {}", file_label(path));
                    Ok(path.to_path_buf())
                }
                PathRequestKind::ProjectOpen
                | PathRequestKind::ImportDem
                | PathRequestKind::ImportObj
                | PathRequestKind::ImportGlb
                | PathRequestKind::Authoring(_) => unreachable!("write branch"),
            }
        } else {
            validate_read_target(kind, path)?;
            match kind {
                PathRequestKind::ProjectOpen => {
                    self.open_project_discarding(path)?;
                    Ok(path.to_path_buf())
                }
                PathRequestKind::ImportDem => {
                    let _ = self.import_dem_from_path(path)?;
                    Ok(path.to_path_buf())
                }
                PathRequestKind::ImportObj => {
                    self.import_mesh_from_prompt(MeshFormat::Obj, path)?;
                    Ok(path.to_path_buf())
                }
                PathRequestKind::ImportGlb => {
                    self.import_mesh_from_prompt(MeshFormat::Glb, path)?;
                    Ok(path.to_path_buf())
                }
                PathRequestKind::ProjectSaveAs
                | PathRequestKind::ExportCadStep
                | PathRequestKind::ExportCadStl
                | PathRequestKind::ExportCadGcode
                | PathRequestKind::ExportGeoSvg
                | PathRequestKind::ExportImagePng
                | PathRequestKind::ExportDccHeroGlb
                | PathRequestKind::ExportPlayableLevel
                | PathRequestKind::Authoring(_) => unreachable!("read branch"),
            }
        }
    }

    pub(super) fn open_confirm_new(&mut self) {
        self.cancel_contact();
        self.close_file_browser();
        self.path_requests.cancel();
        let unsaved = self.unsaved_documents().join(", ");
        self.project.prompt = Some(Prompt {
            kind: PromptKind::ConfirmNew,
            text: String::new(),
            error: None,
            unsaved,
        });
    }

    /// Opens the in-window modal prompt to edit print map title, subtitle, credit, and DPI.
    pub fn open_geo_print_setup_prompt(&mut self) {
        self.cancel_contact();
        self.close_file_browser();
        self.path_requests.cancel();
        let fallback_title = self.default_geo_map_title();
        let text = self.geo_print_settings.format_prompt_line(&fallback_title);
        self.project.prompt = Some(Prompt {
            kind: PromptKind::GeoPrintSetup,
            text,
            error: None,
            unsaved: String::new(),
        });
    }

    pub(super) fn prompt_event(&mut self, ev: HostEvent) {
        let Some(kind) = self.project.prompt.as_ref().map(|p| p.kind.clone()) else {
            return;
        };
        let ev = PromptLayout::STANDARD.button_event(ev);
        if matches!(ev, HostEvent::TextEscape | HostEvent::TextEnter) {
            self.cancel_contact();
        }
        match kind {
            PromptKind::ConfirmNew => match ev {
                HostEvent::TextEscape => {
                    self.project.prompt = None;
                    self.mode_status = "Cancelled".into();
                }
                HostEvent::TextEnter => {
                    self.project.prompt = None;
                    self.reset_project();
                }
                _ => {}
            },
            PromptKind::GeoPrintSetup => match ev {
                HostEvent::TextChar(ch) if !ch.is_control() => {
                    if let Some(p) = self.project.prompt.as_mut() {
                        p.text.push(ch);
                        p.error = None;
                    }
                }
                HostEvent::TextBackspace => {
                    if let Some(p) = self.project.prompt.as_mut() {
                        p.text.pop();
                        p.error = None;
                    }
                }
                HostEvent::TextEscape => {
                    self.project.prompt = None;
                    self.mode_status = "Cancelled".into();
                }
                HostEvent::TextEnter => {
                    let line = self
                        .project
                        .prompt
                        .as_ref()
                        .map(|p| p.text.clone())
                        .unwrap_or_default();
                    match self.geo_print_settings.apply_prompt_line(&line) {
                        Ok(()) => {
                            self.project.prompt = None;
                            let opts = self.geo_print_options();
                            self.mode_status = format!(
                                "MAP SHEET: {} · {} dpi",
                                opts.title.as_deref().unwrap_or("Map"),
                                opts.dpi
                            );
                        }
                        Err(err) => {
                            if let Some(p) = self.project.prompt.as_mut() {
                                p.error = Some(err.clone());
                            }
                            self.mode_status = err;
                        }
                    }
                }
                _ => {}
            },
        }
    }

    pub(super) fn path_request_event(&mut self, ev: HostEvent) {
        // The file list is modal over the prompt. Down opens it.
        if self.file_browser_event(ev) {
            return;
        }
        let Some(request) = self.path_requests.active() else {
            return;
        };
        match PromptLayout::for_path(&request.phase).button_event(ev) {
            HostEvent::ViewportPointerDown {
                x,
                y,
                right_button: false,
                ..
            } if PATH_BROWSE_BTN.contains(x, y) => {
                // Refused while a confirmation is pending, which shows no button.
                self.open_file_browser();
            }
            HostEvent::TextChar(ch) => self.path_requests.push_char(ch),
            HostEvent::TextBackspace => self.path_requests.pop_char(),
            HostEvent::TextEscape => {
                let _ = self.cancel_path_request();
            }
            HostEvent::TextEnter => {
                let _ = self.submit_path_request();
            }
            _ => {}
        }
    }

    /// Draw the prompt over the current frame and return the frame hash.
    pub(crate) fn draw_project_prompt(&mut self) -> u64 {
        if let Some(prompt) = self.project.prompt.clone() {
            let names = &prompt.unsaved;
            let (title, _, _) = self.project_prompt().expect("prompt present");
            let fb = &mut self.framebuffer;
            let ink = rgb(237, 242, 250);
            let muted = rgb(173, 195, 221);
            let layout = PromptLayout::STANDARD;
            let header = match prompt.kind {
                PromptKind::ConfirmNew => "B R O A D S W O R D    /    P R O J E C T",
                PromptKind::GeoPrintSetup => "B R O A D S W O R D    /    G E O   S H E E T",
            };
            layout.draw_header(fb, header, title);
            let body_y = layout.top + 92;
            match prompt.kind {
                PromptKind::ConfirmNew => {
                    fb.draw_text(330, body_y, 1, &format!("Unsaved: {names}"), muted);
                    fb.draw_text(
                        330,
                        body_y + 20,
                        1,
                        "Start a new untitled project and discard them?",
                        ink,
                    );
                }
                PromptKind::GeoPrintSetup => {
                    fb.fill_rect(330, body_y, 620, 34, rgb(13, 19, 30));
                    let shown: String = {
                        let chars: Vec<char> = prompt.text.chars().collect();
                        let tail = chars.len().saturating_sub(84);
                        let mut s: String = chars[tail..].iter().collect();
                        if tail > 0 {
                            s.insert_str(0, "...");
                        }
                        s.push('_');
                        s
                    };
                    fb.draw_text(342, body_y + 12, 1, &shown, ink);
                    if prompt.error.is_none() {
                        fb.draw_text(
                            330,
                            body_y + 48,
                            1,
                            "Edit title=..., subtitle=..., credit=..., dpi=72..600",
                            muted,
                        );
                    }
                }
            }
            if let Some(error) = &prompt.error {
                let error: String = error.chars().take(96).collect();
                fb.draw_text(330, body_y + 48, 1, &error, rgb(255, 135, 114));
            }
            layout.draw_buttons(fb, "CONFIRM  [ENTER]");
            return fb.fnv1a_hash();
        }

        let Some(req) = self.path_requests.active().cloned() else {
            return self.framebuffer.fnv1a_hash();
        };
        let title = self.path_requests.title().unwrap_or(req.kind.title());
        let header = req.kind.category_header();
        let fb = &mut self.framebuffer;
        let ink = rgb(237, 242, 250);
        let muted = rgb(173, 195, 221);
        let layout = PromptLayout::for_path(&req.phase);
        layout.draw_header(fb, header, title);
        let body_y = layout.top + 92;
        let mut confirm_label = "CONFIRM  [ENTER]";
        match &req.phase {
            PathRequestPhase::Editing => {
                fb.fill_rect(330, body_y, 620, 34, rgb(13, 19, 30));
                let shown: String = {
                    let chars: Vec<char> = req.text.chars().collect();
                    let tail = chars.len().saturating_sub(84);
                    let mut s: String = chars[tail..].iter().collect();
                    if tail > 0 {
                        s.insert_str(0, "...");
                    }
                    s.push('_');
                    s
                };
                fb.draw_text(342, body_y + 12, 1, &shown, ink);
            }
            PathRequestPhase::ConfirmOverwrite { target } => {
                confirm_label = "OVERWRITE  [ENTER]";
                fb.draw_text(
                    330,
                    body_y,
                    1,
                    &format!("Existing file: {}", file_label(target)),
                    muted,
                );
                fb.draw_text(
                    330,
                    body_y + 20,
                    1,
                    "Overwrite this file? Enter confirms, Esc cancels.",
                    ink,
                );
            }
            PathRequestPhase::ConfirmDiscardUnsaved { target, unsaved } => {
                fb.draw_text(330, body_y, 1, &format!("Unsaved: {unsaved}"), muted);
                fb.draw_text(
                    330,
                    body_y + 20,
                    1,
                    &format!("Open {} and discard them?", file_label(target)),
                    ink,
                );
            }
        }
        if let Some(error) = &req.error {
            let error: String = error.chars().take(96).collect();
            fb.draw_text(330, body_y + 48, 1, &error, rgb(255, 135, 114));
        } else if req.phase == PathRequestPhase::Editing {
            fb.draw_text(
                330,
                body_y + 48,
                1,
                "Type a path, or press Down to browse",
                muted,
            );
        }
        if req.phase == PathRequestPhase::Editing {
            draw_button(fb, PATH_BROWSE_BTN, "BROWSE  [DOWN]", muted, false);
        }
        layout.draw_buttons(fb, confirm_label);
        self.draw_file_browser()
    }
}
