//! A flat picture inside an editor: a menu or display of a game.

use std::collections::BTreeMap;
use std::sync::Arc;

use game_runtime::world::draw_paint;
use game_ui::{Atlas, Paint};
use gpu::flat::FlatRenderer;
use gpu::scene;
use studio_ui::TextureId;
use studio_ui::gpu_output::GpuOutput;
use studio_ui::picture::Picture;

/// Everything on it. The first box has to cover all of it.
#[derive(Clone, Copy)]
pub struct Sheet<'a> {
    pub paint: &'a Paint,
    pub atlas: &'a Atlas,
    /// By the names in [`Paint::images`]. Those that are missing are left out.
    pub pictures: &'a BTreeMap<String, Arc<scene::Picture>>,
    pub size: [u32; 2],
    /// Counts everything that the picture depends on.
    pub changes: u64,
}

pub struct SheetStage {
    flat: FlatRenderer,
    target: Picture,
    pictures: BTreeMap<String, (Arc<scene::Picture>, u32)>,
    current: bool,
    drawn: Option<(u64, [u32; 2])>,
}

impl SheetStage {
    /// Uses the device of the interface.
    pub fn new(output: &GpuOutput) -> Self {
        Self {
            flat: FlatRenderer::new(output.context().clone(), output.format()),
            target: Picture::default(),
            pictures: BTreeMap::new(),
            current: false,
            drawn: None,
        }
    }

    /// The picture for the editor.
    pub fn picture(&self) -> Option<TextureId> {
        self.target.id().filter(|_| self.current)
    }

    /// Bring the picture up to date, after the editor was shown. After an error
    /// make another stage.
    pub fn draw(&mut self, output: &mut GpuOutput, sheet: &Sheet<'_>) -> Result<(), String> {
        self.current = false;
        let now = (sheet.changes, sheet.size);
        if self.drawn != Some(now) {
            let flat = &mut self.flat;
            self.pictures.retain(|name, (shown, id)| {
                let same = (sheet.pictures.get(name)).is_some_and(|new| Arc::ptr_eq(new, shown));
                if !same {
                    flat.remove_picture(*id);
                }
                same
            });
            for (name, picture) in sheet.pictures {
                if !self.pictures.contains_key(name) {
                    let id = flat.add_picture(picture.width, picture.height, &picture.rgba);
                    let id = id.map_err(|e| format!("{name}: {e}"))?;
                    self.pictures.insert(name.clone(), (picture.clone(), id));
                }
            }
            let images = sheet.paint.images.iter();
            let images: Vec<_> = images
                .map(|name| self.pictures.get(name).map(|(_, id)| *id))
                .collect();
            let target = self.target.view(output, sheet.size, "Screen");
            let painted = (sheet.paint, sheet.atlas);
            let size = sheet.size.into();
            draw_paint(&mut self.flat, painted, &images, target, size)
                .map_err(|e| e.to_string())?;
            self.drawn = Some(now);
        }
        self.current = true;
        Ok(())
    }

    /// The next picture is of something else.
    pub fn forget(&mut self) {
        self.current = false;
        self.drawn = None;
    }

    /// Let go of the picture. Call this before the stage is dropped, unless
    /// the output goes, too.
    pub fn close(&mut self, output: &mut GpuOutput) {
        self.target.close(output);
        self.forget();
    }
}
