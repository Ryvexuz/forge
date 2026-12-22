//! Project capture, save, load and CLI inputs, plus the portable game package.

use std::path::{Path, PathBuf};

use live_link::export_glb_textured_bytes;
use live_link::level::{LevelEntity, LevelEntityKind, PlayableLevel};

use crate::sculpt::{TERRAIN_WORLD_SIZE, sample_terrain_height};
use crate::session::{
    ProceduralTextureGraph, StudioSessionData, fnv1a64, json_escape, verify_portable_game_package,
};
use crate::viewport::STUDIO_ORDER;
use crate::{
    DesktopStudioApp, asset_gen, capability_pipeline, material_graph, material_graph_session,
    project_docs, session,
};

impl DesktopStudioApp {
    /// Capture settings for legacy imports. Use `capture_project` to include authored artwork.
    pub fn capture_session(&self) -> StudioSessionData {
        let active_studio_idx = STUDIO_ORDER
            .iter()
            .position(|&s| s == self.active_studio)
            .unwrap_or(0);
        StudioSessionData {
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
            studio_docs: self.project_docs(),
        }
    }

    pub fn capture_project(&self) -> Result<StudioSessionData, String> {
        let mut data = self.capture_material_project()?;
        data.model = self
            .model
            .as_ref()
            .map(|m| (self.model_visible, m.serialize()));
        project_docs::capture_all(self, &mut data)?;
        Ok(data)
    }

    pub(crate) fn capture_material_project(&self) -> Result<StudioSessionData, String> {
        self.check_graph_edit()?;
        let mut data = self.capture_session();
        data.attach_material(
            &self.proc_graph,
            &self.workspace.interactive.paint,
            &self.workspace.context.doc.db,
            &self.material_library_dir(),
        )?;
        self.note_material_capture(&data);
        Ok(data)
    }

    /// Applies a project, resolving linked material groups from the current
    /// material library folder.
    pub fn apply_session(&mut self, data: &StudioSessionData) -> Result<(), String> {
        let library_dir = self.material_library_dir();
        self.apply_session_in(data, &library_dir)
    }

    /// Applies a project, resolving linked `.bsg` material groups strictly
    /// from `library_dir` (normally the project's folder).
    fn apply_session_in(
        &mut self,
        data: &StudioSessionData,
        library_dir: &Path,
    ) -> Result<(), String> {
        if self.graph_draft.is_some() {
            return Err("assign or abort the graph draft before loading".into());
        }
        // Phase 1: Pure validation & reconstruction. Do NOT mutate `self` until
        // every project section (draft, model, studio docs, material, graph) passes.
        let draft = data
            .graph_draft
            .as_deref()
            .map(|text| material_graph::open_graph_in_dir(text, library_dir))
            .transpose()?;
        let model = self.prepare_project_model(data.model.as_ref())?;
        let prepared_docs = project_docs::prepare_all(data)?;
        let asset_gen_profiles = asset_gen::studio::prepare_profiles(data)?;
        let math_graph = material_graph::prepare_math_graph(data)?;
        let loading_material = data.material.is_some();
        let restored_material = data.restored_material(library_dir)?;
        let next_generation = if restored_material.is_some() {
            Some(
                self.material_generation
                    .checked_add(1)
                    .ok_or("generation exhausted")?,
            )
        } else {
            None
        };
        let fallback_graph = if restored_material.is_none()
            && self
                .workspace
                .context
                .doc
                .db
                .get_by_uri(session::SOURCE)
                .is_none()
        {
            // A settings-only import has no artwork to replace an active graph or canvas.
            let mut graph = ProceduralTextureGraph::new();
            graph.set_blend_factor(data.nodegraph_blend)?;
            graph.set_solid_luma(data.nodegraph_solid)?;
            Some(graph)
        } else {
            None
        };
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
        }
        if let Some(studio) = STUDIO_ORDER.get(data.active_studio_idx).copied() {
            self.select_studio(studio);
        }
        let rebuild = data.is_settings_only() || self.active_biome != data.biome;
        if rebuild {
            self.active_biome = data.biome;
            self.apply_biome_palette();
        }
        if rebuild || self.sun_angle_idx != data.sun_angle_idx {
            self.apply_sun_preset(data.sun_angle_idx, !data.is_settings_only());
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
        if self.model_visible {
            self.restore_terrain_to_visbuffer();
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
        if loading_material && self.proc_graph.authored && !matches!(data.model, Some((true, _))) {
            self.show_authored_hero();
        }
        if let Some(model) = model {
            self.install_project_model(model);
        }
        if let Some(draft) = draft {
            self.graph_draft = Some(draft);
            self.mode_status = "Recovered graph draft. Assign or abort it before saving.".into();
        }
        project_docs::install_all(self, prepared_docs);
        self.install_asset_gen_profiles(asset_gen_profiles);
        self.math_graph = math_graph;
        self.apply_project_docs(data);
        Ok(())
    }

    /// Capture for an explicit save. Unlike [`Self::capture_project`], an open
    /// unassigned graph draft is kept: it is written in the `BSSESSION 5 draft=`
    /// envelope beside the live material and reopens as the same draft.
    fn capture_project_for_save(&self) -> Result<StudioSessionData, String> {
        let Some(draft) = &self.graph_draft else {
            return self.capture_project();
        };
        let dir = self.material_library_dir();
        let mut base = self.capture_session();
        if self.proc_graph.authored {
            self.workspace
                .interactive
                .paint
                .check_source(&self.workspace.context.doc.db)?;
        }
        base.attach_material(
            &self.proc_graph,
            &self.workspace.interactive.paint,
            &self.workspace.context.doc.db,
            &dir,
        )?;
        base.model = self
            .model
            .as_ref()
            .map(|m| (self.model_visible, m.serialize()));
        project_docs::capture_all(self, &mut base)?;
        let envelope = material_graph_session::capture_with_draft(&base, draft, &dir)?;
        let data = StudioSessionData::from_text_in(&envelope, &dir)?;
        self.note_material_capture(&data);
        Ok(data)
    }

    /// Write the project to `path` without changing the current project.
    /// Refuses to replace a file this session did not open, or one that
    /// changed on disk since it was opened or saved.
    pub fn save_session_to_path(&self, path: &Path) -> Result<(), String> {
        let data = self.capture_project_for_save()?;
        self.session_files.save(path, &data)?;
        self.note_project_model(&data);
        Ok(())
    }

    /// Save or Save As: only the open project may be replaced.
    pub(crate) fn write_project(&self, path: &Path) -> Result<StudioSessionData, String> {
        let data = self.capture_project_for_save()?;
        self.session_files
            .save_project(path, self.project_path().as_deref(), &data)?;
        self.note_project_model(&data);
        Ok(data)
    }

    fn note_project_model(&self, data: &StudioSessionData) {
        self.project_model_digest.set(
            data.model
                .as_ref()
                .map(|(_, text)| foundation::sha256::sha256(text.as_bytes())),
        );
    }

    pub fn load_session_from_path(&mut self, path: &Path) -> Result<StudioSessionData, String> {
        let (data, key, digest) = session::storage::Projects::open(path)?;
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
        self.mark_project_saved();
        Ok(data)
    }
}

/// Project inputs named on the command line. Headless modes load them before
/// they run, exactly as the interactive window does.
#[derive(Clone, Copy, Debug, Default)]
pub struct StudioCliInputs<'a> {
    pub session: Option<&'a Path>,
    pub level: Option<&'a Path>,
    pub obj: Option<&'a Path>,
    pub glb: Option<&'a Path>,
    pub assets: Option<&'a Path>,
}

impl DesktopStudioApp {
    /// Load `--session`, `--level`, `--obj`, `--glb` and `--assets`. A named
    /// session must exist: headless runs never start from an empty project
    /// in place of the one asked for.
    pub fn load_cli_inputs(&mut self, inputs: StudioCliInputs<'_>) -> Result<(), String> {
        if let Some(path) = inputs.session {
            if !path.is_file() {
                return Err(format!(
                    "--session {}: no such project file",
                    path.display()
                ));
            }
            self.load_session_from_path(path)
                .map_err(|e| format!("--session {}: {e}", path.display()))?;
        }
        if let Some(path) = inputs.level {
            self.load_level_from_path(path)
                .map_err(|e| format!("--level {}: {e}", path.display()))?;
        }
        if let Some(path) = inputs.obj {
            self.load_obj_from_path(path)
                .map_err(|e| format!("--obj {}: {e}", path.display()))?;
        }
        if let Some(path) = inputs.glb {
            self.load_glb_from_path(path)
                .map_err(|e| format!("--glb {}: {e}", path.display()))?;
        }
        if let Some(dir) = inputs.assets {
            self.attach_assets_dir(Some(dir))?;
        }
        Ok(())
    }
}

impl DesktopStudioApp {
    /// Exports this active authored workspace (`--level`/`--glb`/`--obj`/`--session` or interactive
    /// scene edits) as a self-contained portable game package with `PACKAGE_MANIFEST.txt` and
    /// `export_manifest.json`. Falls back to the 8-entity demo course only when no authored scene
    /// geometry, entities, imported mesh, or CLI inputs are present, and records the fallback
    /// explicitly in `export_manifest.json`.
    pub fn export_portable_game_package(
        &mut self,
        out_dir: &Path,
        exe_override: Option<&Path>,
    ) -> Result<String, String> {
        if self.showing_habit() {
            return Err(
                "Use Save Copy for Habit levels. Packaging requires the Habit player.".into(),
            );
        }
        if self.showing_study() {
            return Err("Study projects require study_save, game packaging is unsupported".into());
        }
        if self.model_visible {
            return Err("editable models need model_save, game packaging is unsupported".into());
        }
        self.flush_pending_paint()?;
        let assets_dir = out_dir.join("assets");
        std::fs::create_dir_all(&assets_dir).map_err(|e| {
            format!(
                "failed to create game package dir {}: {e}",
                assets_dir.display()
            )
        })?;

        let has_authored_scene = !self.placed_entities.is_empty()
            || !self.sculpt_stamps.is_empty()
            || self.loaded_heightfield.is_some()
            || self.authored_level_name.is_some()
            || self.imported_glb_bytes.is_some()
            || self.imported_mesh_source.is_some()
            || self.imported_dag.is_some()
            || self.cli_level_input.is_some()
            || self.cli_obj_input.is_some()
            || self.cli_glb_input.is_some()
            || self.cli_session_input.is_some();
        let is_demo_fallback = !has_authored_scene;

        let png_bytes = self
            .workspace
            .interactive
            .paint
            .export_png_and_publish(&mut self.workspace.context.doc.db)?;
        std::fs::write(assets_dir.join("hero_albedo.png"), &png_bytes)
            .map_err(|e| e.to_string())?;

        let glb_out = assets_dir.join("hero_character.glb");
        let glb_bytes = if let Some(ref imported_glb) = self.imported_glb_bytes {
            std::fs::write(&glb_out, imported_glb).map_err(|e| e.to_string())?;
            let mut meta = std::collections::BTreeMap::new();
            meta.insert("format".into(), "glb_2_0_imported".into());
            self.workspace.context.doc.db.upsert(
                "dcc://hero/character_rig.glb",
                asset_db::AssetKind::Mesh,
                imported_glb.clone(),
                meta,
            );
            imported_glb.clone()
        } else if let Some((ref name, ref mesh)) = self.imported_mesh_source {
            let uvs = vec![[0.0_f32, 0.0_f32]; mesh.positions.len()];
            let encoded = export_glb_textured_bytes(
                name,
                &mesh.positions,
                &mesh.normals,
                &mesh.colors,
                &uvs,
                &mesh.indices,
                None,
            )?;
            std::fs::write(&glb_out, &encoded).map_err(|e| e.to_string())?;
            let mut meta = std::collections::BTreeMap::new();
            meta.insert("format".into(), "glb_2_0_from_obj".into());
            meta.insert("tris".into(), mesh.indices.len().to_string());
            self.workspace.context.doc.db.upsert(
                "dcc://hero/character_rig.glb",
                asset_db::AssetKind::Mesh,
                encoded.clone(),
                meta,
            );
            encoded
        } else {
            let _ = self.export_dcc_hero_glb(&glb_out)?;
            std::fs::read(&glb_out).map_err(|e| e.to_string())?
        };

        let wav_bytes = capability_pipeline::execute_real_audio_dsp_wav(
            &mut self.workspace.interactive.audio,
            &mut self.workspace.context.doc.db,
        )?
        .wav_bytes;
        std::fs::write(assets_dir.join("soundtrack.wav"), &wav_bytes).map_err(|e| e.to_string())?;

        let level_name = self
            .authored_level_name
            .as_deref()
            .unwrap_or(if is_demo_fallback {
                "demo_fallback_course"
            } else {
                "studio_authored"
            });
        let mut level = self.export_playable_level(level_name);
        if is_demo_fallback && level.entities.is_empty() {
            level.entities = self.build_demo_fallback_entities();
            if let Some(spawn) = level
                .entities
                .iter()
                .find(|e| e.kind == LevelEntityKind::PlayerSpawn)
            {
                level.player_spawn = spawn.pos;
            }
        }
        level
            .save_to_path(&assets_dir.join("level.bslevel"))
            .map_err(|e| e.to_string())?;
        let level_bytes =
            std::fs::read(assets_dir.join("level.bslevel")).map_err(|e| e.to_string())?;

        // A hidden editor may still contain unrelated, private source geometry.
        self.capture_material_project()?
            .save_to_path(&assets_dir.join("session.bssession"))?;
        let sess_bytes =
            std::fs::read(assets_dir.join("session.bssession")).map_err(|e| e.to_string())?;

        let mut manifest_entries: Vec<(&'static str, &'static str, Vec<u8>)> = vec![
            ("assets/hero_albedo.png", "texture", png_bytes),
            ("assets/hero_character.glb", "mesh", glb_bytes),
            ("assets/soundtrack.wav", "audio", wav_bytes),
            ("assets/level.bslevel", "level", level_bytes),
            ("assets/session.bssession", "session", sess_bytes),
        ];

        let src_exe = resolve_broadsword_game_exe(exe_override)?;
        let exe_bytes = std::fs::read(&src_exe)
            .map_err(|e| format!("failed to read game exe {}: {e}", src_exe.display()))?;
        let exe_sha = asset_db::sha256_hex(&exe_bytes);
        let exe_size = exe_bytes.len();
        let exe_name = src_exe
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(session::GAME_EXE_PACKAGE_NAME)
            .to_string();
        let dest_exe = out_dir.join(session::GAME_EXE_PACKAGE_NAME);
        std::fs::write(&dest_exe, &exe_bytes).map_err(|e| {
            format!(
                "failed to copy {} into package: {e}",
                session::GAME_EXE_PACKAGE_NAME
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let src_mode = std::fs::metadata(&src_exe)
                .map(|m| m.permissions().mode())
                .unwrap_or(0o755);
            let mode = (src_mode & 0o777) | 0o111;
            std::fs::set_permissions(&dest_exe, std::fs::Permissions::from_mode(mode)).map_err(
                |e| {
                    format!(
                        "failed to set execute permission on {}: {e}",
                        dest_exe.display()
                    )
                },
            )?;
        }
        let bundled_exe_info = Some((exe_name, exe_size, exe_sha));
        manifest_entries.push((session::GAME_EXE_PACKAGE_NAME, "executable", exe_bytes));

        let launcher_body = if cfg!(windows) {
            "@echo off\r\n\"%~dp0broadsword-game.exe\" --manifest \"%~dp0export_manifest.json\"\r\n"
        } else {
            "#!/bin/sh\nset -eu\nDIR=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd)\nexec \"$DIR/broadsword-game\" --manifest \"$DIR/export_manifest.json\" \"$@\"\n"
        };
        let launcher_path = out_dir.join(session::LAUNCHER_SCRIPT_NAME);
        std::fs::write(&launcher_path, launcher_body.as_bytes()).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&launcher_path, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| {
                    format!(
                        "failed to set execute permission on {}: {e}",
                        launcher_path.display()
                    )
                })?;
        }
        manifest_entries.push((
            session::LAUNCHER_SCRIPT_NAME,
            "launcher",
            launcher_body.as_bytes().to_vec(),
        ));

        let mut manifest = String::new();
        manifest.push_str(session::GAME_PKG_HEADER);
        manifest.push('\n');
        for (rel, _kind, bytes) in &manifest_entries {
            manifest.push_str(&format!("{rel}|{}|{:016x}\n", bytes.len(), fnv1a64(bytes)));
        }
        std::fs::write(out_dir.join("PACKAGE_MANIFEST.txt"), manifest.as_bytes())
            .map_err(|e| e.to_string())?;

        let invoker_exe = std::env::current_exe().ok().and_then(|p| {
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
                .to_string();
            std::fs::read(&p)
                .ok()
                .map(|bytes| (name, bytes.len(), asset_db::sha256_hex(&bytes)))
        });

        let export_json = self.build_export_manifest_json(
            has_authored_scene,
            is_demo_fallback,
            &level,
            &manifest_entries,
            bundled_exe_info.as_ref(),
            invoker_exe.as_ref(),
        );
        std::fs::write(out_dir.join("export_manifest.json"), export_json.as_bytes())
            .map_err(|e| e.to_string())?;

        let verified = verify_portable_game_package(out_dir)?;
        self.verify_invariants()?;
        Ok(format!(
            "game_pkg_ok files={verified} authored={has_authored_scene} core_copies={}",
            self.workspace.context.core_copies
        ))
    }

    fn build_demo_fallback_entities(&self) -> Vec<LevelEntity> {
        let specs = [
            (0.50_f32, 0.50_f32, LevelEntityKind::PlayerSpawn),
            (0.36, 0.42, LevelEntityKind::Crystal),
            (0.64, 0.40, LevelEntityKind::Crystal),
            (0.62, 0.64, LevelEntityKind::Crystal),
            (0.38, 0.66, LevelEntityKind::Crystal),
            (0.50, 0.34, LevelEntityKind::PatrolDrone),
            (0.50, 0.68, LevelEntityKind::PatrolDrone),
            (0.74, 0.52, LevelEntityKind::Prop),
        ];
        specs
            .into_iter()
            .enumerate()
            .map(|(idx, (nx, ny, kind))| {
                let id = (idx + 1) as u64;
                let hx = (nx - 0.5) * (TERRAIN_WORLD_SIZE * 0.45);
                let hz = (ny - 0.5) * (TERRAIN_WORLD_SIZE * 0.45);
                let hy = sample_terrain_height(&self.sculpt_positions, hx, hz);
                let speed = match kind {
                    LevelEntityKind::PatrolDrone => 5.5,
                    _ => 0.0,
                };
                LevelEntity {
                    id,
                    name: format!("{}_{}", kind.as_str(), id),
                    kind,
                    pos: [hx, hy, hz],
                    yaw: 0.0,
                    speed,
                }
            })
            .collect()
    }

    fn build_export_manifest_json(
        &self,
        is_authored_scene: bool,
        is_demo_fallback: bool,
        level: &PlayableLevel,
        manifest_entries: &[(&str, &str, Vec<u8>)],
        bundled_exe: Option<&(String, usize, String)>,
        invoker_exe: Option<&(String, usize, String)>,
    ) -> String {
        use std::fmt::Write as _;

        let mut out = String::with_capacity(4096);
        out.push_str("{\n");
        let _ = writeln!(
            out,
            "  \"schema_version\": {},",
            session::EXPORT_MANIFEST_SCHEMA_VERSION
        );
        let _ = writeln!(
            out,
            "  \"package_format\": {},",
            json_escape(session::GAME_PKG_HEADER)
        );
        let _ = writeln!(out, "  \"is_authored_scene\": {is_authored_scene},");
        let _ = writeln!(out, "  \"is_demo_fallback\": {is_demo_fallback},");

        out.push_str("  \"executable\": {\n");
        if let Some((name, size, sha)) = bundled_exe {
            let _ = writeln!(out, "    \"present\": true,");
            let _ = writeln!(out, "    \"file_name\": {},", json_escape(name));
            let _ = writeln!(
                out,
                "    \"package_path\": {},",
                json_escape(session::GAME_EXE_PACKAGE_NAME)
            );
            let _ = writeln!(out, "    \"size_bytes\": {size},");
            let _ = writeln!(out, "    \"sha256\": {}", json_escape(sha));
        } else {
            out.push_str("    \"present\": false,\n");
            out.push_str("    \"file_name\": null,\n");
            out.push_str("    \"package_path\": null,\n");
            out.push_str("    \"size_bytes\": null,\n");
            out.push_str("    \"sha256\": null\n");
        }
        out.push_str("  },\n");

        out.push_str("  \"invoker_executable\": {\n");
        if let Some((name, size, sha)) = invoker_exe {
            let _ = writeln!(out, "    \"file_name\": {},", json_escape(name));
            let _ = writeln!(out, "    \"size_bytes\": {size},");
            let _ = writeln!(out, "    \"sha256\": {}", json_escape(sha));
        } else {
            out.push_str("    \"file_name\": null,\n");
            out.push_str("    \"size_bytes\": null,\n");
            out.push_str("    \"sha256\": null\n");
        }
        out.push_str("  },\n");

        out.push_str("  \"scene\": {\n");
        let _ = writeln!(out, "    \"level_name\": {},", json_escape(&level.name));
        let _ = writeln!(out, "    \"biome\": {},", json_escape(level.biome.as_str()));
        let _ = writeln!(out, "    \"entity_count\": {},", level.entities.len());
        let _ = writeln!(
            out,
            "    \"sculpt_stamp_count\": {},",
            level.sculpt_stamps.len()
        );
        let _ = writeln!(
            out,
            "    \"has_heightfield\": {},",
            level.heightfield.is_some()
        );
        let _ = writeln!(
            out,
            "    \"imported_mesh\": {},",
            self.imported_glb_bytes.is_some()
                || self.imported_mesh_source.is_some()
                || self.imported_dag.is_some()
        );
        let _ = writeln!(
            out,
            "    \"paint_stroke_count\": {},",
            self.workspace.interactive.paint.stroke_count
        );
        out.push_str("    \"cli_inputs\": {\n");
        let opt_json = |v: &Option<String>| match v {
            Some(s) => json_escape(s),
            None => "null".to_string(),
        };
        let _ = writeln!(out, "      \"level\": {},", opt_json(&self.cli_level_input));
        let _ = writeln!(out, "      \"obj\": {},", opt_json(&self.cli_obj_input));
        let _ = writeln!(out, "      \"glb\": {},", opt_json(&self.cli_glb_input));
        let _ = writeln!(
            out,
            "      \"session\": {}",
            opt_json(&self.cli_session_input)
        );
        out.push_str("    },\n");

        out.push_str("    \"entities\": [\n");
        for (idx, ent) in level.entities.iter().enumerate() {
            let comma = if idx + 1 < level.entities.len() {
                ","
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "      {{\"id\": {}, \"name\": {}, \"kind\": {}, \"pos\": [{:.4}, {:.4}, {:.4}], \"yaw\": {:.4}, \"speed\": {:.4}}}{comma}",
                ent.id,
                json_escape(&ent.name),
                json_escape(ent.kind.as_str()),
                ent.pos[0],
                ent.pos[1],
                ent.pos[2],
                ent.yaw,
                ent.speed
            );
        }
        out.push_str("    ]\n");
        out.push_str("  },\n");

        out.push_str("  \"assets\": [\n");
        for (idx, (rel, kind, bytes)) in manifest_entries.iter().enumerate() {
            let comma = if idx + 1 < manifest_entries.len() {
                ","
            } else {
                ""
            };
            let sha = asset_db::sha256_hex(bytes);
            let fnv = format!("{:016x}", fnv1a64(bytes));
            let _ = writeln!(
                out,
                "    {{\"path\": {}, \"kind\": {}, \"size_bytes\": {}, \"sha256\": {}, \"fnv1a64\": {}}}{comma}",
                json_escape(rel),
                json_escape(kind),
                bytes.len(),
                json_escape(&sha),
                json_escape(&fnv)
            );
        }
        out.push_str("  ],\n");

        let mut db_records: Vec<_> = self.workspace.context.doc.db.records().collect();
        db_records.sort_by(|a, b| a.uri.cmp(&b.uri));
        out.push_str("  \"asset_db_inventory\": [\n");
        for (idx, rec) in db_records.iter().enumerate() {
            let comma = if idx + 1 < db_records.len() { "," } else { "" };
            let sha = asset_db::sha256_hex(&rec.payload);
            let _ = writeln!(
                out,
                "    {{\"id\": {}, \"uri\": {}, \"kind\": {}, \"version\": {}, \"size_bytes\": {}, \"sha256\": {}}}{comma}",
                rec.id.0,
                json_escape(&rec.uri),
                json_escape(rec.kind.as_str()),
                rec.version,
                rec.payload.len(),
                json_escape(&sha)
            );
        }
        out.push_str("  ]\n");
        out.push_str("}\n");
        out
    }
}

/// Bundles a self-contained, relocatable game package from explicit CLI asset/scene inputs
/// (`--level`, `--obj`, `--glb`, `--session`), or falls back to a default workspace if none are given.
pub fn export_portable_game_package_with_cli(
    out_dir: &Path,
    exe_override: Option<&Path>,
    level_path: Option<&Path>,
    obj_path: Option<&Path>,
    glb_path: Option<&Path>,
    session_path: Option<&Path>,
) -> Result<String, String> {
    let mut app = DesktopStudioApp::new();
    if let Some(p) = session_path {
        let _ = app.load_session_from_path(p)?;
    }
    if let Some(p) = level_path {
        let _ = app.load_level_from_path(p)?;
    }
    if let Some(p) = obj_path {
        app.load_obj_from_path(p)?;
    }
    if let Some(p) = glb_path {
        let _ = app.load_glb_from_path(p)?;
    }
    app.export_portable_game_package(out_dir, exe_override)
}

pub fn resolve_broadsword_game_exe(exe_override: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = exe_override {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!(
            "explicit game executable not found at {}",
            p.display()
        ));
    }
    let names = [session::GAME_EXE_PACKAGE_NAME];
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    let cur_exe = std::env::current_exe().ok();
    let is_release = cur_exe
        .as_ref()
        .map(|p| {
            p.components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case("release"))
        })
        .unwrap_or(false);
    let (primary_profile, secondary_profile) = if is_release {
        ("release", "debug")
    } else {
        ("debug", "release")
    };
    if let Some(cur) = cur_exe {
        // Cargo 1.100 places test binaries at `<target>/<profile>/build/<pkg>/<hash>/out/<exe>`.
        for anc in cur.ancestors().skip(1).take(6) {
            search_dirs.push(anc.to_path_buf());
            search_dirs.push(anc.join(primary_profile));
            search_dirs.push(anc.join(secondary_profile));
        }
    }
    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        let td = PathBuf::from(target_dir);
        search_dirs.push(td.join(primary_profile));
        search_dirs.push(td.join(secondary_profile));
    }
    for base in [
        std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from),
        std::env::current_dir().ok(),
    ]
    .into_iter()
    .flatten()
    {
        for anc in base.ancestors().take(4) {
            let build_root = anc.join("build");
            search_dirs.push(build_root.join(primary_profile));
            search_dirs.push(build_root.join(secondary_profile));
        }
    }
    for dir in &search_dirs {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    Err(format!(
        "standalone {} not found (refusing to package {} or ship executable.present=false)",
        session::GAME_EXE_PACKAGE_NAME,
        session::STUDIO_EXE_NAME
    ))
}

/// Bundles a self-contained, relocatable game package (`assets/` + optional executable + `%~dp0`
/// launcher + `BSGAMEPKG 1` checksum manifest + `export_manifest.json`) and verifies every entry cleanly.
pub fn export_portable_game_package(
    out_dir: &Path,
    exe_override: Option<&Path>,
) -> Result<String, String> {
    export_portable_game_package_with_cli(out_dir, exe_override, None, None, None, None)
}
