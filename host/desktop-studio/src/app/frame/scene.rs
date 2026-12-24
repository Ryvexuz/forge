//! Live scene synchronization and picking for the interactive viewport.
use super::{
    DesktopStudioApp, LiveViewportEngine, VIEWPORT_3D_H, VIEWPORT_3D_W, VisBufferSceneSource,
};
use crate::live_viewport::user_scene::{UserScene, frame_camera, reframe_after_reset};

impl DesktopStudioApp {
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

    pub(super) fn mark_live_scene_stale(&mut self) {
        if let Some(engine) = &mut self.live_viewport {
            engine.mark_user_scene_stale();
        }
    }

    /// Makes the path tracer show the project's visible mesh, hero, model or instanced
    /// scene, or the built-in showcase when the project has none. A changed scene
    /// restarts accumulation. An unchanged one costs nothing.
    pub(super) fn sync_live_scene(&mut self) -> Result<(), String> {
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
            // The hero survives a pose or paint refresh. An instanced scene
            // has stable source IDs. A standalone replacement has neither.
            let had_project_scene = engine.user_scene_label().is_some();
            let same_kind = engine.can_refresh_user_scene(label);
            let same_hero = self.hero_mesh_active && same_kind;
            let keep_edits = same_hero || (same_kind && self.active_instanced_scene.is_some());
            let focus = scene.focus();
            let selected = inspector.selected_object_id;
            let remapped = engine.show_user_scene_with_selection(scene, keep_edits, selected)?;
            if had_project_scene {
                inspector.selected_object_id = if selected.is_none() && !same_kind {
                    engine.default_object_id()
                } else {
                    remapped
                };
            }
            if same_hero {
                reframe_after_reset(&mut inspector.camera, focus);
            } else {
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

    /// Resolve the edit target before touching either its transform or its
    /// material. A default selected when switching to or from the showcase
    /// is a different subject and must not receive this edit.
    pub(super) fn sync_edit_target(&mut self) -> Result<Option<u64>, String> {
        if self.viewport_inspector.selected_object_id.is_none() {
            return Ok(None);
        }
        let was_project = self
            .live_viewport
            .as_ref()
            .and_then(LiveViewportEngine::user_scene_label)
            .is_some();
        self.sync_live_scene()?;
        let is_project = self
            .live_viewport
            .as_ref()
            .and_then(LiveViewportEngine::user_scene_label)
            .is_some();
        if was_project != is_project {
            return Ok(None);
        }
        Ok(self.viewport_inspector.selected_object_id)
    }

    /// Click ray-picks an object in the interactive 3D viewport via `RayQueryService::batch_closest_hit`.
    pub fn pick_viewport_object_at_norm(
        &mut self,
        norm_x: f32,
        norm_y: f32,
    ) -> Result<Option<u64>, String> {
        self.sync_live_scene()?;
        let engine = self.live_viewport.as_mut().expect("scene synchronized");
        engine.sync_pending_transforms(&mut self.viewport_inspector)?;
        let aspect = (VIEWPORT_3D_W.max(1) as f32) / (VIEWPORT_3D_H.max(1) as f32);
        let (picked, pick_ms) =
            engine.pick_object_at_norm(&self.viewport_inspector.camera, aspect, norm_x, norm_y)?;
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
}
