//! Saved document baselines and comparisons with the current workspace.

use super::{Digest, StudioDoc};
use crate::{DesktopStudioApp, project_docs, session::StudioSessionData};
use foundation::sha256::{Sha256Hasher, sha256};
use std::collections::BTreeMap;

fn material_digest(data: &StudioSessionData) -> Digest {
    let text = format!(
        "{:?}|{}|{}",
        data.material, data.nodegraph_blend, data.nodegraph_solid
    );
    sha256(text.as_bytes())
}

/// Settings that matter to the saved project. View state (active tab, media
/// playhead) and fields tracked by other categories are left out.
fn settings_digest(data: &StudioSessionData) -> Digest {
    // Copy only the small settings fields, without duplicating a song,
    // mesh, image or model just to discard it.
    let data = StudioSessionData {
        active_studio_idx: 0,
        media_playhead_sec: 0.0,
        cad_solid_idx: 0,
        cad_fillet_r_m: 0.0,
        nodegraph_blend: 0.0,
        nodegraph_solid: 0.0,
        material: None,
        model: None,
        graph_draft: None,
        studio_docs: BTreeMap::new(),
        ..*data
    };
    sha256(data.to_text().as_bytes())
}

pub(super) fn docs_digest(docs: &BTreeMap<String, String>) -> BTreeMap<String, Digest> {
    docs.iter()
        .map(|(name, text)| (name.clone(), sha256(text.as_bytes())))
        .collect()
}

/// Hash the exact little-endian bits of `values` through a fixed buffer.
fn hash_f32_bits(hash: &mut Sha256Hasher, values: &[f32]) {
    let mut bytes = [0u8; 4096];
    for chunk in values.chunks(bytes.len() / 4) {
        for (out, v) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(chunk) {
            out.copy_from_slice(&v.to_bits().to_le_bytes());
        }
        hash.update(&bytes[..chunk.len() * 4]);
    }
}

/// Everything an Image document would save: layer order, properties,
/// pixels and masks, whether or not a layer is visible.
fn image_digest(doc: &crate::studio_shell::ImageDocument) -> Digest {
    use raster::tile::TILE_SIZE;
    let mut hash = Sha256Hasher::new();
    hash.update(&doc.width().to_le_bytes());
    hash.update(&doc.height().to_le_bytes());
    let tiles_x = (doc.width() as usize).div_ceil(TILE_SIZE) as i32;
    let tiles_y = (doc.height() as usize).div_ceil(TILE_SIZE) as i32;
    for layer in doc.layers() {
        hash.update(
            format!(
                "{}|{}|{}|{:?}|{}|{}|{}\n",
                layer.name,
                layer.visible,
                layer.opacity.to_bits(),
                layer.blend_mode,
                layer.default_roughness.to_bits(),
                layer.default_metallic.to_bits(),
                layer.mask.is_some(),
            )
            .as_bytes(),
        );
        let mut tiles: Vec<_> = layer.tiles.tiles().collect();
        tiles.sort_by_key(|(coord, _)| **coord);
        for ((x, y), tile) in tiles {
            hash.update(&x.to_le_bytes());
            hash.update(&y.to_le_bytes());
            hash_f32_bits(&mut hash, tile.pixels().as_flattened());
        }
        if let Some(mask) = &layer.mask {
            for y in 0..tiles_y {
                for x in 0..tiles_x {
                    if let Some(values) = mask.tile_at(x, y) {
                        hash.update(&x.to_le_bytes());
                        hash.update(&y.to_le_bytes());
                        hash_f32_bits(&mut hash, values);
                    }
                }
            }
        }
    }
    hash.finalize()
}

/// Digest of the editable multilayer Image document plus persisted interactive view settings.
fn current_image_doc_digest(app: &DesktopStudioApp) -> Option<Digest> {
    let interactive = &app.workspace.interactive;
    let doc = interactive.editable_image_doc()?;
    let mut bytes = Vec::with_capacity(64);
    bytes.extend_from_slice(&image_digest(doc));
    bytes.extend_from_slice(&(interactive.editable_image_layer_index() as u64).to_le_bytes());
    bytes.extend_from_slice(interactive.image_preview_channel.as_key().as_bytes());
    bytes.push(u8::from(interactive.image_stabilize));
    Some(sha256(&bytes))
}

impl DesktopStudioApp {
    /// Only an unsaved, unedited seed may be recreated from Habit. Keep
    /// actual documents even when they happen to look like the hero.
    pub(crate) fn image_doc_is_fresh_habit_seed(&self) -> bool {
        let interactive = &self.workspace.interactive;
        let Some(doc) = interactive.editable_image_doc() else {
            return false;
        };
        self.project.image_doc.get().is_none()
            && doc.layer_count() == 1
            && !doc.has_active_stroke()
            && doc.undo_len() == 0
            && crate::studio_shell::ImageDocument::from_habit_canvas_scaled(
                &interactive.paint,
                doc.width(),
                doc.height(),
            )
            .is_ok_and(|seed| image_digest(&seed) == image_digest(doc))
    }

    /// Only the authored layer data is input to the live PBR bridge.
    pub(crate) fn image_layer_digest(&self) -> Option<Digest> {
        self.workspace
            .interactive
            .editable_image_doc()
            .map(image_digest)
    }

    /// The managed entries are recaptured from the live workspace separately.
    pub(crate) fn unmanaged_project_docs(&self) -> BTreeMap<String, String> {
        self.project
            .docs
            .borrow()
            .iter()
            .filter(|(name, _)| !project_docs::PROJECT_DOC_KEYS.contains(&name.as_str()))
            .map(|(name, text)| (name.clone(), text.clone()))
            .collect()
    }

    /// Document categories with edits that are not in the saved project.
    pub fn dirty_documents(&self) -> Vec<StudioDoc> {
        let mut dirty = Vec::new();
        let state = &self.project;
        match self.capture_assigned_settings() {
            Ok(data) => {
                if state.material.get() != Some(material_digest(&data)) {
                    dirty.push(StudioDoc::Material);
                }
                if state.settings.get() != Some(settings_digest(&data)) {
                    dirty.push(StudioDoc::Settings);
                }
            }
            Err(_) => dirty.push(StudioDoc::Material),
        }
        let interactive = &self.workspace.interactive;
        let dirty_image = match state.image_doc.get() {
            Some(saved) => interactive.editable_image_doc().is_none_or(|doc| {
                doc.has_active_stroke() || current_image_doc_digest(self) != Some(saved)
            }),
            None => {
                interactive.editable_image_doc().is_some() && !self.image_doc_is_fresh_habit_seed()
            }
        };
        if dirty_image {
            dirty.push(StudioDoc::ImageDoc);
        }
        // The `audio_daw` project document holds the step pattern and the
        // whole DAW v2 project, so a project save also saves DAW v2 edits.
        let saved_audio = state.audio.borrow().clone().unwrap_or(None);
        match project_docs::audio_daw::tracking_digest(self) {
            Ok(current) if current == saved_audio => {}
            _ => dirty.push(StudioDoc::Daw),
        }
        let saved_geo = state.geo.borrow().clone().unwrap_or(None);
        match project_docs::geo_scene::dirty_digest(self) {
            Ok(current) if current == saved_geo => {}
            _ => dirty.push(StudioDoc::Geo),
        }
        let saved_scrub_step = state.dcc_scrub_step.get().unwrap_or(0.25_f64.to_bits());
        let dcc_step_dirty = interactive.dcc.scrub_step_sec.to_bits() != saved_scrub_step;
        let dcc_session_dirty = if let Some(session) = interactive.dcc.session() {
            let mut saved = state.dcc.borrow_mut();
            if saved.is_none() {
                // Nothing was saved or loaded: compare with a fresh stage.
                *saved = crate::dcc_stage::DccStageSession::new()
                    .ok()
                    .map(|fresh| fresh.state);
            }
            saved.as_ref() != Some(&session.state)
        } else {
            state.dcc.borrow().is_some()
        };
        if dcc_session_dirty || dcc_step_dirty {
            dirty.push(StudioDoc::DccStage);
        }
        match project_docs::cad_part::state_digest(self) {
            Ok(digest) if state.cad.get() == Some(digest) => {}
            _ => dirty.push(StudioDoc::Cad),
        }
        let saved_media = state.media.get().unwrap_or(None);
        match project_docs::media_ws::dirty_digest(self) {
            Ok(current) if current == saved_media => {}
            _ => dirty.push(StudioDoc::Media),
        }
        if self.study.dirty() {
            dirty.push(StudioDoc::Study);
        }
        if self.eda_dirty() {
            dirty.push(StudioDoc::Eda);
        }
        if interactive.motor.dirty() {
            dirty.push(StudioDoc::Motor);
        }
        let saved_sim = state.sim.get().unwrap_or(None);
        match project_docs::sim_analysis::dirty_digest(self) {
            Ok(current) if current == saved_sim => {}
            _ => dirty.push(StudioDoc::SimAnalysis),
        }
        if self.dev_workspace_dirty() {
            dirty.push(StudioDoc::DevWorkspace);
        }
        if self.level_dirty() {
            dirty.push(StudioDoc::Terrain);
        }
        if self.imported_mesh_dirty() {
            dirty.push(StudioDoc::ImportedMesh);
        }
        // Retained document bodies change only on installation or explicit
        // edits. Never scan a large saved image or song on each UI refresh.
        let docs = state.doc_digests.borrow();
        let saved = state.saved_docs.borrow();
        for (name, digest) in docs.iter() {
            if saved.get(name) != Some(digest) {
                dirty.push(Self::doc_category(name));
            }
        }
        if saved.keys().any(|name| !docs.contains_key(name)) {
            dirty.push(StudioDoc::Settings);
        }
        dirty.sort();
        dirty.dedup();
        dirty
    }

    pub(super) fn imported_mesh_revision(&self) -> Option<u64> {
        self.imported_mesh.as_ref().map(|mesh| mesh.revision)
    }

    pub(super) fn imported_mesh_dirty(&self) -> bool {
        self.imported_mesh_revision() != self.project.imported_mesh.get()
    }

    fn doc_category(name: &str) -> StudioDoc {
        use StudioDoc::*;
        [
            Material,
            Settings,
            ImageDoc,
            Daw,
            DccStage,
            Cad,
            Media,
            Study,
            Eda,
            Motor,
            SimAnalysis,
            DevWorkspace,
            Geo,
            Terrain,
            ImportedMesh,
        ]
        .into_iter()
        .find(|doc| doc.doc_name() == name)
        .unwrap_or(Settings)
    }

    /// EDA state is saved when it matches the last project save or load (the
    /// `eda_board` project document), or when the copper matches a board file
    /// saved or opened since and the `.bspcb2` board document matches its file.
    pub(super) fn eda_dirty(&self) -> bool {
        let saved = self.project.eda.get().unwrap_or(None);
        let in_project =
            matches!(project_docs::eda_board::dirty_digest(self), Ok(current) if current == saved);
        let in_files =
            self.saved_copper.is_some() && !self.eda_copper_dirty() && !self.eda_doc_dirty();
        !(in_project || in_files)
    }

    fn dev_workspace_dirty(&self) -> bool {
        let saved = self.project.dev.get().unwrap_or(None);
        !matches!(project_docs::dev_workspace::dirty_digest(self), Ok(current) if current == saved)
    }

    /// Scanning the Forge crates when DevSelfHost first opens is not an edit:
    /// a clean workspace stays clean.
    pub(crate) fn rebaseline_dev_workspace_if(&self, was_clean: bool) {
        if was_clean {
            self.project
                .dev
                .set(project_docs::dev_workspace::dirty_digest(self).ok());
        }
    }

    pub(crate) fn dev_workspace_clean(&self) -> bool {
        !self.dev_workspace_dirty()
    }

    pub(super) fn eda_doc_dirty(&self) -> bool {
        self.eda_board_doc.as_ref().is_some_and(|doc| {
            doc.revision_sha256().ok().as_ref() != self.project.eda_doc.borrow().as_ref()
        })
    }

    /// The `.bspcb2` board document now matches a file on disk.
    pub(crate) fn mark_eda_doc_saved(&self) {
        *self.project.eda_doc.borrow_mut() = self
            .eda_board_doc
            .as_ref()
            .and_then(|doc| doc.revision_sha256().ok());
    }

    /// Startup content (demo dab, demo course, CLI imports) is the clean
    /// baseline for every category.
    pub(crate) fn mark_startup_baseline(&self) {
        self.mark_project_saved();
        self.mark_level_saved();
        self.mark_eda_doc_saved();
    }

    pub fn project_is_dirty(&self) -> bool {
        !self.unsaved_documents().is_empty()
    }

    /// A model or recovered draft can arrive without a material. Do not
    /// discard a stroke or a live canvas that has never been saved.
    pub(crate) fn check_artwork_removal(&self) -> Result<(), String> {
        let paint = &self.workspace.interactive.paint;
        let message = "Save your artwork before replacing it";
        if paint.has_pending_commit() {
            return Err(message.into());
        }
        if self
            .workspace
            .context
            .doc
            .db
            .get_by_uri(crate::session::SOURCE)
            .is_none()
        {
            if self.proc_graph.authored
                || paint.stroke_count != 0
                || paint.pixels
                    != crate::studio_shell::interactive::TexturePaintCanvas::default().pixels
            {
                return Err(message.into());
            }
            return Ok(());
        }
        let data = self
            .capture_material_settings()
            .map_err(|e| format!("{message}. {e}"))?;
        let current = Some(material_digest(&data));
        if self.project.material.get() == current {
            return Ok(());
        }
        Err(message.into())
    }

    /// A settings-only import keeps the active canvas. It cannot establish a
    /// new save point for artwork absent from the imported file.
    pub(crate) fn mark_loaded_project_saved(&self, data: &StudioSessionData) {
        let retained = data.is_settings_only()
            && self
                .workspace
                .context
                .doc
                .db
                .get_by_uri(crate::session::SOURCE)
                .is_some();
        let baseline = self.project.material.get();
        self.mark_project_saved();
        if retained {
            self.project.material.set(baseline);
        }
    }

    /// Record the current state as the saved project baseline.
    pub(crate) fn mark_project_saved(&self) {
        if let Ok(data) = self.capture_assigned_settings() {
            self.project_saved_as(&data);
        }
        self.project
            .imported_mesh
            .set(self.imported_mesh_revision());
    }

    pub(super) fn project_saved_as(&self, data: &StudioSessionData) {
        let state = &self.project;
        state.material.set(Some(material_digest(data)));
        state.settings.set(Some(settings_digest(data)));
        state.image_doc.set(current_image_doc_digest(self));
        state
            .cad
            .set(project_docs::cad_part::state_digest(self).ok());
        self.mark_dcc_stage_saved();
        state
            .media
            .set(project_docs::media_ws::dirty_digest(self).ok());
        state
            .sim
            .set(project_docs::sim_analysis::dirty_digest(self).ok());
        state
            .dev
            .set(project_docs::dev_workspace::dirty_digest(self).ok());
        state
            .eda
            .set(project_docs::eda_board::dirty_digest(self).ok());
        *state.audio.borrow_mut() = project_docs::audio_daw::tracking_digest(self).ok();
        *state.geo.borrow_mut() = project_docs::geo_scene::dirty_digest(self).ok();
        state
            .saved_docs
            .borrow_mut()
            .clone_from(&state.doc_digests.borrow());
    }

    pub(crate) fn note_material_capture(&self, data: &StudioSessionData) {
        if self.project.pinning.get() {
            self.project.pinned.set(Some(material_digest(data)));
        }
    }

    /// A Habit level save that creates the level's artwork writes the
    /// captured paint and material into the level file, so that material is
    /// saved. Play keeps its artwork in memory only.
    pub(crate) fn habit_action_tracked(
        &mut self,
        action: crate::habit_editor::Action,
    ) -> Result<(), String> {
        let saving = action == crate::habit_editor::Action::Save;
        self.project.pinning.set(saving);
        self.project.pinned.set(None);
        let result = self.habit_action(action);
        self.project.pinning.set(false);
        if let (Ok(()), Some(digest)) = (&result, self.project.pinned.take()) {
            self.project.material.set(Some(digest));
        }
        result
    }

    /// The DCC stage now matches a stage file or project on disk.
    pub(crate) fn mark_dcc_stage_saved(&self) {
        *self.project.dcc.borrow_mut() = self
            .workspace
            .interactive
            .dcc
            .session()
            .map(|session| session.state.clone());
        self.project.dcc_scrub_step.set(Some(
            self.workspace.interactive.dcc.scrub_step_sec.to_bits(),
        ));
    }

    pub(crate) fn remember_close_names(&self) -> bool {
        let names = self.unsaved_documents();
        let any = !names.is_empty();
        *self.project.close_names.borrow_mut() = names;
        any
    }

    pub(crate) fn close_names(&self) -> Vec<&'static str> {
        self.project.close_names.borrow().clone()
    }
}

#[cfg(test)]
mod image_digest_tests {
    use super::image_digest;
    use crate::studio_shell::{ImageDocument, ImageLayer};
    use foundation::sha256::sha256;
    use raster::{
        layer::BlendMode,
        mask::Mask,
        tile::{TILE_PIXEL_COUNT, Tile},
    };

    /// The streamed digest covers the same bytes, in the same order, as one
    /// contiguous buffer.
    #[test]
    fn streamed_image_digest_matches_the_contiguous_bytes() {
        let pixels = |seed: usize| -> Vec<[f32; 4]> {
            (0..TILE_PIXEL_COUNT)
                .map(|i| {
                    let v = ((i * 31 + seed) % 509) as f32 / 1024.0;
                    [v, v * 0.5, v * 0.25, 0.75]
                })
                .collect()
        };
        let values: Vec<f32> = (0..TILE_PIXEL_COUNT)
            .map(|i| (i % 997) as f32 / 997.0)
            .collect();
        let mut painted = ImageLayer::new("Painted", BlendMode::Normal, 0.5).unwrap();
        // Written out of order: the digest sorts tiles by coordinate.
        for (x, y) in [(1, 1), (0, 0), (1, 0)] {
            let tile = Tile::from_pixels(pixels((x + 2 * y) as usize)).unwrap();
            painted.tiles.write_tile(x, y, tile);
        }
        let mut mask = Mask::new();
        mask.write_tile(1, 0, values.clone()).unwrap();
        painted.mask = Some(mask);
        let empty = ImageLayer::new("Empty", BlendMode::Normal, 1.0).unwrap();
        let doc = ImageDocument::from_restored_parts(300, 270, vec![painted, empty], 0).unwrap();

        let mut bytes = Vec::<u8>::new();
        bytes.extend(300u32.to_le_bytes());
        bytes.extend(270u32.to_le_bytes());
        for (layer, tiles) in doc
            .layers()
            .iter()
            .zip([&[(0i32, 0i32), (1, 0), (1, 1)][..], &[]])
        {
            let head = format!(
                "{}|true|{}|Normal|{}|{}|{}\n",
                layer.name,
                layer.opacity.to_bits(),
                layer.default_roughness.to_bits(),
                layer.default_metallic.to_bits(),
                layer.mask.is_some(),
            );
            bytes.extend(head.as_bytes());
            for &(x, y) in tiles {
                bytes.extend(x.to_le_bytes());
                bytes.extend(y.to_le_bytes());
                for v in pixels((x + 2 * y) as usize).iter().flatten() {
                    bytes.extend(v.to_bits().to_le_bytes());
                }
            }
            if layer.mask.is_some() {
                bytes.extend(1i32.to_le_bytes());
                bytes.extend(0i32.to_le_bytes());
                for v in &values {
                    bytes.extend(v.to_bits().to_le_bytes());
                }
            }
        }
        assert_eq!(image_digest(&doc), sha256(&bytes));
    }
}
