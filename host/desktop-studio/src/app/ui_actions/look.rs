//! Viewport quality, lighting and material actions.

use super::*;

impl DesktopStudioApp {
    pub(super) fn viewport_action(&mut self, action: ViewportAction) -> Result<(), String> {
        match action {
            ViewportAction::TogglePathTrace => {
                self.set_path_tracing(!self.viewport_inspector.quality_mode.is_path_traced())
            }
            ViewportAction::ClearEnvironment => self.clear_viewport_environment(),
            ViewportAction::Material(source) => self.set_viewport_material(source),
        }
    }

    /// Path traces the project's mesh, hero or model, or the built-in showcase
    /// without one. Turning it on again picks up a changed scene.
    pub(crate) fn set_path_tracing(&mut self, on: bool) -> Result<(), String> {
        self.set_viewport_quality_mode(if on {
            ViewportQualityMode::PathTraced
        } else {
            ViewportQualityMode::Preview
        })
    }

    /// Lights the path traced viewport with the panorama at `path`. A file that
    /// cannot be used keeps the lighting as it is.
    pub(crate) fn load_viewport_environment(&mut self, path: &Path) -> Result<(), String> {
        let captured = CapturedEnvironment::from_exr_file(path)?;
        let loaded = format!(
            "EXR light {}x{} {}",
            captured.width, captured.height, captured.label
        );
        self.ensure_live_viewport()?.set_captured_env(captured)?;
        self.viewport_inspector.mark_material_or_lighting_changed();
        self.mode_status = if self.viewport_inspector.quality_mode.is_path_traced() {
            loaded
        } else {
            format!("{loaded}. Path trace (T) to see it")
        };
        Ok(())
    }

    pub(crate) fn clear_viewport_environment(&mut self) -> Result<(), String> {
        let cleared = match &mut self.live_viewport {
            Some(engine) => engine.clear_captured_env()?,
            None => false,
        };
        if cleared {
            self.viewport_inspector.mark_material_or_lighting_changed();
        }
        self.mode_status = if cleared {
            "Default studio lighting"
        } else {
            "No EXR light is loaded"
        }
        .into();
        Ok(())
    }

    /// Path traces every object of the project's scene with one material.
    pub(crate) fn set_viewport_material(&mut self, source: ViewportMaterial) -> Result<(), String> {
        if self.vis_scene_source != VisBufferSceneSource::ImportedMesh {
            return Err("Import a mesh or show the hero or model first".into());
        }
        let (material, name) = match source {
            ViewportMaterial::Default => (None, "default".to_string()),
            ViewportMaterial::Image => {
                let doc = self
                    .workspace
                    .interactive
                    .image_doc
                    .as_ref()
                    .ok_or("Open a layered image in the Image studio first")?;
                (
                    Some(UserMaterial::from_image_document(doc)?),
                    "image layers".to_string(),
                )
            }
            ViewportMaterial::Lookdev => {
                let stage = self.workspace.interactive.dcc.ensure_session()?;
                let geometry = stage.active_lookdev_geometry().map_err(|e| e.to_string())?;
                let subject = LookdevMeshInput::from_stage_geometry(&geometry);
                // One material covers the scene, so take the largest part's.
                let part = subject
                    .submeshes
                    .iter()
                    .max_by_key(|part| part.indices.len())
                    .ok_or("The DCC stage has no mesh")?;
                (
                    Some(UserMaterial::from_lookdev_material(&part.material)?),
                    format!(
                        "lookdev for entire scene from largest submesh '{}' ({})",
                        part.name, part.material.name
                    ),
                )
            }
        };
        // Also brings a changed scene up to date, so the material lands on it.
        self.set_path_tracing(true)?;
        let engine = self
            .live_viewport
            .as_mut()
            .expect("path tracing enabled above");
        match material {
            Some(material) => engine.set_user_material(None, material)?,
            None => {
                engine.clear_user_material(None)?;
            }
        }
        engine.refresh_inspector_selection(&mut self.viewport_inspector);
        self.viewport_inspector.mark_material_or_lighting_changed();
        self.mode_status = format!("Viewport material: {name}");
        Ok(())
    }

    /// What `query viewport` answers.
    pub(crate) fn viewport_report(&self) -> String {
        let engine = self.live_viewport.as_ref();
        // Preview may still cache the last traced scene after a replacement
        // or terrain restore. Lighting belongs to the viewport independently.
        let current = engine.filter(|engine| {
            self.vis_scene_source == VisBufferSceneSource::ImportedMesh
                && !engine.needs_user_scene()
        });
        let material = current.is_some_and(LiveViewportEngine::has_user_material);
        format!(
            "path_traced={};scene={};environment={};material={}",
            self.viewport_inspector.quality_mode.is_path_traced(),
            current
                .and_then(LiveViewportEngine::user_scene_label)
                .unwrap_or("none"),
            engine
                .and_then(LiveViewportEngine::captured_env)
                .map_or("default", |env| env.label.as_str()),
            if material { "project" } else { "default" }
        )
    }
}
