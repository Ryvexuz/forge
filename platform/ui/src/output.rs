//! From controls to pixels.
//!
//! egui turns a frame into textures and triangles. [`Output`] is the one place
//! that takes them, so the rest of Studio does not care whether a graphics card
//! or the software renderer in [`crate::software`] draws them.

use egui::epaint::ClippedPrimitive;
use egui::epaint::textures::TexturesDelta;
use egui::{Context, FullOutput, TextureId, epaint::ImageDelta};

/// One frame's triangles, in points, back to front.
pub struct FrameData<'a> {
    /// Size of the drawing surface in pixels.
    pub size: [u32; 2],
    pub pixels_per_point: f32,
    pub primitives: &'a [ClippedPrimitive],
}

/// Something that can draw the interface.
///
/// For every frame: textures are set, then the triangles are drawn, then the
/// textures that are no longer used are freed. Colours are premultiplied sRGB
/// and are blended as they are stored, which is what egui expects.
pub trait Output {
    type Error;

    fn set_texture(&mut self, id: TextureId, delta: &ImageDelta) -> Result<(), Self::Error>;
    fn draw(&mut self, frame: &FrameData<'_>) -> Result<(), Self::Error>;
    fn free_texture(&mut self, id: TextureId);
}

/// Triangles that are ready to draw, with the texture changes they need.
#[must_use = "texture changes are lost if a frame is not drawn"]
pub struct Tessellated {
    pub primitives: Vec<ClippedPrimitive>,
    pub pixels_per_point: f32,
    textures: TexturesDelta,
}

impl Tessellated {
    /// Takes the shapes and textures out of a finished frame.
    pub fn from_output(ctx: &Context, output: &mut FullOutput) -> Self {
        let shapes = std::mem::take(&mut output.shapes);
        Self {
            primitives: ctx.tessellate(shapes, output.pixels_per_point),
            pixels_per_point: output.pixels_per_point,
            textures: std::mem::take(&mut output.textures_delta),
        }
    }

    /// Draws the frame, keeping the order [`Output`] asks for.
    pub fn draw<O: Output>(mut self, output: &mut O, size: [u32; 2]) -> Result<(), O::Error> {
        let textures = std::mem::take(&mut self.textures);
        let result = (|| {
            for (id, deltas) in &textures.set {
                for delta in deltas {
                    output.set_texture(*id, delta)?;
                }
            }
            output.draw(&FrameData {
                size,
                pixels_per_point: self.pixels_per_point,
                primitives: &self.primitives,
            })
        })();
        for id in &textures.free {
            output.free_texture(*id);
        }
        discard(textures);
        result
    }

    /// Takes over the textures without drawing, for a window that shows nothing
    /// at the moment. Later frames need them.
    pub fn textures_only<O: Output>(mut self, output: &mut O) -> Result<(), O::Error> {
        self.primitives.clear();
        let textures = std::mem::take(&mut self.textures);
        let result = textures
            .set
            .iter()
            .flat_map(|(id, deltas)| deltas.iter().map(move |delta| (*id, delta)))
            .try_for_each(|(id, delta)| output.set_texture(id, delta));
        for id in &textures.free {
            output.free_texture(*id);
        }
        discard(textures);
        result
    }

    /// The triangles and the texture changes, for drawing them later.
    pub(crate) fn into_parts(mut self) -> (Vec<ClippedPrimitive>, TexturesDelta) {
        (
            std::mem::take(&mut self.primitives),
            std::mem::take(&mut self.textures),
        )
    }

    /// Drops the frame. Only for a surface that is gone for good.
    pub fn discard(mut self) {
        discard(std::mem::take(&mut self.textures));
    }
}

/// egui checks that texture changes are not dropped by accident.
pub(crate) fn discard(mut textures: TexturesDelta) {
    textures.clear();
}
