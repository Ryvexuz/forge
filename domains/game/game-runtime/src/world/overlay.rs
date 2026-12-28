//! Draws the menus and displays of a game over its finished picture.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use game_ui::{Atlas, Paint, Source};
use gpu::flat::{FlatClip, FlatFrame, FlatQuad, FlatRenderer, FlatSource, Letters};
use gpu::scene::Picture;
use gpu::{GpuContext, GpuError, wgpu};

use super::crew::Task;
use super::game::Game;
use super::project::LoadedLevel;

/// What the graphics card has of the interface. One for each target format.
#[derive(Default)]
pub struct Overlay {
    flat: Option<FlatRenderer>,
    /// Textures of the level by name.
    pictures: BTreeMap<String, Shown>,
    level: Option<Rc<LoadedLevel>>,
    notes: Vec<String>,
}

/// A texture of the level.
enum Shown {
    /// In a level with parts, files are read when they are needed, beside the game.
    Loading(Task<Result<Picture, String>>),
    Ready(u32),
    Failed,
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
            for picture in std::mem::take(&mut self.pictures).into_values() {
                if let Shown::Ready(picture) = picture {
                    flat.remove_picture(picture);
                }
            }
            self.level = Some(world.level.clone());
        }
        let pictures = paint.images.iter().map(|name| {
            let read = match self.pictures.get(name) {
                Some(Shown::Ready(known)) => return Some(*known),
                Some(Shown::Failed) => return None,
                Some(Shown::Loading(task)) => task.poll()?.and_then(|read| read),
                None => match world.level.textures.get(name) {
                    Some(file) => (file.read().map_err(|e| e.to_string()))
                        .and_then(|bytes| Picture::from_file(&bytes)),
                    None => {
                        let (files, name) = (world.files.clone(), name.clone());
                        let level = world.level.document.clone();
                        let asked = name.clone();
                        let task = world
                            .crew
                            .run(move || Picture::from_file(&files.bytes(&level, &asked)?));
                        self.pictures.insert(name, Shown::Loading(task));
                        return None;
                    }
                },
            };
            let added = read.and_then(|picture| {
                let added = flat.add_picture(picture.width, picture.height, &picture.rgba);
                added.map_err(|e| e.to_string())
            });
            let (shown, id) = match added {
                Ok(id) => (Shown::Ready(id), Some(id)),
                Err(error) => {
                    self.notes.push(format!("texture `{name}`: {error}"));
                    (Shown::Failed, None)
                }
            };
            self.pictures.insert(name.clone(), shown);
            id
        });
        let pictures: Vec<Option<u32>> = pictures.collect();
        draw_paint(flat, (paint, atlas), &pictures, target, size)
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

/// Draws what an interface shows over `target`. `pictures` has the numbers of [`Paint::images`]
/// in `flat`, and those without one are left out.
pub fn draw_paint(
    flat: &mut FlatRenderer,
    (paint, atlas): (&Paint, &Atlas),
    pictures: &[Option<u32>],
    target: &wgpu::TextureView,
    size: (u32, u32),
) -> Result<(), GpuError> {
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
