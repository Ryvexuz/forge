//! Draws the menus and displays of a game over its finished picture.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use game_ui::Source;
use gpu::flat::{FlatClip, FlatFrame, FlatQuad, FlatRenderer, FlatSource, Letters};
use gpu::scene::Picture;
use gpu::{GpuContext, GpuError, wgpu};

use super::game::Game;
use super::project::LoadedLevel;

/// What the graphics card has of the interface. One for each target format.
#[derive(Default)]
pub struct Overlay {
    flat: Option<FlatRenderer>,
    /// Textures of the level by name, `None` for those that cannot be shown.
    pictures: BTreeMap<String, Option<u32>>,
    level: Option<Rc<LoadedLevel>>,
    notes: Vec<String>,
}

impl Overlay {
    /// Draws over `target`, which has `size` pixels.
    pub fn draw(
        &mut self,
        game: &Game,
        ctx: &Arc<GpuContext>,
        format: wgpu::TextureFormat,
        target: &wgpu::TextureView,
        size: (u32, u32),
    ) -> Result<(), GpuError> {
        let world = game.world();
        let (paint, atlas) = world.screen().paint();
        if paint.quads.is_empty() {
            return Ok(());
        }
        let flat = (self.flat).get_or_insert_with(|| FlatRenderer::new(ctx.clone(), format));
        if !(self.level.as_ref()).is_some_and(|level| Rc::ptr_eq(level, &world.level)) {
            for picture in std::mem::take(&mut self.pictures).into_values().flatten() {
                flat.remove_picture(picture);
            }
            self.level = Some(world.level.clone());
        }
        let pictures = paint.images.iter().map(|name| {
            if let Some(known) = self.pictures.get(name) {
                return *known;
            }
            let file = world.level.textures.get(name);
            let added = file.ok_or_else(|| "it is not loaded".to_owned());
            let added = added
                .and_then(|file| Picture::from_file(file))
                .and_then(|picture| {
                    let added = flat.add_picture(picture.width, picture.height, &picture.rgba);
                    added.map_err(|e| e.to_string())
                });
            let added =
                added.map_err(|error| self.notes.push(format!("texture `{name}`: {error}")));
            self.pictures.insert(name.clone(), added.ok());
            added.ok()
        });
        let pictures: Vec<Option<u32>> = pictures.collect();
        let quads = paint.quads.iter().filter_map(|quad| {
            let source = match quad.source {
                Source::Plain => FlatSource::Plain,
                Source::Letters => FlatSource::Letters,
                Source::Image(at) => FlatSource::Picture((*pictures.get(at)?)?),
            };
            Some(FlatQuad {
                place: quad.place.0,
                rect: quad.rect,
                source,
                part: quad.part,
                radius: quad.radius,
                colors: quad.colors,
                along: quad.along,
                border: quad.border,
                border_color: quad.border_color,
                blur: quad.blur,
                clip: quad.clip,
            })
        });
        let clips = paint.clips.iter().map(|clip| FlatClip {
            back: clip.back.0,
            rect: clip.rect,
            radius: clip.radius,
        });
        let frame = FlatFrame {
            quads: &quads.collect::<Vec<_>>(),
            clips: &clips.collect::<Vec<_>>(),
            letters: Some(Letters {
                side: atlas.side(),
                pixels: atlas.pixels(),
                revision: atlas.revision(),
            }),
        };
        flat.render(&frame, target, size)
    }

    /// Pictures that could not be shown.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// Starts over, for a new graphics device.
    pub fn forget(&mut self) {
        *self = Self::default();
    }
}
