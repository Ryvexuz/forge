//! Level installation, terrain editing, entity placement and playtesting.

use crate::{
    DesktopStudioApp, EditOp, PlacementTool, PlaytestState, SessionIdentity, VisBufferSceneSource,
    app::frame::{build_terrain_gi_grid, cross3, dot3, sun_preset, viewport_ray_dir},
    capability_pipeline,
    modes_ui::resolve_scratch_file,
    sculpt::{
        self, BrushEdit, MAX_ENTITY_UNDO_STEPS, MAX_SCULPT_UNDO_STEPS, SculptSnapshot,
        TERRAIN_CHUNKS, TERRAIN_HEIGHT_SCALE, TERRAIN_NX, TERRAIN_NZ, TERRAIN_WORLD_SIZE,
        intersect_terrain_ray, normalize3, restore_sculpt_snapshot, sample_terrain_height,
    },
    viewport::{VIEWPORT_3D_H, VIEWPORT_3D_W},
};
use adaptive_geom::{MutableClusterGrid, SourceMesh};
use live_link::level::{
    LevelBiome, LevelEntity, LevelEntityKind, MAX_LEVEL_ENTITIES, PlayableLevel,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Original level metadata, independent of the preview grid and editable spawn entities.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LevelSource {
    session: SessionIdentity,
    path: Option<PathBuf>,
    terrain_world_size: f32,
    terrain_world_size_z: Option<f32>,
    terrain_height_scale: f32,
    player_spawn: [f32; 3],
    separate_spawn: bool,
}

fn checked_next_entity_id(level: &PlayableLevel) -> Result<u64, String> {
    level.validate().map_err(|error| error.to_string())?;
    let mut ids = BTreeSet::new();
    for entity in &level.entities {
        if entity.id == 0 || !ids.insert(entity.id) {
            return Err(format!(
                "invalid or duplicate level entity ID {}",
                entity.id
            ));
        }
    }
    ids.last()
        .copied()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| "level entity ID space exhausted".to_owned())
}

impl DesktopStudioApp {
    pub fn set_brush(&mut self, radius: f32, strength: f32) {
        self.brush.set(radius, strength);
    }

    pub fn adjust_brush_radius(&mut self, delta: f32) {
        self.brush.adjust_radius(delta);
    }

    pub fn adjust_brush_strength(&mut self, delta: f32) {
        self.brush.adjust_strength(delta);
    }

    pub fn begin_sculpt_stroke(&mut self) {
        self.sculpt_drag_active = true;
        self.drag_sculpt_undo_pushed = false;
    }

    pub fn end_sculpt_stroke(&mut self) {
        self.sculpt_drag_active = false;
        self.drag_sculpt_undo_pushed = false;
    }

    /// Maps normalized viewport coordinates `(norm_x, norm_y)` in `[0, 1]^2` onto the
    /// `128x128` terrain heightfield, applies a smooth quartic brush displacement,
    /// refits only affected `MutableClusterGrid` chunks, and performs targeted GPU
    /// `update_dirty_clusters` buffer uploads.
    /// Refuses a new stamp if the level format would snap an affected elevation.
    pub fn apply_sculpt_brush(&mut self, norm_x: f32, norm_y: f32, raise: bool) -> bool {
        if self.vis_scene_source != VisBufferSceneSource::Terrain {
            return false;
        }
        if !norm_x.is_finite() || !norm_y.is_finite() {
            return false;
        }
        let view = self.compute_camera_view();
        let ray_dir = viewport_ray_dir(&view, norm_x.clamp(0.0, 1.0), norm_y.clamp(0.0, 1.0));
        let Some((hx, hz)) = intersect_terrain_ray(
            &self.sculpt_positions,
            view.eye,
            ray_dir,
            self.camera_distance(),
        ) else {
            return false;
        };

        let mut effective_brush = self.brush;
        let pressure_scale = (0.25 + 0.75 * self.pen_pressure.clamp(0.05, 1.0)).clamp(0.25, 1.0);
        effective_brush.strength = self.brush.strength * pressure_scale;
        let edit = match BrushEdit::prepare(
            effective_brush,
            hx,
            hz,
            raise,
            &self.sculpt_positions,
            self.sculpt_stamps.len(),
        ) {
            Ok(Some(edit)) => edit,
            Ok(None) => return false,
            Err(reason) => {
                self.show_ui_error("Sculpt refused", reason);
                return false;
            }
        };

        let should_push_undo = !self.sculpt_drag_active || !self.drag_sculpt_undo_pushed;
        let pre_snapshot = if should_push_undo {
            Some(SculptSnapshot::capture(
                &self.sculpt_positions,
                &self.sculpt_normals,
                &self.sculpt_stamps,
                &self.mutable_grid,
                Vec::new(),
            ))
        } else {
            None
        };

        let Some(res) = edit.apply(
            &mut self.sculpt_positions,
            &mut self.sculpt_normals,
            &mut self.mutable_grid,
            self.gpu_vis.as_mut(),
            &mut self.sculpt_stamps,
        ) else {
            return false;
        };

        if let Some(mut snap) = pre_snapshot {
            snap.dirty_chunks = res.dirty_chunks;
            if self.sculpt_undo_stack.len() >= MAX_SCULPT_UNDO_STEPS {
                self.sculpt_undo_stack.remove(0);
                if let Some(idx) = self
                    .edit_undo_stack
                    .iter()
                    .position(|op| *op == EditOp::Sculpt)
                {
                    self.edit_undo_stack.remove(idx);
                }
            }
            self.sculpt_undo_stack.push(snap);
            self.edit_undo_stack.push(EditOp::Sculpt);
            self.sculpt_redo_stack.clear();
            self.entity_redo_stack.clear();
            self.edit_redo_stack.clear();
            if self.sculpt_drag_active {
                self.drag_sculpt_undo_pushed = true;
            }
        } else if let Some(top) = self.sculpt_undo_stack.last_mut() {
            top.merge_dirty_chunks(&res.dirty_chunks);
        }

        self.sculpt_refit_count += 1;
        self.last_refit_us = res.refit_us;
        if self.mode_status.starts_with("Sculpt refused:") {
            self.mode_status = "Sculpt applied".into();
        }
        true
    }

    pub fn undo_sculpt(&mut self) -> bool {
        let Some(prev) = self.sculpt_undo_stack.pop() else {
            return false;
        };
        let dirty_chunks = prev.dirty_chunks.clone();
        let current = SculptSnapshot::capture(
            &self.sculpt_positions,
            &self.sculpt_normals,
            &self.sculpt_stamps,
            &self.mutable_grid,
            dirty_chunks.clone(),
        );
        self.sculpt_redo_stack.push(current);

        let is_terrain = self.vis_scene_source == VisBufferSceneSource::Terrain;
        restore_sculpt_snapshot(
            &prev,
            &dirty_chunks,
            &mut self.sculpt_positions,
            &mut self.sculpt_normals,
            &mut self.sculpt_stamps,
            &mut self.mutable_grid,
            if is_terrain {
                self.gpu_vis.as_mut()
            } else {
                None
            },
        );
        if !is_terrain {
            self.restore_terrain_to_visbuffer();
        }
        if let Some(idx) = self
            .edit_undo_stack
            .iter()
            .rposition(|op| *op == EditOp::Sculpt)
        {
            self.edit_undo_stack.remove(idx);
        }
        self.edit_redo_stack.push(EditOp::Sculpt);
        true
    }

    pub fn redo_sculpt(&mut self) -> bool {
        let Some(next) = self.sculpt_redo_stack.pop() else {
            return false;
        };
        let dirty_chunks = next.dirty_chunks.clone();
        let current = SculptSnapshot::capture(
            &self.sculpt_positions,
            &self.sculpt_normals,
            &self.sculpt_stamps,
            &self.mutable_grid,
            dirty_chunks.clone(),
        );
        self.sculpt_undo_stack.push(current);

        let is_terrain = self.vis_scene_source == VisBufferSceneSource::Terrain;
        restore_sculpt_snapshot(
            &next,
            &dirty_chunks,
            &mut self.sculpt_positions,
            &mut self.sculpt_normals,
            &mut self.sculpt_stamps,
            &mut self.mutable_grid,
            if is_terrain {
                self.gpu_vis.as_mut()
            } else {
                None
            },
        );
        if !is_terrain {
            self.restore_terrain_to_visbuffer();
        }
        if let Some(idx) = self
            .edit_redo_stack
            .iter()
            .rposition(|op| *op == EditOp::Sculpt)
        {
            self.edit_redo_stack.remove(idx);
        }
        self.edit_undo_stack.push(EditOp::Sculpt);
        true
    }

    pub fn sculpt_undo_len(&self) -> usize {
        self.sculpt_undo_stack.len()
    }

    pub fn sculpt_redo_len(&self) -> usize {
        self.sculpt_redo_stack.len()
    }

    pub fn undo(&mut self) -> bool {
        match self.edit_undo_stack.last().copied() {
            Some(EditOp::Entity) => self.undo_entity_edit(),
            Some(EditOp::Sculpt) => self.undo_sculpt(),
            None => {
                if !self.entity_undo_stack.is_empty() {
                    self.undo_entity_edit()
                } else if !self.sculpt_undo_stack.is_empty() {
                    self.undo_sculpt()
                } else {
                    false
                }
            }
        }
    }

    pub fn redo(&mut self) -> bool {
        match self.edit_redo_stack.last().copied() {
            Some(EditOp::Entity) => self.redo_entity_edit(),
            Some(EditOp::Sculpt) => self.redo_sculpt(),
            None => {
                if !self.entity_redo_stack.is_empty() {
                    self.redo_entity_edit()
                } else if !self.sculpt_redo_stack.is_empty() {
                    self.redo_sculpt()
                } else {
                    false
                }
            }
        }
    }

    fn push_entity_undo(&mut self) {
        if self.entity_undo_stack.len() >= MAX_ENTITY_UNDO_STEPS {
            self.entity_undo_stack.remove(0);
            if let Some(idx) = self
                .edit_undo_stack
                .iter()
                .position(|op| *op == EditOp::Entity)
            {
                self.edit_undo_stack.remove(idx);
            }
        }
        self.entity_undo_stack.push(self.placed_entities.clone());
        self.edit_undo_stack.push(EditOp::Entity);
        self.entity_redo_stack.clear();
        self.sculpt_redo_stack.clear();
        self.edit_redo_stack.clear();
    }

    fn allocate_entity_id(&mut self) -> Option<u64> {
        if self.placed_entities.len() >= MAX_LEVEL_ENTITIES {
            return None;
        }
        // Public entity edits may have advanced the live maximum. Never reuse
        // IDs removed by an undo, or allocate the terminal ID with no successor.
        let mut id = self.next_entity_id;
        for entity in &self.placed_entities {
            if entity.id >= id {
                id = entity.id.checked_add(1)?;
            }
        }
        self.next_entity_id = id.checked_add(1)?;
        Some(id)
    }

    pub fn place_entity_at_norm(
        &mut self,
        norm_x: f32,
        norm_y: f32,
        kind: LevelEntityKind,
    ) -> Option<u64> {
        if !norm_x.is_finite() || !norm_y.is_finite() {
            return None;
        }
        let view = self.compute_camera_view();
        let ray_dir = viewport_ray_dir(&view, norm_x.clamp(0.0, 1.0), norm_y.clamp(0.0, 1.0));
        let (hx, hz) = intersect_terrain_ray(
            &self.sculpt_positions,
            view.eye,
            ray_dir,
            self.camera_distance(),
        )?;
        let hy = sample_terrain_height(&self.sculpt_positions, hx, hz);
        let id = self.allocate_entity_id()?;
        self.push_entity_undo();
        let name = format!("{}_{}", kind.as_str(), id);
        let speed = match kind {
            LevelEntityKind::PatrolDrone => 5.5,
            _ => 0.0,
        };
        self.placed_entities.push(LevelEntity {
            id,
            name,
            kind,
            pos: [hx, hy, hz],
            yaw: 0.0,
            speed,
        });
        self.selected_entity_id = Some(id);
        Some(id)
    }

    pub fn select_entity_at_norm(&mut self, norm_x: f32, norm_y: f32) -> Option<u64> {
        if !norm_x.is_finite() || !norm_y.is_finite() {
            return None;
        }
        let view = self.compute_camera_view();
        let f = normalize3(view.forward);
        let world_up = if f[1].abs() > 0.99 {
            [0.0, 0.0, 1.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let right = normalize3(cross3(f, world_up));
        let up = cross3(right, f);
        let tan_half_v = (view.fov_y_rad.clamp(0.05, 3.0) * 0.5).tan().max(1e-4);
        let aspect = (VIEWPORT_3D_W.max(1) as f32) / (VIEWPORT_3D_H.max(1) as f32);
        let tan_half_h = tan_half_v * aspect;

        let mut best: Option<(u64, f32)> = None;
        let max_d2 = 0.08_f32 * 0.08_f32;
        for ent in &self.placed_entities {
            let rel = [
                ent.pos[0] - view.eye[0],
                (ent.pos[1] + 1.0) - view.eye[1],
                ent.pos[2] - view.eye[2],
            ];
            let z_cam = dot3(rel, f);
            if z_cam <= 0.2 {
                continue;
            }
            let x_ndc = dot3(rel, right) / (z_cam * tan_half_h);
            let y_ndc = dot3(rel, up) / (z_cam * tan_half_v);
            let px_norm = 0.5 + 0.5 * x_ndc;
            let py_norm = 0.5 - 0.5 * y_ndc;
            let dx = px_norm - norm_x;
            let dy = py_norm - norm_y;
            let d2 = dx * dx + dy * dy;
            if d2 <= max_d2 && best.is_none_or(|(_, bd2)| d2 < bd2) {
                best = Some((ent.id, d2));
            }
        }
        self.selected_entity_id = best.map(|(id, _)| id);
        self.selected_entity_id
    }

    pub fn delete_selected_entity(&mut self) -> bool {
        let Some(sel_id) = self.selected_entity_id else {
            return false;
        };
        let Some(pos) = self.placed_entities.iter().position(|e| e.id == sel_id) else {
            self.selected_entity_id = None;
            return false;
        };
        self.push_entity_undo();
        self.placed_entities.remove(pos);
        self.selected_entity_id = None;
        true
    }

    pub fn undo_entity_edit(&mut self) -> bool {
        let Some(prev) = self.entity_undo_stack.pop() else {
            return false;
        };
        self.entity_redo_stack.push(self.placed_entities.clone());
        self.placed_entities = prev;
        if let Some(sel) = self.selected_entity_id
            && !self.placed_entities.iter().any(|e| e.id == sel)
        {
            self.selected_entity_id = None;
        }
        if let Some(idx) = self
            .edit_undo_stack
            .iter()
            .rposition(|op| *op == EditOp::Entity)
        {
            self.edit_undo_stack.remove(idx);
        }
        self.edit_redo_stack.push(EditOp::Entity);
        true
    }

    pub fn redo_entity_edit(&mut self) -> bool {
        let Some(next) = self.entity_redo_stack.pop() else {
            return false;
        };
        self.entity_undo_stack.push(self.placed_entities.clone());
        self.placed_entities = next;
        if let Some(sel) = self.selected_entity_id
            && !self.placed_entities.iter().any(|e| e.id == sel)
        {
            self.selected_entity_id = None;
        }
        if let Some(idx) = self
            .edit_redo_stack
            .iter()
            .rposition(|op| *op == EditOp::Entity)
        {
            self.edit_redo_stack.remove(idx);
        }
        self.edit_undo_stack.push(EditOp::Entity);
        true
    }

    pub fn move_selected_entity_to_norm(
        &mut self,
        norm_x: f32,
        norm_y: f32,
        push_undo: bool,
    ) -> bool {
        let Some(sel_id) = self.selected_entity_id else {
            return false;
        };
        if !norm_x.is_finite() || !norm_y.is_finite() {
            return false;
        }
        let view = self.compute_camera_view();
        let ray_dir = viewport_ray_dir(&view, norm_x.clamp(0.0, 1.0), norm_y.clamp(0.0, 1.0));
        let Some((hx, hz)) = intersect_terrain_ray(
            &self.sculpt_positions,
            view.eye,
            ray_dir,
            self.camera_distance(),
        ) else {
            return false;
        };
        let hy = sample_terrain_height(&self.sculpt_positions, hx, hz);
        if push_undo {
            self.push_entity_undo();
        }
        if let Some(ent) = self.placed_entities.iter_mut().find(|e| e.id == sel_id) {
            ent.pos = [hx, hy, hz];
            true
        } else {
            false
        }
    }

    pub fn apply_playable_level(&mut self, level: &PlayableLevel) -> Result<(), String> {
        self.install_playable_level(level, None)
    }

    pub(crate) fn level_name(&self) -> &str {
        self.authored_level_name
            .as_deref()
            .unwrap_or("studio_authored")
    }

    pub(crate) fn level_dimensions(&self) -> (f32, f32) {
        self.level_source
            .as_ref()
            .map_or((TERRAIN_WORLD_SIZE, TERRAIN_HEIGHT_SCALE), |source| {
                (source.terrain_world_size, source.terrain_height_scale)
            })
    }

    pub(crate) fn level_world_size_z(&self) -> Option<f32> {
        self.level_source
            .as_ref()
            .and_then(|source| source.terrain_world_size_z)
    }

    /// BSLEVEL 1 has a world spawn even without a marker. Only a marker
    /// that already supplied the spawn on import should keep driving it.
    /// Fresh Studio levels retain their first-marker or ground fallback.
    pub(crate) fn level_spawn(&self) -> [f32; 3] {
        if let Some(source) = &self.level_source
            && source.separate_spawn
        {
            return source.player_spawn;
        }
        self.placed_entities
            .iter()
            .find(|e| e.kind == LevelEntityKind::PlayerSpawn)
            .map(|e| e.pos)
            .unwrap_or_else(|| {
                [
                    0.0,
                    sample_terrain_height(&self.sculpt_positions, 0.0, 0.0),
                    0.0,
                ]
            })
    }

    fn install_playable_level(
        &mut self,
        level: &PlayableLevel,
        path: Option<&Path>,
    ) -> Result<(), String> {
        let next_entity_id = checked_next_entity_id(level)?;
        let (preview_world_x, preview_world_z) = if let Some(size_z) = level.terrain_world_size_z {
            (level.terrain_world_size, size_z)
        } else {
            (TERRAIN_WORLD_SIZE, TERRAIN_WORLD_SIZE)
        };
        let mut base = if let Some(ref hf) = level.heightfield {
            let vx = TERRAIN_NX + 1;
            let vz = TERRAIN_NZ + 1;
            let mut sampled = Vec::with_capacity(vx * vz);
            for iz in 0..vz {
                let nz = iz as f32 / TERRAIN_NZ as f32;
                for ix in 0..vx {
                    let nx = ix as f32 / TERRAIN_NX as f32;
                    sampled.push(hf.sample_bilinear(nx, nz));
                }
            }
            SourceMesh::from_heightfield_rect(
                vx,
                vz,
                &sampled,
                preview_world_x,
                preview_world_z,
                level.terrain_height_scale.max(TERRAIN_HEIGHT_SCALE),
            )?
        } else {
            SourceMesh::terrain_grid(
                TERRAIN_NX,
                TERRAIN_NZ,
                TERRAIN_WORLD_SIZE,
                TERRAIN_HEIGHT_SCALE,
            )
        };
        let half_x = preview_world_x * 0.5;
        let half_z = preview_world_z * 0.5;
        let cell_x = preview_world_x / TERRAIN_NX as f32;
        let cell_z = preview_world_z / TERRAIN_NZ as f32;
        let vx = TERRAIN_NX + 1;

        // Existing BSLEVEL 1 strokes have no alternate height semantics.
        // Keep their original replay, including saturation on imported data.
        for stamp in &level.sculpt_stamps {
            if stamp.radius <= 1e-4 {
                continue;
            }
            let ix_min = (((stamp.center[0] - stamp.radius + half_x) / cell_x).floor() as isize)
                .clamp(0, TERRAIN_NX as isize) as usize;
            let ix_max = (((stamp.center[0] + stamp.radius + half_x) / cell_x).ceil() as isize)
                .clamp(0, TERRAIN_NX as isize) as usize;
            let iz_min = (((stamp.center[2] - stamp.radius + half_z) / cell_z).floor() as isize)
                .clamp(0, TERRAIN_NZ as isize) as usize;
            let iz_max = (((stamp.center[2] + stamp.radius + half_z) / cell_z).ceil() as isize)
                .clamp(0, TERRAIN_NZ as isize) as usize;
            let mut touched = false;
            for iz in iz_min..=iz_max {
                for ix in ix_min..=ix_max {
                    let idx = iz * vx + ix;
                    if let Some(height) = sculpt::stamp_height(base.positions[idx], stamp) {
                        base.positions[idx][1] = sculpt::legacy_height(height);
                        touched = true;
                    }
                }
            }
            // The live brush updates normals only in its footprint and one
            // neighboring row. Keep the generated face-weighted normals on
            // every other vertex, including when no strokes were saved.
            if touched && level.heightfield.is_none() {
                sculpt::recompute_terrain_normals(
                    &base.positions,
                    &mut base.normals,
                    ix_min,
                    ix_max,
                    iz_min,
                    iz_max,
                );
            }
        }

        // Imported surveys already use finite differences on the full grid.
        if level.heightfield.is_some() {
            sculpt::recompute_terrain_normals(
                &base.positions,
                &mut base.normals,
                0,
                TERRAIN_NX,
                0,
                TERRAIN_NZ,
            );
        }

        if base
            .positions
            .iter()
            .chain(&base.normals)
            .chain(&base.colors)
            .flatten()
            .any(|v| !v.is_finite())
        {
            return Err("level produces non-finite terrain geometry".into());
        }
        let sun = sun_preset(level.biome, self.sun_angle_idx).ok_or("unknown sun preset")?;
        tint_terrain(&mut base, level.biome, level.terrain_height_scale);
        let grid = MutableClusterGrid::with_chunks(base, TERRAIN_CHUNKS, TERRAIN_CHUNKS);
        let gi_grid = build_terrain_gi_grid(&grid.dag, sun);
        let source = LevelSource {
            session: self.session_identity.clone(),
            path: path.map(Path::to_owned),
            terrain_world_size: level.terrain_world_size,
            terrain_world_size_z: level.terrain_world_size_z,
            terrain_height_scale: level.terrain_height_scale,
            player_spawn: level.player_spawn,
            separate_spawn: level
                .entities
                .iter()
                .find(|e| e.kind == LevelEntityKind::PlayerSpawn)
                .is_none_or(|entity| entity.pos != level.player_spawn),
        };

        self.sculpt_positions = grid.mesh.positions.clone();
        self.sculpt_normals = grid.mesh.normals.clone();
        self.mutable_grid = grid;
        self.gi_grid = gi_grid;
        self.background_actions.scene_replaced();
        self.active_instanced_scene = None;
        self.model_visible = false;
        self.imported_dag = None;
        self.imported_focus = None;
        self.hero_mesh_active = false;
        self.vis_scene_source = VisBufferSceneSource::Terrain;
        self.invalidate_preview_frame();
        if let Some(engine) = &mut self.live_viewport {
            engine.detach_user_scene();
        }
        if let Some(ref mut vis) = self.gpu_vis {
            vis.set_sun_direction(sun.dir);
            vis.upload_scene(&self.mutable_grid.dag, Some(&self.gi_grid));
            vis.clear_albedo_texture();
        }

        self.sculpt_stamps = level.sculpt_stamps.clone();
        self.placed_entities = level.entities.clone();
        self.loaded_heightfield = level.heightfield.clone();
        self.authored_level_name = Some(level.name.clone());
        self.active_biome = level.biome;
        self.next_entity_id = next_entity_id;
        self.cli_level_input = source.path.as_deref().map(|path| {
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("level.bslevel")
                .to_string()
        });
        self.level_source = Some(source);
        self.entity_undo_stack.clear();
        self.entity_redo_stack.clear();
        self.sculpt_undo_stack.clear();
        self.sculpt_redo_stack.clear();
        self.edit_undo_stack.clear();
        self.edit_redo_stack.clear();
        self.drag_entity_undo_pushed = false;
        self.sculpt_drag_active = false;
        self.drag_sculpt_undo_pushed = false;
        self.selected_entity_id = None;
        self.playtest = None;

        let view = self.compute_camera_view();
        self.last_cut = self.mutable_grid.dag.select_cut(&view, &self.cut_config);
        Ok(())
    }

    pub fn load_level_from_path(&mut self, path: &Path) -> Result<PlayableLevel, String> {
        let level = self.read_level(path)?;
        self.mark_level_saved_at(path, &level);
        Ok(level)
    }

    pub(crate) fn load_quick_level(&mut self, path: &Path) -> Result<(), String> {
        let level = self.read_level(path)?;
        if !self.adopt_quick_level(path, &level) {
            self.last_level_status.push_str(". Named level unchanged");
        }
        Ok(())
    }

    fn read_level(&mut self, path: &Path) -> Result<PlayableLevel, String> {
        let level = PlayableLevel::load_from_path(path).map_err(|e| e.to_string())?;
        self.install_playable_level(&level, Some(path))?;
        self.last_level_status = format!("loaded {}", path.display());
        if self.level_dimensions() != (TERRAIN_WORLD_SIZE, TERRAIN_HEIGHT_SCALE) {
            let notice = format!(
                "Studio previews a {TERRAIN_WORLD_SIZE} m grid with base scale {TERRAIN_HEIGHT_SCALE}. Level files retain {} m and scale {}",
                level.terrain_world_size, level.terrain_height_scale
            );
            self.last_level_status.push_str(". ");
            self.last_level_status.push_str(&notice);
            self.mode_status = notice;
        }
        Ok(level)
    }

    /// Cycles the active terrain biome (`Alpine -> Forest -> Volcanic -> Alpine`),
    /// re-tints terrain & GI palette, and re-uploads to GPU VisBuffer.
    pub fn cycle_biome(&mut self) -> LevelBiome {
        self.active_biome = match self.active_biome {
            LevelBiome::Alpine => LevelBiome::Forest,
            LevelBiome::Forest => LevelBiome::Volcanic,
            LevelBiome::Volcanic => LevelBiome::Alpine,
        };
        self.apply_biome_palette();
        self.active_biome
    }

    pub(super) fn apply_biome_palette(&mut self) {
        let mut mesh = SourceMesh {
            positions: self.sculpt_positions.clone(),
            normals: self.sculpt_normals.clone(),
            colors: Vec::new(),
            indices: self.mutable_grid.mesh.indices.clone(),
            is_foliage: false,
        };
        let scale = self
            .level_source
            .as_ref()
            .map_or(TERRAIN_HEIGHT_SCALE, |level| level.terrain_height_scale);
        tint_terrain(&mut mesh, self.active_biome, scale);
        self.mutable_grid = MutableClusterGrid::with_chunks(mesh, TERRAIN_CHUNKS, TERRAIN_CHUNKS);
        self.refresh_environment(true);
        if self.vis_scene_source == VisBufferSceneSource::Terrain {
            self.invalidate_preview_frame();
            let view = self.compute_camera_view();
            self.last_cut = self.mutable_grid.dag.select_cut(&view, &self.cut_config);
        }
        self.show_package_edit(format!(
            "biome: {}",
            self.active_biome.as_str().to_ascii_uppercase()
        ));
    }

    /// Populates a structured 8-entity playable course (1 spawn, 4 crystals, 2 drones, 1 landmark)
    /// across the terrain when no custom entities have been placed yet.
    pub fn populate_authored_demo_course(&mut self) {
        if !self.placed_entities.is_empty() {
            return;
        }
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
        // Refuse the whole demo before placing anything if its IDs cannot fit.
        if self
            .next_entity_id
            .checked_add(specs.len() as u64)
            .is_none()
        {
            return;
        }
        for (nx, ny, kind) in specs {
            if self.place_entity_at_norm(nx, ny, kind).is_none() {
                let hx = (nx - 0.5) * (TERRAIN_WORLD_SIZE * 0.45);
                let hz = (ny - 0.5) * (TERRAIN_WORLD_SIZE * 0.45);
                let hy = sample_terrain_height(&self.sculpt_positions, hx, hz);
                let Some(id) = self.allocate_entity_id() else {
                    return;
                };
                let speed = match kind {
                    LevelEntityKind::PatrolDrone => 5.5,
                    _ => 0.0,
                };
                self.placed_entities.push(LevelEntity {
                    id,
                    name: format!("{}_{}", kind.as_str(), id),
                    kind,
                    pos: [hx, hy, hz],
                    yaw: 0.0,
                    speed,
                });
            }
        }
    }

    /// Generates the active Geo DEM preset via `gis-core`, applies it to the Studio terrain, and exports `BSLEVEL 1`.
    pub fn apply_geo_dem_to_terrain(&mut self) -> Result<PlayableLevel, String> {
        let level = capability_pipeline::build_real_geo_level(
            &mut self.workspace.interactive.geo,
            &mut self.workspace.context.doc,
        )?;
        self.apply_playable_level(&level)?;
        self.imported_geo_dataset = None;
        let out_path = resolve_scratch_file("geo-terrain.bslevel");
        level.save_to_path(&out_path).map_err(|e| e.to_string())?;
        self.last_level_status = format!("geo DEM saved {}", out_path.display());
        self.mode_status = format!("DEM {} -> terrain", level.name);
        Ok(level)
    }

    pub fn toggle_playtest(&mut self) -> bool {
        if self.playtest.is_some() {
            self.playtest = None;
            return false;
        }
        let spawn = self.level_spawn();
        let total_crystals = self
            .placed_entities
            .iter()
            .filter(|e| e.kind == LevelEntityKind::Crystal)
            .count();
        self.sculpt_mode = false;
        self.placement_tool = PlacementTool::Orbit;
        self.playtest = Some(PlaytestState {
            player_pos: spawn,
            player_yaw: 0.0,
            collected_ids: Vec::new(),
            active_entities: self.placed_entities.clone(),
            drone_phase: 0.0,
            total_crystals,
            distance_moved: 0.0,
        });
        true
    }

    pub fn step_playtest(&mut self, forward_input: f32, right_input: f32, dt: f32) -> bool {
        let Some(mut pie) = self.playtest.take() else {
            return false;
        };
        let dt = dt.clamp(0.0, 0.25);
        let cam = self.compute_camera_view();
        let fx = cam.forward[0];
        let fz = cam.forward[2];
        let flen = (fx * fx + fz * fz).sqrt().max(1e-4);
        let fwd_xz = [fx / flen, fz / flen];
        let right_xz = [-fwd_xz[1], fwd_xz[0]];

        let move_x = fwd_xz[0] * forward_input + right_xz[0] * right_input;
        let move_z = fwd_xz[1] * forward_input + right_xz[1] * right_input;
        let move_len = (move_x * move_x + move_z * move_z).sqrt();
        if move_len > 1e-4 && dt > 0.0 {
            let speed = 18.0_f32;
            let step = speed * dt;
            let half = TERRAIN_WORLD_SIZE * 0.5 - 1.0;
            let old_x = pie.player_pos[0];
            let old_z = pie.player_pos[2];
            pie.player_pos[0] = (old_x + (move_x / move_len) * step).clamp(-half, half);
            pie.player_pos[2] = (old_z + (move_z / move_len) * step).clamp(-half, half);
            pie.player_yaw = (move_x / move_len).atan2(move_z / move_len);
            let dx = pie.player_pos[0] - old_x;
            let dz = pie.player_pos[2] - old_z;
            pie.distance_moved += (dx * dx + dz * dz).sqrt();
        }
        pie.player_pos[1] =
            sample_terrain_height(&self.sculpt_positions, pie.player_pos[0], pie.player_pos[2]);

        pie.drone_phase += dt;
        let drone_delta = 1.8 * dt;
        for ent in &mut pie.active_entities {
            if ent.kind == LevelEntityKind::PatrolDrone {
                let ang = pie.drone_phase * 2.2 + ent.id as f32;
                let half = TERRAIN_WORLD_SIZE * 0.5 - 1.0;
                ent.pos[0] = (ent.pos[0] + ang.cos() * drone_delta).clamp(-half, half);
                ent.pos[2] = (ent.pos[2] + ang.sin() * drone_delta).clamp(-half, half);
                ent.pos[1] = sample_terrain_height(&self.sculpt_positions, ent.pos[0], ent.pos[2]);
            }
        }

        let px = pie.player_pos[0];
        let pz = pie.player_pos[2];
        let mut newly_collected = Vec::new();
        pie.active_entities.retain(|ent| {
            if ent.kind == LevelEntityKind::Crystal {
                let dx = ent.pos[0] - px;
                let dz = ent.pos[2] - pz;
                if dx * dx + dz * dz <= 9.0 {
                    newly_collected.push(ent.id);
                    return false;
                }
            }
            true
        });
        if !newly_collected.is_empty() {
            pie.collected_ids.extend(newly_collected);
            let all_done = pie.collected_ids.len() >= pie.total_crystals && pie.total_crystals > 0;
            self.pie_audio_trigger = Some(if all_done { 2 } else { 1 });
        }
        self.playtest = Some(pie);
        true
    }
}

/// Match the generated Alpine colors when cycling back to the original biome.
/// The other two palettes use the visible height range of the terrain.
fn tint_terrain(mesh: &mut SourceMesh, biome: LevelBiome, scale: f32) {
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for p in &mesh.positions {
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    }
    let inv_span = 1.0 / (max_y - min_y).max(0.25);
    let base = min_y.min(0.0);
    let span = (max_y - base).max(scale).max(TERRAIN_HEIGHT_SCALE);
    mesh.colors.clear();
    mesh.colors.reserve(mesh.positions.len());
    for (p, normal) in mesh.positions.iter().zip(&mesh.normals) {
        let h = ((p[1] - min_y) * inv_span).clamp(0.0, 1.0);
        let col = match biome {
            LevelBiome::Alpine => {
                let elevation = ((p[1] - base) / span).clamp(0.0, 1.0);
                SourceMesh::alpine_color(elevation, normal[1])
            }
            LevelBiome::Forest => {
                if h < 0.45 {
                    lerp3([0.12, 0.34, 0.14], [0.22, 0.48, 0.19], h / 0.45)
                } else {
                    lerp3([0.22, 0.48, 0.19], [0.42, 0.36, 0.24], (h - 0.45) / 0.55)
                }
            }
            LevelBiome::Volcanic => {
                if h < 0.55 {
                    lerp3([0.14, 0.13, 0.15], [0.28, 0.22, 0.20], h / 0.55)
                } else {
                    lerp3([0.28, 0.22, 0.20], [0.82, 0.30, 0.12], (h - 0.55) / 0.45)
                }
            }
        };
        mesh.colors.push(col);
    }
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let u = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * u,
        a[1] + (b[1] - a[1]) * u,
        a[2] + (b[2] - a[2]) * u,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_identity_is_unique_for_each_app_and_fresh_project() {
        let first = DesktopStudioApp::new_cpu_preview();
        let mut second = DesktopStudioApp::new_cpu_preview();
        assert_ne!(first.session_identity, second.session_identity);
        let prior = second.session_identity.clone();
        assert_eq!(prior, second.session_identity);
        second.new_project().unwrap();
        assert_ne!(prior, second.session_identity);
        assert_ne!(first.session_identity, second.session_identity);
    }

    #[test]
    fn source_and_independent_spawn_change_only_on_successful_adoption() {
        let dir = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "level-source",
        );
        let path = dir.join("separate-spawn.bslevel");
        let mut incoming = PlayableLevel::new("coast");
        incoming.terrain_world_size = 58.0;
        incoming.terrain_height_scale = 19.0;
        incoming.player_spawn = [4.0, 1.0, 14.0];
        incoming.entities.push(LevelEntity {
            id: 37,
            name: "legacy".into(),
            kind: LevelEntityKind::PlayerSpawn,
            pos: [2.0, 1.0, 2.0],
            yaw: 0.0,
            speed: 0.0,
        });
        incoming.save_to_path(&path).unwrap();
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.load_level_from_path(&path).unwrap();
        let expected = LevelSource {
            session: app.session_identity.clone(),
            path: Some(path.clone()),
            terrain_world_size: incoming.terrain_world_size,
            terrain_world_size_z: incoming.terrain_world_size_z,
            terrain_height_scale: incoming.terrain_height_scale,
            player_spawn: incoming.player_spawn,
            separate_spawn: true,
        };
        assert_eq!(app.level_source.as_ref(), Some(&expected));
        assert_eq!(
            app.cli_level_input.as_deref(),
            Some("separate-spawn.bslevel")
        );
        assert_eq!(app.next_entity_id, 38);
        let mut invalid = incoming.clone();
        invalid.entities[0].id = u64::MAX;
        invalid.player_spawn = [0.0; 3];
        assert!(app.apply_playable_level(&invalid).is_err());
        assert_eq!(app.level_source.as_ref(), Some(&expected));
        assert_eq!(
            app.cli_level_input.as_deref(),
            Some("separate-spawn.bslevel")
        );
        assert_eq!(app.next_entity_id, 38);

        app.apply_playable_level(&incoming).unwrap();
        assert_eq!(
            app.level_source,
            Some(LevelSource {
                path: None,
                ..expected
            })
        );
        assert!(app.cli_level_input.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missed_rays_use_the_checked_allocator_for_the_complete_demo() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        // Aim away from the grid so every placement uses the real fallback path.
        app.camera_pan_offset[0] = 10_000.0;
        app.next_entity_id = u64::MAX - 8;
        assert_eq!(
            app.place_entity_at_norm(0.5, 0.5, LevelEntityKind::PlayerSpawn),
            None
        );
        assert_eq!(app.next_entity_id, u64::MAX - 8);
        app.populate_authored_demo_course();
        assert_eq!(app.placed_entities.len(), 8);
        assert_eq!(app.placed_entities[0].id, u64::MAX - 8);
        assert_eq!(app.placed_entities[7].id, u64::MAX - 1);
        assert_eq!(app.next_entity_id, u64::MAX);
        assert!(app.entity_undo_stack.is_empty());
        assert!(app.edit_undo_stack.is_empty());
        assert!(app.allocate_entity_id().is_none());
        assert_eq!(app.next_entity_id, u64::MAX);
        app.export_playable_level("demo").validate().unwrap();
    }
}
