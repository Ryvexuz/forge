//! Studio CLI inputs and portable game packaging.
//!
//! A game package is built from [`PackageInputs`], a copy of everything it
//! contains. Both blocking and background exports stage and verify files
//! beside the entries being replaced. Only the main thread publishes them
//! and adopts the exported assets.

mod executable;
mod sdl3;
mod session_io;
mod staging;

pub use executable::resolve_broadsword_game_exe;
pub(crate) use session_io::ImportedMeshInfo;
use staging::PackageStage;

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use adaptive_geom::SourceMesh;
use asset_db::{AssetDb, AssetRecord};
use live_link::export_glb_textured_bytes;
use live_link::level::{LevelEntity, LevelEntityKind, PlayableLevel};

use crate::app::frame::build_dcc_hero_mesh;
use crate::background_actions::{
    BackgroundAction, FileRevision, FolderRevision, Publication, StagingDir, StagingPlan, Step,
    asset_state,
};
use crate::path_requests::{check_new_folder_target, check_parent_folder};
use crate::sculpt::{TERRAIN_WORLD_SIZE, sample_terrain_height};
use crate::session::{StudioSessionData, fnv1a64, json_escape, verify_portable_game_package};
use crate::studio_shell::interactive::{AudioPatternState, EXPORTED_PNG, TexturePaintCanvas};
use crate::viewport::STUDIO_ORDER;
use crate::{DesktopStudioApp, capability_pipeline, session};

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
    /// An active imported GLB is copied verbatim, including embedded extras and unseen nodes.
    pub fn export_portable_game_package(
        &mut self,
        out_dir: &Path,
        exe_override: Option<&Path>,
    ) -> Result<String, String> {
        let out_dir = &self.named_path(out_dir);
        self.build_game_package(PackageTarget::update(out_dir)?, exe_override)
    }

    /// The synchronous prompt has the same new-or-empty folder contract as the
    /// background prompt. Adopt records only after the final destination wins.
    pub(super) fn export_game_package_to_new_folder(
        &mut self,
        dir: &Path,
        create_missing_parents: bool,
    ) -> Result<String, String> {
        let dir = &self.named_path(dir);
        self.build_game_package(
            PackageTarget::new_folder(dir, create_missing_parents)?,
            None,
        )
    }

    fn build_game_package(
        &mut self,
        target: PackageTarget,
        exe_override: Option<&Path>,
    ) -> Result<String, String> {
        target.check_sources(self)?;
        let mut inputs = self.package_inputs()?;
        let player = PlayerSource::capture(exe_override)?;
        let package = target.stage(&mut inputs, player, &|_, _| Ok(()))?;
        self.publish_package(package, &inputs)
    }

    fn publish_package(
        &mut self,
        package: StagedPackage,
        inputs: &PackageInputs,
    ) -> Result<String, String> {
        self.verify_invariants()?;
        let status = package.publish(self)?;
        self.record_package(inputs);
        Ok(inputs.publication_status(status))
    }

    /// Starts [`Self::export_portable_game_package`] in the background and
    /// returns the job number. The package holds the project as it is now,
    /// whatever is edited meanwhile. A package that is already in `out_dir` stays
    /// as it is until the new one is complete.
    pub fn start_game_package(
        &mut self,
        out_dir: &Path,
        exe_override: Option<&Path>,
    ) -> Result<u64, String> {
        let out_dir = &self.named_path(out_dir);
        self.start_package_job(PackageTarget::update(out_dir)?, exe_override)
    }

    /// As [`Self::start_game_package`], for a new or empty folder chosen in the
    /// path prompt.
    pub fn start_game_package_to_folder(
        &mut self,
        dir: &Path,
        create_missing_parents: bool,
        exe_override: Option<&Path>,
    ) -> Result<u64, String> {
        let dir = &self.named_path(dir);
        self.start_package_job(
            PackageTarget::new_folder(dir, create_missing_parents)?,
            exe_override,
        )
    }

    fn start_package_job(
        &mut self,
        target: PackageTarget,
        exe_override: Option<&Path>,
    ) -> Result<u64, String> {
        self.check_action_free(BackgroundAction::PackageGame)?;
        target.check_sources(self)?;
        let mut inputs = self.package_inputs()?;
        // Resolve once at dispatch. A missing player still reports through
        // Jobs like other build errors, even if it appears while queued.
        let player = PlayerSource::capture(exe_override);
        self.start_action(BackgroundAction::PackageGame, move |step| {
            let package = target.stage(&mut inputs, player?, step)?;
            Ok(Box::new(move |app: &mut Self| {
                app.publish_package(package, &inputs)
                    .map(Publication::Published)
            }))
        })
    }

    /// Studio can reopen the packaged session to reproduce the scene and its
    /// scalar sound and material controls. The player uses the rendered WAV,
    /// PNG and mesh. Start with v1 defaults so CAD, Geo, playhead and pattern
    /// editor state stay private, as do all project documents and graph sources.
    fn capture_game_session(
        &self,
        paint: &TexturePaintCanvas,
        db: &AssetDb,
    ) -> Result<StudioSessionData, String> {
        let mut settings =
            StudioSessionData::from_text_in(session::SESSION_HEADER, Path::new("."))?;
        settings.active_studio_idx = STUDIO_ORDER
            .iter()
            .position(|&s| s == self.active_studio)
            .unwrap_or(0);
        settings.biome = self.active_biome;
        settings.sun_angle_idx = self.sun_angle_idx;
        settings.audio_bpm = self.workspace.interactive.audio.bpm;
        settings.audio_fx = self.workspace.interactive.audio.master_fx;
        settings.nodegraph_blend = self.proc_graph.blend_factor();
        settings.nodegraph_solid = self.proc_graph.solid_luma();
        // A first export can bind the painted source in the candidate DB only.
        // Validate that exact pair without packaging any editable material.
        settings.clone().attach_material(
            &self.proc_graph,
            paint,
            db,
            &self.material_library_dir(),
        )?;
        Ok(settings)
    }

    /// Copies what a package contains. Fails if this project cannot be packaged.
    fn package_inputs(&mut self) -> Result<PackageInputs, String> {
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
        self.check_graph_edit()?;
        // Preserve the user's pending paint commit. A source needed only for
        // export belongs to the candidate DB until the package is published.
        let original_db = self.workspace.context.doc.db.clone();
        let mut db = original_db.clone();
        let mut paint = self.workspace.interactive.paint.clone();
        paint.export_binding(&mut db)?;

        let hero = HeroSource::capture(self);
        let has_authored_scene = !self.placed_entities.is_empty()
            || !self.sculpt_stamps.is_empty()
            || self.loaded_heightfield.is_some()
            || self.authored_level_name.is_some()
            || !matches!(hero, HeroSource::Rig { .. })
            || self.imported_dag.is_some()
            || self.cli_level_input.is_some()
            || self.cli_session_input.is_some();
        let is_demo_fallback = !has_authored_scene;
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
        Ok(PackageInputs {
            previous: PackageOwner::capture(self),
            has_authored_scene,
            is_demo_fallback,
            level,
            hero,
            session: self.capture_game_session(&paint, &db)?,
            paint,
            audio: self.workspace.interactive.audio.clone(),
            cli_level: self.cli_level_input.clone(),
            cli_session: self.cli_session_input.clone(),
            core_copies: self.workspace.context.core_copies,
            original_db,
            db,
        })
    }

    /// Records the assets of a finished package in the project. An asset that was
    /// changed after the package was started is newer and stays.
    fn record_package(&mut self, built: &PackageInputs) {
        const WAV: &str = "audio://studio/pattern_stereo.wav";
        const HERO: &str = "dcc://hero/character_rig.glb";
        let current = PackageOwner::capture(self);
        let live = &mut self.workspace.context.doc.db;
        let unchanged =
            |db: &AssetDb, uri: &str| asset_state(db, uri) == asset_state(&built.original_db, uri);
        let material_current =
            current.material == built.previous.material && unchanged(live, session::SOURCE);
        let hero_current = current.import == built.previous.import
            && (!matches!(built.hero, HeroSource::Rig { .. }) || material_current);
        let png_current = material_current && unchanged(live, EXPORTED_PNG);
        let wav_current = unchanged(live, WAV);
        let mut records: Vec<&AssetRecord> = built
            .db
            .records()
            .filter(|record| built.original_db.get_by_uri(&record.uri) != Some(record))
            .collect();
        records.sort_unstable_by_key(|record| record.id);
        for record in records {
            let uri = record.uri.as_str();
            if !unchanged(live, uri)
                || (uri == session::SOURCE && !material_current)
                || (uri == EXPORTED_PNG && !png_current)
                || (uri == HERO && !hero_current)
            {
                continue;
            }
            let mut metadata = record.metadata.clone();
            if metadata.get("source_uri").map(String::as_str) == Some(session::SOURCE) {
                // A different asset can take the next ID while the package is
                // built. Pin the newly adopted source under its live ID.
                let Some(source) = live.get_by_uri(session::SOURCE) else {
                    continue;
                };
                let Ok(pin) = live.source_revision(source.id) else {
                    continue;
                };
                metadata.insert("source_id".into(), pin.id.0.to_string());
                metadata.insert("source_manifest_sha256".into(), pin.manifest_sha256);
            }
            live.upsert(
                record.uri.clone(),
                record.kind,
                record.payload.as_ref().clone(),
                metadata,
            );
        }
        let interactive = &mut self.workspace.interactive;
        if png_current && current.png == built.previous.png {
            interactive.paint.last_png_bytes = built.paint.last_png_bytes;
        }
        if wav_current && current.wav == built.previous.wav {
            interactive.audio.last_wav_bytes = built.audio.last_wav_bytes;
            interactive.audio.last_peak = built.audio.last_peak;
            interactive.audio.spectrum_bands = built.audio.spectrum_bands;
        }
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
}

/// Where a package is built and where replaced files wait, inside its
/// staging folder.
const NEW_PACKAGE: &str = "new";
const OLD_PACKAGE: &str = "old";

/// The mesh of the package's hero.
enum HeroSource {
    /// An imported GLB and its name, packaged as it is.
    Glb(String, Vec<u8>),
    /// An imported OBJ and its name.
    Mesh(String, SourceMesh),
    /// The built-in character with the painted picture.
    Rig { anim_phase: f32 },
}

impl HeroSource {
    fn capture(app: &DesktopStudioApp) -> Self {
        // Project files retain the last import even after switching back to
        // terrain. Only a selected import belongs in either game manifest.
        if app.imported_mesh_shown()
            && let Some(info) = &app.imported_mesh
        {
            // Mesh names can come from a project saved on another platform.
            let name = info.name.rsplit(['/', '\\']).next().unwrap_or_default();
            if let Some(glb) = &app.imported_glb_bytes {
                return Self::Glb(name.to_owned(), glb.clone());
            }
            if let Some((_, mesh)) = &app.imported_mesh_source {
                return Self::Mesh(name.to_owned(), mesh.clone());
            }
        }
        Self::Rig {
            anim_phase: app.hero_anim_phase,
        }
    }
}

/// A package may still publish its captured scene after edits. Adopt only
/// records and diagnostics that still describe the same live selection.
struct PackageOwner {
    import: Option<u64>,
    material: u64,
    png: usize,
    wav: (usize, f32, [f32; 8]),
}

impl PackageOwner {
    fn capture(app: &DesktopStudioApp) -> Self {
        let interactive = &app.workspace.interactive;
        let audio = &interactive.audio;
        Self {
            import: app
                .imported_mesh
                .as_ref()
                .filter(|_| app.imported_mesh_shown())
                .map(|mesh| mesh.revision),
            material: app.material_generation,
            png: interactive.paint.last_png_bytes,
            wav: (audio.last_wav_bytes, audio.last_peak, audio.spectrum_bands),
        }
    }
}

/// A copy of everything a game package contains, independent of the app.
struct PackageInputs {
    previous: PackageOwner,
    has_authored_scene: bool,
    is_demo_fallback: bool,
    level: PlayableLevel,
    hero: HeroSource,
    session: StudioSessionData,
    paint: TexturePaintCanvas,
    audio: AudioPatternState,
    cli_level: Option<String>,
    cli_session: Option<String>,
    core_copies: usize,
    /// The project's assets when the package was started.
    original_db: AssetDb,
    /// Updated copy used to publish changes back to the editor after success.
    db: AssetDb,
}

impl PackageInputs {
    fn publication_status(&self, mut status: String) -> String {
        if matches!(self.hero, HeroSource::Glb(..)) {
            status.push_str(" (original GLB copied with all embedded extras and unseen nodes)");
        }
        status
    }

    /// Writes and verifies a private package. Returns its summary.
    fn build(
        &mut self,
        stage: &mut PackageStage,
        player: &PlayerSource,
        step: Step<'_>,
    ) -> Result<(String, PackageRevision), String> {
        let out_dir = stage.create_tree(NEW_PACKAGE)?;
        let assets_dir = out_dir.join("assets");

        step(0.05, "writing the picture and the mesh")?;
        let png_bytes = self.paint.export_png_and_publish(&mut self.db)?;
        stage.write(&assets_dir.join("hero_albedo.png"), &png_bytes)?;

        let glb_bytes = self.hero_glb()?;
        stage.write(&assets_dir.join("hero_character.glb"), &glb_bytes)?;

        step(0.2, "writing the audio, level and session")?;
        let wav_bytes =
            capability_pipeline::execute_real_audio_dsp_wav(&mut self.audio, &mut self.db)?
                .wav_bytes;
        stage.write(&assets_dir.join("soundtrack.wav"), &wav_bytes)?;

        let level_text = self.level.to_text().map_err(|e| e.to_string())?;
        stage.write(&assets_dir.join("level.bslevel"), level_text.as_bytes())?;
        let level_bytes =
            std::fs::read(assets_dir.join("level.bslevel")).map_err(|e| e.to_string())?;

        stage.save_session(&assets_dir.join("session.bssession"), &self.session)?;
        let sess_bytes =
            std::fs::read(assets_dir.join("session.bssession")).map_err(|e| e.to_string())?;

        let mut manifest_entries: Vec<(&'static str, &'static str, Vec<u8>)> = vec![
            ("assets/hero_albedo.png", "texture", png_bytes),
            ("assets/hero_character.glb", "mesh", glb_bytes),
            ("assets/soundtrack.wav", "audio", wav_bytes),
            ("assets/level.bslevel", "level", level_bytes),
            ("assets/session.bssession", "session", sess_bytes),
        ];

        step(0.35, "copying the game")?;
        let dest_exe = out_dir.join(session::GAME_EXE_PACKAGE_NAME);
        let exe_bytes = player.copy_to(&dest_exe, stage.create(&dest_exe)?, step)?;
        let exe_sha = asset_db::sha256_hex(&exe_bytes);
        let exe_size = exe_bytes.len();
        let exe_name = player
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(session::GAME_EXE_PACKAGE_NAME)
            .to_string();
        let bundled_exe_info = Some((exe_name, exe_size, exe_sha));
        manifest_entries.push((session::GAME_EXE_PACKAGE_NAME, "executable", exe_bytes));

        let sdl3 = sdl3::runtime_files();
        if let Ok(files) = &sdl3 {
            for (name, kind, bytes) in files {
                stage.write(&out_dir.join(name), bytes)?;
                manifest_entries.push((*name, *kind, bytes.clone()));
            }
        }

        // Both launchers open the game. `--smoke-frames N` runs the check instead.
        let launcher_body = if cfg!(windows) {
            "@echo off\r\n\"%~dp0broadsword-game.exe\" --manifest \"%~dp0export_manifest.json\" --play %*\r\n".to_owned()
        } else {
            let sdl3_dir = if sdl3.as_ref().is_ok_and(|files| !files.is_empty()) {
                "export FORGE_SDL3_DIR=\"$DIR\"\n"
            } else {
                ""
            };
            format!(
                "#!/bin/sh\nset -eu\nDIR=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd)\n{sdl3_dir}exec \"$DIR/broadsword-game\" --manifest \"$DIR/export_manifest.json\" --play \"$@\"\n"
            )
        };
        let launcher_path = out_dir.join(session::LAUNCHER_SCRIPT_NAME);
        let launcher = stage.create(&launcher_path)?;
        launcher
            .write_all(launcher_body.as_bytes())
            .map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            launcher
                .set_permissions(std::fs::Permissions::from_mode(0o755))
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
        stage.write(&out_dir.join("PACKAGE_MANIFEST.txt"), manifest.as_bytes())?;

        step(0.6, "writing the manifest")?;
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
            &manifest_entries,
            bundled_exe_info.as_ref(),
            invoker_exe.as_ref(),
        );
        stage.write(
            &out_dir.join("export_manifest.json"),
            export_json.as_bytes(),
        )?;

        step(0.85, "checking the package")?;
        stage.check()?;
        let staged = inspect_stage(&out_dir)?;
        let verified = verify_owned_package(&out_dir)?;
        let mut summary = format!(
            "game_pkg_ok files={verified} authored={} core_copies={}",
            self.has_authored_scene, self.core_copies
        );
        if let Err(why) = sdl3 {
            summary.push_str(&format!(
                " (SDL3 not included, so the game needs it on the other PC: {why})"
            ));
        }
        Ok((summary, staged))
    }

    /// The hero as GLB, recorded like `export_dcc_hero_glb` does.
    fn hero_glb(&mut self) -> Result<Vec<u8>, String> {
        let mut meta = std::collections::BTreeMap::new();
        let glb = match &self.hero {
            HeroSource::Glb(_, glb) => {
                meta.insert("format".into(), "glb_2_0_imported".into());
                glb.clone()
            }
            HeroSource::Mesh(name, mesh) => {
                let uvs = vec![[0.0_f32, 0.0_f32]; mesh.positions.len()];
                meta.insert("format".into(), "glb_2_0_from_obj".into());
                meta.insert("tris".into(), mesh.indices.len().to_string());
                export_glb_textured_bytes(
                    name,
                    &mesh.positions,
                    &mesh.normals,
                    &mesh.colors,
                    &uvs,
                    &mesh.indices,
                    None,
                )?
            }
            HeroSource::Rig { anim_phase } => {
                meta = self.paint.export_binding(&mut self.db)?;
                let (mesh, uvs) = build_dcc_hero_mesh(&self.paint, *anim_phase, None);
                let png = mediaio::export_rgba_png_bytes(
                    self.paint.width as u32,
                    self.paint.height as u32,
                    self.paint.pixels.as_flattened(),
                )?;
                meta.insert("format".into(), "glb_2_0_textured".into());
                meta.insert("tris".into(), mesh.indices.len().to_string());
                export_glb_textured_bytes(
                    "hero_character",
                    &mesh.positions,
                    &mesh.normals,
                    &mesh.colors,
                    &uvs,
                    &mesh.indices,
                    Some(&png),
                )?
            }
        };
        self.db.upsert(
            "dcc://hero/character_rig.glb",
            asset_db::AssetKind::Mesh,
            glb.clone(),
            meta,
        );
        Ok(glb)
    }

    fn build_export_manifest_json(
        &self,
        manifest_entries: &[(&str, &str, Vec<u8>)],
        bundled_exe: Option<&(String, usize, String)>,
        invoker_exe: Option<&(String, usize, String)>,
    ) -> String {
        use std::fmt::Write as _;

        let level = &self.level;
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
        let _ = writeln!(out, "  \"is_authored_scene\": {},", self.has_authored_scene);
        let _ = writeln!(out, "  \"is_demo_fallback\": {},", self.is_demo_fallback);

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
        let (obj, glb) = match &self.hero {
            HeroSource::Glb(name, _) => (None, Some(name)),
            HeroSource::Mesh(name, _) => (Some(name), None),
            HeroSource::Rig { .. } => (None, None),
        };
        let _ = writeln!(
            out,
            "    \"imported_mesh\": {},",
            obj.is_some() || glb.is_some()
        );
        let _ = writeln!(
            out,
            "    \"paint_stroke_count\": {},",
            self.paint.stroke_count
        );
        out.push_str("    \"cli_inputs\": {\n");
        let opt_json = |v: Option<&String>| match v {
            Some(s) => json_escape(s),
            None => "null".to_string(),
        };
        let _ = writeln!(
            out,
            "      \"level\": {},",
            opt_json(self.cli_level.as_ref())
        );
        let _ = writeln!(out, "      \"obj\": {},", opt_json(obj));
        let _ = writeln!(out, "      \"glb\": {},", opt_json(glb));
        let _ = writeln!(
            out,
            "      \"session\": {}",
            opt_json(self.cli_session.as_ref())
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

        // Only these three outputs have package-owned database records.
        // Even a private asset with identical bytes must keep its URI private.
        let db_records: Vec<_> = [
            ("audio://studio/pattern_stereo.wav", "assets/soundtrack.wav"),
            ("dcc://hero/character_rig.glb", "assets/hero_character.glb"),
            (EXPORTED_PNG, "assets/hero_albedo.png"),
        ]
        .into_iter()
        .filter_map(|(uri, path)| {
            let record = self.db.get_by_uri(uri)?;
            manifest_entries
                .iter()
                .any(|(rel, _, bytes)| {
                    *rel == path && record.payload.as_slice() == bytes.as_slice()
                })
                .then_some(record)
        })
        .collect();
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

/// A rebuild can replace even the automatically discovered player between
/// dispatch and publication. Keep only its path and revision on the host.
struct PlayerSource {
    path: PathBuf,
    revision: FileRevision,
}

impl PlayerSource {
    fn capture(exe_override: Option<&Path>) -> Result<Self, String> {
        let path = resolve_broadsword_game_exe(exe_override)?;
        let path = std::path::absolute(&path).map_err(|e| io_error(&path, e))?;
        let file = fs::File::open(&path).map_err(|e| io_error(&path, e))?;
        let meta = file.metadata().map_err(|e| io_error(&path, e))?;
        if !meta.is_file() {
            return Err(format!("game executable is not a file: {}", path.display()));
        }
        let revision = FileRevision::from_file(&file).map_err(|e| io_error(&path, e))?;
        Ok(Self { path, revision })
    }

    fn changed(&self) -> String {
        format!("game executable changed: {}", self.path.display())
    }

    fn check(&self) -> Result<(), String> {
        if !self.revision.unchanged(&self.path) {
            return Err(self.changed());
        }
        Ok(())
    }

    /// Copy only the observed length, checking cancellation after each chunk.
    /// Both manifests and the execute bits describe this same open file.
    fn copy_to(
        &self,
        dest: &Path,
        output: &mut fs::File,
        step: Step<'_>,
    ) -> Result<Vec<u8>, String> {
        let failed = |e| {
            format!(
                "failed to copy {} to {}: {e}",
                self.path.display(),
                dest.display()
            )
        };
        self.check()?;
        let mut input = fs::File::open(&self.path).map_err(failed)?;
        let meta = input.metadata().map_err(failed)?;
        if self.revision != FileRevision::from_file(&input).map_err(failed)? {
            return Err(self.changed());
        }
        let mut bytes = Vec::new();
        while (bytes.len() as u64) < meta.len() {
            let start = bytes.len();
            let chunk = (meta.len() - start as u64).min(1024 * 1024);
            let read = (&mut input)
                .take(chunk)
                .read_to_end(&mut bytes)
                .map_err(failed)?;
            if read as u64 != chunk {
                return Err(self.changed());
            }
            output.write_all(&bytes[start..]).map_err(failed)?;
            let progress = bytes.len() as f32 / meta.len() as f32;
            step(0.35 + 0.2 * progress, "copying the game")?;
        }
        if input.read(&mut [0]).map_err(failed)? != 0
            || self.revision != FileRevision::from_file(&input).map_err(failed)?
        {
            return Err(self.changed());
        }
        self.check()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = (meta.permissions().mode() & 0o777) | 0o111;
            output
                .set_permissions(fs::Permissions::from_mode(mode))
                .map_err(failed)?;
        }
        Ok(bytes)
    }
}

// The two inventories go last. No other name in the output tree belongs to
// the exporter, even when the containing folder was created by Studio.
const REQUIRED: [&str; 7] = [
    "assets/hero_albedo.png",
    "assets/hero_character.glb",
    "assets/soundtrack.wav",
    "assets/level.bslevel",
    "assets/session.bssession",
    session::GAME_EXE_PACKAGE_NAME,
    session::LAUNCHER_SCRIPT_NAME,
];
const OPTIONAL: [&str; 2] = [session::PACKAGED_SDL3, session::PACKAGED_SDL3_LICENSE];
const INVENTORIES: [&str; 2] = ["PACKAGE_MANIFEST.txt", "export_manifest.json"];

fn members() -> impl Iterator<Item = &'static str> {
    REQUIRED.into_iter().chain(OPTIONAL).chain(INVENTORIES)
}

type Files = BTreeMap<&'static str, FileStamp>;

/// Identity and file attributes expected to survive a transaction's renames.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    size: u64,
    modified: Option<std::time::SystemTime>,
    permissions: fs::Permissions,
    id: foundation::file_id::FileId,
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

fn io_error(path: &Path, error: io::Error) -> String {
    format!("{}: {error}", path.display())
}

/// Never follow a symlink or Windows junction, even at an intermediate folder.
fn entry(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match path.symlink_metadata() {
        Ok(meta) => {
            #[cfg(windows)]
            let linked = {
                use std::os::windows::fs::MetadataExt;
                meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
            };
            #[cfg(not(windows))]
            let linked = meta.is_symlink();
            if linked {
                return Err(format!("refusing linked package path {}", path.display()));
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_error(path, e)),
    }
}

fn check_folders(dir: &Path) -> Result<(), String> {
    let mut current = PathBuf::new();
    for part in dir.components() {
        current.push(part);
        if matches!(part, std::path::Component::Normal(_))
            && entry(&current)?.is_some_and(|meta| !meta.is_dir())
        {
            return Err(format!(
                "Target path is not a folder: {}",
                current.display()
            ));
        }
    }
    Ok(())
}

fn file_stamp(file: &Path) -> Result<Option<FileStamp>, String> {
    entry(file)?.map(|meta| stamp(file, &meta)).transpose()
}

fn stamp(file: &Path, meta: &fs::Metadata) -> Result<FileStamp, String> {
    if !meta.is_file() {
        return Err(format!("{} is not a regular package file", file.display()));
    }
    let id = foundation::file_id::FileId::from_path(file).map_err(|e| io_error(file, e))?;
    Ok(FileStamp {
        size: meta.len(),
        modified: meta.modified().ok(),
        permissions: meta.permissions(),
        id,
        #[cfg(not(unix))]
        created: meta.created().ok(),
    })
}

/// NTFS can reuse a recently vacated name's creation time on rename. Read
/// the new time from the same file handle, keeping all other checks intact.
/// Once rename succeeds the caller must record the move even if querying
/// the handle fails, so rollback can still account for it.
fn move_member(from: &Path, to: &Path, expected: &FileStamp) -> io::Result<FileStamp> {
    #[cfg(windows)]
    let source = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new().access_mode(0).open(from)?
    };
    fs::rename(from, to)?;
    #[cfg(windows)]
    if let Ok(created) = source.metadata().and_then(|m| m.created()) {
        return Ok(FileStamp {
            created: Some(created),
            ..expected.clone()
        });
    }
    Ok(expected.clone())
}

/// Keep inventory and payload hashing on the worker. A later in-place edit
/// can preserve both length and mtime, so compare Unix change times as well
/// until publication starts. Renames themselves can change ctime, so rollback
/// uses the stable file stamps separately.
#[derive(Debug, Default, PartialEq, Eq)]
struct PackageRevision {
    files: Files,
    #[cfg(unix)]
    changed: BTreeMap<&'static str, (i64, i64)>,
}

impl PackageRevision {
    fn capture(dir: &Path) -> Result<Self, String> {
        check_folders(&dir.join("assets"))?;
        let mut revision = Self::default();
        for name in members() {
            let path = dir.join(name);
            if let Some(meta) = entry(&path)? {
                revision.files.insert(name, stamp(&path, &meta)?);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    revision
                        .changed
                        .insert(name, (meta.ctime(), meta.ctime_nsec()));
                }
            }
        }
        Ok(revision)
    }
}

fn inspect_members(dir: &Path) -> Result<Files, String> {
    Ok(PackageRevision::capture(dir)?.files)
}

fn inspect_stage(dir: &Path) -> Result<PackageRevision, String> {
    let revision = PackageRevision::capture(dir)?;
    let optional = OPTIONAL.map(|name| revision.files.contains_key(name));
    if !REQUIRED
        .iter()
        .chain(&INVENTORIES)
        .all(|name| revision.files.contains_key(name))
        || optional[0] != optional[1]
    {
        return Err(format!("incomplete staged package in {}", dir.display()));
    }
    // A new destination is published by renaming the whole folder, so also
    // reject undeclared files in the stage. Foreign destination files stay.
    for path in [dir.to_owned(), dir.join("assets")] {
        for item in fs::read_dir(&path).map_err(|e| io_error(&path, e))? {
            let item = item.map_err(|e| io_error(&path, e))?.path();
            if item != dir.join("assets") && !members().any(|name| item == dir.join(name)) {
                return Err(format!(
                    "unexpected staged package member {}",
                    item.display()
                ));
            }
        }
    }
    Ok(revision)
}

/// A familiar filename is not permission to replace it. Before following
/// either inventory, require the exact payload names once in each. The
/// existing verifier then checks the actual bytes against both inventories.
fn verify_owned_package(dir: &Path) -> Result<usize, String> {
    use foundation::json::{JsonValue, parse_json};
    let read = |name: &str| {
        let path = dir.join(name);
        fs::read_to_string(&path).map_err(|e| io_error(&path, e))
    };
    let text = read(INVENTORIES[0])?;
    let listed: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .skip(1)
        .map(|line| line.split('|').next().unwrap_or_default())
        .collect();
    let json = parse_json(&read(INVENTORIES[1])?)
        .map_err(|e| format!("invalid export_manifest.json: {e}"))?;
    let assets = json
        .get("assets")
        .and_then(JsonValue::as_array)
        .ok_or("missing game assets")?;
    // An optional file on disk belongs to the package only if it is listed.
    let mut expected = REQUIRED.to_vec();
    for name in OPTIONAL {
        if listed.contains(&name) || entry(&dir.join(name))?.is_some() {
            expected.push(name);
        }
    }
    if listed.len() != expected.len()
        || assets.len() != expected.len()
        || !expected.iter().all(|path| {
            listed.contains(path)
                && assets
                    .iter()
                    .any(|asset| asset.get("path").and_then(JsonValue::as_str) == Some(*path))
        })
    {
        return Err(format!(
            "package inventories do not identify all files in {}",
            dir.display()
        ));
    }
    verify_portable_game_package(dir)
}

struct PackageTarget {
    dir: PathBuf,
    selected: FolderRevision,
    staging: StagingPlan,
    previous: PackageRevision,
    prompt_status: Option<String>,
}

impl PackageTarget {
    /// A verified package can itself supply Studio's open project, level or clip.
    /// Only its members are replaced. Other files beside them remain usable.
    fn check_sources(&self, app: &DesktopStudioApp) -> Result<(), String> {
        let paths: Vec<_> = members().map(|name| self.dir.join(name)).collect();
        app.export_sources()
            .check_outputs(paths.iter().map(PathBuf::as_path))
    }

    fn update(path: &Path) -> Result<Self, String> {
        Self::capture(path, true, None)
    }

    fn new_folder(path: &Path, create_missing_parents: bool) -> Result<Self, String> {
        check_folders(path)?;
        check_parent_folder(path, create_missing_parents)?;
        check_new_folder_target(path)?;
        Self::capture(
            path,
            create_missing_parents,
            Some(format!("Exported game to {}", path.display())),
        )
    }

    fn capture(
        path: &Path,
        create_missing_parents: bool,
        prompt_status: Option<String>,
    ) -> Result<Self, String> {
        let dir = std::path::absolute(path).map_err(|e| io_error(path, e))?;
        let previous = PackageRevision::capture(&dir)?;
        let complete = REQUIRED
            .iter()
            .chain(&INVENTORIES)
            .all(|name| previous.files.contains_key(name));
        if !previous.files.is_empty() && !complete {
            return Err(format!(
                "refusing to overwrite unverified game files in {}",
                path.display()
            ));
        }
        // An existing output can be a mount root or have a read-only parent.
        // Stage inside it for updates. A new folder or an empty-folder prompt
        // needs a sibling stage so the target stays absent or empty.
        let selected = FolderRevision::capture(&dir)?;
        let beside = if prompt_status.is_none() && selected.exists() {
            dir.join(INVENTORIES[0])
        } else {
            dir.clone()
        };
        let staging = StagingPlan::beside(&beside, "package", create_missing_parents)?;
        Ok(Self {
            dir,
            selected,
            staging,
            previous,
            prompt_status,
        })
    }

    fn check(&self) -> Result<(), String> {
        if PackageRevision::capture(&self.dir)? != self.previous {
            return Err(format!(
                "game package changed before publication in {}",
                self.dir.display()
            ));
        }
        if self.prompt_status.is_some() {
            check_new_folder_target(&self.dir)?;
        }
        // The existing verifier refuses packages containing Studio. A foreign
        // Studio binary beside the game must survive a rejected update.
        for name in ["broadsword-studio", "broadsword-studio.exe"] {
            if entry(&self.dir.join(name))?.is_some() {
                return Err(format!("portable game package must not bundle {name}"));
            }
        }
        self.selected.check()
    }

    fn stage(
        self,
        inputs: &mut PackageInputs,
        player: PlayerSource,
        step: Step<'_>,
    ) -> Result<StagedPackage, String> {
        self.check()?;
        player.check()?;
        if !self.previous.files.is_empty() {
            step(0.01, "checking the previous package")?;
            verify_owned_package(&self.dir).map_err(|e| {
                format!(
                    "refusing to overwrite unverified game package in {}: {e}",
                    self.dir.display()
                )
            })?;
        }
        step(0.04, "preparing the package")?;
        let mut stage = PackageStage::new(self.staging.create()?);
        let (summary, verified) = inputs.build(&mut stage, &player, step)?;
        step(0.99, "ready to publish the package")?;
        Ok(StagedPackage {
            target: self,
            player,
            stage,
            verified,
            summary,
        })
    }
}

struct StagedPackage {
    target: PackageTarget,
    player: PlayerSource,
    stage: PackageStage,
    verified: PackageRevision,
    summary: String,
}

impl StagedPackage {
    fn publish(mut self, app: &DesktopStudioApp) -> Result<String, String> {
        self.stage.check()?;
        let new = self.stage.folder.file(NEW_PACKAGE);
        if inspect_stage(&new)? != self.verified {
            return Err("staged game package changed before publication".into());
        }
        self.target.check()?;
        self.player.check()?;
        // A binding or Save As can change even after a worker is ready.
        self.target.check_sources(app)?;
        let dir = &self.target.dir;
        if entry(dir)?.is_none() || (cfg!(unix) && self.target.prompt_status.is_some()) {
            fs::rename(&new, dir).map_err(|e| {
                format!("failed to move the game package to {}: {e}", dir.display())
            })?;
        } else {
            self.stage.create_tree(OLD_PACKAGE)?;
            self.stage.backups = replace_package(
                &self.stage.folder,
                dir,
                &self.target.previous.files,
                &self.verified.files,
            )?;
        }
        let mut status = self.target.prompt_status.unwrap_or(self.summary);
        if let Err(warning) = self.stage.published() {
            status.push_str(&format!(" (package published, cleanup failed: {warning})"));
        }
        Ok(status)
    }
}

/// Move the verified files into an existing directory, preserving unrelated
/// contents. Check the entire set and then each move. As with other staged
/// exports, external writers can still race a filesystem check and rename.
fn replace_package(
    folder: &StagingDir,
    dir: &Path,
    previous: &Files,
    staged: &Files,
) -> Result<BTreeMap<PathBuf, FileStamp>, String> {
    let mut change = Replacement::begin(folder, dir, previous, staged)?;
    for name in members() {
        let new = staged.get(name);
        // A file the new package no longer has is still backed up, so an old
        // library cannot stay behind outside the new inventory.
        if new.is_none() && !previous.contains_key(name) {
            continue;
        }
        if let Err(error) = change
            .backup(name, previous.get(name))
            .and_then(|file| match new {
                Some(new) => file.install(new),
                None => Ok(()),
            })
        {
            return Err(change.rollback_error(error));
        }
    }
    Ok(change.commit())
}

/// Track the backup separately from the install. A conflict between them
/// belongs to someone else and must never be removed to make rollback succeed.
struct MemberChange {
    target: PathBuf,
    backup: PathBuf,
    staged: PathBuf,
    previous: Option<FileStamp>,
    installed: Option<FileStamp>,
}

impl MemberChange {
    fn install(&mut self, new: &FileStamp) -> Result<(), String> {
        check_folders(self.target.parent().unwrap())?;
        check_folders(self.staged.parent().unwrap())?;
        if file_stamp(&self.staged)?.as_ref() != Some(new) {
            return Err(format!("staged member changed: {}", self.staged.display()));
        }
        if entry(&self.target)?.is_some() {
            return Err(format!(
                "{} appeared during publication",
                self.target.display()
            ));
        }
        self.installed = Some(
            move_member(&self.staged, &self.target, new).map_err(|e| io_error(&self.target, e))?,
        );
        Ok(())
    }

    fn restore(&self) -> Result<(), String> {
        if self.installed.is_none() && self.previous.is_none() {
            return Ok(());
        }
        check_folders(self.target.parent().unwrap())?;
        if let Some(old) = &self.previous {
            check_folders(self.backup.parent().unwrap())?;
            if file_stamp(&self.backup)?.as_ref() != Some(old) {
                return Err(format!("backup changed: {}", self.backup.display()));
            }
        }
        if let Some(current) = file_stamp(&self.target)? {
            if self.installed.as_ref() != Some(&current) {
                return Err("destination occupied or changed".into());
            }
            check_folders(self.staged.parent().unwrap())?;
            if entry(&self.staged)?.is_some() {
                return Err(format!("staging path occupied: {}", self.staged.display()));
            }
            fs::rename(&self.target, &self.staged).map_err(|e| io_error(&self.target, e))?;
        }
        if self.previous.is_some() {
            if entry(&self.target)?.is_some() {
                return Err("destination occupied during restore".into());
            }
            fs::rename(&self.backup, &self.target).map_err(|e| io_error(&self.backup, e))?;
        }
        Ok(())
    }
}

struct Replacement<'a> {
    folder: &'a StagingDir,
    dir: &'a Path,
    changes: Vec<MemberChange>,
    created_assets: bool,
}

impl<'a> Replacement<'a> {
    fn begin(
        folder: &'a StagingDir,
        dir: &'a Path,
        previous: &Files,
        staged: &Files,
    ) -> Result<Self, String> {
        if inspect_members(dir)? != *previous
            || inspect_members(&folder.file(NEW_PACKAGE))? != *staged
        {
            return Err("game package changed before replacement".into());
        }
        let old = folder.file(OLD_PACKAGE);
        if !inspect_members(&old)?.is_empty() {
            return Err(format!("backup folder occupied: {}", old.display()));
        }
        fs::create_dir_all(old.join("assets")).map_err(|e| io_error(&old, e))?;
        let assets = dir.join("assets");
        let created_assets = entry(&assets)?.is_none();
        if created_assets {
            fs::create_dir(&assets).map_err(|e| io_error(&assets, e))?;
        }
        Ok(Self {
            folder,
            dir,
            changes: Vec::with_capacity(staged.len()),
            created_assets,
        })
    }

    fn backup(
        &mut self,
        name: &str,
        previous: Option<&FileStamp>,
    ) -> Result<&mut MemberChange, String> {
        let mut change = MemberChange {
            target: self.dir.join(name),
            staged: self.folder.file(NEW_PACKAGE).join(name),
            backup: self.folder.file(OLD_PACKAGE).join(name),
            previous: None,
            installed: None,
        };
        check_folders(change.target.parent().unwrap())?;
        if file_stamp(&change.target)?.as_ref() != previous {
            return Err(format!(
                "{} changed during publication",
                change.target.display()
            ));
        }
        if let Some(old) = previous {
            check_folders(change.backup.parent().unwrap())?;
            if entry(&change.backup)?.is_some() {
                return Err(format!("backup path occupied: {}", change.backup.display()));
            }
            change.previous = Some(
                move_member(&change.target, &change.backup, old)
                    .map_err(|e| io_error(&change.target, e))?,
            );
        }
        self.changes.push(change);
        Ok(self.changes.last_mut().expect("just recorded"))
    }

    fn rollback(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        for change in self.changes.drain(..).rev() {
            if let Err(error) = change.restore() {
                self.folder.preserve();
                let mut message = format!("failed to restore {}: {error}", change.target.display());
                if change.previous.is_some() {
                    message.push_str(&format!("; recovery backup: {}", change.backup.display()));
                }
                errors.push(message);
            }
        }
        if std::mem::take(&mut self.created_assets) {
            // Remove only the empty directory we created. A late occupant stays.
            let _ = fs::remove_dir(self.dir.join("assets"));
        }
        errors
    }

    fn rollback_error(mut self, cause: String) -> String {
        let mut error = format!(
            "failed to replace the game package in {}: {cause}",
            self.dir.display()
        );
        for detail in self.rollback() {
            error.push_str("; ");
            error.push_str(&detail);
        }
        error
    }

    fn commit(mut self) -> BTreeMap<PathBuf, FileStamp> {
        self.created_assets = false;
        self.changes
            .drain(..)
            .filter_map(|change| change.previous.map(|stamp| (change.backup, stamp)))
            .collect()
    }
}

impl Drop for Replacement<'_> {
    fn drop(&mut self) {
        // Handle unwinding as well as returned I/O errors.
        for detail in self.rollback() {
            let _ = writeln!(io::stderr(), "game package rollback: {detail}");
        }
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

/// Bundles a self-contained, relocatable game package (`assets/` + optional executable + `%~dp0`
/// launcher + `BSGAMEPKG 1` checksum manifest + `export_manifest.json`) and verifies every entry cleanly.
pub fn export_portable_game_package(
    out_dir: &Path,
    exe_override: Option<&Path>,
) -> Result<String, String> {
    export_portable_game_package_with_cli(out_dir, exe_override, None, None, None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        crate::scratch::create_dir(foundation::native::resolve_scratch_dir(None), name)
    }

    #[test]
    fn the_packaged_hero_is_the_one_the_dcc_export_writes() {
        let path = scratch("package-hero").join("hero.glb");
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.hero_anim_phase = 0.8;
        let mut inputs = app.package_inputs().unwrap();
        let glb = inputs.hero_glb().unwrap();
        app.export_dcc_hero_glb(&path).unwrap();
        assert!(glb == std::fs::read(&path).unwrap());
        let uri = "dcc://hero/character_rig.glb";
        assert_eq!(
            inputs.db.get_by_uri(uri),
            app.workspace.context.doc.db.get_by_uri(uri)
        );
    }

    #[test]
    fn player_copy_detects_a_resize_and_never_chases_appended_bytes() {
        use std::cell::Cell;

        let dir = scratch("package-player-resized");
        let source = dir.join("player");
        let file = fs::File::create_new(&source).unwrap();
        let length = 1024 * 1024 + 1;
        for resized in [length + 1024, length - 1] {
            file.set_len(length).unwrap();
            let player = PlayerSource::capture(Some(&source)).unwrap();
            let dest = dir.join(format!("copy-{resized}"));
            let edited = Cell::new(false);
            let mut output = fs::File::create_new(&dest).unwrap();
            let result = player.copy_to(&dest, &mut output, &|_, _| {
                if !edited.replace(true) {
                    assert!(dest.metadata().unwrap().len() < length);
                    file.set_len(resized).unwrap();
                }
                Ok(())
            });
            assert!(edited.get());
            assert!(result.unwrap_err().contains("changed"));
            assert!(dest.metadata().unwrap().len() <= length);
        }
        drop(file);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelling_while_copying_the_player_removes_only_the_private_stage() {
        use std::cell::Cell;
        let dir = scratch("package-interrupt-copy");
        let out = dir.join("package");
        fs::create_dir(&out).unwrap();
        fs::write(out.join("notes"), "keep").unwrap();
        let mut app = DesktopStudioApp::new_cpu_preview();
        let mut inputs = app.package_inputs().unwrap();
        // Interrupt an actual executable copy after a chunk, before either
        // manifest is created. The worker sees the same Step failure on cancel.
        let source = std::env::current_exe().unwrap();
        let interrupted = Cell::new(false);
        let target = PackageTarget::update(&out).unwrap();
        let player = PlayerSource::capture(Some(&source)).unwrap();
        let result = target.stage(&mut inputs, player, &|fraction, label| {
            if label == "copying the game" && fraction > 0.35 {
                let path = fs::read_dir(&out)
                    .unwrap()
                    .map(Result::unwrap)
                    .find(|entry| entry.file_type().unwrap().is_dir())
                    .unwrap()
                    .path()
                    .join(NEW_PACKAGE)
                    .join(session::GAME_EXE_PACKAGE_NAME);
                let bytes = path.metadata().unwrap().len();
                assert!(bytes > 0 && bytes < source.metadata().unwrap().len());
                interrupted.set(true);
                return Err("cancelled".into());
            }
            Ok(())
        });
        assert!(interrupted.get());
        assert_eq!(result.err().unwrap(), "cancelled");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
        assert_eq!(fs::read(out.join("notes")).unwrap(), b"keep");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn package_stage_does_not_overwrite_a_late_payload_or_remove_replaced_assets() {
        let dir = scratch("package-stage-replaced-assets");
        let root = dir.join("stage");
        let mut stage = PackageStage::new(StagingDir::create(root.clone()).unwrap());
        let new = stage.create_tree(NEW_PACKAGE).unwrap();
        let assets = new.join("assets");
        let late = assets.join("hero_albedo.png");
        fs::write(&late, "another export").unwrap();
        assert!(stage.write(&late, b"our export").is_err());
        assert_eq!(fs::read(&late).unwrap(), b"another export");

        let manifest = new.join("PACKAGE_MANIFEST.txt");
        stage.write(&manifest, b"our manifest").unwrap();
        let moved = dir.join("moved");
        fs::rename(&assets, &moved).unwrap();
        fs::create_dir(&assets).unwrap();
        assert!(stage.write(&assets.join("level.bslevel"), b"ours").is_err());
        drop(stage);
        assert!(!manifest.exists());
        assert_eq!(fs::read_dir(&assets).unwrap().count(), 0);
        assert_eq!(
            fs::read(moved.join("hero_albedo.png")).unwrap(),
            b"another export"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn package_stage_discards_only_unchanged_committed_backups() {
        let dir = scratch("package-stage-committed-backups");
        let root = dir.join("stage");
        let out = dir.join("game");
        fs::create_dir_all(out.join("assets")).unwrap();
        let mut stage = PackageStage::new(StagingDir::create(root.clone()).unwrap());
        let new = stage.create_tree(NEW_PACKAGE).unwrap();
        let old = stage.create_tree(OLD_PACKAGE).unwrap();
        let first = "assets/level.bslevel";
        let last = "PACKAGE_MANIFEST.txt";
        for name in [first, last] {
            fs::write(out.join(name), b"old").unwrap();
            stage.write(&new.join(name), b"new").unwrap();
        }
        let before = inspect_members(&out).unwrap();
        let after = inspect_members(&new).unwrap();
        stage.backups = replace_package(&stage.folder, &out, &before, &after).unwrap();
        // A new file arrives at a backup name between commit and cleanup.
        let moved = dir.join("previous level");
        fs::rename(old.join(first), &moved).unwrap();
        fs::write(old.join(first), b"independent edit").unwrap();
        let warning = stage.published().unwrap_err();
        assert!(warning.contains(&root.display().to_string()), "{warning}");
        drop(stage);
        assert_eq!(fs::read(old.join(first)).unwrap(), b"independent edit");
        assert_eq!(fs::read(moved).unwrap(), b"old");
        assert!(!old.join(last).exists());
        assert!(!new.exists());
        for name in [first, last] {
            assert_eq!(fs::read(out.join(name)).unwrap(), b"new");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn interrupted_install_at_every_member_rolls_back_the_entire_set() {
        let dir = scratch("package-each-move");
        let out = dir.join("game");
        let folder = StagingDir::create(dir.join("stage")).unwrap();
        let new = folder.file(NEW_PACKAGE);
        for (root, label) in [(&out, "old"), (&new, "new")] {
            fs::create_dir_all(root.join("assets")).unwrap();
            for name in members() {
                fs::write(root.join(name), format!("{label} {name}")).unwrap();
            }
        }
        let previous = inspect_members(&out).unwrap();
        let staged = inspect_stage(&new).unwrap().files;
        for interrupt in members() {
            let mut change = Replacement::begin(&folder, &out, &previous, &staged).unwrap();
            for name in members() {
                let file = change.backup(name, previous.get(name)).unwrap();
                if name == interrupt {
                    // An I/O failure between the backup and install moves.
                    let held = dir.join("not available");
                    fs::rename(&file.staged, &held).unwrap();
                    let error = file.install(&staged[name]).unwrap_err();
                    fs::rename(&held, &file.staged).unwrap();
                    let message = change.rollback_error(error);
                    assert!(message.contains(name), "{message}");
                    break;
                }
                file.install(&staged[name]).unwrap();
            }
            for name in members() {
                assert_eq!(
                    fs::read_to_string(out.join(name)).unwrap(),
                    format!("old {name}")
                );
                assert_eq!(
                    fs::read_to_string(new.join(name)).unwrap(),
                    format!("new {name}")
                );
            }
        }
        replace_package(&folder, &out, &previous, &staged).unwrap();
        for name in members() {
            assert_eq!(
                fs::read_to_string(out.join(name)).unwrap(),
                format!("new {name}")
            );
        }
        drop(folder);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn rollback_tracks_creation_times_at_reused_windows_names() {
        use std::os::windows::fs::FileTimesExt;
        use std::time::{Duration, UNIX_EPOCH};
        let dir = scratch("package-windows-times");
        let out = dir.join("game");
        let folder = StagingDir::create(dir.join("stage")).unwrap();
        let new = folder.file(NEW_PACKAGE);
        let name = "assets/level.bslevel";
        for (root, bytes, seconds) in [(&out, "old", 1_700_000_000), (&new, "new", 1_710_000_000)] {
            fs::create_dir_all(root.join("assets")).unwrap();
            let mut file = fs::File::create_new(root.join(name)).unwrap();
            file.write_all(bytes.as_bytes()).unwrap();
            file.set_times(
                fs::FileTimes::new().set_created(UNIX_EPOCH + Duration::from_secs(seconds)),
            )
            .unwrap();
        }
        let previous = inspect_members(&out).unwrap();
        let staged = inspect_members(&new).unwrap();
        assert_ne!(previous[name].created, staged[name].created);
        let mut change = Replacement::begin(&folder, &out, &previous, &staged).unwrap();
        let member = change.backup(name, previous.get(name)).unwrap();
        member.install(&staged[name]).unwrap();
        assert_eq!(member.previous, file_stamp(&member.backup).unwrap());
        assert_eq!(member.installed, file_stamp(&member.target).unwrap());
        assert_eq!(change.rollback(), Vec::<String>::new());
        assert_eq!(fs::read(out.join(name)).unwrap(), b"old");
        assert_eq!(fs::read(new.join(name)).unwrap(), b"new");
        drop(change);
        drop(folder);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn f9_distinguishes_running_cancel_from_a_failed_install_with_recovery_backup() {
        use crate::jobs_panel::{JobPhase, JobStatus, JobsPanelState};
        use crate::modes_ui::{JobsPanelAction, ModeUiAction, render_jobs_panel};
        use crate::viewport::{StudioFramebuffer, rgb};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        const TIMEOUT: Duration = Duration::from_secs(120);
        fn check_footer(fb: &StudioFramebuffer, text: &str) {
            let mut expected = StudioFramebuffer::new(1280, 720);
            expected.fill_rect(324, 584, 632, 14, rgb(25, 34, 49));
            expected.draw_text(324, 584, 1, text, rgb(142, 222, 168));
            for y in 584..598 {
                let start = y * 1280 + 324;
                assert!(
                    fb.pixels()[start..start + 632] == expected.pixels()[start..start + 632],
                    "F9 footer should show {text:?} on line {y}"
                );
            }
        }

        let first = "assets/level.bslevel";
        let last = "export_manifest.json";
        for cancel in [true, false] {
            let dir = scratch("package-f9-recovery");
            let out = dir.join("game");
            fs::create_dir_all(out.join("assets")).unwrap();
            for name in [first, last] {
                fs::write(out.join(name), "old").unwrap();
            }
            let mut app = DesktopStudioApp::new_cpu_preview();
            let (entered, held) = mpsc::channel();
            let (resume, wait) = mpsc::channel();
            let target = out.clone();
            let plan = StagingPlan::beside(&out, "package", false).unwrap();
            let job = app
                .start_action(BackgroundAction::PackageGame, move |step| {
                    let folder = plan.create()?;
                    let new = folder.file(NEW_PACKAGE);
                    fs::create_dir_all(new.join("assets")).unwrap();
                    for name in [first, last] {
                        fs::write(new.join(name), "new").unwrap();
                    }
                    let previous = inspect_members(&target)?;
                    let staged = inspect_members(&new)?;
                    step(0.9, "checking staged files")?;
                    entered.send(folder.file("")).unwrap();
                    wait.recv_timeout(TIMEOUT).unwrap();
                    step(1.0, "ready")?;
                    Ok(Box::new(move |app: &mut DesktopStudioApp| {
                        // The bridge merge is done. The owner has yet to publish
                        // the files, and cancellation can no longer stop it.
                        app.jobs_panel.refresh_jobs(&app.bg_pool);
                        let job = app.jobs_panel.selected_job_id().unwrap();
                        assert_eq!(app.jobs_panel.job_phase(job), Some(JobPhase::Publishing));
                        assert_eq!(app.jobs_panel.jobs_summary().cancellable, 0);
                        assert!(!app.jobs_panel.cancel_selected_in_pool(&app.bg_pool));

                        let mut change = Replacement::begin(&folder, &target, &previous, &staged)?;
                        change
                            .backup(first, previous.get(first))?
                            .install(&staged[first])?;
                        let member = change.backup(last, previous.get(last))?;
                        fs::write(target.join(last), "late occupant").unwrap();
                        let error = member.install(&staged[last]).unwrap_err();
                        Err(change.rollback_error(error))
                    }))
                })
                .unwrap();
            let stage = held.recv_timeout(TIMEOUT).unwrap();
            let backup = stage.join(OLD_PACKAGE).join(last);
            app.execute_mode_ui_action(ModeUiAction::JobsPanel(JobsPanelAction::Toggle))
                .unwrap();
            assert_eq!(app.jobs_panel.selected_job_id(), Some(job));
            assert_eq!(app.jobs_panel.job_phase(job), Some(JobPhase::Running));
            if cancel {
                app.execute_mode_ui_action(ModeUiAction::JobsPanel(JobsPanelAction::Cancel))
                    .unwrap();
                assert_eq!(app.jobs_panel.job_phase(job), Some(JobPhase::Cancelling));
                // Publication has been vetoed, but the worker still owns the stage.
                // The legacy receipt stays available to callers of the action.
                let receipt = format!("cancelled job #{job}");
                assert_eq!(app.mode_status, receipt);
                app.step_and_render().unwrap();
                assert!(stage.is_dir());
                assert!(!app.bg_pool.job_info(job).unwrap().completed);
                let stopping = format!("Cancelling job #{job}. Publication blocked.");
                check_footer(app.framebuffer(), &stopping);

                let mut panel = JobsPanelState::new();
                panel.refresh_from_app(&app).unwrap();
                let mut fb = StudioFramebuffer::new(1280, 720);
                render_jobs_panel(&mut fb, &panel, app.active_studio, None, &receipt);
                check_footer(&fb, &stopping);
                let newer = "Saved project with a warning";
                render_jobs_panel(&mut fb, &panel, app.active_studio, None, newer);
                check_footer(&fb, newer);
            }
            resume.send(()).unwrap();
            let until = Instant::now() + TIMEOUT;
            while !app.bg_pool.job_info(job).unwrap().completed {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(app.bg_pool.job_info(job).unwrap().succeeded, !cancel);
            app.jobs_panel.refresh_jobs(&app.bg_pool);
            if !cancel {
                assert_eq!(app.jobs_panel.job_phase(job), Some(JobPhase::Ready));
            }
            app.step_and_render().unwrap();
            app.execute_mode_ui_action(ModeUiAction::JobsPanel(JobsPanelAction::Refresh))
                .unwrap();
            assert_eq!(fs::read(out.join(first)).unwrap(), b"old");
            if cancel {
                assert_eq!(app.jobs_panel.job_phase(job), Some(JobPhase::Cancelled));
                assert_eq!(fs::read(out.join(last)).unwrap(), b"old");
                assert!(!stage.exists());
                let receipt = format!("cancelled job #{job}");
                let mut fb = StudioFramebuffer::new(1280, 720);
                render_jobs_panel(&mut fb, &app.jobs_panel, app.active_studio, None, &receipt);
                check_footer(&fb, &receipt);
            } else {
                assert_eq!(app.jobs_panel.job_phase(job), Some(JobPhase::Failed));
                let row = app.jobs_panel.selected_job().unwrap();
                let JobStatus::Failed(reason) = &row.status else {
                    panic!("{row:?}")
                };
                assert!(reason.contains("failed to restore"), "{reason}");
                assert!(reason.ends_with(&backup.display().to_string()), "{reason}");
                assert_eq!(&row.stage, reason);
                assert_eq!(fs::read(out.join(last)).unwrap(), b"late occupant");
                assert_eq!(fs::read(&backup).unwrap(), b"old");
                // The recovery location remains visible even when a refresh
                // replaces the transient status line.
                let mut fb = StudioFramebuffer::new(1280, 720);
                render_jobs_panel(&mut fb, &app.jobs_panel, app.active_studio, None, "");
                let mut expected = StudioFramebuffer::new(1280, 720);
                expected.fill_rect(324, 598, 632, 14, rgb(25, 34, 49));
                let suffix: String = reason
                    .chars()
                    .skip(reason.chars().count().saturating_sub(85))
                    .collect();
                expected.draw_text(324, 598, 1, &format!("...{suffix}"), rgb(255, 135, 114));
                for y in 598..612 {
                    let start = y * 1280 + 324;
                    assert!(
                        fb.pixels()[start..start + 632] == expected.pixels()[start..start + 632],
                        "missing recovery path on F9 line {y}"
                    );
                }
            }
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn blocked_restore_preserves_the_backup_and_restores_other_files_even_on_unwind() {
        let first = "assets/level.bslevel";
        let last = "export_manifest.json";
        for unwind in [false, true] {
            let dir = scratch("package-recovery");
            let out = dir.join("game");
            let folder = StagingDir::create(dir.join("stage")).unwrap();
            let new = folder.file(NEW_PACKAGE);
            for (root, content) in [(&out, "old"), (&new, "new")] {
                fs::create_dir_all(root.join("assets")).unwrap();
                fs::write(root.join(first), content).unwrap();
                fs::write(root.join(last), content).unwrap();
            }
            let backup = folder.file(OLD_PACKAGE).join(last);
            let previous = inspect_members(&out).unwrap();
            let staged = inspect_members(&new).unwrap();
            let mut change = Replacement::begin(&folder, &out, &previous, &staged).unwrap();
            change
                .backup(first, previous.get(first))
                .unwrap()
                .install(&staged[first])
                .unwrap();
            let file = change.backup(last, previous.get(last)).unwrap();
            fs::write(out.join(last), "late occupant").unwrap();
            let error = file.install(&staged[last]).unwrap_err();
            if unwind {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let _pending = change;
                    panic!("interrupted before rollback");
                }));
                assert!(result.is_err());
            } else {
                let message = change.rollback_error(error);
                assert!(message.contains("failed to restore"), "{message}");
                assert!(message.contains(&backup.display().to_string()), "{message}");
            }
            drop(folder);
            assert_eq!(fs::read(out.join(first)).unwrap(), b"old");
            assert_eq!(fs::read(out.join(last)).unwrap(), b"late occupant");
            assert_eq!(fs::read(&backup).unwrap(), b"old");
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_package_that_cannot_be_replaced_is_put_back() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("package-rollback");
        let out = dir.join("game");
        let folder = StagingDir::create(dir.join("staged")).unwrap();
        let new = folder.file(NEW_PACKAGE);
        for (root, text) in [(&out, "old"), (&new, "new")] {
            std::fs::create_dir_all(root.join("assets")).unwrap();
            std::fs::write(root.join("PACKAGE_MANIFEST.txt"), text).unwrap();
            std::fs::write(root.join("assets/level.bslevel"), text).unwrap();
        }
        let allow = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(out.join("assets"), mode).unwrap();
        };
        let read = |file: &str| std::fs::read_to_string(out.join(file)).unwrap();

        let previous = inspect_members(&out).unwrap();
        let staged = inspect_members(&new).unwrap();
        allow(0o555);
        let error = replace_package(&folder, &out, &previous, &staged);
        allow(0o755);
        assert!(error.unwrap_err().contains("failed to replace"));
        assert_eq!(read("PACKAGE_MANIFEST.txt"), "old");
        assert_eq!(read("assets/level.bslevel"), "old");

        replace_package(&folder, &out, &previous, &staged).unwrap();
        assert_eq!(read("PACKAGE_MANIFEST.txt"), "new");
        assert_eq!(read("assets/level.bslevel"), "new");
    }
}
