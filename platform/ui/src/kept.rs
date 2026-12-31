//! Drawings of thousands of small shapes that look the same for many frames, such as the dots of a
//! board or the picture of a sound. Their triangles are kept until something about them changes.

use std::sync::Arc;

use egui::epaint::{Mesh, Tessellator};
use egui::{Painter, Rect, Shape};

/// One such drawing. `K` is all that it depends on.
#[derive(Clone, Debug)]
pub struct Kept<K>(Option<(K, Rect, f32, Arc<Mesh>)>);

impl<K> Default for Kept<K> {
    fn default() -> Self {
        Self(None)
    }
}

impl<K: PartialEq> Kept<K> {
    /// Paints it, and calls `draw` only if `of`, the clip rectangle or the scale of the screen is
    /// another than the last time. It looks the same as shapes given to the painter one by one.
    pub fn paint(
        &mut self,
        painter: &Painter,
        of: K,
        draw: impl FnOnce(&mut Tessellator, &mut Mesh),
    ) {
        let (clip, scale) = (painter.clip_rect(), painter.pixels_per_point());
        let same = |(key, inside, at, _): &(K, Rect, f32, Arc<Mesh>)| {
            *key == of && *inside == clip && *at == scale
        };
        if !self.0.as_ref().is_some_and(same) {
            let options = painter.ctx().tessellation_options(|options| *options);
            // Such shapes need nothing of the texture that holds the letters.
            let mut tessellator = Tessellator::new(scale, options, [1, 1], Vec::new());
            tessellator.set_clip_rect(clip);
            let mut mesh = Mesh::default();
            draw(&mut tessellator, &mut mesh);
            self.0 = Some((of, clip, scale, Arc::new(mesh)));
        }
        if let Some((.., mesh)) = &self.0
            && !mesh.is_empty()
        {
            painter.add(Shape::Mesh(mesh.clone()));
        }
    }
}
