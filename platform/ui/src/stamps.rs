//! Small drawings that show many times, such as the signs of all lights of a level. Each is drawn
//! once into a picture that they share, as letters are, and then shows for the price of one
//! rectangle.

use std::collections::HashMap;
use std::hash::Hash;

use egui::epaint::{ClippedShape, ImageDelta, Mesh};
use egui::{
    Color32, ColorImage, Painter, Pos2, Rect, Shape, TextureHandle, TextureId, TextureOptions,
    pos2, vec2,
};

use crate::output::{FrameData, Output};
use crate::software::SoftwareRenderer;

/// Empty pixels around each, for soft edges.
const AROUND: usize = 1;
/// How many lie side by side.
const ROW: usize = 16;

/// The drawings of one size, each known by a `K` that says all about how it looks.
pub struct Stamps<K> {
    /// The width and height of each, in points.
    side: f32,
    scale: f32,
    /// How many come before each one in the picture.
    known: HashMap<K, usize>,
    picture: Option<TextureHandle>,
}

impl<K: Copy + Eq + Hash> Stamps<K> {
    pub fn new(side: f32) -> Self {
        Self {
            side,
            scale: 0.0,
            known: HashMap::new(),
            picture: None,
        }
    }

    /// Paints each of `all` around its place, in order, on whole pixels. `draw` gives the shapes of
    /// one within a rectangle, for a window with so many pixels per point, and is asked only for
    /// those that are new.
    pub fn paint(
        &mut self,
        painter: &Painter,
        all: &[(K, Pos2)],
        draw: impl Fn(K, f32, Rect, &mut dyn FnMut(Shape)),
    ) {
        let scale = painter.pixels_per_point();
        let mut new = self.scale != scale;
        if new {
            self.known.clear();
            self.scale = scale;
        }
        for (kind, _) in all {
            let next = self.known.len();
            self.known.entry(*kind).or_insert_with(|| {
                new = true;
                next
            });
        }
        if all.is_empty() {
            return;
        }
        if new {
            let picture = self.draw(painter, draw);
            let options = TextureOptions::NEAREST;
            self.picture = Some(painter.ctx().load_texture("stamps", picture, options));
        }
        let Some(picture) = &self.picture else {
            return;
        };
        let pixels = self.pixels() as f32;
        let [columns, rows] = self.size().map(|count| count as f32);
        let mut mesh = Mesh::with_texture(picture.id());
        mesh.reserve_vertices(4 * all.len());
        mesh.reserve_triangles(2 * all.len());
        for (kind, at) in all {
            // Where the corner of the drawing comes to lie, without what is around it.
            let corner = |at: f32| ((at - 0.5 * self.side) * scale).round() - AROUND as f32;
            let (x, y) = (corner(at.x), corner(at.y));
            let to = |x: f32, y: f32| pos2(x / scale, y / scale);
            let [column, row] = place_of(self.known[kind]).map(|at| at as f32);
            mesh.add_rect_with_uv(
                Rect::from_min_max(to(x, y), to(x + pixels, y + pixels)),
                Rect::from_min_max(
                    pos2(column / columns, row / rows),
                    pos2((column + 1.0) / columns, (row + 1.0) / rows),
                ),
                Color32::WHITE,
            );
        }
        painter.add(Shape::mesh(mesh));
    }

    /// The width and height of one in the picture.
    fn pixels(&self) -> usize {
        (self.side * self.scale).ceil() as usize + 2 * AROUND
    }

    /// How many the picture has side by side, and rows of them.
    fn size(&self) -> [usize; 2] {
        [ROW, self.known.len().div_ceil(ROW)]
    }

    fn draw(
        &self,
        painter: &Painter,
        draw: impl Fn(K, f32, Rect, &mut dyn FnMut(Shape)),
    ) -> ColorImage {
        let (scale, pixels) = (self.scale, self.pixels());
        let mut shapes = Vec::new();
        for (kind, before) in &self.known {
            let [x, y] = place_of(*before).map(|at| (at * pixels + AROUND) as f32 / scale);
            let place = Rect::from_min_size(pos2(x, y), vec2(self.side, self.side));
            draw(*kind, scale, place, &mut |shape| {
                shapes.push(ClippedShape::new(Rect::EVERYTHING, shape));
            });
        }
        let ctx = painter.ctx();
        let primitives = ctx.tessellate(shapes, scale);
        // Small discs are in the texture of the letters.
        let letters = ctx.fonts(|fonts| fonts.image());
        let letters = ImageDelta::full(letters, TextureOptions::LINEAR);
        let mut renderer = SoftwareRenderer::new(Color32::TRANSPARENT);
        let Ok(()) = renderer.set_texture(TextureId::default(), &letters);
        let size = self.size().map(|count| count * pixels);
        let picture = renderer.render(&FrameData {
            size: size.map(|size| size as u32),
            pixels_per_point: scale,
            primitives: &primitives,
        });
        ColorImage::new(size, picture.pixels)
    }
}

/// The column and the row of one that has so many before it.
const fn place_of(before: usize) -> [usize; 2] {
    [before % ROW, before / ROW]
}
