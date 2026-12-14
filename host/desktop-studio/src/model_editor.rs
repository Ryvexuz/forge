//! Local-space procedural edits with a world-space preview of the bound mesh.
//! Models can be saved separately or in a Studio session. Terrain or hero uploads can replace
//! the preview without destroying the model or its undo history.

use crate::{ClusterDag, DesktopStudioApp, SourceMesh, StudioId, ViewportQualityMode, modes_ui};
use mesh_kernel::{attr::compute_vertex_normals, halfedge::Mesh, vec3::Vec3};
use procedural_geometry::{asset::build_default_building_asset, config::ProceduralConfig};
use scene::{format::SceneFile, hierarchy::Node};
use sculpt_model::{
    brush::SculptDab,
    config::SculptConfig,
    model_scene::{Edit, ModelScene},
};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub(super) fn world_mesh(model: &ModelScene) -> Result<SourceMesh, String> {
    let scene = &model.file().scene;
    let index = scene
        .hierarchy
        .nodes
        .iter()
        .position(|n| n.mesh == Some(0))
        .ok_or("no generated mesh")?;
    let world = scene
        .hierarchy
        .world_matrices()
        .map_err(|e| format!("model transform: {e:?}"))?[index];
    let axis = |i: usize| {
        Vec3::new(
            world.m[i][0] as f64,
            world.m[i][1] as f64,
            world.m[i][2] as f64,
        )
    };
    let det = axis(0).dot(axis(1).cross(axis(2)));
    if !det.is_finite() || det == 0.0 {
        return Err("invalid model transform".into());
    }
    let mesh = &scene.meshes[0];
    let mut positions = Vec::with_capacity(mesh.positions.len());
    let mut vertices = Vec::with_capacity(mesh.positions.len());
    for &[x, y, z] in &mesh.positions {
        let p = world.transform_point3(scene::math::Vec3::new(x, y, z));
        let xyz = [p.x, p.y, p.z];
        // Cluster normals and camera distances use squared f32 lengths.
        // Leave headroom for the square of an edge cross product too.
        if xyz
            .iter()
            .any(|x| !x.is_finite() || x.abs() > f32::MAX.sqrt().sqrt() / 8.0)
        {
            return Err("invalid world position".into());
        }
        positions.push(xyz);
        vertices.push(Vec3::new(p.x as f64, p.y as f64, p.z as f64));
    }
    let (faces, remainder) = mesh.indices.as_chunks::<3>();
    if !remainder.is_empty() || faces.is_empty() {
        return Err("invalid model triangles".into());
    }
    let mut indices = faces.to_vec();
    if det < 0.0 {
        for face in &mut indices {
            face.swap(1, 2);
        }
    }
    let triangles = indices
        .iter()
        .map(|face| face.map(|i| i as usize))
        .collect::<Vec<_>>();
    let surface =
        Mesh::from_triangles(vertices, &triangles).map_err(|e| format!("model mesh: {e:?}"))?;
    let normals = compute_vertex_normals(&surface)
        .map_err(|e| format!("model normals: {e:?}"))?
        .into_iter()
        .map(|n| [n.x as f32, n.y as f32, n.z as f32])
        .collect();
    let colors = vec![[0.72, 0.61, 0.45]; positions.len()];
    Ok(SourceMesh {
        positions,
        normals,
        colors,
        indices,
        is_foliage: false,
    })
}

fn preview(model: &ModelScene) -> Result<ClusterDag, String> {
    let dag = ClusterDag::build(&world_mesh(model)?);
    let (center, radius) = crate::compute_dag_focus(&dag);
    if !radius.is_finite() || !center.iter().all(|v| v.is_finite()) {
        return Err("invalid model bounds".into());
    }
    Ok(dag)
}

fn read_model(path: &Path) -> std::io::Result<String> {
    const LIMIT: u64 = 1 << 20;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() > LIMIT {
        return Err(std::io::Error::other(
            "expected a regular model file up to 1 MiB",
        ));
    }
    let mut text = String::new();
    File::open(path)?
        .take(LIMIT + 1)
        .read_to_string(&mut text)?;
    Ok(text)
}

fn save(path: &Path, text: &str, saved: Option<&(PathBuf, String)>) -> Result<(), String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let write = || -> std::io::Result<()> {
        match read_model(path) {
            Ok(previous) if previous == text => return Ok(()),
            Ok(previous) if saved.is_some_and(|(p, bytes)| p == path && *bytes == previous) => {}
            Ok(_) => {
                return Err(std::io::Error::other(
                    "file changed or belongs to another model",
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_file_name(format!(
            ".model-{}-{}.tmp",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = File::create_new(&tmp)?;
        let result = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        result
            .and_then(|()| fs::rename(&tmp, path))
            .inspect_err(|_| {
                let _ = fs::remove_file(&tmp);
            })
    };
    write().map_err(|e| format!("save model {}: {e}", path.display()))
}

fn edit(model: &mut ModelScene, words: &[&str]) -> Result<(), String> {
    let number = |s: &str| s.parse::<f64>().map_err(|_| "expected a number");
    let count = |s: &str| {
        s.parse::<usize>()
            .map_err(|_| "expected an unsigned integer")
    };
    let result = match words {
        ["model_undo"] => model.undo(),
        ["model_redo"] => model.redo(),
        _ => {
            let op = match words {
                ["model_set", "width", v] => Edit::Width(number(v)?),
                ["model_set", "floors", v] => Edit::Floors(count(v)?),
                ["model_subdivide", n] => Edit::Subdivide(count(n)?),
                ["model_dab", x, y, z, radius, strength, pressure] => Edit::Dab(SculptDab {
                    x: number(x)?,
                    y: number(y)?,
                    z: number(z)?,
                    radius: number(radius)?,
                    strength: number(strength)?,
                    pressure: number(pressure)?,
                    spacing: 0.2,
                    stabilizer: 0.1,
                    timestamp_us: model.history().0.len() as u64,
                }),
                _ => return Err("invalid model command or arguments".into()),
            };
            model.edit(op).map(|()| true)
        }
    };
    match result {
        Ok(true) => Ok(()),
        Ok(false) => Err("model history exhausted".into()),
        Err(e) => Err(format!("model edit: {e:?}")),
    }
}

fn model_config() -> Result<(ProceduralConfig, SculptConfig), String> {
    let config = ProceduralConfig::from_bytes(include_bytes!(
        "../../../domains/model/procedural-geometry/broadsword.toml"
    ))
    .map_err(|e| format!("generator config: {e:?}"))?;
    let sculpt = SculptConfig::from_bytes(include_bytes!(
        "../../../domains/model/sculpting/broadsword.toml"
    ))
    .map_err(|e| format!("sculpt config: {e:?}"))?;
    Ok((config, sculpt))
}

pub(super) fn open_project_model(text: &str) -> Result<ModelScene, String> {
    let (config, sculpt) = model_config()?;
    ModelScene::open(text, &config, &sculpt).map_err(|e| format!("model open: {e:?}"))
}

pub(super) struct ProjectModel {
    scene: ModelScene,
    dag: Option<ClusterDag>,
}

impl DesktopStudioApp {
    pub(super) fn model_dirty(&self) -> bool {
        let Some(model) = &self.model else { return false };
        let text = model.serialize();
        self.model_saved.as_ref().is_none_or(|(_, saved)| *saved != text)
            && self.project_model_digest.get() != Some(foundation::sha256::sha256(text.as_bytes()))
    }

    /// Resolve the geometry and its bounds before changing any live material or settings.
    pub(super) fn prepare_project_model(
        &self, entry: Option<&(bool, String)>,
    ) -> Result<Option<ProjectModel>, String> {
        let Some((visible, text)) = entry else { return Ok(None) };
        if self.playtest.is_some() {
            return Err("Stop playtesting before loading an editable model".into());
        }
        if self.model_dirty() && self.model.as_ref().is_some_and(|m| m.serialize() != *text) {
            return Err("Save your model before replacing it".into());
        }
        let scene = open_project_model(text)?;
        let dag = preview(&scene)?;
        Ok(Some(ProjectModel {
            scene,
            dag: visible.then_some(dag),
        }))
    }

    pub(super) fn install_project_model(&mut self, project: ProjectModel) {
        self.model_saved = None;
        self.project_model_digest.set(None);
        if let Some(dag) = project.dag {
            self.camera_pan_offset = [0.; 3];
            self.camera_zoom = 1.;
            self.viewport_inspector.quality_mode = ViewportQualityMode::Preview;
            self.adaptive_enabled = true;
            self.hero_anim_playing = false;
            self.placement_tool = crate::PlacementTool::Orbit;
            self.activate_imported_dag(dag, false, summary(&project.scene));
            self.model_visible = true;
        }
        self.model = Some(project.scene);
    }

    // Keep earlier quick saves available when creating another building.
    // Quick Open follows the last slot. Named scripts can open any slot.
    fn model_path(&self, arg: &str, writing: bool) -> Result<PathBuf, String> {
        if !arg.is_empty() {
            return Ok(PathBuf::from(arg));
        }
        let mut slot = modes_ui::resolve_scratch_file("building.model");
        let mut last = None;
        for n in 2.. {
            if !slot.try_exists().map_err(|e| format!("quick model: {e}"))? {
                break;
            }
            last = Some(slot);
            slot = modes_ui::resolve_scratch_file(&format!("building-{n}.model"));
        }
        if let Some(path) = last
            && (!writing || self.model_saved.as_ref().is_some_and(|(p, _)| *p == path))
        {
            return Ok(path);
        }
        Ok(slot)
    }

    fn current_model(&self) -> Result<&ModelScene, String> {
        if !self.model_visible
            || !self.adaptive_enabled
            || self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced
        {
            return Err("use Show Model before editing".into());
        }
        self.model
            .as_ref()
            .ok_or_else(|| "no editable model".into())
    }

    pub(crate) fn model_command(&mut self, line: &str) -> Result<String, String> {
        self.model_command_checked(line, || Ok(()))
    }

    // Interactive commands and the local adapter build the same candidate.
    // Only geometry/history changes reach this last cancellation boundary.
    pub(crate) fn model_command_checked(
        &mut self,
        line: &str,
        before_install: impl FnOnce() -> Result<(), String>,
    ) -> Result<String, String> {
        if self.active_studio != StudioId::Dcc || self.playtest.is_some() {
            return Err("switch to Model to edit geometry".into());
        }
        let words: Vec<_> = line.split_whitespace().collect();
        let (cmd, arg) = line
            .split_once(char::is_whitespace)
            .map(|(k, v)| (k, v.trim()))
            .unwrap_or((line, ""));
        if words == ["query", "model"] {
            return self.current_model().map(summary);
        }
        if cmd == "model_hide" && arg.is_empty() {
            self.current_model()?;
            self.restore_terrain_to_visbuffer();
            return Ok(self.mode_status.clone());
        }
        if cmd == "model_save" {
            let path = self.model_path(arg, true)?;
            let text = self.current_model()?.serialize();
            save(&path, &text, self.model_saved.as_ref())?;
            let name = path.file_name().ok_or("model filename required")?;
            self.mode_status = format!("Saved {}", name.to_string_lossy());
            self.model_saved = Some((path, text));
            return Ok(self.mode_status.clone());
        }
        let (config, sculpt) = model_config()?;
        let open = |text: &str| {
            ModelScene::open(text, &config, &sculpt).map_err(|e| format!("model open: {e:?}"))
        };
        let reset = matches!(cmd, "model_new" | "model_open" | "model_show");
        if matches!(cmd, "model_new" | "model_open") && self.model_dirty() {
            return Err("Save your model before replacing it".into());
        }
        let mut opened = None;
        let candidate = match cmd {
            "model_new" if arg.is_empty() => {
                let mut f = SceneFile::default();
                f.node_names.push("Building".into());
                f.scene.hierarchy.nodes.push(Node {
                    parent: None,
                    mesh: None,
                    transform: Default::default(),
                });
                let generator = build_default_building_asset(&config)
                    .map_err(|e| format!("generator: {e:?}"))?;
                ModelScene::new(f, 0, generator, &config, &sculpt)
                    .map_err(|e| format!("model: {e:?}"))?
            }
            "model_open" => {
                let path = self.model_path(arg, false)?;
                let text = read_model(&path).map_err(|e| format!("open model: {e}"))?;
                let model = open(&text)?;
                opened = Some((path, text));
                model
            }
            "model_show" if arg.is_empty() => {
                open(&self.model.as_ref().ok_or("no model to show")?.serialize())?
            }
            _ => {
                // Rebuild a candidate because transforms and normal computation
                // may still fail after the local-space edit has succeeded.
                let mut next = open(&self.current_model()?.serialize())?;
                edit(&mut next, &words)?;
                next
            }
        };
        let dag = preview(&candidate)?;
        let status = summary(&candidate);
        before_install()?;
        if reset {
            self.camera_pan_offset = [0.; 3];
            self.camera_zoom = 1.;
        }
        self.set_viewport_quality_mode(ViewportQualityMode::Preview)?;
        self.adaptive_enabled = true;
        self.hero_anim_playing = false;
        self.placement_tool = crate::PlacementTool::Orbit;
        self.activate_imported_dag(dag, false, status.clone());
        if matches!(cmd, "model_new" | "model_open") {
            self.model_saved = opened;
            self.project_model_digest.set(None);
        }
        self.model = Some(candidate);
        self.model_visible = true;
        Ok(status)
    }
}

fn summary(model: &ModelScene) -> String {
    let (undo, redo) = model.history();
    format!(
        "triangles={} undo={} redo={}",
        model.file().scene.meshes[0].indices.len() / 3,
        undo.len(),
        redo.len()
    )
}
