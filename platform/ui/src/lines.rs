//! Many lines at once, such as the edges of all objects that are chosen in a large level.

use egui::epaint::{Mesh, Tessellator};
use egui::{Painter, Pos2, Shape, Stroke};

/// Things whose lines one thread makes before it takes more.
const SHARE: usize = 64;

/// Paints the lines that `lines` gives for each item, in order. It looks like
/// [`Painter::line_segment`] for each of them, but several threads turn them into triangles, and
/// egui does not have to go through them again.
pub fn paint<T: Sync>(
    painter: &Painter,
    items: &[T],
    lines: impl Fn(&T, &mut dyn FnMut([Pos2; 2], Stroke)) + Sync,
) {
    let options = painter.ctx().tessellation_options(|options| *options);
    let scale = painter.pixels_per_point();
    let made = |items: &[T]| {
        // Lines need nothing of the texture that holds the letters.
        let mut tessellator = Tessellator::new(scale, options, [1, 1], Vec::new());
        tessellator.set_clip_rect(painter.clip_rect());
        let mut mesh = Mesh::default();
        for item in items {
            lines(item, &mut |ends, stroke| {
                tessellator.tessellate_line_segment(ends, stroke, &mut mesh);
            });
        }
        mesh
    };
    let shares = items.chunks(SHARE).collect();
    for mesh in threads::Pool::shared().map(shares, made) {
        if !mesh.is_empty() {
            painter.add(Shape::mesh(mesh));
        }
    }
}
