//! Capture, validate and install Studio projects, including their imported mesh.

use std::cell::OnceCell;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use live_link::GlbImportReport;

use crate::daw_io::RecordState;
use crate::document_undo::DocumentKind;
use crate::geo_real_import::{LAST_IMPORTED_TERRAIN_GRID_URI, LAST_IMPORTED_TERRAIN_URI};
use crate::import_scene::PreparedMesh;
use crate::session::{ProceduralTextureGraph, StudioSessionData};
use crate::studio_shell::interactive::PREVIEW;
use crate::viewport::STUDIO_ORDER;
use crate::{
    DesktopStudioApp, VisBufferSceneSource, asset_gen, material_graph, material_graph_session,
    project_docs, session,
};

// Stopped can mean either a finished capture worker or an earlier recording
// that failed placement. Neither is part of the saved song yet.
fn recording_notice(state: RecordState) -> Option<&'static str> {
    match state {
        RecordState::Starting => Some("DAW recording (starting)"),
        RecordState::Recording { .. } => Some("DAW recording (active)"),
        RecordState::Stopped { .. } => Some("DAW recording (unplaced take)"),
        RecordState::Idle | RecordState::Failed(_) => None,
    }
}

fn pending_recording(state: RecordState) -> bool {
    recording_notice(state).is_some()
}

/// The imported mesh as a project document.
pub(crate) struct ImportedMeshInfo {
    pub(super) name: String,
    pub(crate) glb_report: Option<GlbImportReport>,
    /// Differs for every import, also when a file is imported again.
    pub(crate) revision: u64,
    /// Bounds and triangle count of its scene, `None` if it was never shown.
    scene: Option<MeshScene>,
    /// Encoded on the first save. `None` inside if it can never fit.
    body: OnceCell<Option<String>>,
}

type MeshScene = (([f32; 3], f32), usize);

/// Decodes the imported mesh of a project, if it has one.
fn prepare_imported_mesh(data: &StudioSessionData) -> Result<Option<PreparedMesh>, String> {
    let Some(text) = data.studio_doc(session::IMPORTED_MESH_DOC) else {
        return Ok(None);
    };
    let prepare = || {
        let doc = session::parse_imported_mesh(text)?;
        PreparedMesh::prepare(doc, || Ok(()))
    };
    prepare().map(Some).map_err(|e: String| {
        format!(
            "project document '{}' invalid: {e}",
            session::IMPORTED_MESH_DOC
        )
    })
}

impl DesktopStudioApp {
    /// Call after the imported mesh was replaced, and shown if `shown`.
    pub(crate) fn note_imported_mesh(
        &mut self,
        name: String,
        shown: bool,
        glb_report: Option<GlbImportReport>,
    ) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.imported_mesh = Some(ImportedMeshInfo {
            name,
            glb_report,
            revision: NEXT.fetch_add(1, Ordering::Relaxed),
            scene: shown.then(|| self.mesh_scene()).flatten(),
            body: OnceCell::new(),
        });
    }

    fn mesh_scene(&self) -> Option<MeshScene> {
        self.imported_focus
            .zip(self.imported_dag.as_ref().map(|dag| dag.source_tri_count))
    }

    /// Whether the viewport shows the imported mesh. The hero, models and CAD
    /// solids use the same scene slot.
    pub(super) fn imported_mesh_shown(&self) -> bool {
        self.vis_scene_source == VisBufferSceneSource::ImportedMesh
            && !self.hero_mesh_active
            && !self.model_visible
            && self
                .imported_mesh
                .as_ref()
                .is_some_and(|info| info.scene.is_some() && info.scene == self.mesh_scene())
    }

    /// Stores the imported mesh in `data`, after every other document. A mesh
    /// that does not fit is left out, see [`Self::omitted_mesh_notice`].
    pub(crate) fn attach_imported_mesh(&self, data: &mut StudioSessionData, separate: bool) {
        data.remove_studio_doc(session::IMPORTED_MESH_DOC);
        let Some(info) = &self.imported_mesh else {
            return;
        };
        let body = info.body.get_or_init(|| {
            if let Some(glb) = &self.imported_glb_bytes {
                session::imported_glb_body(&info.name, glb)
            } else {
                let (name, mesh) = self.imported_mesh_source.as_ref()?;
                session::imported_obj_body(name, mesh)
            }
        });
        if let Some(body) = body {
            let text = session::imported_mesh_text(self.imported_mesh_shown(), body);
            // Refused only for its size, which the caller reports.
            if separate {
                if session::check_studio_doc_budget(data.studio_docs.len() + 1, text.len()).is_ok()
                {
                    data.studio_docs
                        .insert(session::IMPORTED_MESH_DOC.to_owned(), text);
                }
            } else {
                let _ = data.set_studio_doc(session::IMPORTED_MESH_DOC, text);
            }
        }
    }

    /// Why `data`, captured from this app, lacks the imported mesh.
    pub(crate) fn omitted_mesh_notice(&self, data: &StudioSessionData) -> Option<String> {
        let info = self.imported_mesh.as_ref()?;
        data.studio_doc(session::IMPORTED_MESH_DOC)
            .is_none()
            .then(|| info.too_large_notice())
    }

    /// Forgets the imported mesh of the project that is being replaced.
    fn clear_imported_mesh(&mut self) {
        if self.imported_mesh_shown() {
            self.restore_terrain_to_visbuffer();
        }
        if self.imported_mesh.take().is_some() {
            self.imported_glb_bytes = None;
            self.imported_mesh_source = None;
            self.cli_obj_input = None;
            self.cli_glb_input = None;
        }
    }

    /// Removing either record also removes its provenance and every incoming
    /// edge. As with artwork, a retained map must not silently lose an input.
    fn check_imported_terrain_removal(&self) -> Result<(), String> {
        let db = &self.workspace.context.doc.db;
        let cache = [LAST_IMPORTED_TERRAIN_URI, LAST_IMPORTED_TERRAIN_GRID_URI];
        for uri in cache {
            let Some(record) = db.get_by_uri(uri) else {
                continue;
            };
            if db.provenance(record.id).is_some() {
                return Err(format!("Cannot discard stored provenance for {uri}"));
            }
            for id in db.dependents(record.id) {
                if let Some(asset) = db.get(id)
                    && !cache.contains(&asset.uri.as_str())
                {
                    return Err(format!(
                        "Cannot replace terrain still used by {}",
                        asset.uri
                    ));
                }
            }
        }
        Ok(())
    }

    /// A cached grid belongs to the session that imported it. Even an identical
    /// saved path and dimensions can refer to new elevations after a reload.
    /// Let the incoming project's remembered terrain resolve from its own doc.
    fn clear_imported_terrain_cache(&mut self) {
        let context = &mut self.workspace.context;
        for uri in [LAST_IMPORTED_TERRAIN_URI, LAST_IMPORTED_TERRAIN_GRID_URI] {
            let _ = context.doc.db.remove_by_uri(uri);
            if context.selected_uri.as_deref() == Some(uri) {
                context.selected_uri = None;
            }
        }
    }

    /// Removing an AssetDb entry also deletes edges to it. Only the live DCC
    /// preview is disposable. Retained assets must not lose an input.
    fn prepare_artwork_removal(&self) -> Result<bool, String> {
        self.check_artwork_removal()?;
        let db = &self.workspace.context.doc.db;
        let Some(source) = db.get_by_uri(session::SOURCE) else {
            return Ok(false);
        };
        let preview = db.get_by_uri(PREVIEW).filter(|record| {
            self.workspace.interactive.paint.preview_source() == Some(source.id)
                && record.kind == asset_db::AssetKind::Texture
                && record.payload == source.payload
                && record.metadata.get("source_uri").map(String::as_str) == Some(session::SOURCE)
                && record
                    .metadata
                    .get("source_id")
                    .and_then(|s| s.parse::<u64>().ok())
                    == Some(source.id.0)
                && db.dependencies(record.id).contains(&source.id)
        });
        for id in db.transitive_dependents(source.id) {
            if preview.is_none_or(|p| p.id != id) {
                let asset = db
                    .get(id)
                    .map_or("another asset", |record| record.uri.as_str());
                return Err(format!("Cannot replace artwork still used by {asset}"));
            }
        }
        for record in std::iter::once(source).chain(preview) {
            if db.provenance(record.id).is_some() {
                return Err(format!(
                    "Cannot discard stored provenance for {}",
                    record.uri
                ));
            }
        }
        Ok(preview.is_some())
    }

    fn clear_project_artwork(&mut self, generation: u64, remove_preview: bool) {
        let context = &mut self.workspace.context;
        for uri in remove_preview
            .then_some(PREVIEW)
            .into_iter()
            .chain([session::SOURCE])
        {
            let _ = context.doc.db.remove_by_uri(uri);
            if context.selected_uri.as_deref() == Some(uri) {
                context.selected_uri = None;
            }
            if self
                .last_outcome
                .as_ref()
                .is_some_and(|outcome| outcome.artifact_uri == uri)
            {
                self.last_outcome = None;
            }
        }
        self.workspace
            .interactive
            .paint
            .reset_project_artwork(generation, &mut context.doc.db);
        self.install_material_generation(generation);
    }
}

impl ImportedMeshInfo {
    pub(crate) fn too_large_notice(&self) -> String {
        format!(
            "Imported mesh {} was not saved: it does not fit in the project's {} MiB for studio documents. Keep its file and import it again",
            self.name,
            session::MAX_IMPORTED_MESH_BYTES >> 20
        )
    }
}

/// A successful capture may omit only a mesh that cannot be embedded.
/// The caller chooses strict export, project save with warning, or recovery.
pub(crate) struct ProjectCapture {
    pub(crate) data: StudioSessionData,
    pub(crate) omitted_mesh: Option<String>,
}

impl DesktopStudioApp {
    /// Capture settings for legacy imports. Use `capture_project` to include authored artwork.
    pub fn capture_session(&self) -> StudioSessionData {
        let mut data = self.capture_settings();
        data.studio_docs = self.project_docs();
        data.project_origin = !data.studio_docs.is_empty();
        data
    }

    fn capture_settings(&self) -> StudioSessionData {
        let active_studio_idx = STUDIO_ORDER
            .iter()
            .position(|&s| s == self.active_studio)
            .unwrap_or(0);
        StudioSessionData {
            project_origin: true,
            separate_members: false,
            active_studio_idx,
            biome: self.active_biome,
            sun_angle_idx: self.sun_angle_idx,
            cad_solid_idx: self.workspace.interactive.cad.solid_kind_idx,
            cad_fillet_r_m: self.workspace.interactive.cad.fillet_r_m,
            geo_preset_idx: self.workspace.interactive.geo.preset_idx,
            geo_elev_scale: self.workspace.interactive.geo.elevation_scale,
            audio_bpm: self.workspace.interactive.audio.bpm,
            audio_stereo: self.workspace.interactive.audio.stereo_export,
            audio_steps: self.workspace.interactive.audio.steps,
            audio_muted: self.workspace.interactive.audio.track_muted,
            audio_gain: self.workspace.interactive.audio.track_gain,
            audio_fx: self.workspace.interactive.audio.master_fx,
            media_playhead_sec: self.workspace.interactive.media.playhead_sec,
            nodegraph_blend: self.proc_graph.blend_factor(),
            nodegraph_solid: self.proc_graph.solid_luma(),
            material: None,
            model: None,
            graph_draft: None,
            studio_docs: Default::default(),
        }
    }

    /// A project includes the biome and Geo documents. The default playable
    /// level (heightfield, stamps, world parameters, spawn and entities) has
    /// its own `.bslevel` file and saved baseline.
    pub fn capture_project(&self) -> Result<StudioSessionData, String> {
        if self.graph_draft.is_some() {
            self.check_graph_edit()?;
        }
        Ok(self.capture_project_for_save()?.data)
    }

    /// Dirty checks do not need to clone any saved document bodies.
    pub(crate) fn capture_material_settings(&self) -> Result<StudioSessionData, String> {
        if self.graph_draft.is_some() {
            self.check_graph_edit()?;
        }
        self.capture_assigned_settings()
    }

    /// An unassigned draft coexists with the material already on the canvas.
    /// Compare and save the latter without assigning or discarding the former.
    pub(crate) fn capture_assigned_settings(&self) -> Result<StudioSessionData, String> {
        let dir = self.material_library_dir();
        if let Some(policy) = &self.session_files.policy {
            policy.check_folder(&dir)?;
        }
        if self.proc_graph.authored {
            self.workspace
                .interactive
                .paint
                .check_source(&self.workspace.context.doc.db)?;
        }
        let mut data = self.capture_settings();
        data.attach_material(
            &self.proc_graph,
            &self.workspace.interactive.paint,
            &self.workspace.context.doc.db,
            &dir,
        )?;
        self.note_material_capture(&data);
        Ok(data)
    }

    pub(crate) fn has_pending_recording(&self) -> bool {
        self.daw_workspace()
            .is_some_and(|ws| pending_recording(ws.recording_state()))
    }

    pub(crate) fn recording_notice(&self) -> Option<&'static str> {
        recording_notice(self.daw_workspace()?.recording_state())
    }

    fn check_session_replacement(&self) -> Result<(), String> {
        let graph = self.check_graph_replacement();
        if self.has_pending_recording() {
            let message = "Finish or discard the DAW recording before loading a session";
            return Err(match graph {
                Ok(()) => message.into(),
                Err(reason) => format!("{reason} {message}"),
            });
        }
        graph
    }

    /// Applies a project, resolving linked material groups from the current
    /// material library folder.
    pub fn apply_session(&mut self, data: &StudioSessionData) -> Result<(), String> {
        self.check_session_replacement()?;
        let library_dir = self.material_library_dir();
        self.apply_session_in(data, &library_dir)
    }

    /// Both entry points check pending edits before resolving files. Prepare
    /// linked groups strictly from `library_dir` (normally the project folder).
    fn apply_session_in(
        &mut self,
        data: &StudioSessionData,
        library_dir: &Path,
    ) -> Result<(), String> {
        // An unadorned settings import has no incoming terrain. Even a blank
        // project capture or a named legacy file replaces the old survey.
        let keep_terrain =
            !data.project_origin && data.is_settings_only() && data.studio_docs().next().is_none();
        let policy = self.session_files.policy.as_ref();
        if let Some(policy) = policy {
            policy.check_folder(library_dir)?;
        }
        // Phase 1: Pure validation & reconstruction. Do NOT mutate `self` until
        // every project section (draft, model, studio docs, material, graph) passes.
        let draft = data
            .graph_draft
            .as_deref()
            .map(|text| material_graph::open_graph_in_dir(text, library_dir))
            .transpose()?;
        let model = self.prepare_project_model(data.model.as_ref())?;
        // A settings import leaves the user's artwork in place. A project
        // without a model must not inherit the previous scene or its undo log.
        let clear_model = model.is_none() && !data.is_settings_only();
        if clear_model && self.model_dirty() {
            return Err("Save your model before replacing it".into());
        }
        let prepared_docs = project_docs::prepare_all_in(data, library_dir, policy)?;
        if !keep_terrain {
            self.check_imported_terrain_removal()?;
        }
        // The Offline Mix remains open even when another studio is visible.
        // Refuse before replacing any project state, including artwork and DB.
        if self.mix.is_some()
            && prepared_docs
                .audio_daw
                .as_ref()
                .and_then(|audio| audio.daw_v2())
                .is_some()
        {
            return Err(
                "Close Offline Mix before loading a project with a DAW v2 Workspace".into(),
            );
        }
        let imported_mesh = prepare_imported_mesh(data)?;
        let asset_gen_profiles = asset_gen::studio::prepare_profiles(data)?;
        let math_graph = material_graph::prepare_math_graph(data)?;
        let loading_material = data.material.is_some();
        if let Some(policy) = policy {
            policy.check_folder(library_dir)?;
        }
        let restored_material = data.restored_material(library_dir)?;
        let clear_artwork = restored_material.is_none() && !data.is_settings_only();
        let remove_preview = clear_artwork && self.prepare_artwork_removal()?;
        let had_source = self
            .workspace
            .context
            .doc
            .db
            .get_by_uri(session::SOURCE)
            .is_some();
        let next_generation = if restored_material.is_some() || (clear_artwork && had_source) {
            Some(
                self.material_generation
                    .checked_add(1)
                    .ok_or("generation exhausted")?,
            )
        } else {
            None
        };
        let fallback_graph = if restored_material.is_none() && (clear_artwork || !had_source) {
            // Only a legacy settings import keeps a pre-existing live material.
            let mut graph = ProceduralTextureGraph::new();
            graph.set_blend_factor(data.nodegraph_blend)?;
            graph.set_solid_luma(data.nodegraph_solid)?;
            Some(graph)
        } else {
            None
        };
        // Resolve only the incoming graph. A model-only project need not
        // contain the outgoing project's linked material groups.
        let linked_baseline = self.prepare_graph_baseline(
            restored_material
                .as_ref()
                .map(|m| &m.graph)
                .or(fallback_graph.as_ref()),
            draft.as_ref(),
            library_dir,
        )?;
        if let Some(material) = &restored_material {
            self.workspace
                .context
                .doc
                .db
                .restore_source(&material.pin, material.paint.pixels.as_flattened().to_vec())
                .map_err(|e| e.to_string())?;
        }

        // Phase 2: Infallible installation into `self`.
        if let (Some(material), Some(generation)) = (restored_material, next_generation) {
            self.proc_graph = material.graph;
            let mut paint = material.paint;
            paint.resume_preview(
                &mut self.workspace.interactive.paint,
                generation,
                &mut self.workspace.context.doc.db,
            );
            self.workspace.interactive.paint = paint;
            self.workspace.context.selected_uri = Some(material.pin.uri);
            self.install_material_generation(generation);
            if !self.proc_graph.authored {
                self.refresh_active_hero();
            }
        } else if let Some(graph) = fallback_graph {
            self.proc_graph = graph;
            if clear_artwork {
                self.clear_project_artwork(
                    next_generation.unwrap_or(self.material_generation),
                    remove_preview,
                );
            }
        }
        if let Some(studio) = STUDIO_ORDER.get(data.active_studio_idx).copied() {
            self.select_studio(studio);
        }
        // A mesh-only project has a legacy settings header inside its document
        // envelope. Reapplying an unchanged biome would repaint the generated
        // terrain and change the bounce light on the mesh. A bare settings
        // import still explicitly reapplies the palette to the retained terrain.
        let rebuild = keep_terrain || self.active_biome != data.biome;
        if rebuild {
            self.active_biome = data.biome;
            self.sun_angle_idx = data.sun_angle_idx;
            self.apply_biome_palette();
        } else if self.sun_angle_idx != data.sun_angle_idx {
            self.apply_sun_preset(data.sun_angle_idx);
        }
        self.workspace.interactive.cad.solid_kind_idx = data.cad_solid_idx;
        self.workspace.interactive.cad.fillet_r_m = data.cad_fillet_r_m.clamp(0.0, 0.03);
        self.workspace.interactive.geo.preset_idx = data.geo_preset_idx % 3;
        self.workspace.interactive.geo.elevation_scale = data.geo_elev_scale.clamp(1.0, 80.0);
        self.workspace.interactive.geo.loaded_dem_name =
            self.workspace.interactive.geo.preset_name().to_string();
        let audio = &mut self.workspace.interactive.audio;
        audio.bpm = data.audio_bpm.clamp(40.0, 240.0);
        audio.stereo_export = data.audio_stereo;
        audio.steps = data.audio_steps;
        audio.track_muted = data.audio_muted;
        audio.track_gain = data.audio_gain;
        audio.master_fx = data.audio_fx;
        self.workspace
            .interactive
            .media
            .scrub_to(data.media_playhead_sec);
        self.sync_timeline_playhead_from_media();
        if self.model_visible || (clear_artwork && self.hero_mesh_active) {
            self.restore_terrain_to_visbuffer();
        }
        self.clear_imported_mesh();
        if !keep_terrain {
            self.clear_imported_terrain_cache();
        }
        self.mode_status = format!(
            "{} ({})",
            if data.is_settings_only() {
                "settings only imported"
            } else {
                "session loaded"
            },
            self.active_biome.as_str().to_ascii_uppercase()
        );
        // Old jobs may replace this ordinary load notice with cancellation.
        // Later recovery and dependency warnings belong to the new session.
        self.background_actions
            .retire_session(&self.mode_status, &self.bg_pool);
        if loading_material && self.proc_graph.authored && !matches!(data.model, Some((true, _))) {
            self.show_authored_hero();
        }
        if let Some(mesh) = imported_mesh {
            self.install_imported_mesh(mesh, false);
            self.append_glb_notice();
        }
        if let Some(model) = model {
            self.install_project_model(model);
        } else if clear_model {
            self.model = None;
            self.model_saved = None;
            self.project_model_digest.set(None);
        }
        if let Some(draft) = draft {
            self.graph_draft = Some(draft);
            self.mode_status =
                "Recovered graph draft. Assign or abort it to finish editing.".into();
        }
        project_docs::install_all(self, prepared_docs);
        self.install_asset_gen_profiles(asset_gen_profiles);
        self.math_graph = math_graph;
        if linked_baseline.is_some() {
            self.bind_graph_library(library_dir);
        }
        self.linked_baseline = linked_baseline;
        self.apply_project_docs(data, keep_terrain);

        // Equal documents also replace the old owner's undo and redo stacks.
        // Direct installs keep unknown save points. F7 and fresh Open explicitly
        // establish a clean baseline. The DAW installer resets the song itself.
        for kind in DocumentKind::ALL {
            let clean = !self.document_is_dirty(kind);
            self.clear_document_history(kind, clean);
        }
        self.retire_session_live_runs();
        self.retire_dev_cargo();
        self.session_identity = Default::default();
        Ok(())
    }

    /// Capture for an explicit save or a recovery checkpoint. Unlike [`Self::capture_project`], an open
    /// unassigned graph draft is kept: it is written in the `BSSESSION 5 draft=`
    /// envelope beside the live material and reopens as the same draft.
    pub(crate) fn capture_project_for_save(&self) -> Result<ProjectCapture, String> {
        self.capture_project_to(
            self.project_path()
                .as_deref()
                .filter(|p| session::archive::selected(p)),
        )
    }

    pub(crate) fn capture_project_to(&self, path: Option<&Path>) -> Result<ProjectCapture, String> {
        // Draft envelopes only wrap the project core. Add the final document
        // set afterwards, without serializing or validating stale payloads.
        let mut data = self.capture_assigned_settings()?;
        data.model = self
            .model
            .as_ref()
            .map(|m| (self.model_visible, m.serialize()));
        if let Some(draft) = &self.graph_draft {
            let dir = self.material_library_dir();
            let envelope = material_graph_session::capture_with_draft(&data, draft, &dir)?;
            data = StudioSessionData::from_text_in(&envelope, &dir)?;
        }
        data.studio_docs = self.unmanaged_project_docs();
        project_docs::capture_all_to(self, &mut data, path)?;
        if let Some(path) = path {
            self.rebase_terrain_doc(&mut data, path)?;
        }
        let separate = path.is_some_and(session::archive::selected);
        self.attach_imported_mesh(&mut data, separate);
        let omitted_mesh = self.omitted_mesh_notice(&data);
        if separate && let Some(notice) = &omitted_mesh {
            return Err(format!("Cannot save all project members. {notice}"));
        }
        Ok(ProjectCapture { data, omitted_mesh })
    }

    /// Write the project to `path` without changing the current project.
    /// Refuses to replace a file this session did not open, or one that
    /// changed on disk since it was opened or saved, and to write a project
    /// without its imported mesh.
    /// Save the default level separately with [`Self::export_level_to_path`].
    pub fn save_session_to_path(&self, path: &Path) -> Result<(), String> {
        let path = &self.named_path(path);
        let ProjectCapture { data, omitted_mesh } = self.capture_project_to(Some(path))?;
        if let Some(notice) = omitted_mesh {
            return Err(notice);
        }
        self.session_files
            .save(self.project_destination(path)?, &data)?;
        self.note_project_model(&data);
        if let Some(notice) = self.session_notice(&data) {
            eprintln!("broadsword_studio: saved session: {notice}");
        }
        Ok(())
    }

    pub(crate) fn note_project_model(&self, data: &StudioSessionData) {
        self.project_model_digest.set(
            data.model
                .as_ref()
                .map(|(_, text)| foundation::sha256::sha256(text.as_bytes())),
        );
    }

    pub fn load_session_from_path(&mut self, path: &Path) -> Result<StudioSessionData, String> {
        let data = self.read_project_file(path)?;
        let _ = self.report_project_dependencies();
        Ok(data)
    }

    pub(crate) fn read_project_file(&mut self, path: &Path) -> Result<StudioSessionData, String> {
        self.check_session_replacement()?;
        let path = &self.named_path(path);
        let (data, key, digest) =
            session::storage::Projects::open_with_policy(path, self.session_files.policy.as_ref())?;
        let folder = key.parent().ok_or("Missing project folder")?;
        self.apply_session_in(&data, folder)?;
        self.material_panel.beside(&key);
        self.session_files.remember(key, digest);
        if let Some((_, text)) = &data.model {
            self.project_model_digest
                .set(Some(foundation::sha256::sha256(text.as_bytes())));
        }
        self.cli_session_input = Some(
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("session.bssession")
                .to_string(),
        );
        self.set_project_target(path);
        self.mark_loaded_project_saved(&data);
        Ok(data)
    }
}

#[cfg(test)]
mod session_generation {
    use crate::DesktopStudioApp as App;
    use crate::document_undo::{DocumentKind, SimEdit};
    use crate::project_docs::audio_daw;
    use crate::studio_shell::StudioId;
    use crate::win32_host::HostEvent;
    use std::path::PathBuf;

    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            Self(crate::scratch::create_dir(
                foundation::native::resolve_scratch_dir(None),
                "session-identity",
            ))
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn opening_active_and_stopped_recordings_all_need_adoption() {
        use super::{RecordState, pending_recording};
        assert!(pending_recording(RecordState::Starting));
        assert!(pending_recording(RecordState::Recording { frames: 0 }));
        assert!(pending_recording(RecordState::Recording { frames: 1024 }));
        assert!(pending_recording(RecordState::Stopped { frames: 1024 }));
        assert!(!pending_recording(RecordState::Idle));
        assert!(!pending_recording(RecordState::Failed("no input".into())));
    }

    #[test]
    fn identical_reload_and_returning_to_a_previous_path_each_retire_their_session() {
        let folder = Folder::new();
        let mut app = App::new_cpu_preview();
        let first = app.session_identity.clone();
        let a = app.save_project_as(&folder.0.join("a.bssession")).unwrap();
        let mut other = App::new_cpu_preview();
        other
            .sim_apply_undoable_edit(SimEdit::SetLoad(37.5))
            .unwrap();
        let b = other
            .save_project_as(&folder.0.join("b.bssession"))
            .unwrap();
        app.save_project().unwrap();
        assert_eq!(first, app.session_identity);

        let mut retired = vec![first];
        let mut expect_new = |app: &App| {
            assert!(!retired.contains(&app.session_identity));
            retired.push(app.session_identity.clone());
        };
        app.load_session_from_path(&a).unwrap();
        expect_new(&app);
        app.run_script_text(&format!("load_session \"{}\"", b.display()))
            .unwrap();
        assert_eq!(app.workspace.interactive.sim.load_kn, 37.5);
        expect_new(&app);
        app.run_script_text(&format!("load_session \"{}\"", a.display()))
            .unwrap();
        assert_eq!(app.project_path().as_ref(), Some(&a));
        expect_new(&app);
        let returned = app.session_identity.clone();
        std::fs::write(&b, "damaged").unwrap();
        assert!(app.load_session_from_path(&b).is_err());
        assert_eq!(returned, app.session_identity);
        assert_eq!(app.project_path().as_ref(), Some(&a));
        app.select_studio(StudioId::Dcc);
        app.handle_event(HostEvent::QuickLoadSession).unwrap();
        expect_new(&app);
        let project = app.capture_project().unwrap();
        app.apply_session(&project).unwrap();
        expect_new(&app);
        let settings = App::new_cpu_preview().capture_session();
        assert!(settings.is_settings_only());
        app.apply_session(&settings).unwrap();
        expect_new(&app);
    }

    #[test]
    fn failed_in_place_and_prepared_fresh_installs_preserve_owner_and_history() {
        let folder = Folder::new();
        let mut app = App::new_cpu_preview();
        app.sim_apply_undoable_edit(SimEdit::SetLoad(61.5)).unwrap();
        let a = app.save_project_as(&folder.0.join("a.bssession")).unwrap();
        let b = folder.0.join("damaged.bssession");
        // A real session envelope which fails document preparation, after parsing.
        let mut broken = app.capture_session();
        broken
            .set_studio_doc(audio_daw::DOC_KEY, "{}".into())
            .unwrap();
        broken.save_to_path(&b).unwrap();
        let before = app.session_identity.clone();
        let history = app.document_undo_status(DocumentKind::Sim);
        assert!(history.can_undo);
        for error in [
            app.apply_session(&broken).unwrap_err(),
            app.load_session_from_path(&b).unwrap_err(),
            app.open_project(&b).unwrap_err(),
        ] {
            assert!(error.contains(audio_daw::DOC_KEY), "{error}");
        }
        assert_eq!(before, app.session_identity);
        assert_eq!(app.project_path().as_ref(), Some(&a));
        assert_eq!(history, app.document_undo_status(DocumentKind::Sim));
        assert_eq!(app.workspace.interactive.sim.load_kn, 61.5);
        app.open_project(&a).unwrap();
        let fresh = app.session_identity.clone();
        assert_ne!(before, fresh);
        assert!(!app.can_undo_document(DocumentKind::Sim));
        app.new_project().unwrap();
        assert_ne!(before, app.session_identity);
        assert_ne!(fresh, app.session_identity);
        assert!(app.project_path().is_none());
    }
}
