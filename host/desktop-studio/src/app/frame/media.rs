//! Fixed-step clocks and paint, hero and image previews.
//! Their order relative to asset polling and rendering lives in the frame loop.
use super::{
    DesktopStudioApp, HERO_ANIM_STEP, StudioId, ViewportQualityMode, hero_pose_dag, next_hero_phase,
};

impl DesktopStudioApp {
    pub(super) fn sync_frame_paint(&mut self) -> Result<(), String> {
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
        Ok(())
    }

    pub(super) fn step_frame_camera(&mut self) {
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
    }

    pub(super) fn step_frame_playback(&mut self, interactive: bool) {
        if self.playtest.is_some() {
            let _ = self.step_playtest(0.0, 0.0, 1.0 / 60.0);
        }
        if self.workspace.interactive.audio.playing {
            self.workspace.interactive.audio.advance(1.0 / 60.0);
        }
        // Interactive Media already followed the window or audio clock, even
        // if another viewport needed to stop its device before rendering.
        if !interactive && self.workspace.interactive.media.playing {
            self.workspace.interactive.media.advance(1.0 / 60.0);
            self.sync_timeline_playhead_from_media();
        }
    }

    pub(super) fn update_frame_previews(&mut self) -> Result<(), String> {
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
        Ok(())
    }
}
