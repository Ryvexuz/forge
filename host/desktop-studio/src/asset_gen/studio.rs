//! Script verbs and project hooks that make the asset-generation panel, persisted provider
//! profiles and the material/scene bridge reachable from a live [`DesktopStudioApp`].
//!
//! Verbs (all `asset_gen_*`, plus `query asset_gen` and `query asset_gen_panel`):
//!
//! | verb | effect |
//! | --- | --- |
//! | `asset_gen_config <file>` | load a `forge-model --asset-gen-config` file and apply it |
//! | `asset_gen_profiles_load [file]` | load `asset_gen_profiles.json` (project folder by default) |
//! | `asset_gen_profiles_save [file]` | write the live providers back to the sidecar |
//! | `asset_gen_provider <id>` | select the active provider |
//! | `asset_gen_generate <w> <h> <seed> <prompt...>` | Generate Image tab submit |
//! | `asset_gen_to_3d <job_id> [glb\|obj]` | Image to 3D tab submit from a finished image job |
//! | `asset_gen_poll` | poll running jobs |
//! | `asset_gen_import <job_id> <artifact_index> <target>` | stage an artifact into a workspace |
//! | `asset_gen_import_saved <out_root> <tool_result.json> <artifact_index> <target>` | import an artifact the `asset_gen` MCP tool saved |
//! | `asset_gen_apply_material <asset_uri> [slot]` | apply an imported PNG to a material slot |
//! | `asset_gen_apply_scene <asset_uri>` | place an imported GLB/OBJ in the scene |
//!
//! `<job_id>` may be `last` (the newest queued job) and `<asset_uri>` may be `last` (the newest
//! import), so scripts can chain verbs without knowing provider-assigned IDs.
//!
//! Provider profiles travel with the project as the `asset_gen_profiles` studio document and
//! are validated before a project load mutates anything.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use agent_api::asset_gen::config::AssetGenConfig;
use agent_api::asset_gen::{
    AssetGenArtifactKind, AssetGenJobId, AssetGenJobState, AssetGenRegistry, OFFLINE_PROVIDER_ID,
};
use asset_db::AssetKind;
use foundation::json::{JsonValue, parse_json, to_json_compact};
use foundation::sha256::sha256_hex;

use super::bridge::read_staged_snapshot;
use super::import::ArtifactFile;
use super::{
    ArtifactImporter, AssetGenPanelAction, AssetGenPanelEvent, AssetGenPanelTab,
    AssetGenProfileStore, AssetGenStudioController, AssetImportRecord, BridgeLimits,
    MaterialTextureSlot, PROFILES_STUDIO_DOC_KEY, SavedArtifactRef, SceneMeshFormat,
    StudioImportTarget, plan_material_texture, plan_scene_object,
};
use crate::DesktopStudioApp;
use crate::import_scene::PreparedMesh;
use crate::session::{ImportedMeshDoc, StoredMesh, StudioSessionData};

/// Largest MCP tool-result JSON accepted by `asset_gen_import_saved`.
const MAX_TOOL_RESULT_BYTES: u64 = 1 << 20;
/// Staging folder for imported artifacts, inside the project (material library) folder.
const STAGING_DIR: &str = "asset_gen";
const HERO_URI: &str = "textures://hero/painted_albedo.png";

/// Studio asset-generation state owned by the app: the panel controller and the provider
/// profiles that are saved with the project. Both default to the offline provider.
#[derive(Default)]
pub(crate) struct AssetGenHost {
    pub(crate) controller: AssetGenStudioController,
    pub(crate) profiles: AssetGenProfileStore,
}

/// Profiles read from a project, validated and built before any app state changes.
pub(crate) struct PreparedAssetGenProfiles {
    profiles: AssetGenProfileStore,
    registry: AssetGenRegistry,
}

/// Phase 1 of a project load: parse the `asset_gen_profiles` document (if any) and build its
/// registry. Nothing is spawned or contacted.
pub(crate) fn prepare_profiles(
    data: &StudioSessionData,
) -> Result<PreparedAssetGenProfiles, String> {
    let profiles = match data.studio_doc(PROFILES_STUDIO_DOC_KEY) {
        Some(payload) => AssetGenProfileStore::from_studio_doc(PROFILES_STUDIO_DOC_KEY, payload)
            .map_err(|e| format!("project document '{PROFILES_STUDIO_DOC_KEY}' invalid: {e}"))?,
        None => AssetGenProfileStore::offline_default(),
    };
    let registry = profiles
        .build_controller_registry()
        .map_err(|e| format!("project document '{PROFILES_STUDIO_DOC_KEY}' invalid: {e}"))?;
    Ok(PreparedAssetGenProfiles { profiles, registry })
}

fn parse_target(name: &str) -> Result<StudioImportTarget, String> {
    StudioImportTarget::ALL
        .into_iter()
        .find(|t| t.as_str() == name)
        .ok_or_else(|| {
            let all: Vec<&str> = StudioImportTarget::ALL.iter().map(|t| t.as_str()).collect();
            format!(
                "unknown import target '{name}' (expected {})",
                all.join("|")
            )
        })
}

fn parse_num<T: std::str::FromStr>(raw: &str, what: &str) -> Result<T, String> {
    raw.parse().map_err(|_| format!("invalid {what} '{raw}'"))
}

fn expect_job(event: AssetGenPanelEvent) -> Result<String, String> {
    match event {
        AssetGenPanelEvent::JobSubmitted { job_id, state } => {
            Ok(format!("{job_id};state={}", state.as_str()))
        }
        AssetGenPanelEvent::Error(e) => Err(e),
        other => Err(format!("unexpected panel event {other:?}")),
    }
}

fn expect_updated(event: AssetGenPanelEvent) -> Result<(), String> {
    match event {
        AssetGenPanelEvent::Error(e) => Err(e),
        _ => Ok(()),
    }
}

/// Nearest-neighbour resample of `src` (`sw` x `sh`) to `dw` x `dh`.
fn resample_nearest(src: &[[u8; 4]], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<[u8; 4]> {
    let mut out = Vec::with_capacity(dw * dh);
    for y in 0..dh {
        let sy = y * sh / dh;
        for x in 0..dw {
            out.push(src[sy * sw + x * sw / dw]);
        }
    }
    out
}

struct GeneratedMesh {
    record: AssetImportRecord,
    source: ArtifactFile,
    format: SceneMeshFormat,
    mesh: PreparedMesh,
    bytes: Vec<u8>,
}

impl DesktopStudioApp {
    /// The asset-generation panel controller (providers, jobs, imports).
    pub fn asset_gen(&self) -> &AssetGenStudioController {
        &self.asset_gen.controller
    }

    /// Mutable panel controller, for UI dispatch.
    pub fn asset_gen_mut(&mut self) -> &mut AssetGenStudioController {
        &mut self.asset_gen.controller
    }

    /// Provider profiles currently applied and saved with the project.
    pub fn asset_gen_profiles(&self) -> &AssetGenProfileStore {
        &self.asset_gen.profiles
    }

    /// Phase 2 of a project load: install validated profiles. Infallible.
    pub(crate) fn install_asset_gen_profiles(&mut self, prepared: PreparedAssetGenProfiles) {
        // Even an in-place reload of the same path starts a new project session.
        // Discard the old prompt and source images as well as its jobs and imports.
        self.asset_gen = AssetGenHost {
            controller: AssetGenStudioController::from_profiles(prepared.registry),
            profiles: prepared.profiles,
        };
    }

    /// Applies `profiles` to the panel and stages them as the project's provider document.
    pub fn apply_asset_gen_profiles(
        &mut self,
        profiles: AssetGenProfileStore,
    ) -> Result<(), String> {
        let registry = profiles
            .build_controller_registry()
            .map_err(|e| e.to_string())?;
        self.update_asset_gen_profiles(profiles, |controller, _| {
            controller.replace_registry(registry);
            Ok(())
        })
    }

    /// Stage the document before changing the live selection or publishing a sidecar.
    /// Only the controller is available to the operation, so the prior document is
    /// guaranteed to fit if we need to put it back.
    fn update_asset_gen_profiles(
        &mut self,
        profiles: AssetGenProfileStore,
        apply: impl FnOnce(&mut AssetGenStudioController, &AssetGenProfileStore) -> Result<(), String>,
    ) -> Result<(), String> {
        let key = PROFILES_STUDIO_DOC_KEY;
        let payload = profiles.to_json_canonical().map_err(|e| e.to_string())?;
        let previous = self.project_doc(key);
        self.set_project_doc(key, payload)?;
        if let Err(error) = apply(&mut self.asset_gen.controller, &profiles) {
            if let Some(previous) = previous {
                self.set_project_doc(key, previous)?;
            } else {
                let _ = self.remove_project_doc(key);
            }
            return Err(error);
        }
        self.asset_gen.profiles = profiles;
        Ok(())
    }

    fn select_asset_gen_provider(&mut self, id: &str) -> Result<(), String> {
        let select = |controller: &mut AssetGenStudioController| {
            expect_updated(controller.dispatch(AssetGenPanelAction::SelectProvider(id.to_owned())))
        };
        let mut profiles = self.asset_gen.profiles.clone();
        if profiles.providers.iter().any(|p| p.id == id) {
            profiles.active = Some(id.to_owned());
        } else if id == OFFLINE_PROVIDER_ID {
            // The built-in offline fallback can be selected without a profile entry.
            profiles.active = None;
        } else {
            // An explicitly registered provider can be local to this controller.
            return select(&mut self.asset_gen.controller);
        }
        self.update_asset_gen_profiles(profiles, |controller, _| select(controller))
    }

    fn asset_gen_project_dir(&self) -> PathBuf {
        self.material_library_dir()
    }

    fn find_asset_gen_import(&self, uri: &str) -> Result<AssetImportRecord, String> {
        if uri == "last" {
            return self
                .asset_gen
                .controller
                .imported_assets()
                .last()
                .cloned()
                .ok_or_else(|| "no imported asset yet".to_string());
        }
        self.asset_gen
            .controller
            .imported_assets()
            .iter()
            .rev()
            .find(|r| r.asset_uri == uri)
            .cloned()
            .ok_or_else(|| format!("no imported asset '{uri}' (use asset_gen_import first)"))
    }

    fn resolve_asset_gen_job(&self, job: &str) -> Result<&super::TrackedAssetGenJob, String> {
        let panel = &self.asset_gen.controller;
        let id = if job == "last" {
            panel
                .jobs()
                .last()
                .ok_or_else(|| "job 'last' not found".to_string())?
                .job_id
                .clone()
        } else {
            AssetGenJobId::from(job)
        };
        let index = panel.tracked_job_index(None, &id)?;
        Ok(&panel.jobs()[index])
    }

    fn check_asset_gen_destination(
        &self,
        target: StudioImportTarget,
        filename: &str,
    ) -> Result<PathBuf, String> {
        let name = ArtifactImporter::sanitize_filename(filename).map_err(|e| e.to_string())?;
        let dir = self.asset_gen_project_dir().join(STAGING_DIR);
        if let Some(policy) = &self.session_files.policy {
            policy.check(&dir.join(target.as_str()).join(name))?;
        }
        Ok(dir)
    }

    fn with_project_staging<T>(
        &mut self,
        dir: PathBuf,
        import: impl FnOnce(&mut AssetGenStudioController) -> Result<T, String>,
    ) -> Result<T, String> {
        let controller = &mut self.asset_gen.controller;
        let previous = controller.staging_dir().map(Path::to_owned);
        controller.set_staging_dir(Some(dir));
        import(controller).inspect_err(|_| controller.set_staging_dir(previous))
    }

    fn check_generated_source(&self, record: &AssetImportRecord) -> Result<(), String> {
        let path = record
            .saved_path
            .as_deref()
            .ok_or("imported artifact was not staged to disk")?;
        let dir = self
            .asset_gen
            .controller
            .staging_dir()
            .ok_or("missing staging directory")?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("missing staging filename")?;
        if dir.join(record.target.as_str()).join(name) != path
            || ArtifactImporter::asset_uri(record.target, name) != record.asset_uri
        {
            return Err("generated artifact no longer belongs to this staging directory".into());
        }
        if let Some(policy) = &self.session_files.policy {
            policy.check(path)?;
        }
        Ok(())
    }

    fn check_generated_adoption(
        &self,
        record: &AssetImportRecord,
        source: &mut ArtifactFile,
        kind: AssetKind,
        payload: &[u8],
    ) -> Result<(), String> {
        if self.find_asset_gen_import(&record.asset_uri)? != *record {
            return Err("generated import changed before adoption".into());
        }
        self.check_generated_source(record)?;
        if let Some(old) = self.workspace.context.doc.db.get_by_uri(&record.asset_uri)
            && (old.kind != kind
                || old.metadata.get("source").map(String::as_str) != Some("asset_gen")
                || old.metadata.get("sha256") != Some(&record.sha256_hex)
                || old.payload.as_slice() != payload)
        {
            return Err(format!(
                "{} is already in use by another asset",
                record.asset_uri
            ));
        }
        source.verify(record.byte_len, &record.sha256_hex)
    }

    /// Applies an imported PNG to a material slot. Color slots (`base_color`, `albedo`)
    /// replace the live hero canvas as one undoable paint stroke that is kept through graph
    /// edits and saved with the project; every slot is also published to the asset database
    /// under the import's URI.
    pub fn apply_generated_texture(
        &mut self,
        uri: &str,
        slot: MaterialTextureSlot,
    ) -> Result<String, String> {
        let record = self.find_asset_gen_import(uri)?;
        let limits = BridgeLimits::default();
        self.check_generated_source(&record)?;
        let (bytes, mut source) =
            read_staged_snapshot(&record, &limits).map_err(|e| e.to_string())?;
        let plan =
            plan_material_texture(&record, &bytes, slot, &limits).map_err(|e| e.to_string())?;
        let live = matches!(
            slot,
            MaterialTextureSlot::BaseColor | MaterialTextureSlot::Albedo
        );
        if live {
            self.check_graph_edit()?;
            // check_graph_edit only checks a canvas with an authored graph.
            if !self.proc_graph.authored {
                self.workspace
                    .interactive
                    .paint
                    .check_source(&self.workspace.context.doc.db)?;
            }
        }
        let meta = BTreeMap::from([
            ("width".to_string(), plan.width.to_string()),
            ("height".to_string(), plan.height.to_string()),
            ("format".to_string(), "rgba8".to_string()),
            ("slot".to_string(), slot.as_str().to_string()),
            ("source".to_string(), "asset_gen".to_string()),
            ("sha256".to_string(), plan.sha256_hex.clone()),
        ]);
        let mut reply = format!(
            "slot={};uri={};size={}x{}",
            slot.as_str(),
            plan.asset_uri,
            plan.width,
            plan.height
        );
        if live {
            // A failed hero commit must leave both slots, paint history, DB
            // event queues, selection and the active editor untouched.
            let mut db = self.workspace.context.doc.db.clone();
            let mut paint = self.workspace.interactive.paint.clone();
            let pixels = resample_nearest(
                plan.pixels(),
                plan.width as usize,
                plan.height as usize,
                paint.width,
                paint.height,
            );
            paint.begin_stroke();
            for index in 0..pixels.len() {
                paint.mark_override(index);
            }
            paint.pixels = pixels;
            let version = paint.commit_to_asset_db(&mut db)?;
            self.check_generated_adoption(&record, &mut source, AssetKind::Texture, &plan.rgba8)?;
            db.upsert(&plan.asset_uri, AssetKind::Texture, plan.rgba8, meta);
            self.activate_paint_tools();
            self.workspace.context.doc.db = db;
            self.workspace.interactive.paint = paint;
            self.workspace.context.selected_uri = Some(HERO_URI.to_string());
            self.refresh_active_hero();
            self.mode_status = format!("generated texture {} -> hero v{version}", plan.asset_uri);
            reply.push_str(&format!(";hero_version={version}"));
        } else {
            self.check_generated_adoption(&record, &mut source, AssetKind::Texture, &plan.rgba8)?;
            self.workspace.context.doc.db.upsert(
                &plan.asset_uri,
                AssetKind::Texture,
                plan.rgba8,
                meta,
            );
        }
        Ok(reply)
    }

    /// Places an imported GLB or OBJ mesh in the live scene (VisBuffer, DCC preview and game
    /// package) through the shared decoder, at the plan's identity placement.
    pub fn apply_generated_mesh(&mut self, uri: &str) -> Result<String, String> {
        let ready = self.prepare_generated_mesh(uri)?;
        self.adopt_generated_mesh(ready)
    }

    fn prepare_generated_mesh(&self, uri: &str) -> Result<GeneratedMesh, String> {
        let record = self.find_asset_gen_import(uri)?;
        self.check_generated_source(&record)?;
        let limits = BridgeLimits::default();
        let (bytes, source) = read_staged_snapshot(&record, &limits).map_err(|e| e.to_string())?;
        let plan = plan_scene_object(&record, &bytes, None, &limits).map_err(|e| e.to_string())?;
        let name = plan
            .source_path
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .ok_or("missing staging filename")?
            .to_owned();
        // Both the shared scene decoder and the DB receive these verified
        // bytes. A path is never used to re-fetch mesh data after validation.
        let mesh = match plan.format {
            SceneMeshFormat::Glb => PreparedMesh::glb(name, bytes.clone())?,
            SceneMeshFormat::Obj => {
                let obj = std::str::from_utf8(&bytes).map_err(|err| err.to_string())?;
                let doc = ImportedMeshDoc {
                    name,
                    shown: true,
                    mesh: StoredMesh::Obj(adaptive_geom::SourceMesh::from_obj_str(obj)?),
                };
                PreparedMesh::prepare(doc, || Ok(()))?
            }
        };
        Ok(GeneratedMesh {
            record,
            source,
            format: plan.format,
            mesh,
            bytes,
        })
    }

    fn adopt_generated_mesh(&mut self, ready: GeneratedMesh) -> Result<String, String> {
        let GeneratedMesh {
            record,
            mut source,
            format,
            mesh,
            bytes,
        } = ready;
        let format = format.as_str();
        let meta = BTreeMap::from([
            ("format".to_string(), format.to_string()),
            ("source".to_string(), "asset_gen".to_string()),
            ("sha256".to_string(), record.sha256_hex.clone()),
        ]);
        self.check_generated_adoption(&record, &mut source, AssetKind::Mesh, &bytes)?;
        self.workspace
            .context
            .doc
            .db
            .upsert(&record.asset_uri, AssetKind::Mesh, bytes, meta);
        self.install_imported_mesh(mesh, true);
        self.mode_status = format!("generated mesh {} placed in scene", record.asset_uri);
        self.append_glb_notice();
        Ok(format!(
            "uri={};format={format};sha256={}",
            record.asset_uri, record.sha256_hex
        ))
    }

    fn asset_gen_import_saved(
        &mut self,
        out_root: &Path,
        tool_result: &Path,
        index: usize,
        target: StudioImportTarget,
    ) -> Result<AssetImportRecord, String> {
        if let Some(policy) = &self.session_files.policy {
            policy.check_folder(out_root)?;
            policy.check(tool_result)?;
        }
        let read_error = |e| format!("cannot read {}: {e}", tool_result.display());
        let meta = std::fs::symlink_metadata(tool_result).map_err(read_error)?;
        if !meta.is_file()
            || crate::agent_studio_tools::access::is_link(&meta)
            || meta.len() > MAX_TOOL_RESULT_BYTES
        {
            return Err(format!(
                "{} must be a regular file of at most {MAX_TOOL_RESULT_BYTES} bytes",
                tool_result.display()
            ));
        }
        let mut text = String::new();
        std::fs::File::open(tool_result)
            .map_err(read_error)?
            .take(MAX_TOOL_RESULT_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(read_error)?;
        if text.len() as u64 > MAX_TOOL_RESULT_BYTES {
            return Err("tool result grew above the size limit while reading".into());
        }
        let json = parse_json(&text).map_err(|e| format!("invalid tool result JSON: {e}"))?;
        let job = json
            .get("job_id")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("tool result has no job_id")?;
        if json
            .get("ok")
            .is_some_and(|value| !matches!(value, JsonValue::Bool(true)))
            || json
                .get("state")
                .is_some_and(|value| value.as_str() != Some(AssetGenJobState::Succeeded.as_str()))
        {
            return Err("tool result is not a completed success".into());
        }
        let entries = json
            .get("artifacts")
            .and_then(JsonValue::as_array)
            .filter(|entries| index < entries.len())
            .ok_or_else(|| format!("tool result has no artifact {index}"))?;

        // Scope every descriptor and the selected destination before reading
        // any source bytes. Never infer which artifact the user selected.
        let mut saved = Vec::with_capacity(entries.len());
        for entry in entries {
            let mut member = SavedArtifactRef::from_tool_json(entry).map_err(|e| e.to_string())?;
            ArtifactImporter::sanitize_filename(&member.filename).map_err(|e| e.to_string())?;
            if let Some(policy) = &self.session_files.policy {
                member.saved_path =
                    std::path::absolute(&member.saved_path).map_err(|e| e.to_string())?;
                policy.check_source(out_root, &member.saved_path)?;
            }
            saved.push(member);
        }
        let selected = &saved[index];
        ArtifactImporter::validate_compatibility(selected.kind, target)
            .map_err(|e| e.to_string())?;
        let dir = self.check_asset_gen_destination(target, &selected.filename)?;
        // Verify siblings one at a time before loading the selected member.
        // No output directory, file or record exists until the whole set passes.
        let load = |i: usize| {
            let artifact = ArtifactImporter::load_saved_artifact(out_root, &saved[i])
                .map_err(|e| e.to_string())?;
            if entries[i]
                .get("byte_len")
                .is_some_and(|len| len.as_i64() != Some(artifact.bytes.len() as i64))
            {
                return Err(format!("artifact {i} has the wrong byte length"));
            }
            Ok(artifact)
        };
        for i in 0..saved.len() {
            if i != index {
                ArtifactImporter::verify_payload(&load(i)?).map_err(|e| e.to_string())?;
            }
        }
        let artifact = load(index)?;
        self.with_project_staging(dir, |panel| {
            panel.import_loaded_artifact(&AssetGenJobId::from(job.to_owned()), &artifact, target)
        })
    }

    fn asset_gen_summary(&self) -> String {
        let c = &self.asset_gen.controller;
        format!(
            "active={};providers={};jobs={};imported={};canvas_sha256={};scene={}",
            c.registry().active_provider_id().unwrap_or("none"),
            c.registry().list_providers().len(),
            c.jobs().len(),
            c.imported_assets().len(),
            sha256_hex(self.workspace.interactive.paint.pixels.as_flattened()),
            self.cli_glb_input
                .as_deref()
                .or(self.cli_obj_input.as_deref())
                .unwrap_or("none"),
        )
    }

    /// Runs one `asset_gen_*` script verb (or `query asset_gen[_panel]`). Returns the reply
    /// that the script records as a query result.
    pub(crate) fn asset_gen_command(&mut self, tokens: &[&str]) -> Result<String, String> {
        match tokens {
            ["query", "asset_gen"] => Ok(self.asset_gen_summary()),
            ["query", "asset_gen_panel"] => {
                to_json_compact(&self.asset_gen.controller.snapshot().to_json())
                    .map_err(|e| e.to_string())
            }
            ["asset_gen_config", path] => {
                let config = AssetGenConfig::from_path(path).map_err(|e| e.to_string())?;
                let profiles =
                    AssetGenProfileStore::from_agent_config(&config).map_err(|e| e.to_string())?;
                self.apply_asset_gen_profiles(profiles)?;
                Ok(self.asset_gen_summary())
            }
            ["asset_gen_profiles_load"] | ["asset_gen_profiles_load", _] => {
                let path = match tokens {
                    [_, path] => PathBuf::from(path),
                    _ => AssetGenProfileStore::sidecar_path(&self.asset_gen_project_dir()),
                };
                let profiles =
                    AssetGenProfileStore::load_from_path(&path).map_err(|e| e.to_string())?;
                self.apply_asset_gen_profiles(profiles)?;
                Ok(self.asset_gen_summary())
            }
            ["asset_gen_profiles_save"] | ["asset_gen_profiles_save", _] => {
                let path = match tokens {
                    [_, path] => PathBuf::from(path),
                    _ => AssetGenProfileStore::sidecar_path(&self.asset_gen_project_dir()),
                };
                let profiles = AssetGenProfileStore::capture_from_controller_preserving(
                    &self.asset_gen.controller,
                    Some(&self.asset_gen.profiles),
                );
                // Capture is a snapshot of this registry. Replacing it would drop
                // the provider instances and their live poll/cancellation routes.
                self.update_asset_gen_profiles(profiles, |_, profiles| {
                    profiles.save_to_path(&path).map_err(|e| e.to_string())
                })?;
                Ok(path.display().to_string())
            }
            ["asset_gen_provider", id] => {
                self.select_asset_gen_provider(id)?;
                Ok(self.asset_gen_summary())
            }
            ["asset_gen_generate", width, height, seed, prompt @ ..] if !prompt.is_empty() => {
                let width = parse_num(width, "width")?;
                let height = parse_num(height, "height")?;
                let seed = parse_num(seed, "seed")?;
                let panel = &mut self.asset_gen.controller;
                for action in [
                    AssetGenPanelAction::SelectTab(AssetGenPanelTab::GenerateImage),
                    AssetGenPanelAction::SetPrompt(prompt.join(" ")),
                    AssetGenPanelAction::SetResolution { width, height },
                    AssetGenPanelAction::SetSeed(Some(seed)),
                ] {
                    expect_updated(panel.dispatch(action))?;
                }
                expect_job(panel.dispatch(AssetGenPanelAction::Submit))
            }
            ["asset_gen_to_3d", job] | ["asset_gen_to_3d", job, "glb" | "obj"] => {
                let source = self
                    .resolve_asset_gen_job(job)?
                    .artifacts
                    .iter()
                    .find(|a| a.kind == AssetGenArtifactKind::ImagePng)
                    .ok_or_else(|| format!("job '{job}' has no PNG artifact"))?;
                ArtifactImporter::verify_payload(source).map_err(|e| e.to_string())?;
                let source = source.clone();
                let panel = &mut self.asset_gen.controller;
                if let [_, _, format] = tokens {
                    panel.draft_mut().mesh_format = (*format).to_string();
                }
                for action in [
                    AssetGenPanelAction::SelectTab(AssetGenPanelTab::ImageTo3d),
                    AssetGenPanelAction::SetSourceImage {
                        bytes: source.bytes,
                        label: Some(source.filename),
                    },
                ] {
                    expect_updated(panel.dispatch(action))?;
                }
                expect_job(panel.dispatch(AssetGenPanelAction::Submit))
            }
            ["asset_gen_poll"] => {
                match self
                    .asset_gen
                    .controller
                    .dispatch(AssetGenPanelAction::PollJobs)
                {
                    AssetGenPanelEvent::JobsPolled { updated_count } => {
                        Ok(format!("updated={updated_count}"))
                    }
                    AssetGenPanelEvent::Error(e) => Err(e),
                    other => Err(format!("unexpected panel event {other:?}")),
                }
            }
            ["asset_gen_import", job, index, target] => {
                let job = self.resolve_asset_gen_job(job)?;
                let artifact_index = parse_num::<usize>(index, "artifact index")?;
                let target_workspace = parse_target(target)?;
                let artifact = job.artifacts.get(artifact_index).ok_or_else(|| {
                    format!(
                        "artifact index {artifact_index} out of bounds for job '{}'",
                        job.job_id
                    )
                })?;
                let dir = self.check_asset_gen_destination(target_workspace, &artifact.filename)?;
                let action = AssetGenPanelAction::ImportArtifact {
                    job_id: job.job_id.clone(),
                    artifact_index,
                    target_workspace,
                };
                self.with_project_staging(dir, |panel| match panel.dispatch(action) {
                    AssetGenPanelEvent::ArtifactImported(record) => Ok(record.asset_uri),
                    AssetGenPanelEvent::Error(e) => Err(e),
                    other => Err(format!("unexpected panel event {other:?}")),
                })
            }
            ["asset_gen_import_saved", root, result, index, target] => self
                .asset_gen_import_saved(
                    Path::new(root),
                    Path::new(result),
                    parse_num(index, "artifact index")?,
                    parse_target(target)?,
                )
                .map(|record| record.asset_uri),
            ["asset_gen_apply_material", uri] => {
                self.apply_generated_texture(uri, MaterialTextureSlot::BaseColor)
            }
            ["asset_gen_apply_material", uri, slot] => {
                let slot = MaterialTextureSlot::from_name(slot)
                    .ok_or_else(|| format!("unknown material slot '{slot}'"))?;
                self.apply_generated_texture(uri, slot)
            }
            ["asset_gen_apply_scene", uri] => self.apply_generated_mesh(uri),
            _ => Err(format!(
                "unsupported asset_gen command or arguments: {}",
                tokens.join(" ")
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_api::asset_gen::AssetGenArtifact;
    use std::fs;

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn triangle(x: f32) -> Vec<u8> {
        live_link::export_glb_bytes(
            "triangle",
            &[[0., 0., 0.], [x, 0., 0.], [0., 1., 0.]],
            &[[0., 0., 1.]; 3],
            &[[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            &[[0, 1, 2]],
        )
        .unwrap()
    }

    #[test]
    fn replacement_or_in_place_edit_after_decode_aborts_before_any_mesh_effect() {
        let root = Scratch(crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "staged-mesh",
        ));
        let mut app = DesktopStudioApp::new_cpu_preview();
        let prior = triangle(1.);
        let previous = root.0.join("previous.glb");
        fs::write(&previous, &prior).unwrap();
        app.load_glb_from_path(&previous).unwrap();
        let prior_dag = format!("{:?}", app.imported_dag);
        let status = app.mode_status.clone();
        let selection = app.workspace.context.selected_uri.clone();
        app.asset_gen_mut()
            .set_staging_dir(Some(root.0.join("stage")));
        let obj = |x| format!("v 0 0 0\nv {x} 0 0\nv 0 1 0\nf 1 2 3\n").into_bytes();
        let mut records = Vec::new();
        for (kind, name, mime, bytes, alternate) in [
            (
                AssetGenArtifactKind::MeshGlb,
                "new.glb",
                "model/gltf-binary",
                triangle(2.),
                triangle(8.),
            ),
            (
                AssetGenArtifactKind::MeshObj,
                "new.obj",
                "text/plain",
                obj(2),
                obj(8),
            ),
        ] {
            let artifact = AssetGenArtifact::new(
                name,
                kind,
                mime,
                name,
                bytes.clone(),
                None,
                None,
                BTreeMap::new(),
            );
            let record = app
                .asset_gen_mut()
                .import_loaded_artifact(
                    &AssetGenJobId::from("test"),
                    &artifact,
                    StudioImportTarget::DccScene,
                )
                .unwrap();
            let path = record.saved_path.as_deref().unwrap();
            for replace in [true, false] {
                let ready = app.prepare_generated_mesh(&record.asset_uri).unwrap();
                let modified = fs::metadata(path).unwrap().modified().unwrap();
                if replace {
                    fs::rename(path, path.with_extension("original")).unwrap();
                }
                fs::write(path, &alternate).unwrap();
                if !replace {
                    // Length and modification time can both match after an edit.
                    assert_eq!(alternate.len(), bytes.len());
                    fs::File::options()
                        .write(true)
                        .open(path)
                        .unwrap()
                        .set_modified(modified)
                        .unwrap();
                }
                assert!(app.adopt_generated_mesh(ready).is_err());
                assert_eq!(fs::read(path).unwrap(), alternate);
                assert_eq!(app.imported_glb_bytes.as_ref(), Some(&prior));
                assert_eq!(format!("{:?}", app.imported_dag), prior_dag);
                assert_eq!(app.mode_status, status);
                assert_eq!(app.workspace.context.selected_uri, selection);
                assert!(
                    app.workspace
                        .context
                        .doc
                        .db
                        .get_by_uri(&record.asset_uri)
                        .is_none()
                );
                fs::write(path, &bytes).unwrap();
            }
            records.push((record.asset_uri, bytes));
        }
        for (uri, bytes) in records {
            app.apply_generated_mesh(&uri).unwrap();
            assert_eq!(
                app.workspace
                    .context
                    .doc
                    .db
                    .get_by_uri(&uri)
                    .unwrap()
                    .payload
                    .as_slice(),
                bytes
            );
        }
        assert!(app.imported_glb_bytes.is_none());
        assert_eq!(app.cli_obj_input.as_deref(), Some("new.obj"));
        assert_ne!(format!("{:?}", app.imported_dag), prior_dag);
    }
}
