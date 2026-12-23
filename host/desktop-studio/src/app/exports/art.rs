use std::path::{Path, PathBuf};

use live_link::export_glb_textured_bytes;
use mediaio::export_rgba_png_bytes;

use crate::app::frame::build_dcc_hero_mesh;
use crate::modes_ui::resolve_scratch_file;
use crate::path_requests::{check_parent_folder, check_writable_target, write_bytes_atomic};
use crate::{DesktopStudioApp, studio_shell};

impl DesktopStudioApp {
    /// Exports the active ImageTexture paint canvas as a standalone PNG to a chosen path and `AssetDb`.
    pub fn export_image_png_to_path(
        &mut self,
        out_path: &Path,
    ) -> Result<(PathBuf, usize), String> {
        self.export_image_png_to_path_with_options(out_path, true, true)
    }

    pub(crate) fn export_image_png_to_path_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(PathBuf, usize), String> {
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        self.flush_pending_paint()?;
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
        self.activate_paint_tools();
        let png = self
            .workspace
            .interactive
            .paint
            .export_png_and_publish(&mut self.workspace.context.doc.db)?;
        write_bytes_atomic(out_path, &png, create_missing_parents, allow_overwrite)?;
        let byte_len = png.len();
        self.workspace.context.selected_uri =
            Some("textures://hero/painted_albedo.png".to_string());
        self.mode_status = format!(
            "PNG exported {} ({byte_len}B)",
            studio_shell::interactive::EXPORTED_PNG
        );
        Ok((out_path.to_path_buf(), byte_len))
    }

    /// Exports the active ImageTexture paint canvas as a standalone PNG inside scratch and `AssetDb`.
    pub fn export_image_png_to_scratch(&mut self) -> Result<(PathBuf, usize), String> {
        let out_path = resolve_scratch_file("hero_albedo.png");
        self.export_image_png_to_path(&out_path)
    }

    /// Exports a procedural stylized hero character rig assembly as binary glTF 2.0 (`.glb`),
    /// embedding the live painted `TexturePaintCanvas` albedo PNG texture.
    pub fn export_dcc_hero_glb(&mut self, out_path: &Path) -> Result<usize, String> {
        self.export_dcc_hero_glb_with_options(out_path, true, true)
    }

    pub(crate) fn export_dcc_hero_glb_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<usize, String> {
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        self.flush_pending_paint()?;
        let paint = &mut self.workspace.interactive.paint;
        let mut meta = paint.export_binding(&mut self.workspace.context.doc.db)?;
        let (mesh, uvs) = build_dcc_hero_mesh(paint, self.hero_anim_phase, None);
        let png = export_rgba_png_bytes(
            paint.width as u32,
            paint.height as u32,
            paint.pixels.as_flattened(),
        )?;
        let tri_count = mesh.indices.len();
        let glb = export_glb_textured_bytes(
            "hero_character",
            &mesh.positions,
            &mesh.normals,
            &mesh.colors,
            &uvs,
            &mesh.indices,
            Some(&png),
        )?;
        let len = glb.len();
        write_bytes_atomic(out_path, &glb, create_missing_parents, allow_overwrite)?;
        meta.insert("format".into(), "glb_2_0_textured".into());
        meta.insert("tris".into(), tri_count.to_string());
        self.workspace.context.doc.db.upsert(
            "dcc://hero/character_rig.glb",
            asset_db::AssetKind::Mesh,
            glb,
            meta,
        );
        Ok(len)
    }
}
