//! Frame rendering: camera, scene uploads to the VisBuffer, the live viewport
//! controls and the studio frame compositor.

use std::cell::RefCell;

use adaptive_geom::{
    CameraView, ClusterDag, DagScene, ParametricSolidKind, SourceMesh, VoxelBrickLod, VoxelGiGrid,
};
use editor_shell::viewport_state::{TransformGizmoMode, ViewportAovMode, ViewportQualityMode};
use gpu::visbuffer::VisDebugMode;
use live_link::level::LevelBiome;

use crate::live_viewport::LiveViewportEngine;
use crate::live_viewport::user_scene::{UserScene, frame_camera, reframe_after_reset};
use crate::modes_ui::{render_command_palette, render_jobs_panel};
use crate::sculpt::normalize3;
use crate::studio_shell::{self, StudioId};
use crate::viewport::{
    AdaptiveVizMode, PlaytestOverlay, StudioFramebuffer, VIEWPORT_3D_H, VIEWPORT_3D_W,
    ViewportRenderState, render_studio_frame,
};
use crate::{
    CachedOcctCadVisMesh, DesktopStudioApp, PlacementTool, VisBufferSceneSource, ZOOM_MAX,
    ZOOM_MIN, cad_workspace, session, sim_suite_panel, win32_host,
};

impl DesktopStudioApp {
    pub fn dag(&self) -> &ClusterDag {
        if self.vis_scene_source == VisBufferSceneSource::ImportedMesh
            && let Some(ref dag) = self.imported_dag
        {
            dag
        } else {
            &self.mutable_grid.dag
        }
    }

    pub fn gpu_adapter_name(&self) -> &str {
        self.gpu_vis
            .as_ref()
            .map(|v| v.adapter_name())
            .unwrap_or("CPU Software Fallback")
    }

    pub fn last_ui_composite_ms(&self) -> f64 {
        self.framebuffer.last_ui_composite_ms()
    }

    pub fn camera_distance(&self) -> f32 {
        if self.vis_scene_source == VisBufferSceneSource::ImportedMesh
            && let Some((_, radius)) = self.imported_focus
        {
            return (radius * 2.8 * self.camera_zoom.clamp(ZOOM_MIN, ZOOM_MAX)).max(radius + 0.35);
        }
        65.0 * self.camera_zoom.clamp(ZOOM_MIN, ZOOM_MAX).powf(1.25)
    }

    pub fn compute_camera_view(&self) -> CameraView {
        if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
            let (eye, forward, _, _) = self.viewport_inspector.camera.basis();
            return CameraView {
                eye,
                forward,
                fov_y_rad: self.viewport_inspector.camera.fov_y_rad,
                viewport_w: VIEWPORT_3D_W,
                viewport_h: VIEWPORT_3D_H,
                enable_frustum: true,
                enable_backface: true,
            };
        }
        let base_target = if self.vis_scene_source == VisBufferSceneSource::ImportedMesh
            && let Some((center, _)) = self.imported_focus
        {
            center
        } else {
            [0.0_f32, 11.0, 0.0]
        };
        let target = [
            base_target[0] + self.camera_pan_offset[0],
            base_target[1] + self.camera_pan_offset[1],
            base_target[2] + self.camera_pan_offset[2],
        ];
        let dist = self.camera_distance();
        let (sy, cy) = self.orbit_yaw.sin_cos();
        let (sp, cp) = self.orbit_pitch.clamp(-1.25, 1.25).sin_cos();
        let eye = [
            target[0] + dist * cp * sy,
            target[1] + dist * sp,
            target[2] + dist * cp * cy,
        ];
        let dx = target[0] - eye[0];
        let dy = target[1] - eye[1];
        let dz = target[2] - eye[2];
        let len = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-6);
        CameraView {
            eye,
            forward: [dx / len, dy / len, dz / len],
            fov_y_rad: 55.0_f32.to_radians(),
            viewport_w: VIEWPORT_3D_W,
            viewport_h: VIEWPORT_3D_H,
            enable_frustum: true,
            enable_backface: true,
        }
    }

    pub(crate) fn activate_imported_dag(
        &mut self,
        dag: ClusterDag,
        hero_active: bool,
        status: String,
    ) {
        self.background_actions.scene_replaced();
        self.model_visible = false;
        let focus = compute_dag_focus(&dag);
        self.active_instanced_scene = None;
        self.imported_focus = Some(focus);
        self.vis_scene_source = VisBufferSceneSource::ImportedMesh;
        self.hero_mesh_active = hero_active;
        if !hero_active && let Some(ref mut vis) = self.gpu_vis {
            vis.clear_albedo_texture();
        }
        self.sculpt_mode = false;
        if self.placement_tool == PlacementTool::Sculpt {
            self.placement_tool = PlacementTool::Orbit;
        }
        self.last_gpu_cut_stats = None;
        if let Some(ref mut vis) = self.gpu_vis {
            vis.upload_scene(&dag, Some(&self.gi_grid));
        }
        self.imported_dag = Some(dag);
        self.mark_live_scene_stale();
        let view = self.compute_camera_view();
        self.last_cut = self.dag().select_cut(&view, &self.cut_config);
        self.mode_status = status;
    }

    /// Upload the bound DCC image, or the standalone canvas before the preset is bound.
    pub fn sync_paint_albedo_to_gpu(&mut self) -> Result<(), String> {
        let paint = &self.workspace.interactive.paint;
        let Some(ref mut vis) = self.gpu_vis else {
            return Ok(());
        };
        let preview = paint.preview_pixels(&self.workspace.context.doc.db)?;
        if !self.hero_mesh_active || (preview.is_none() && paint.stroke_count == 0) {
            vis.clear_albedo_texture();
            return Ok(());
        }
        let (width, height, pixels) = match preview {
            Some(pixels) => (64, 64, pixels),
            None => (paint.width, paint.height, paint.pixels.as_slice()),
        };
        vis.set_albedo_texture_rgba8(
            width as u32,
            height as u32,
            pixels.as_flattened(),
            0.72,
            0.90,
        )
        .map_err(|error| format!("DCC texture upload failed: {error:?}"))
    }

    /// Cycles the directional sun preset and re-propagates `VoxelGiGrid` bounce irradiance to GPU.
    pub fn cycle_sun_angle(&mut self) {
        let material = self
            .workspace
            .context
            .doc
            .db
            .get_by_uri(session::SOURCE)
            .is_some();
        self.apply_sun_preset(self.sun_angle_idx + 1, material);
    }

    pub(crate) fn apply_sun_preset(&mut self, idx: usize, material: bool) {
        self.sun_angle_idx = idx % SUN_PRESETS.len();
        let p = &SUN_PRESETS[self.sun_angle_idx];
        // The hero is lit by the same environment whether loaded before
        // or after the preset. Its painted albedo must not become the light.
        let environment = if material && self.hero_mesh_active {
            &self.mutable_grid.dag
        } else {
            self.dag()
        };
        let gi = build_terrain_gi_grid_with_sun(environment, p.dir, p.sun_col, p.sky_col);
        if let Some(ref mut vis) = self.gpu_vis {
            vis.set_sun_direction(p.dir);
            vis.update_gi_grid(&gi);
        }
        self.gi_grid = gi;
        self.mode_status = format!("sun: {}", p.label);
    }

    pub(crate) fn refresh_active_hero(&mut self) {
        // A failed upload remains pending and is retried on the next frame.
        if self.hero_mesh_active && self.workspace.interactive.paint.pending_preview_upload() {
            let _ = self.load_hero_mesh_to_visbuffer();
        }
    }

    /// Uploads the stylized hero rig colored by `TexturePaintCanvas` into the Studio VisBuffer.
    pub fn load_hero_mesh_to_visbuffer(&mut self) -> Result<usize, String> {
        let paint = &mut self.workspace.interactive.paint;
        paint.sync_dcc_preview(&mut self.workspace.context.doc.db)?;
        let preview = paint.preview_pixels(&self.workspace.context.doc.db)?;
        let dag = hero_pose_dag(paint, self.hero_anim_phase, preview);
        let tri_count = dag.source_tri_count;
        self.activate_imported_dag(dag, true, format!("hero -> 3D ({tri_count} tris)"));
        self.sync_paint_albedo_to_gpu()?;
        self.workspace.interactive.paint.mark_preview_uploaded();
        Ok(tri_count)
    }

    /// Counters for this thread's hero pose cache.
    pub fn hero_pose_cache_stats(&self) -> HeroPoseCacheStats {
        HERO_POSES.with_borrow(|cache| HeroPoseCacheStats {
            builds: cache.builds,
            hits: cache.hits,
            len: cache.poses.len(),
            capacity: HERO_POSE_CAPACITY,
        })
    }

    /// Drops every cached hero pose, so the next hero frame builds its DAG from scratch.
    pub fn clear_hero_pose_cache(&mut self) {
        HERO_POSES.with_borrow_mut(|cache| cache.poses.clear());
    }

    /// Tessellates the active CAD parametric solid and uploads its `ClusterDag` into the GPU VisBuffer.
    pub fn load_parametric_cad_to_visbuffer(&mut self) -> Result<(), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad = &mut self.workspace.interactive.cad;
        let kind = match cad.solid_kind_idx % 3 {
            0 => ParametricSolidKind::FilletedBracket,
            1 => ParametricSolidKind::FlangedPlate,
            _ => ParametricSolidKind::ChamferedBlock,
        };
        let mesh = SourceMesh::parametric_solid(kind, cad.dims_m, cad.fillet_r_m, 6)?;
        let tri_count = mesh.indices.len();
        cad.last_tri_count = tri_count;
        let solid_name = cad.solid_name().to_string();

        let dag = ClusterDag::build(&mesh);
        self.activate_imported_dag(
            dag,
            false,
            format!("cad {solid_name} -> GPU ({tri_count} tris)"),
        );
        Ok(())
    }

    /// Uploads an instanced `DagScene` directly to the Studio GPU VisBuffer (`AG-8`).
    pub fn load_instanced_scene_to_visbuffer(&mut self, scene: DagScene) {
        self.background_actions.scene_replaced();
        self.model_visible = false;
        let focus = compute_scene_focus(&scene);
        if let Some(ref mut vis) = self.gpu_vis {
            vis.upload_instanced_scene(&scene, Some(&self.gi_grid));
        }
        self.active_instanced_scene = Some(scene);
        self.mark_live_scene_stale();
        self.imported_dag = None;
        self.imported_focus = Some(focus);
        self.vis_scene_source = VisBufferSceneSource::ImportedMesh;
        self.hero_mesh_active = false;
        self.sculpt_mode = false;
        if self.placement_tool == PlacementTool::Sculpt {
            self.placement_tool = PlacementTool::Orbit;
        }
        self.last_gpu_cut_stats = None;
    }

    /// Re-uploads `&self.mutable_grid.dag` to `gpu_vis` and restores `VisBufferSceneSource::Terrain`.
    pub fn restore_terrain_to_visbuffer(&mut self) {
        self.background_actions.scene_replaced();
        self.model_visible = false;
        self.vis_scene_source = VisBufferSceneSource::Terrain;
        self.active_instanced_scene = None;
        self.imported_dag = None;
        self.imported_focus = None;
        self.hero_mesh_active = false;
        self.last_gpu_cut_stats = None;
        if let Some(ref mut vis) = self.gpu_vis {
            vis.clear_albedo_texture();
            vis.upload_scene(&self.mutable_grid.dag, Some(&self.gi_grid));
        }
        let view = self.compute_camera_view();
        self.last_cut = self.mutable_grid.dag.select_cut(&view, &self.cut_config);
        self.mode_status = "scene: terrain".to_string();
    }

    /// Additive OCCT B-rep mode: tessellates an explicit [`cad_workspace::OcctBrepPreset`]
    /// from ONE live OCCT `CadWorkspace` and uploads its `ClusterDag` into the GPU VisBuffer.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn load_occt_brep_cad_to_visbuffer(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
    ) -> Result<(), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad = &mut self.workspace.interactive.cad;
        let cache_key = (
            preset,
            cad.dims_m.map(f32::to_bits),
            cad.fillet_r_m.to_bits(),
        );
        let (solid_name, mesh) = match &self.cached_occt_cad_vis_mesh {
            Some(cached) if cached.key == cache_key => (cached.name.clone(), cached.mesh.clone()),
            _ => {
                let cad_ws = cad_workspace::CadWorkspace::from_occt_brep_preset(preset, cad)?;
                let built = cad_ws.build_visbuffer_mesh()?;
                let name = cad_ws.part_id().to_string();
                self.cached_occt_cad_vis_mesh = Some(CachedOcctCadVisMesh {
                    key: cache_key,
                    name: name.clone(),
                    mesh: built.clone(),
                });
                (name, built)
            }
        };
        let tri_count = mesh.indices.len();
        cad.last_tri_count = tri_count;
        cad.last_vert_count = mesh.positions.len();

        let dag = ClusterDag::build(&mesh);
        self.activate_imported_dag(
            dag,
            false,
            format!("occt-brep {solid_name} -> GPU ({tri_count} tris)"),
        );
        Ok(())
    }

    pub fn framebuffer(&self) -> &StudioFramebuffer {
        &self.framebuffer
    }

    // =========================================================================
    // Wave 3 Interactive GPU Viewport, Ray-Picking, Gizmo, Watcher & Bg Jobs
    // =========================================================================

    /// Lazily initializes the Wave 3 `LiveViewportEngine` (`GpuPathTracer`, `RayQueryService`,
    /// OCIO ACES 2.0 `GpuLut3D`, `GpuHdriEnvMap`), using `DerivedCache` when available.
    pub fn ensure_live_viewport(&mut self) -> Result<&mut LiveViewportEngine, String> {
        if self.live_viewport.is_none() {
            let cache_opt = self.asset_sync.as_mut().map(|s| &mut s.derived_cache);
            let engine = LiveViewportEngine::new(cache_opt)?;
            self.viewport_inspector.accum.active_rt_backend =
                engine.active_rt_backend_label().to_string();
            self.viewport_inspector.accum_dirty = true;
            if let Some(ref sync) = self.asset_sync {
                sync.sync_cache_telemetry(&mut self.viewport_inspector);
            }
            self.live_viewport = Some(engine);
        }
        Ok(self.live_viewport.as_mut().expect("initialized above"))
    }

    fn mark_live_scene_stale(&mut self) {
        if let Some(engine) = &mut self.live_viewport {
            engine.mark_user_scene_stale();
        }
    }

    /// Makes the path tracer show the project's visible mesh, hero, model or instanced
    /// scene, or the built-in showcase when the project has none. A changed scene
    /// restarts accumulation. An unchanged one costs nothing.
    fn sync_live_scene(&mut self) -> Result<(), String> {
        let has_mesh = self.vis_scene_source == VisBufferSceneSource::ImportedMesh
            && (self.active_instanced_scene.is_some() || self.imported_dag.is_some());
        if has_mesh && self.gpu_vis.is_none() {
            return Err(
                "Live path tracing of a mesh needs the GPU viewport. This session uses \
                 the CPU Preview."
                    .into(),
            );
        }
        self.ensure_live_viewport()?;
        let engine = self.live_viewport.as_mut().expect("initialized above");
        let inspector = &mut self.viewport_inspector;
        if !has_mesh {
            if !engine.show_showcase()? {
                return Ok(());
            }
            inspector.camera = Default::default();
            // The light level may have changed while the showcase was hidden.
            inspector.mark_material_or_lighting_changed();
        } else if engine.needs_user_scene() {
            let label = if self.hero_mesh_active {
                "Hero"
            } else if self.model_visible {
                "Model"
            } else if self.active_instanced_scene.is_some() {
                "Scene"
            } else {
                "Mesh"
            };
            let limit = engine.max_user_triangles();
            let scene = match (&self.active_instanced_scene, &self.imported_dag) {
                (Some(scene), _) => UserScene::from_instances(label, scene, limit)?,
                (None, Some(dag)) => UserScene::from_dag(label, dag, limit)?,
                (None, None) => unreachable!("has_mesh checked both"),
            };
            // A new pose or paint stroke is still the same hero. Anything else is new geometry.
            let same_hero = self.hero_mesh_active && engine.user_scene_label() == Some(label);
            let focus = scene.focus();
            engine.show_user_scene(scene, same_hero)?;
            if !same_hero {
                frame_camera(&mut inspector.camera, focus);
            }
            inspector.reset_accumulation();
        } else {
            if let Some(focus) = engine.user_scene_focus()
                && reframe_after_reset(&mut inspector.camera, focus)
            {
                inspector.reset_accumulation();
            }
            return Ok(());
        }
        inspector.scene_tlas_dirty = false;
        if inspector
            .selected_object_id
            .is_some_and(|id| engine.find_object(id).is_none())
        {
            inspector.selected_object_id = engine.default_object_id();
        }
        engine.refresh_inspector_selection(inspector);
        Ok(())
    }

    pub fn set_viewport_quality_mode(&mut self, mode: ViewportQualityMode) -> Result<(), String> {
        if mode == ViewportQualityMode::PathTraced {
            self.sync_live_scene()?;
            self.viewport_inspector.quality_mode = mode;
            self.viewport_inspector.reset_accumulation();
            if self.viewport_inspector.selected_object_id.is_none() {
                let id = self
                    .live_viewport
                    .as_ref()
                    .and_then(LiveViewportEngine::default_object_id);
                self.select_viewport_object(id);
            }
            let source = self
                .live_viewport
                .as_ref()
                .and_then(LiveViewportEngine::user_scene_label)
                .map_or(String::new(), |label| format!(" {label}"));
            self.mode_status = format!(
                "viewport: PATHTRACED{source} ({})",
                self.viewport_inspector.accum.active_rt_backend
            );
        } else {
            self.viewport_inspector.quality_mode = mode;
            self.mode_status = "viewport: PREVIEW".to_string();
        }
        Ok(())
    }

    pub fn set_viewport_aov_mode(&mut self, aov: ViewportAovMode) {
        self.viewport_inspector.aov_mode = aov;
        self.viewport_inspector.reset_accumulation();
        self.mode_status = format!("aov: {}", aov.label());
    }

    pub fn set_gizmo_mode(&mut self, mode: TransformGizmoMode) {
        self.viewport_inspector.gizmo_mode = mode;
        self.mode_status = format!("gizmo: {}", mode.label());
    }

    pub fn pan_viewport(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        self.viewport_inspector.camera.pan_immediate(dx, dy);
        let cam_view = self.compute_camera_view();
        let f = normalize3(cam_view.forward);
        let up_ref = if f[1].abs() > 0.99 {
            [0.0, 0.0, 1.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let right = normalize3(cross3(f, up_ref));
        let up = cross3(right, f);
        let scale = self.camera_distance() * 0.002;
        for k in 0..3 {
            self.camera_pan_offset[k] += -right[k] * dx * scale + up[k] * dy * scale;
        }
        if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
            self.viewport_inspector.mark_camera_moved();
        }
    }

    /// Click ray-picks an object in the interactive 3D viewport via `RayQueryService::batch_closest_hit`.
    pub fn pick_viewport_object_at_norm(
        &mut self,
        norm_x: f32,
        norm_y: f32,
    ) -> Result<Option<u64>, String> {
        let cam = self.viewport_inspector.camera.clone();
        let aspect = (VIEWPORT_3D_W.max(1) as f32) / (VIEWPORT_3D_H.max(1) as f32);
        self.sync_live_scene()?;
        let (picked, pick_ms) = {
            let engine = self.live_viewport.as_mut().unwrap();
            engine.pick_object_at_norm(&cam, aspect, norm_x, norm_y)?
        };
        self.viewport_inspector.accum.last_pick_ms = pick_ms;
        self.select_viewport_object(picked);
        Ok(picked)
    }

    pub fn select_viewport_object(&mut self, object_id: Option<u64>) {
        self.viewport_inspector.selected_object_id = object_id;
        if let Some(ref engine) = self.live_viewport {
            engine.refresh_inspector_selection(&mut self.viewport_inspector);
        }
        if let Some(ref tr) = self.viewport_inspector.selected_transform {
            self.mode_status = format!("picked {} (#{})", tr.name, tr.object_id);
        }
    }

    /// Edits the selected object's translation / rotation / scale and queues an incremental
    /// TLAS refit (without rebuilding BLAS or source meshes).
    pub fn transform_selected_object(
        &mut self,
        dpos: [f32; 3],
        drot: [f32; 3],
        dscale: [f32; 3],
    ) -> Result<bool, String> {
        let Some(sel_id) = self.viewport_inspector.selected_object_id else {
            return Ok(false);
        };
        let _ = self.ensure_live_viewport()?;
        let Some(engine) = self.live_viewport.as_mut() else {
            return Ok(false);
        };
        let Some(obj) = engine.find_object_mut(sel_id) else {
            return Ok(false);
        };
        for k in 0..3 {
            obj.transform.translation[k] += dpos[k];
            obj.transform.rotation_euler[k] += drot[k];
            obj.transform.scale[k] = (obj.transform.scale[k] + dscale[k]).clamp(0.05, 20.0);
        }
        engine.refresh_inspector_selection(&mut self.viewport_inspector);
        self.viewport_inspector.mark_scene_transform_changed();
        Ok(true)
    }

    /// Edits the selected object's material properties (albedo, roughness, metallic, emission)
    /// without rebuilding geometry or BVH.
    pub fn set_selected_material_properties(
        &mut self,
        albedo: Option<[f32; 3]>,
        roughness: Option<f32>,
        metallic: Option<f32>,
        emission: Option<[f32; 3]>,
    ) -> Result<bool, String> {
        let Some(sel_id) = self.viewport_inspector.selected_object_id else {
            return Ok(false);
        };
        let _ = self.ensure_live_viewport()?;
        let Some(engine) = self.live_viewport.as_mut() else {
            return Ok(false);
        };
        let Some(mat_id) = engine
            .find_object(sel_id)
            .map(|o| o.transform.material_id as usize)
        else {
            return Ok(false);
        };
        let Some(mat) = engine.rt_scene.materials.get_mut(mat_id) else {
            return Ok(false);
        };
        if let Some(rgb) = albedo {
            mat.base_color = [
                rgb[0].clamp(0.0, 1.0),
                rgb[1].clamp(0.0, 1.0),
                rgb[2].clamp(0.0, 1.0),
            ];
        }
        if let Some(r) = roughness {
            mat.roughness = r.clamp(0.02, 1.0);
        }
        if let Some(m) = metallic {
            mat.metallic = m.clamp(0.0, 1.0);
        }
        if let Some(em) = emission {
            mat.emission = [em[0].max(0.0), em[1].max(0.0), em[2].max(0.0)];
            if let Some(base) = engine.base_emissions.get_mut(mat_id) {
                *base = mat.emission;
            }
        }
        engine.refresh_inspector_selection(&mut self.viewport_inspector);
        self.viewport_inspector.mark_material_or_lighting_changed();
        Ok(true)
    }

    pub fn set_viewport_lighting(
        &mut self,
        light_intensity: Option<f32>,
        exposure_ev: Option<f32>,
        aces_ocio: Option<bool>,
    ) {
        if let Some(int) = light_intensity {
            self.viewport_inspector.lighting.light_intensity = int.clamp(0.0, 20.0);
            self.viewport_inspector.mark_material_or_lighting_changed();
        }
        if let Some(ev) = exposure_ev {
            self.viewport_inspector.lighting.exposure_ev = ev.clamp(-8.0, 8.0);
            self.viewport_inspector.reset_accumulation();
        }
        if let Some(aces) = aces_ocio {
            self.viewport_inspector.lighting.aces_ocio_enabled = aces;
            self.viewport_inspector.reset_accumulation();
        }
    }

    pub fn step_and_render(&mut self) -> Result<u64, String> {
        let hash = self.step_and_render_frame()?;
        win32_host::request_overlay_text_capture(self.overlay_open());
        if self.confirming_close() {
            return Ok(hash);
        }
        if self.project_prompt_active() {
            return Ok(self.draw_project_prompt());
        }
        if self.overlay_open() {
            return Ok(self.draw_overlay());
        }
        Ok(hash)
    }

    /// Draws the open palette or panel over the finished frame.
    fn draw_overlay(&mut self) -> u64 {
        if self.command_palette.is_open() {
            render_command_palette(
                &mut self.framebuffer,
                &self.command_palette,
                &self.mode_status,
            );
        } else {
            self.jobs_panel.refresh_jobs(&self.bg_pool);
            // After the job rows, so a job shown as completed has its results in.
            self.drain_completions();
            let live_verb = self.live_document_verb().map(|(verb, ..)| verb);
            render_jobs_panel(
                &mut self.framebuffer,
                &self.jobs_panel,
                self.active_studio,
                live_verb,
                &self.mode_status,
            );
        }
        self.framebuffer.fnv1a_hash()
    }

    fn step_and_render_frame(&mut self) -> Result<u64, String> {
        if self.confirming_close() {
            self.frame_index += 1;
            return Ok(self.draw_close_prompt());
        }
        self.drain_completions();
        self.poll_debug_panel();
        self.poll_dev_cargo();
        self.poll_media_workspace_export();
        if self.showing_eda()
            || self.showing_mix()
            || self.showing_daw_workspace()
            || self.showing_cut()
            || self.showing_habit()
            || self.showing_material()
        {
            self.verify_invariants()?;
            self.frame_index += 1;
            return self.render_current_frame();
        }
        if self.showing_study() {
            self.verify_invariants()?;
            self.study.render(true)?;
            self.frame_index += 1;
            return self.render_current_frame();
        }
        match self
            .workspace
            .interactive
            .paint
            .sync_dcc_preview(&mut self.workspace.context.doc.db)
        {
            Err(error) => self.mode_status = format!("DCC preview stale: {error}"),
            Ok(_)
                if self.hero_mesh_active
                    && self.workspace.interactive.paint.pending_preview_upload()
                    && self
                        .workspace
                        .interactive
                        .paint
                        .preview_pixels(&self.workspace.context.doc.db)?
                        .is_some() =>
            {
                self.load_hero_mesh_to_visbuffer()?;
            }
            _ => {}
        }
        if self.corrupt_mode {
            self.workspace.context.core_copies += 1;
        }
        self.verify_invariants()?;
        if !self.paused && self.playtest.is_none() && !self.showing_fem() && !self.showing_game() {
            self.orbit_yaw += 0.04;
            if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
                self.viewport_inspector.camera.orbit_immediate(0.04, 0.0);
                self.viewport_inspector.mark_camera_moved();
            }
        }
        if self.viewport_inspector.camera.step_smooth(1.0 / 60.0)
            && self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced
        {
            self.viewport_inspector.mark_camera_moved();
        }
        if self.asset_sync.is_some()
            && self
                .frame_index
                .saturating_sub(self.last_watched_poll_frame)
                >= 15
        {
            self.last_watched_poll_frame = self.frame_index;
            let _ = self.poll_asset_watcher();
        }
        self.viewport_inspector.background_jobs = self.bg_pool.snapshot();
        if self.playtest.is_some() {
            let _ = self.step_playtest(0.0, 0.0, 1.0 / 60.0);
        }
        if self.workspace.interactive.audio.playing {
            self.workspace.interactive.audio.advance(1.0 / 60.0);
        }
        if self.workspace.interactive.media.playing {
            self.workspace.interactive.media.advance(1.0 / 60.0);
            self.sync_timeline_playhead_from_media();
        }
        if self.hero_anim_playing
            && self.hero_mesh_active
            && !self.paused
            && !self.showing_game()
            && self
                .workspace
                .interactive
                .paint
                .dcc_preview_error()
                .is_none()
        {
            // A playing Media timeline sets the phase every frame. Snapping would jitter it.
            let timeline_driven =
                self.active_studio == StudioId::Media && self.workspace.interactive.media.playing;
            self.hero_anim_phase = if timeline_driven {
                self.hero_anim_phase + HERO_ANIM_STEP
            } else {
                next_hero_phase(self.hero_anim_phase)
            };
            let paint = &self.workspace.interactive.paint;
            let preview = paint.preview_pixels(&self.workspace.context.doc.db)?;
            let dag = hero_pose_dag(paint, self.hero_anim_phase, preview);
            if let Some(ref mut vis) = self.gpu_vis {
                vis.upload_scene(&dag, Some(&self.gi_grid));
            }
            self.imported_dag = Some(dag);
            self.mark_live_scene_stale();
        }
        if self.active_studio == StudioId::ImageTexture
            && self.workspace.interactive.image_doc_active()
        {
            let _ = self.workspace.interactive.sync_image_doc_preview()?;
        }
        self.frame_index += 1;
        self.render_current_frame()
    }

    fn render_current_frame(&mut self) -> Result<u64, String> {
        let camera_view = self.compute_camera_view();
        if self.showing_material() {
            self.compose_current_frame(&camera_view);
            self.present_material();
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_habit() {
            self.compose_current_frame(&camera_view);
            if let Some(editor) = &self.habit {
                editor.present(&mut self.framebuffer, &self.mode_status);
            }
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_notebook() {
            self.compose_current_frame(&camera_view);
            if let Some(editor) = &self.notebook {
                editor.present(&mut self.framebuffer, &self.mode_status);
            }
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_sim_suite() {
            self.compose_current_frame(&camera_view);
            sim_suite_panel::present(
                &mut self.framebuffer,
                &self.workspace.interactive.sim_suite,
                &self.mode_status,
            );
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_cut() {
            self.compose_current_frame(&camera_view);
            if let Some(cut) = &self.cut_editor {
                cut.present(&mut self.framebuffer, &self.mode_status);
            }
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_media_workspace() {
            self.compose_current_frame(&camera_view);
            self.present_media_workspace();
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_mix() {
            self.compose_current_frame(&camera_view);
            if let Some(mix) = &self.mix {
                mix.present(&mut self.framebuffer, &self.mode_status);
            }
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_daw_workspace() {
            self.compose_current_frame(&camera_view);
            if let Some(daw) = &self.daw_ws {
                daw.present(&mut self.framebuffer, &self.mode_status);
            }
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_eda() {
            self.compose_current_frame(&camera_view);
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_study() {
            self.study.render(false)?;
            self.compose_current_frame(&camera_view);
            return Ok(self.framebuffer.fnv1a_hash());
        }
        let game_visible = self.showing_game();
        // A scene the path tracer cannot take must not stop the frame loop.
        let camera_view = if !game_visible
            && !self.showing_fem()
            && self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced
        {
            if let Err(message) = self.sync_live_scene() {
                if self.vis_scene_source != VisBufferSceneSource::ImportedMesh {
                    return Err(message);
                }
                self.viewport_inspector.quality_mode = ViewportQualityMode::Preview;
                self.mode_status = message;
            }
            self.compute_camera_view()
        } else {
            camera_view
        };
        self.last_cut = self.dag().select_cut(&camera_view, &self.cut_config);

        self.gpu_rgba_scratch.clear();
        if game_visible {
            self.game_preview.as_mut().expect("enabled preview").frame(
                &mut self.workspace.context.doc,
                self.material_generation,
                self.paused,
            );
        } else if !self.showing_fem()
            && self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced
        {
            if let Some(ref mut engine) = self.live_viewport {
                let (rw, rh, rgba) = engine.render_step(
                    &mut self.viewport_inspector,
                    VIEWPORT_3D_W,
                    VIEWPORT_3D_H,
                )?;
                if rw == VIEWPORT_3D_W && rh == VIEWPORT_3D_H {
                    self.gpu_rgba_scratch.extend_from_slice(rgba);
                } else {
                    upscale_rgba8_bilinear(
                        rgba,
                        rw,
                        rh,
                        VIEWPORT_3D_W,
                        VIEWPORT_3D_H,
                        &mut self.gpu_rgba_scratch,
                    );
                }
            }
        } else if !self.showing_fem()
            && self.adaptive_enabled
            && self.use_gpu_visbuffer
            && let Some(ref mut vis) = self.gpu_vis
        {
            let vis_mode = match self.adaptive_viz {
                AdaptiveVizMode::LitGi => VisDebugMode::Shaded,
                AdaptiveVizMode::ClusterIds => VisDebugMode::ClusterIds,
                AdaptiveVizMode::VoxelFarField => VisDebugMode::VoxelBricks,
                AdaptiveVizMode::GiRadiance => VisDebugMode::GiRadiance,
            };
            if self.use_gpu_two_pass {
                let two_pass_res = if let Some(ref scene) = self.active_instanced_scene {
                    vis.render_instanced_two_pass(
                        scene,
                        &camera_view,
                        &self.cut_config,
                        vis_mode,
                        VIEWPORT_3D_W,
                        VIEWPORT_3D_H,
                    )
                } else {
                    vis.render_gpu_driven_two_pass(
                        &camera_view,
                        &self.cut_config,
                        vis_mode,
                        VIEWPORT_3D_W,
                        VIEWPORT_3D_H,
                    )
                };
                match two_pass_res {
                    Ok((pixels, stats)) => {
                        self.gpu_rgba_scratch = pixels;
                        self.last_gpu_cut_stats = Some(stats);
                    }
                    Err(_) => {
                        if let Ok(pixels) = vis.render(
                            &camera_view,
                            &self.last_cut,
                            vis_mode,
                            VIEWPORT_3D_W,
                            VIEWPORT_3D_H,
                        ) {
                            self.gpu_rgba_scratch = pixels;
                        }
                    }
                }
            } else if let Ok(pixels) = vis.render(
                &camera_view,
                &self.last_cut,
                vis_mode,
                VIEWPORT_3D_W,
                VIEWPORT_3D_H,
            ) {
                self.gpu_rgba_scratch = pixels;
            }
        }

        self.compose_current_frame(&camera_view);
        // Keep debugger locals out of the offline export compositor.
        if self.active_studio == StudioId::DevSelfHost
            && let Some(panel) = &self.debug
        {
            panel.render(&mut self.framebuffer, &self.workspace.interactive.dev);
        }
        Ok(self.framebuffer.fnv1a_hash())
    }

    // Offline export can composite the current scene without advancing a game,
    // submitting GPU work, changing the live cut statistics or tracing a new sample.
    pub(crate) fn compose_current_frame(&mut self, camera_view: &CameraView) {
        let game_visible = self.showing_game();
        let preset = self
            .presets
            .iter()
            .find(|p| p.id == self.active_studio)
            .expect("preset exists")
            .clone();
        let mounted = self.workspace.mounted_modes();
        let gpu_rgba = if !self.gpu_rgba_scratch.is_empty() {
            Some(self.gpu_rgba_scratch.as_slice())
        } else {
            None
        };
        let active_dag = if self.vis_scene_source == VisBufferSceneSource::ImportedMesh
            && let Some(ref dag) = self.imported_dag
        {
            dag
        } else {
            &self.mutable_grid.dag
        };
        let state = ViewportRenderState {
            study: self.showing_study().then_some(&self.study),
            game_preview: self.game_preview.as_deref().filter(|_| game_visible),
            active_studio: self.active_studio,
            active_mode: self.workspace.active_mode,
            preset: &preset,
            asset_count: self.workspace.context.doc.db.asset_count(),
            core_copies: self.workspace.context.core_copies,
            mounted_modes: &mounted,
            last_outcome: self
                .last_outcome
                .as_ref()
                .filter(|out| out.studio == self.active_studio),
            orbit_yaw: self.orbit_yaw,
            orbit_pitch: self.orbit_pitch,
            paused: self.paused,
            frame_index: self.frame_index,
            adaptive_enabled: self.adaptive_enabled,
            adaptive_viz: self.adaptive_viz,
            use_gpu_visbuffer: self.use_gpu_visbuffer,
            gpu_backend_label: &self.gpu_backend_label,
            gpu_rgba,
            sculpt_mode: self.sculpt_mode,
            brush: self.brush,
            is_imported_mesh: self.vis_scene_source == VisBufferSceneSource::ImportedMesh,
            use_gpu_two_pass: self.use_gpu_two_pass,
            last_gpu_cut_stats: self.last_gpu_cut_stats,
            interactive: &self.workspace.interactive,
            sculpt_stamp_count: self.sculpt_stamps.len(),
            mode_status: &self.mode_status,
            active_biome_label: match self.active_biome {
                LevelBiome::Alpine => "ALPINE",
                LevelBiome::Forest => "FOREST",
                LevelBiome::Volcanic => "VOLCANIC",
            },
            timeline_view: &self.timeline_view,
            timeline_sample: self.timeline_sample,
            pen_pressure: self.pen_pressure,
            pen_active: self.pen_active,
            last_input_latency_ms: self.last_input_latency_ms,
            proc_graph_blend: self.proc_graph.blend_factor(),
            proc_graph_solid: self.proc_graph.solid_luma(),
            proc_graph_evals: self.proc_graph.eval_calls(),
            proc_graph_undo_len: self.proc_graph.undo_len(),
            proc_graph_redo_len: self.proc_graph.redo_len(),
            placement_tool_label: self.placement_tool.label(),
            placed_entity_count: self.placed_entities.len(),
            placed_entities: &self.placed_entities,
            selected_entity_id: self.selected_entity_id,
            playtest_overlay: self.playtest.as_ref().map(|pie| PlaytestOverlay {
                player_pos: pie.player_pos,
                collected: pie.collected_ids.len(),
                total_crystals: pie.total_crystals,
                active_entities: &pie.active_entities,
            }),
            sculpt_refit_count: self.sculpt_refit_count,
            last_refit_us: self.last_refit_us,
            camera_zoom: self.camera_zoom,
            camera_dist: self.camera_distance(),
            viewport_inspector: Some(&self.viewport_inspector),
            dag: active_dag,
            gi_grid: &self.gi_grid,
            cut: &self.last_cut,
            camera_view,
        };
        render_studio_frame(&mut self.framebuffer, &state);
    }
}

pub(crate) struct SunPreset {
    pub(crate) label: &'static str,
    pub(crate) dir: [f32; 3],
    pub(crate) sun_col: [f32; 3],
    pub(crate) sky_col: [f32; 3],
}

pub(crate) const SUN_PRESETS: [SunPreset; 4] = [
    SunPreset {
        label: "MORNING",
        dir: [0.45, 0.85, 0.30],
        sun_col: [2.4, 2.25, 1.95],
        sky_col: [0.45, 0.65, 0.95],
    },
    SunPreset {
        label: "NOON",
        dir: [0.10, 0.98, 0.15],
        sun_col: [2.8, 2.75, 2.65],
        sky_col: [0.55, 0.72, 1.00],
    },
    SunPreset {
        label: "GOLDEN",
        dir: [-0.78, 0.42, -0.46],
        sun_col: [2.5, 1.65, 0.95],
        sky_col: [0.40, 0.48, 0.78],
    },
    SunPreset {
        label: "SUNSET",
        dir: [0.85, 0.24, -0.47],
        sun_col: [2.2, 1.15, 0.65],
        sky_col: [0.28, 0.35, 0.68],
    },
];

pub(crate) fn build_terrain_gi_grid(dag: &ClusterDag) -> VoxelGiGrid {
    build_terrain_gi_grid_with_sun(
        dag,
        [0.45, 0.85, 0.30],
        [2.4, 2.25, 1.95],
        [0.45, 0.65, 0.95],
    )
}

pub(crate) fn build_terrain_gi_grid_with_sun(
    dag: &ClusterDag,
    sun_dir: [f32; 3],
    sun_col: [f32; 3],
    sky_col: [f32; 3],
) -> VoxelGiGrid {
    let mut gi_grid = VoxelGiGrid::new(24, 12, 24, [-52.0, -2.0, -52.0], 4.5);
    if let Some(level0) = dag.levels.first() {
        let leaf_bricks: Vec<VoxelBrickLod> = level0
            .cluster_ids
            .iter()
            .filter_map(|&cid| {
                dag.clusters[cid]
                    .voxel_brick_idx
                    .map(|bi| dag.voxels[bi].clone())
            })
            .collect();
        gi_grid.inject_bricks(&leaf_bricks);
        gi_grid.propagate_sun_sky_bounce(sun_dir, sun_col, sky_col, 2);
    }
    gi_grid
}

#[inline]
fn upscale_rgba8_bilinear(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32, out: &mut Vec<u8>) {
    out.clear();
    out.resize((dw * dh * 4) as usize, 255);
    if sw == 0 || sh == 0 || src.len() < (sw * sh * 4) as usize {
        return;
    }
    let sx_scale = sw as f32 / dw.max(1) as f32;
    let sy_scale = sh as f32 / dh.max(1) as f32;
    for y in 0..dh {
        let fy = ((y as f32 + 0.5) * sy_scale - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as u32;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = fy - y0 as f32;
        for x in 0..dw {
            let fx = ((x as f32 + 0.5) * sx_scale - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as u32;
            let x1 = (x0 + 1).min(sw - 1);
            let tx = fx - x0 as f32;

            let i00 = ((y0 * sw + x0) * 4) as usize;
            let i10 = ((y0 * sw + x1) * 4) as usize;
            let i01 = ((y1 * sw + x0) * 4) as usize;
            let i11 = ((y1 * sw + x1) * 4) as usize;
            let di = ((y * dw + x) * 4) as usize;
            for c in 0..4 {
                let a = f32::from(src[i00 + c])
                    + (f32::from(src[i10 + c]) - f32::from(src[i00 + c])) * tx;
                let b = f32::from(src[i01 + c])
                    + (f32::from(src[i11 + c]) - f32::from(src[i01 + c])) * tx;
                out[di + c] = (a + (b - a) * ty).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

pub(crate) fn compute_dag_focus(dag: &ClusterDag) -> ([f32; 3], f32) {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for c in &dag.clusters {
        for k in 0..3 {
            min[k] = min[k].min(c.sphere_center[k] - c.sphere_radius);
            max[k] = max[k].max(c.sphere_center[k] + c.sphere_radius);
        }
    }
    if !min[0].is_finite() {
        return ([0.0, 0.0, 0.0], 1.0);
    }
    let center = [
        0.5 * (min[0] + max[0]),
        0.5 * (min[1] + max[1]),
        0.5 * (min[2] + max[2]),
    ];
    let dx = max[0] - min[0];
    let dy = max[1] - min[1];
    let dz = max[2] - min[2];
    let radius = 0.5 * (dx * dx + dy * dy + dz * dz).sqrt();
    (center, radius.max(0.05))
}

fn compute_scene_focus(scene: &DagScene) -> ([f32; 3], f32) {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for inst in &scene.instances {
        for k in 0..3 {
            min[k] = min[k].min(inst.world_bounds_center[k] - inst.world_bounds_radius);
            max[k] = max[k].max(inst.world_bounds_center[k] + inst.world_bounds_radius);
        }
    }
    if !min[0].is_finite() {
        return ([0.0, 0.0, 0.0], 1.0);
    }
    let center = [
        0.5 * (min[0] + max[0]),
        0.5 * (min[1] + max[1]),
        0.5 * (min[2] + max[2]),
    ];
    let dx = max[0] - min[0];
    let dy = max[1] - min[1];
    let dz = max[2] - min[2];
    let radius = 0.5 * (dx * dx + dy * dy + dz * dz).sqrt();
    (center, radius.max(0.1))
}

pub(crate) fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub(crate) fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(crate) fn viewport_ray_dir(view: &CameraView, norm_x: f32, norm_y: f32) -> [f32; 3] {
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
    let ndc_x = norm_x * 2.0 - 1.0;
    let ndc_y = 1.0 - norm_y * 2.0;
    normalize3([
        f[0] + right[0] * (ndc_x * tan_half_h) + up[0] * (ndc_y * tan_half_v),
        f[1] + right[1] * (ndc_x * tan_half_h) + up[1] * (ndc_y * tan_half_v),
        f[2] + right[2] * (ndc_x * tan_half_h) + up[2] * (ndc_y * tan_half_v),
    ])
}

/// Frames in one hero walk cycle. Playback steps through exactly these phases, so
/// every loop after the first finds its poses in the cache.
const HERO_CYCLE_FRAMES: u32 = 45;
const HERO_ANIM_STEP: f32 = std::f32::consts::TAU / HERO_CYCLE_FRAMES as f32;

/// Holds a whole walk cycle plus some scrubbed poses (roughly 100 KB each).
const HERO_POSE_CAPACITY: usize = 64;
const _: () = assert!(HERO_POSE_CAPACITY >= HERO_CYCLE_FRAMES as usize);

/// Returns the walk-cycle phase after `phase`, snapping an off-cycle phase to the nearest frame.
fn next_hero_phase(phase: f32) -> f32 {
    let frame = (phase / HERO_ANIM_STEP)
        .round()
        .rem_euclid(HERO_CYCLE_FRAMES as f32) as u32;
    ((frame + 1) % HERO_CYCLE_FRAMES) as f32 * HERO_ANIM_STEP
}

/// Counters reported by `DesktopStudioApp::hero_pose_cache_stats`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeroPoseCacheStats {
    /// Full `ClusterDag` builds of the hero.
    pub builds: u64,
    pub hits: u64,
    pub len: usize,
    pub capacity: usize,
}

/// Paint image baked into the hero's vertex colors.
struct HeroPaint {
    width: usize,
    height: usize,
    pixels: Vec<[u8; 4]>,
}

/// Built hero DAGs for one paint image, least recently used first.
///
/// The hero mesh depends only on the phase and the paint pixels. Both are compared
/// exactly, so a hit returns the DAG a fresh build of the same inputs produced.
struct HeroPoseCache {
    /// `None` for the unpainted hero.
    paint: Option<HeroPaint>,
    poses: Vec<(u32, ClusterDag)>,
    builds: u64,
    hits: u64,
}

thread_local! {
    static HERO_POSES: RefCell<HeroPoseCache> = const {
        RefCell::new(HeroPoseCache {
            paint: None,
            poses: Vec::new(),
            builds: 0,
            hits: 0,
        })
    };
}

/// Returns the hero's `ClusterDag` at `phase`, building it only when it is not cached.
fn hero_pose_dag(
    paint: &studio_shell::interactive::TexturePaintCanvas,
    phase: f32,
    preview: Option<&[[u8; 4]]>,
) -> ClusterDag {
    let source = match preview {
        Some(pixels) => Some((64, 64, pixels)),
        None if paint.stroke_count > 0 => {
            Some((paint.width, paint.height, paint.pixels.as_slice()))
        }
        None => None,
    };
    let key = phase.to_bits();
    HERO_POSES.with_borrow_mut(|cache| {
        let cached_paint = cache
            .paint
            .as_ref()
            .map(|p| (p.width, p.height, p.pixels.as_slice()));
        if cached_paint != source {
            cache.poses.clear();
            cache.paint = source.map(|(width, height, pixels)| HeroPaint {
                width,
                height,
                pixels: pixels.to_vec(),
            });
        }
        if let Some(i) = cache.poses.iter().position(|(phase, _)| *phase == key) {
            cache.hits += 1;
            cache.poses[i..].rotate_left(1);
        } else {
            let (mesh, _) = build_dcc_hero_mesh(paint, phase, preview);
            let dag = ClusterDag::build(&mesh);
            cache.builds += 1;
            if cache.poses.len() == HERO_POSE_CAPACITY {
                cache.poses.remove(0);
            }
            cache.poses.push((key, dag));
        }
        let (_, dag) = cache.poses.last().expect("pose was just cached");
        dag.clone()
    })
}

/// Builds the articulated procedural hero mesh + UVs, sampling painted strokes onto torso & armor.
pub(crate) fn build_dcc_hero_mesh(
    paint: &studio_shell::interactive::TexturePaintCanvas,
    anim_phase: f32,
    preview: Option<&[[u8; 4]]>,
) -> (SourceMesh, Vec<[f32; 2]>) {
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut colors = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();

    let bob = (anim_phase * 2.0).sin().abs() * 0.04;
    let stride = anim_phase.sin() * 0.22;
    let arm_swing = anim_phase.sin() * 0.18;
    let use_paint = preview.is_some() || paint.stroke_count > 0;

    let mut push_part =
        |mesh: SourceMesh, offset: [f32; 3], scale: [f32; 3], tint: [f32; 3], textured: bool| {
            let base = positions.len() as u32;
            for p in mesh.positions {
                let wp = [
                    p[0] * scale[0] + offset[0],
                    p[1] * scale[1] + offset[1],
                    p[2] * scale[2] + offset[2],
                ];
                let u = ((wp[0] + 0.55) / 1.10).clamp(0.0, 1.0);
                let v = (1.0 - (wp[1] / 1.85)).clamp(0.0, 1.0);
                let col = if textured && use_paint {
                    let s = match preview {
                        Some(pixels) => {
                            studio_shell::TexturePaintCanvas::sample_pixels(pixels, 64, 64, u, v)
                        }
                        None => paint.sample_rgb_f32(u, v),
                    };
                    [
                        tint[0] * 0.25 + s[0] * 0.75,
                        tint[1] * 0.25 + s[1] * 0.75,
                        tint[2] * 0.25 + s[2] * 0.75,
                    ]
                } else {
                    tint
                };
                positions.push(wp);
                uvs.push([u, v]);
                colors.push(col);
            }
            normals.extend_from_slice(&mesh.normals);
            for &[a, b, c] in &mesh.indices {
                indices.push([base + a, base + b, base + c]);
            }
        };

    // Torso & helmet
    push_part(
        SourceMesh::icosphere(2, 0.35),
        [0.0, 0.95 + bob, 0.0],
        [1.0, 1.35, 0.72],
        [0.24, 0.56, 0.92],
        true,
    );
    push_part(
        SourceMesh::icosphere(2, 0.22),
        [0.0, 1.62 + bob, 0.0],
        [1.0, 1.0, 1.0],
        [0.88, 0.92, 0.96],
        false,
    );
    // Shoulder armor bracket
    if let Ok(bracket) = SourceMesh::parametric_solid(
        ParametricSolidKind::FilletedBracket,
        [0.78, 0.16, 0.26],
        0.03,
        4,
    ) {
        push_part(
            bracket,
            [0.0, 1.24 + bob, 0.0],
            [1.0, 1.0, 1.0],
            [0.92, 0.52, 0.18],
            true,
        );
    }
    // Articulated arms (swing opposite legs)
    if let Ok(arm) = SourceMesh::parametric_solid(
        ParametricSolidKind::ChamferedBlock,
        [0.16, 0.54, 0.16],
        0.02,
        2,
    ) {
        push_part(
            arm.clone(),
            [0.44, 0.94 + bob, -arm_swing],
            [1.0, 1.0, 1.0],
            [0.72, 0.78, 0.86],
            true,
        );
        push_part(
            arm,
            [-0.44, 0.94 + bob, arm_swing],
            [1.0, 1.0, 1.0],
            [0.72, 0.78, 0.86],
            true,
        );
    }
    // Articulated legs
    if let Ok(leg) = SourceMesh::parametric_solid(
        ParametricSolidKind::ChamferedBlock,
        [0.20, 0.72, 0.22],
        0.02,
        2,
    ) {
        push_part(
            leg.clone(),
            [0.16, 0.36 + bob * 0.5, stride],
            [1.0, 1.0, 1.0],
            [0.16, 0.20, 0.28],
            false,
        );
        push_part(
            leg,
            [-0.16, 0.36 + bob * 0.5, -stride],
            [1.0, 1.0, 1.0],
            [0.16, 0.20, 0.28],
            false,
        );
    }

    (
        SourceMesh {
            positions,
            normals,
            colors,
            indices,
            is_foliage: false,
        },
        uvs,
    )
}
