use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind};
use live_link::export_glb_textured_bytes;
use mediaio::export_rgba_png_bytes;

use crate::DesktopStudioApp;
use crate::app::frame::build_dcc_hero_mesh;
use crate::modes_ui::resolve_scratch_file;
use crate::path_requests::{check_parent_folder, check_writable_target, write_bytes_atomic};
use crate::studio_shell::{TexturePaintCanvas, interactive::EXPORTED_PNG};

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
        let (mut paint, mut db) = self.prepare_art_export(out_path, create_missing_parents)?;
        let png = paint.export_png_and_publish(&mut db)?;
        write_bytes_atomic(out_path, &png, create_missing_parents, allow_overwrite)?;
        self.workspace.interactive.paint = paint;
        self.workspace.context.doc.db = db;
        self.activate_paint_tools();
        let byte_len = png.len();
        self.workspace.context.selected_uri =
            Some("textures://hero/painted_albedo.png".to_string());
        self.mode_status = format!("PNG exported {EXPORTED_PNG} ({byte_len}B)");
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
        let (mut paint, mut db) = self.prepare_art_export(out_path, create_missing_parents)?;
        let mut meta = paint.export_binding(&mut db)?;
        let (mesh, uvs) = build_dcc_hero_mesh(&paint, self.hero_anim_phase, None);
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
        meta.insert("format".into(), "glb_2_0_textured".into());
        meta.insert("tris".into(), tri_count.to_string());
        let id = db.upsert("dcc://hero/character_rig.glb", AssetKind::Mesh, glb, meta);
        let output = db.get(id).expect("just staged hero GLB");
        write_bytes_atomic(
            out_path,
            output.payload.as_slice(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.workspace.interactive.paint = paint;
        self.workspace.context.doc.db = db;
        Ok(len)
    }

    /// Finish real edits in the document, even if the export later fails.
    /// Preparing an export can also create a missing default source, attach
    /// a preview observer and update the last PNG length. Keep those changes
    /// together on private copies until the file is installed.
    fn prepare_art_export(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
    ) -> Result<(TexturePaintCanvas, AssetDb), String> {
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
        Ok((
            self.workspace.interactive.paint.clone(),
            self.workspace.context.doc.db.clone(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_competitor_after_a_vacant_prompt_check_keeps_the_file_and_blocks_adoption() {
        let dir = crate::scratch::create_dir(std::env::temp_dir(), "art-competitor");
        for png in [true, false] {
            let mut app = DesktopStudioApp::new_cpu_preview();
            let count = app.workspace.context.doc.db.asset_count();
            let observer = app.workspace.context.doc.db.subscribe("art", None);
            let path = dir.join(if png { "paint.png" } else { "hero.glb" });
            // The outer prompt checked an absent target. A regular file now
            // passes the writable check but blocks the final no-clobber link.
            assert!(!path.exists());
            std::fs::write(&path, b"another writer").unwrap();
            let error = if png {
                app.export_image_png_to_path_with_options(&path, false, false)
                    .unwrap_err()
            } else {
                app.export_dcc_hero_glb_with_options(&path, false, false)
                    .unwrap_err()
            };
            assert!(error.contains("refusing to overwrite"), "{error}");
            assert_eq!(std::fs::read(&path).unwrap(), b"another writer");
            assert_eq!(app.workspace.context.doc.db.asset_count(), count);
            assert!(
                app.workspace
                    .context
                    .doc
                    .db
                    .drain_events(observer)
                    .is_empty()
            );
            assert_eq!(app.workspace.interactive.paint.last_png_bytes, 0);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
