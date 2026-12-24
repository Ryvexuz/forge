//! Paint and layered image actions.

use super::*;

impl DesktopStudioApp {
    fn paint_image_doc_dab(&mut self, u: f32, v: f32, start_stroke: bool) -> Result<(), String> {
        let active_pen = self.pointer.active_pen();
        let brush_color = if self.workspace.interactive.paint.eraser {
            [216, 198, 174, 255]
        } else {
            self.workspace.interactive.paint.brush_color
        };
        let brush_radius = self.workspace.interactive.paint.brush_radius;
        let stabilize = self.workspace.interactive.image_stabilize;
        let layer_idx = self.workspace.interactive.active_image_layer_index();
        let canvas = self.mode_ui_frame().rect(modes_ui::IMG_CANVAS_RECT);
        let Some(doc) = self.workspace.interactive.image_doc.as_mut() else {
            return Ok(());
        };
        let doc_w = doc.width();
        let doc_h = doc.height();
        let dab = active_pen
            .and_then(|pen| pen_input::pen_sample_to_stylus_dab_auto(pen, canvas, doc_w, doc_h))
            .unwrap_or_else(|| {
                let cx = f64::from(u.clamp(0.0, 1.0)) * f64::from(doc_w.saturating_sub(1));
                let cy = f64::from(v.clamp(0.0, 1.0)) * f64::from(doc_h.saturating_sub(1));
                let pressure = if self.pen_pressure.is_finite() {
                    self.pen_pressure.clamp(0.05, 1.0)
                } else {
                    1.0
                };
                raster::paint::StylusDab::new([cx, cy], pressure, 0.0, 0.0, 0.0)
            });
        let min_dim = f64::from(doc_w.min(doc_h));
        let size_scale =
            (f64::from(brush_radius.max(0.5)) / 4.0) * (min_dim / 256.0).clamp(0.15, 2.0) * 0.45;
        let options = raster::paint::BrushOptions {
            size_scale,
            hardness: 0.75,
            opacity_scale: 0.95,
            stabilize,
        };
        if start_stroke {
            if doc.has_active_stroke() {
                let _ = doc.finish_interactive_stroke();
            }
            doc.begin_interactive_stroke(layer_idx, brush_color, options)
                .map_err(|e| e.to_string())?;
        } else if !doc.has_active_stroke() {
            doc.begin_interactive_stroke(layer_idx, brush_color, options)
                .map_err(|e| e.to_string())?;
        }
        let change = doc.push_interactive_dab(dab).map_err(|e| e.to_string())?;
        self.mode_status = format!(
            "layer #{layer_idx} {} ({} tiles)",
            if start_stroke { "stroke" } else { "dab" },
            change.tiles.len()
        );
        Ok(())
    }

    pub(super) fn ui_image_paint_start(&mut self, u: f32, v: f32) -> Result<(), String> {
        self.activate_paint_tools();
        if self.workspace.interactive.image_doc_active() {
            self.paint_image_doc_dab(u, v, true)?;
        } else {
            self.workspace.interactive.paint.begin_stroke();
            self.workspace
                .interactive
                .paint
                .paint_dab_with_pressure(u, v, self.pen_pressure);
            self.workspace.interactive.paint.mark_pending_commit();
            self.workspace.context.selected_uri =
                Some("textures://hero/painted_albedo.png".to_string());
            self.refresh_active_hero();
            self.mode_status = format!(
                "paint stroke #{} (pending)",
                self.workspace.interactive.paint.stroke_count
            );
        }
        Ok(())
    }

    pub(super) fn ui_image_paint_drag(&mut self, u: f32, v: f32) -> Result<(), String> {
        self.activate_paint_tools();
        if self.workspace.interactive.image_doc_active() {
            self.paint_image_doc_dab(u, v, false)?;
        } else {
            self.workspace
                .interactive
                .paint
                .paint_dab_with_pressure(u, v, self.pen_pressure);
            self.workspace.interactive.paint.mark_pending_commit();
            self.refresh_active_hero();
            self.mode_status = format!(
                "paint dab #{} (pending)",
                self.workspace.interactive.paint.stroke_count
            );
        }
        Ok(())
    }

    pub(super) fn ui_image_cycle_color(&mut self) {
        self.workspace.interactive.paint.cycle_color();
        self.mode_status = "cycled paint color".to_string();
    }

    pub(super) fn ui_image_undo(&mut self) -> Result<(), String> {
        if let Some(doc) = self.workspace.interactive.image_doc.as_mut() {
            if doc.has_active_stroke() {
                let _ = doc.finish_interactive_stroke();
            }
            if doc.undo().is_some() {
                self.mode_status = format!(
                    "image layer undo (undo={} redo={})",
                    doc.undo_len(),
                    doc.redo_len()
                );
            }
        } else if self.workspace.interactive.paint.undo() {
            let ver = self
                .workspace
                .interactive
                .paint
                .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
            self.refresh_active_hero();
            self.mode_status = format!("paint undo -> v{ver}");
        }
        Ok(())
    }

    pub(super) fn ui_image_redo(&mut self) -> Result<(), String> {
        if let Some(doc) = self.workspace.interactive.image_doc.as_mut() {
            if doc.has_active_stroke() {
                let _ = doc.finish_interactive_stroke();
            }
            if doc.redo().is_some() {
                self.mode_status = format!(
                    "image layer redo (undo={} redo={})",
                    doc.undo_len(),
                    doc.redo_len()
                );
            }
        } else if self.workspace.interactive.paint.redo() {
            let ver = self
                .workspace
                .interactive
                .paint
                .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
            self.refresh_active_hero();
            self.mode_status = format!("paint redo -> v{ver}");
        }
        Ok(())
    }

    pub(super) fn ui_image_adjust_radius(&mut self, delta: f32) {
        self.workspace.interactive.paint.adjust_radius(delta);
        self.mode_status = format!(
            "brush radius {:.0}px",
            self.workspace.interactive.paint.brush_radius
        );
    }

    pub(super) fn ui_image_toggle_eraser(&mut self) {
        self.workspace.interactive.paint.toggle_eraser();
        self.mode_status = if self.workspace.interactive.paint.eraser {
            "eraser active".to_string()
        } else {
            "brush active".to_string()
        };
    }

    pub(super) fn ui_image_commit_asset_db(&mut self) -> Result<(), String> {
        if self.workspace.interactive.image_doc_active() {
            self.workspace
                .interactive
                .sync_image_doc_to_habit_canvas()?;
        }
        let ver = self
            .workspace
            .interactive
            .paint
            .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
        self.workspace.context.selected_uri =
            Some("textures://hero/painted_albedo.png".to_string());
        self.mode_status = format!("committed AssetDb v{ver}");
        Ok(())
    }

    pub(super) fn ui_image_export_png(&mut self) -> Result<(), String> {
        if self.workspace.interactive.image_doc_active() {
            self.workspace
                .interactive
                .paint
                .check_source(&self.workspace.context.doc.db)?;
            let synced = self
                .workspace
                .interactive
                .sync_image_doc_to_habit_canvas_returning_changed()?;
            if synced {
                let _ = self
                    .workspace
                    .interactive
                    .paint
                    .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                self.refresh_active_hero();
            }
        }
        let _ = self.export_image_png_to_scratch()?;
        Ok(())
    }

    pub(super) fn ui_image_toggle_game_preview(&mut self) {
        let enabled = !self.game_preview().is_some_and(|p| p.enabled());
        self.select_view(if enabled {
            StudioMode::Engine
        } else {
            StudioMode::Paint
        });
        self.mode_status = if enabled {
            if self.playtest.is_some() {
                "End playtest to view the runner"
            } else {
                "Game view on"
            }
        } else {
            "Game view off"
        }
        .into();
    }

    pub(super) fn ui_image_apply_to_hero3d(&mut self) -> Result<(), String> {
        if self.workspace.interactive.image_doc_active() {
            self.workspace
                .interactive
                .sync_image_doc_to_habit_canvas()?;
            let _ = self
                .workspace
                .interactive
                .paint
                .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
        }
        self.select_view(StudioMode::Paint);
        let _ = self.load_hero_mesh_to_visbuffer()?;
        Ok(())
    }

    pub(super) fn ui_image_toggle_layer_mode(&mut self) -> Result<(), String> {
        if self.workspace.interactive.image_doc_active() {
            let synced = self
                .workspace
                .interactive
                .disable_image_doc_returning_synced()?;
            if synced {
                let ver = self
                    .workspace
                    .interactive
                    .paint
                    .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                self.workspace.context.selected_uri =
                    Some("textures://hero/painted_albedo.png".to_string());
                self.refresh_active_hero();
                self.mode_status = format!("64x64 Habit canvas mode (synced v{ver})");
            } else {
                self.mode_status = "64x64 Habit canvas mode".to_string();
            }
        } else {
            let dim = studio_shell::DEFAULT_IMAGE_DOC_DIM;
            self.workspace.interactive.ensure_image_doc(dim, dim)?;
            self.workspace.interactive.sync_image_doc_preview()?;
            self.mode_status = format!("multi-layer {dim}x{dim} active");
        }
        Ok(())
    }

    pub(super) fn ui_image_layer_add(&mut self) -> Result<(), String> {
        let idx = self.workspace.interactive.add_image_layer(
            None,
            raster::layer::BlendMode::Normal,
            1.0,
        )?;
        let name = self
            .workspace
            .interactive
            .image_doc
            .as_ref()
            .and_then(|d| d.layer(idx))
            .map_or("Layer", |l| l.name.as_str())
            .to_string();
        self.mode_status = format!("added layer #{idx} ({name})");
        Ok(())
    }

    pub(super) fn ui_image_layer_prev(&mut self) -> Result<(), String> {
        if self.workspace.interactive.image_doc_active() {
            let idx = self.workspace.interactive.cycle_image_layer(-1)?;
            self.mode_status = format!("active layer #{idx}");
        }
        Ok(())
    }

    pub(super) fn ui_image_layer_next(&mut self) -> Result<(), String> {
        if self.workspace.interactive.image_doc_active() {
            let idx = self.workspace.interactive.cycle_image_layer(1)?;
            self.mode_status = format!("active layer #{idx}");
        }
        Ok(())
    }

    pub(super) fn ui_image_layer_select(&mut self, index: usize) -> Result<(), String> {
        let idx = self.workspace.interactive.select_image_layer(index)?;
        self.mode_status = format!("active layer #{idx}");
        Ok(())
    }

    pub(super) fn ui_image_layer_toggle_visible(&mut self) -> Result<(), String> {
        if self.workspace.interactive.image_doc_active() {
            let visible = self
                .workspace
                .interactive
                .toggle_active_image_layer_visibility()?;
            let idx = self.workspace.interactive.active_image_layer_index();
            self.mode_status = format!(
                "layer #{idx} {}",
                if visible { "visible" } else { "hidden" }
            );
        }
        Ok(())
    }

    pub(super) fn ui_image_cycle_pbr_channel(&mut self) {
        let ch = self.workspace.interactive.cycle_image_preview_channel();
        self.mode_status = format!("preview channel: {}", ch.label());
    }

    pub(super) fn ui_image_set_pbr_channel(
        &mut self,
        channel: crate::studio_shell::ImagePreviewChannel,
    ) {
        self.workspace
            .interactive
            .set_image_preview_channel(channel);
        self.mode_status = format!("preview channel: {}", channel.label());
    }

    pub(super) fn ui_image_sync_to_habit(&mut self) -> Result<(), String> {
        if self.workspace.interactive.image_doc_active() {
            self.workspace
                .interactive
                .sync_image_doc_to_habit_canvas()?;
            let ver = self
                .workspace
                .interactive
                .paint
                .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
            self.refresh_active_hero();
            self.mode_status = format!("synced multi-layer -> Habit v{ver}");
        }
        Ok(())
    }
}
