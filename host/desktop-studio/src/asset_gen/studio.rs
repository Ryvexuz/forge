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
use std::path::{Path, PathBuf};

use agent_api::asset_gen::config::AssetGenConfig;
use agent_api::asset_gen::{
    AssetGenArtifactKind, AssetGenJobId, AssetGenRegistry, OFFLINE_PROVIDER_ID,
};
use asset_db::AssetKind;
use foundation::json::{JsonValue, parse_json, to_json_compact};
use foundation::sha256::sha256_hex;

use super::{
    AssetGenPanelAction, AssetGenPanelEvent, AssetGenPanelTab, AssetGenProfileStore,
    AssetGenStudioController, AssetImportRecord, BridgeLimits, MaterialTextureSlot,
    PROFILES_STUDIO_DOC_KEY, SavedArtifactRef, SceneMeshFormat, StudioImportTarget,
    plan_material_texture, plan_scene_object, read_staged_bytes,
};
use crate::DesktopStudioApp;
use crate::session::StudioSessionData;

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

    fn resolve_asset_gen_job(&self, job: &str) -> Result<String, String> {
        let jobs = self.asset_gen.controller.jobs();
        let found = if job == "last" {
            jobs.last()
        } else {
            jobs.iter().find(|j| j.job_id.0 == job)
        };
        found
            .map(|j| j.job_id.0.clone())
            .ok_or_else(|| format!("job '{job}' not found"))
    }

    fn stage_asset_gen_imports(&mut self) {
        let dir = self.asset_gen_project_dir().join(STAGING_DIR);
        self.asset_gen.controller.set_staging_dir(Some(dir));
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
        let bytes = read_staged_bytes(&record, &limits).map_err(|e| e.to_string())?;
        let plan =
            plan_material_texture(&record, &bytes, slot, &limits).map_err(|e| e.to_string())?;
        let live = matches!(
            slot,
            MaterialTextureSlot::BaseColor | MaterialTextureSlot::Albedo
        );
        if live {
            self.check_graph_edit()?;
        }
        let meta = BTreeMap::from([
            ("width".to_string(), plan.width.to_string()),
            ("height".to_string(), plan.height.to_string()),
            ("format".to_string(), "rgba8".to_string()),
            ("slot".to_string(), slot.as_str().to_string()),
            ("source".to_string(), "asset_gen".to_string()),
            ("sha256".to_string(), plan.sha256_hex.clone()),
        ]);
        self.workspace.context.doc.db.upsert(
            &plan.asset_uri,
            AssetKind::Texture,
            plan.rgba8.clone(),
            meta,
        );
        let mut reply = format!(
            "slot={};uri={};size={}x{}",
            slot.as_str(),
            plan.asset_uri,
            plan.width,
            plan.height
        );
        if live {
            self.activate_paint_tools();
            let paint = &mut self.workspace.interactive.paint;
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
            let version = paint.commit_to_asset_db(&mut self.workspace.context.doc.db)?;
            self.workspace.context.selected_uri = Some(HERO_URI.to_string());
            self.refresh_active_hero();
            self.mode_status = format!("generated texture {} -> hero v{version}", plan.asset_uri);
            reply.push_str(&format!(";hero_version={version}"));
        }
        Ok(reply)
    }

    /// Places an imported GLB or OBJ mesh in the live scene (VisBuffer, DCC preview and game
    /// package) through the regular mesh loaders, at the plan's identity placement.
    pub fn apply_generated_mesh(&mut self, uri: &str) -> Result<String, String> {
        let record = self.find_asset_gen_import(uri)?;
        let limits = BridgeLimits::default();
        let bytes = read_staged_bytes(&record, &limits).map_err(|e| e.to_string())?;
        let plan = plan_scene_object(&record, &bytes, None, &limits).map_err(|e| e.to_string())?;
        let path = plan
            .source_path
            .clone()
            .ok_or("imported mesh was not staged to disk")?;
        let format = match plan.format {
            SceneMeshFormat::Glb => {
                self.load_glb_from_path(&path)?;
                "glb"
            }
            SceneMeshFormat::Obj => {
                self.load_obj_from_path(&path)?;
                "obj"
            }
        };
        let meta = BTreeMap::from([
            ("format".to_string(), format.to_string()),
            ("source".to_string(), "asset_gen".to_string()),
            ("sha256".to_string(), plan.sha256_hex.clone()),
        ]);
        self.workspace
            .context
            .doc
            .db
            .upsert(&plan.asset_uri, AssetKind::Mesh, bytes, meta);
        self.mode_status = format!("generated mesh {} placed in scene", plan.asset_uri);
        Ok(format!(
            "uri={};format={format};sha256={}",
            plan.asset_uri, plan.sha256_hex
        ))
    }

    fn asset_gen_import_saved(
        &mut self,
        out_root: &Path,
        tool_result: &Path,
        index: usize,
        target: StudioImportTarget,
    ) -> Result<AssetImportRecord, String> {
        let meta = std::fs::symlink_metadata(tool_result)
            .map_err(|e| format!("cannot read {}: {e}", tool_result.display()))?;
        if !meta.is_file() || meta.len() > MAX_TOOL_RESULT_BYTES {
            return Err(format!(
                "{} must be a regular file of at most {MAX_TOOL_RESULT_BYTES} bytes",
                tool_result.display()
            ));
        }
        let text = std::fs::read_to_string(tool_result)
            .map_err(|e| format!("cannot read {}: {e}", tool_result.display()))?;
        let json = parse_json(&text).map_err(|e| format!("invalid tool result JSON: {e}"))?;
        let job = json
            .get("job_id")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("tool result has no job_id")?;
        let entry = json
            .get("artifacts")
            .and_then(JsonValue::as_array)
            .and_then(|a| a.get(index))
            .ok_or_else(|| format!("tool result has no artifact {index}"))?;
        let mut saved = SavedArtifactRef::from_tool_json(entry).map_err(|e| e.to_string())?;
        if let Some(policy) = &self.session_files.policy {
            // As in load_saved_artifact, a relative path is relative to the
            // producer's working directory. Pin the exact spelling we check.
            saved.saved_path = std::path::absolute(&saved.saved_path).map_err(|e| e.to_string())?;
            policy.check_source(out_root, &saved.saved_path)?;
        }
        self.stage_asset_gen_imports();
        self.asset_gen.controller.import_saved_artifact(
            &AssetGenJobId::from(job.to_string()),
            out_root,
            &saved,
            target,
        )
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
                let job = self.resolve_asset_gen_job(job)?;
                let panel = &mut self.asset_gen.controller;
                if let [_, _, format] = tokens {
                    panel.draft_mut().mesh_format = (*format).to_string();
                }
                let source = panel
                    .jobs()
                    .iter()
                    .find(|j| j.job_id.0 == job)
                    .ok_or_else(|| format!("job '{job}' not found"))?
                    .artifacts
                    .iter()
                    .find(|a| a.kind == AssetGenArtifactKind::ImagePng)
                    .ok_or_else(|| format!("job '{job}' has no PNG artifact"))?
                    .clone();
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
                let action = AssetGenPanelAction::ImportArtifact {
                    job_id: AssetGenJobId::from(self.resolve_asset_gen_job(job)?),
                    artifact_index: parse_num(index, "artifact index")?,
                    target_workspace: parse_target(target)?,
                };
                self.stage_asset_gen_imports();
                match self.asset_gen.controller.dispatch(action) {
                    AssetGenPanelEvent::ArtifactImported(record) => Ok(record.asset_uri),
                    AssetGenPanelEvent::Error(e) => Err(e),
                    other => Err(format!("unexpected panel event {other:?}")),
                }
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
