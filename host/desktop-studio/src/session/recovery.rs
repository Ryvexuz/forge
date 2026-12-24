//! Interrupted interactive sessions leave a numbered project next to the
//! original. Starting another session never adopts an old recovery slot.
use super::storage;
use crate::{DesktopStudioApp, SessionIdentity};
use asset_db::AssetId;
use foundation::sha256::sha256;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Persisted edits that can arrive without a new input event. Reading these
/// fields never serializes a document, clones a payload, or consults job history.
#[derive(PartialEq, Eq)]
struct EditRevision {
    session: SessionIdentity,
    documents: u64,
    mesh: Option<u64>,
    material: u64,
    paint: Option<(AssetId, u64, u64)>,
    // A background solve may commit after the input-triggered checkpoint.
    // Compare only the five authored sim_analysis fields, never a surface,
    // result or transient solve counter.
    beam: (usize, bool, u32, u32, u32),
    study_dirty: bool,
}

impl EditRevision {
    fn current(app: &DesktopStudioApp) -> Self {
        let sim = &app.workspace.interactive.sim;
        Self {
            session: app.session_identity.clone(),
            documents: app.project_docs_revision(),
            mesh: app.imported_mesh.as_ref().map(|mesh| mesh.revision),
            material: app.material_generation,
            beam: (
                sim.preset_idx,
                sim.supported_strip,
                sim.load_kn.to_bits(),
                sim.stiffness_gpa.to_bits(),
                sim.length_m.to_bits(),
            ),
            study_dirty: app.study.dirty(),
            paint: app
                .workspace
                .context
                .doc
                .db
                .get_by_uri(super::SOURCE)
                .map(|record| (record.id, record.version, record.content_hash)),
        }
    }
}

type OwnedCopy = (PathBuf, [u8; 32]);

/// How to open a recovery copy, and what it needs to stay readable.
pub(crate) fn open_copy(file: &Path) -> String {
    let mut message = format!(
        "Open the recovery copy with --session \"{}\"",
        file.display()
    );
    if super::archive::selected(file) {
        message.push_str(". Keep the assets folder beside it");
    }
    message
}

fn unchanged_copy(path: &Path, digest: &[u8; 32]) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_file())
        && storage::read(path).is_ok_and(|text| sha256(text.as_bytes()) == *digest)
}

pub struct Recovery {
    project: PathBuf,
    // A partial snapshot never overwrites the last complete one. As with
    // ordinary checkpoints, only files created by this instance are reused.
    complete: Option<OwnedCopy>,
    partial: Option<OwnedCopy>,
    observed: Option<EditRevision>,
    next: Option<Instant>,
    pending: bool,
    closing: bool,
    /// The last mesh reported as too large for the recovery copy.
    omitted_mesh: Option<String>,
    /// Independent files and uncommitted inputs never change which mesh
    /// recovery slot holds the latest session.
    session_notice: Option<String>,
}

impl DesktopStudioApp {
    pub(crate) fn run_startup_preset(&mut self) -> Result<(), String> {
        // The Image preset adds a brush dab to a zero-stroke canvas.
        if self.cli_session_input.is_none() && !self.model_visible && self.graph_draft.is_none() {
            self.run_active_preset()?;
        }
        Ok(())
    }
}

impl Recovery {
    pub fn new(project: &Path) -> Self {
        Self {
            project: project.to_owned(),
            complete: None,
            partial: None,
            observed: None,
            next: None,
            pending: false,
            closing: false,
            omitted_mesh: None,
            session_notice: None,
        }
    }

    /// Establish the baseline before the window's first frame can adopt work.
    pub(crate) fn watching(project: &Path, app: &DesktopStudioApp) -> Self {
        Self {
            observed: Some(EditRevision::current(app)),
            ..Self::new(project)
        }
    }

    /// The project this recovery copy protects.
    pub fn project(&self) -> &Path {
        &self.project
    }

    pub fn path(&self) -> Option<&Path> {
        let current = if self.omitted_mesh.is_some() {
            &self.partial
        } else {
            &self.complete
        };
        current.as_ref().map(|(path, _)| path.as_path())
    }

    pub(crate) fn omission_warning(&self) -> Option<String> {
        let Some(mut warning) = self.omitted_mesh.clone() else {
            return self.session_notice.clone();
        };
        if let Some((path, digest)) = &self.complete
            && unchanged_copy(path, digest)
        {
            warning.push_str(&format!(
                ". Earlier recovery copy retained at \"{}\"",
                path.display()
            ));
        }
        if let Some(notice) = &self.session_notice {
            warning.push_str(". ");
            warning.push_str(notice);
        }
        Some(warning)
    }

    fn suffix(&self) -> &'static str {
        if super::archive::selected(&self.project) {
            ".bsproject"
        } else {
            ".bssession"
        }
    }

    fn slot(&self, index: u16) -> PathBuf {
        let mut name = self.project.as_os_str().to_owned();
        name.push(format!(".recovery-{index:03}{}", self.suffix()));
        PathBuf::from(name)
    }

    /// Recommend the newest valid copy. A missing embedded mesh does not tell
    /// us whether the user removed it or the writer had to omit it. Offer the
    /// older copy with geometry as a separate option in either case.
    pub(crate) fn previous_copies(&self) -> Option<(PathBuf, Option<PathBuf>)> {
        let parent = self
            .project
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let prefix = format!("{}.recovery-", self.project.file_name()?.to_str()?);
        let mut candidates = Vec::new();
        for entry in fs::read_dir(parent).ok()? {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(index) = name
                .to_str()
                .and_then(|s| s.strip_prefix(&prefix))
                .and_then(|s| s.strip_suffix(self.suffix()))
            else {
                continue;
            };
            if index.len() != 3 || !index.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if meta.is_file()
                && let Ok(modified) = meta.modified()
            {
                candidates.push((modified, entry.path()));
            }
        }
        // Prefer the latest usable checkpoint. A torn write or a corrupt
        // document in another slot must not hide the last good copy.
        candidates.sort_unstable();
        let mut valid = candidates
            .into_iter()
            .rev()
            .filter_map(|(_, path)| validate_candidate(&path).ok().map(|mesh| (path, mesh)));
        let (latest, has_mesh) = valid.next()?;
        let older = if has_mesh {
            None
        } else {
            valid.find_map(|(path, mesh)| mesh.then_some(path))
        };
        Some((latest, older))
    }

    #[cfg(test)]
    fn previous(&self) -> Option<PathBuf> {
        self.previous_copies().map(|(latest, _)| latest)
    }

    /// Coalesce input and durable edits published between input events.
    pub fn update(
        &mut self,
        app: &DesktopStudioApp,
        now: Instant,
        input: bool,
    ) -> Result<(), String> {
        self.update_after_frame(app, now, input).map(drop)
    }

    /// Opening the unsaved-work prompt is the last chance to protect a recent
    /// edit before an interruption. Repainting the prompt does no further work.
    pub(crate) fn update_after_frame(
        &mut self,
        app: &DesktopStudioApp,
        now: Instant,
        input: bool,
    ) -> Result<Option<String>, String> {
        let revision = EditRevision::current(app);
        let changed = self.observed.as_ref().is_some_and(|old| *old != revision);
        self.observed = Some(revision);
        let closing = app.confirming_close();
        let opening = closing && !self.closing;
        self.closing = closing;
        self.pending |= changed || opening || (input && !closing);
        if !self.pending
            || (!opening && self.next.is_some_and(|next| now < next))
            || app.workspace.interactive.paint.has_pending_commit()
        {
            return Ok(None);
        }
        self.next = Some(now + Duration::from_secs(2));
        self.checkpoint_with_notice(app)
    }

    /// This is deliberately separate from Save. A recovery point must not
    /// mark the original, a model or a working graph as saved or assigned.
    pub fn checkpoint(&mut self, app: &DesktopStudioApp) -> Result<(), String> {
        self.checkpoint_with_notice(app).map(drop)
    }

    fn checkpoint_with_notice(&mut self, app: &DesktopStudioApp) -> Result<Option<String>, String> {
        crate::audio_mix::local(&self.project)?;
        // Use the same live document capture as Save, including pending
        // drafts, without adopting the result as a saved project or model.
        let capture = if super::archive::selected(&self.project) {
            app.capture_project_to(Some(&self.project))?
        } else {
            app.capture_project_for_save()?
        };
        let mut data = capture.data;
        app.capture_graph_recovery(&mut data, &self.project)?;
        let partial = capture.omitted_mesh.is_some();
        let prior = if partial {
            &self.partial
        } else {
            &self.complete
        };
        let copy = self.publish_copy(
            &data,
            prior.as_ref(),
            partial == self.omitted_mesh.is_some(),
        )?;
        if partial {
            self.partial = Some(copy);
        } else {
            self.complete = Some(copy);
        }
        // A failed capture or publication must leave the previous copy current
        // and preserve a scheduled retry, including its omission diagnostics.
        self.pending = false;
        self.observed = Some(EditRevision::current(app));
        let session_notice = app.session_notice(&data);
        if capture.omitted_mesh != self.omitted_mesh || session_notice != self.session_notice {
            self.omitted_mesh = capture.omitted_mesh;
            self.session_notice = session_notice;
            if let Some(notice) = self.omission_warning() {
                eprintln!("broadsword_studio: recovery copy: {notice}");
                return Ok(Some(notice));
            }
        }
        Ok(None)
    }

    fn publish_copy(
        &self,
        data: &super::StudioSessionData,
        prior: Option<&OwnedCopy>,
        current: bool,
    ) -> Result<OwnedCopy, String> {
        let (path, target) = if let Some((file, previous)) = prior {
            // On switching back from a partial copy, publish even identical
            // bytes so discovery on restart sees the complete copy as newer.
            if current
                && !super::archive::selected(file)
                && *previous == sha256(data.to_text().as_bytes())
                && unchanged_copy(file, previous)
            {
                return Ok((file.clone(), *previous));
            }
            (file.clone(), storage::Target::Matching(*previous))
        } else {
            let file = (1..=999)
                .map(|n| self.slot(n))
                .filter(|path| {
                    self.complete.as_ref().is_none_or(|(file, _)| path != file)
                        && self.partial.as_ref().is_none_or(|(file, _)| path != file)
                })
                .find(|path| {
                    path.symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                })
                .ok_or("No available recovery slot")?;
            (file, storage::Target::Create)
        };
        storage::prepare(&path)?;
        let digest = storage::publish(&path, data, target)?;
        Ok((path, digest))
    }

    /// On a close conflict protect edits since the last periodic checkpoint.
    pub fn finish(&mut self, app: &DesktopStudioApp) -> Result<(), String> {
        if let Err(save) = app.save_session_to_path(&self.project) {
            if let Err(copy) = self.checkpoint(app) {
                return Err(
                    app.report_failed_recovery(format!("{save}. Recovery also failed: {copy}"))
                );
            }
            if let Some(file) = self.path() {
                let mut message = format!("{save}. {}", open_copy(file));
                if let Some(notice) = self.omission_warning() {
                    message.push_str(". ");
                    message.push_str(&notice);
                }
                return Err(message);
            }
            return Err(save);
        }
        // A close-time save must not implicitly discard an unplaced recording
        // or retire the previous checkpoint while another editor still needs it.
        app.check_session_finish()?;
        self.retire()
    }

    pub fn retire(&mut self) -> Result<(), String> {
        // Only retire our own unchanged temporary copy on a successful save
        // or an explicit discard. Keep every pre-existing recovery project.
        for slot in [&mut self.complete, &mut self.partial] {
            if let Some((file, digest)) = slot.as_ref()
                && unchanged_copy(file, digest)
            {
                fs::remove_file(file)
                    .map_err(|e| format!("Could not retire recovery copy: {e}"))?;
            }
            *slot = None;
        }
        self.omitted_mesh = None;
        self.session_notice = None;
        Ok(())
    }
}

/// Validate only the saved data, without installing a project, contacting
/// providers or opening the user's referenced footage, rigs or stages.
/// Return whether the validated copy includes imported geometry.
fn validate_candidate(path: &Path) -> Result<bool, String> {
    let (data, _, digest) = storage::Projects::open(path)?;
    // The legacy settings reader also accepts incomplete sets of fields.
    // Our own writer always emits all settings, even for an empty project.
    if !super::archive::selected(path) && sha256(data.to_text().as_bytes()) != digest {
        return Err("incomplete recovery copy".into());
    }
    if let Some(body) = data.studio_doc(super::IMPORTED_MESH_DOC)
        && let super::StoredMesh::Glb(bytes) = super::parse_imported_mesh(body)?.mesh
    {
        live_link::import_glb_mesh_bytes(&bytes)?;
    }
    crate::material_graph::prepare_math_graph(&data)?;
    crate::asset_gen::studio::prepare_profiles(&data)?;
    let has_mesh = data.studio_doc(super::IMPORTED_MESH_DOC).is_some();
    crate::project_docs::validate_embedded(data)?;
    Ok(has_mesh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio_shell::StudioId;

    #[test]
    fn previous_chooses_the_newest_intact_copy_without_altering_other_slots() {
        use std::time::SystemTime;
        let dir = crate::scratch::create_dir(std::env::temp_dir(), "recovery-candidates");
        let project = dir.join("edits.bssession");
        let app = DesktopStudioApp::new_cpu_preview();
        let recovery = Recovery::new(&project);
        let older = recovery.slot(3);
        let newer = recovery.slot(1);
        let good = app.capture_project().unwrap();
        good.save_to_path(&older).unwrap();
        fs::File::options()
            .write(true)
            .open(&older)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000))
            .unwrap();
        good.save_to_path(&newer).unwrap();
        assert_eq!(recovery.previous(), Some(newer.clone()));
        let original = fs::read(&older).unwrap();
        for bad in [b"invalid".as_slice(), &original[..original.len() / 2]] {
            fs::write(&newer, bad).unwrap();
            assert_eq!(recovery.previous(), Some(older.clone()));
            assert_eq!(fs::read(&newer).unwrap(), bad);
        }
        // A correct outer digest does not guarantee a usable embedded document.
        for key in [
            crate::project_docs::eda_board::DOC_KEY,
            crate::project_docs::cad_part::DOC_KEY,
            crate::project_docs::media_ws::DOC_KEY,
            crate::project_docs::dcc_stage::DOC_KEY,
            crate::project_docs::artifact_index::DOC_KEY,
            crate::asset_gen::PROFILES_STUDIO_DOC_KEY,
            crate::session::IMPORTED_MESH_DOC,
        ] {
            let mut bad = good.clone();
            bad.set_studio_doc(key, "corrupted".into()).unwrap();
            bad.save_to_path(&newer).unwrap();
            assert_eq!(recovery.previous(), Some(older.clone()), "{key}");
        }
        assert_eq!(fs::read(&older).unwrap(), original);
        fs::write(&older, b"truncated").unwrap();
        assert!(recovery.previous().is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn previous_accepts_a_live_draft_with_model_cad_stage_and_editable_media() {
        let dir = crate::scratch::create_dir(std::env::temp_dir(), "recovery-draft-candidate");
        let mut recovery = Recovery::new(&dir.join("draft.bssession"));
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace.interactive.cad.fillet_r_m = 0.011;
        app.workspace.interactive.dcc.scrub_step_sec = 0.125;
        assert!(app.workspace.interactive.media.split_selected_at_playhead());
        app.select_studio(StudioId::Dcc);
        app.run_script_text(
            "model_new\nmodel_set floors 3\ngraph_new\ngraph_add image.solid 0 0 0.25",
        )
        .unwrap();
        recovery.checkpoint(&app).unwrap();
        let candidate = recovery.previous().expect("valid draft not recommended");
        assert_eq!(Some(candidate.as_path()), recovery.path());
        let mut cold = DesktopStudioApp::new_cpu_preview();
        let data = cold.load_session_from_path(&candidate).unwrap();
        assert!(data.model.is_some() && data.graph_draft.is_some());
        for key in [
            crate::project_docs::cad_part::DOC_KEY,
            crate::project_docs::dcc_stage::DOC_KEY,
            crate::project_docs::media_ws::DOC_KEY,
        ] {
            assert!(data.studio_doc(key).is_some(), "{key}");
        }
        assert_eq!(cold.workspace.interactive.dcc.scrub_step_sec, 0.125);
        assert_eq!(
            cold.workspace.interactive.media.clips.len(),
            app.workspace.interactive.media.clips.len()
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opening_an_untouched_paint_project_never_inserts_the_demo_stroke() {
        let dir = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "recovery-paint",
        );
        let file = dir.join("empty.bssession");
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::ImageTexture);
        let workspace = &mut app.workspace;
        workspace
            .interactive
            .paint
            .commit_to_asset_db(&mut workspace.context.doc.db)
            .unwrap();
        assert_eq!(workspace.interactive.paint.stroke_count, 0);
        let pixels = workspace.interactive.paint.pixels.clone();
        let mut r = Recovery::new(&file);
        r.checkpoint(&app).unwrap();
        assert_eq!(r.previous().as_deref(), r.path());
        let mut reopened = DesktopStudioApp::new_cpu_preview();
        reopened.load_session_from_path(r.path().unwrap()).unwrap();
        assert_eq!(reopened.active_studio, StudioId::ImageTexture);
        reopened.run_startup_preset().unwrap();
        assert_eq!(
            reopened.workspace.interactive.paint.stroke_count, 0,
            "demo altered the recovered canvas"
        );
        assert_eq!(reopened.workspace.interactive.paint.pixels, pixels);
        app.run_startup_preset().unwrap();
        assert_eq!(app.workspace.interactive.paint.stroke_count, 1);
        assert_ne!(app.workspace.interactive.paint.pixels, pixels);
    }
}
