//! A plain software renderer for **tests and small pictures only**.
//!
//! It draws the same triangles a graphics card would, with the same rules
//! (top-left fill rule, blending of premultiplied sRGB values, linear texture
//! filtering), so tests can look at a picture without a window or a graphics
//! card. It is far too slow for an application window.

use std::collections::HashMap;
use std::convert::Infallible;

use egui::epaint::textures::{TextureFilter, TextureOptions, TextureWrapMode};
use egui::epaint::{ImageData, ImageDelta, Mesh, Primitive, Vertex};
use egui::{Color32, Rect, TextureId};

use crate::output::{FrameData, Output};

/// A picture. It is as opaque as what it was drawn on.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<Color32>,
}

impl Image {
    pub fn new(width: usize, height: usize, fill: Color32) -> Self {
        Self {
            width,
            height,
            pixels: vec![fill; width * height],
        }
    }

    pub fn pixel(&self, x: usize, y: usize) -> Color32 {
        self.pixels[y * self.width + x]
    }

    /// Cuts out a part. The rectangle is limited to the picture.
    pub fn crop(&self, x: usize, y: usize, width: usize, height: usize) -> Self {
        let x = x.min(self.width);
        let y = y.min(self.height);
        let width = width.min(self.width - x);
        let height = height.min(self.height - y);
        let mut out = Self::new(width, height, Color32::BLACK);
        for row in 0..height {
            let from = (y + row) * self.width + x;
            out.pixels[row * width..(row + 1) * width]
                .copy_from_slice(&self.pixels[from..from + width]);
        }
        out
    }

    pub fn encode_png(&self) -> Result<Vec<u8>, png::EncodingError> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, self.width as u32, self.height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut writer = encoder.write_header()?;
        let rgb: Vec<u8> = self
            .pixels
            .iter()
            .flat_map(|c| [c.r(), c.g(), c.b()])
            .collect();
        writer.write_image_data(&rgb)?;
        writer.finish()?;
        Ok(bytes)
    }
}

struct Texture {
    size: [usize; 2],
    pixels: Vec<Color32>,
    options: TextureOptions,
}

impl Texture {
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let x = u * self.size[0] as f32 - 0.5;
        let y = v * self.size[1] as f32 - 0.5;
        if self.options.magnification == TextureFilter::Nearest {
            return self.texel((x + 0.5).floor() as i64, (y + 0.5).floor() as i64);
        }
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let a = self.texel(x0, y0);
        if fx == 0.0 && fy == 0.0 {
            return a;
        }
        let b = self.texel(x0 + 1, y0);
        let c = self.texel(x0, y0 + 1);
        let d = self.texel(x0 + 1, y0 + 1);
        std::array::from_fn(|i| {
            let top = a[i] + (b[i] - a[i]) * fx;
            let bottom = c[i] + (d[i] - c[i]) * fx;
            top + (bottom - top) * fy
        })
    }

    fn texel(&self, x: i64, y: i64) -> [f32; 4] {
        let wrap = |value: i64, size: usize| -> usize {
            let size = size as i64;
            (match self.options.wrap_mode {
                TextureWrapMode::ClampToEdge => value.clamp(0, size - 1),
                TextureWrapMode::Repeat => value.rem_euclid(size),
                TextureWrapMode::MirroredRepeat => {
                    let value = value.rem_euclid(2 * size);
                    value.min(2 * size - 1 - value)
                }
            }) as usize
        };
        let (x, y) = (wrap(x, self.size[0]), wrap(y, self.size[1]));
        self.pixels[y * self.size[0] + x]
            .to_array()
            .map(|c| f32::from(c) / 255.0)
    }
}

/// Draws frames into an [`Image`].
pub struct SoftwareRenderer {
    pub image: Image,
    background: Color32,
    textures: HashMap<TextureId, Texture>,
}

impl SoftwareRenderer {
    pub fn new(background: Color32) -> Self {
        Self {
            image: Image::new(0, 0, background),
            background,
            textures: HashMap::new(),
        }
    }

    /// Draws a frame with the textures as they are now.
    pub fn render(&self, frame: &FrameData<'_>) -> Image {
        let [width, height] = frame.size;
        let mut image = Image::new(width as usize, height as usize, self.background);
        for clipped in frame.primitives {
            let clip = PixelRect::new(clipped.clip_rect, frame.pixels_per_point, frame.size);
            match &clipped.primitive {
                Primitive::Mesh(mesh) => {
                    self.mesh(&mut image, clip, frame.pixels_per_point, mesh);
                }
                // Drawn by the application's own renderer, never by this one.
                Primitive::Callback(_) => {}
                Primitive::Clear(rect) => {
                    let rect = PixelRect::new(*rect, frame.pixels_per_point, frame.size);
                    for y in rect.top.max(clip.top)..rect.bottom.min(clip.bottom) {
                        for x in rect.left.max(clip.left)..rect.right.min(clip.right) {
                            image.pixels[(y * i64::from(width) + x) as usize] = self.background;
                        }
                    }
                }
            }
        }
        image
    }

    fn mesh(&self, image: &mut Image, clip: PixelRect, scale: f32, mesh: &Mesh) {
        let Some(texture) = self.textures.get(&mesh.texture_id) else {
            debug_assert!(false, "unknown texture {:?}", mesh.texture_id);
            return;
        };
        for triangle in mesh.indices.as_chunks::<3>().0 {
            let corners = [0, 1, 2].map(|i| &mesh.vertices[triangle[i] as usize]);
            draw_triangle(image, clip, scale, corners, texture);
        }
    }
}

impl Output for SoftwareRenderer {
    type Error = Infallible;

    fn set_texture(&mut self, id: TextureId, delta: &ImageDelta) -> Result<(), Infallible> {
        let ImageData::Color(image) = &delta.image;
        let size = image.resolution();
        match (delta.pos, self.textures.get_mut(&id)) {
            (Some([left, top]), Some(texture)) => {
                for row in 0..size[1] {
                    let to = (top + row) * texture.size[0] + left;
                    texture.pixels[to..to + size[0]]
                        .copy_from_slice(&image.pixels()[row * size[0]..(row + 1) * size[0]]);
                }
            }
            _ => {
                self.textures.insert(
                    id,
                    Texture {
                        size,
                        pixels: image.pixels().to_vec(),
                        options: delta.options,
                    },
                );
            }
        }
        Ok(())
    }

    fn draw(&mut self, frame: &FrameData<'_>) -> Result<(), Infallible> {
        self.image = self.render(frame);
        Ok(())
    }

    fn free_texture(&mut self, id: TextureId) {
        self.textures.remove(&id);
    }
}

#[derive(Clone, Copy)]
struct PixelRect {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
}

impl PixelRect {
    fn new(rect: Rect, scale: f32, size: [u32; 2]) -> Self {
        let edge =
            |value: f32, limit: u32| ((value * scale).round().clamp(0.0, limit as f32)) as i64;
        Self {
            left: edge(rect.min.x, size[0]),
            top: edge(rect.min.y, size[1]),
            right: edge(rect.max.x, size[0]),
            bottom: edge(rect.max.y, size[1]),
        }
    }
}

/// Corners are rounded to 1/256 pixel, like on a graphics card, so triangles
/// that share an edge never both draw a pixel and never leave a gap.
const SUBPIXEL: f32 = 256.0;

fn draw_triangle(
    image: &mut Image,
    clip: PixelRect,
    scale: f32,
    mut corners: [&Vertex; 3],
    texture: &Texture,
) {
    let fixed = |v: &Vertex| {
        (
            (v.pos.x * scale * SUBPIXEL).round() as i64,
            (v.pos.y * scale * SUBPIXEL).round() as i64,
        )
    };
    let mut p = corners.map(fixed);
    let edge = |a: (i64, i64), b: (i64, i64), c: (i64, i64)| {
        (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
    };
    let mut area = edge(p[0], p[1], p[2]);
    if area == 0 {
        return;
    }
    if area < 0 {
        p.swap(1, 2);
        corners.swap(1, 2);
        area = -area;
    }

    let one = SUBPIXEL as i64;
    let low = |f: fn(&(i64, i64)) -> i64| p.iter().map(f).min().unwrap_or(0).div_euclid(one);
    let high = |f: fn(&(i64, i64)) -> i64| p.iter().map(f).max().unwrap_or(0).div_euclid(one) + 1;
    let (left, right) = (low(|c| c.0).max(clip.left), high(|c| c.0).min(clip.right));
    let (top, bottom) = (low(|c| c.1).max(clip.top), high(|c| c.1).min(clip.bottom));
    if left >= right || top >= bottom {
        return;
    }

    // Pixels exactly on an edge belong to the triangle whose left or top edge
    // it is.
    let bias = |a: (i64, i64), b: (i64, i64)| {
        let top_edge = a.1 == b.1 && b.0 > a.0;
        let left_edge = b.1 < a.1;
        if top_edge || left_edge { 0 } else { -1 }
    };
    let edges = [(p[1], p[2]), (p[2], p[0]), (p[0], p[1])];
    let biases = edges.map(|(a, b)| bias(a, b));
    let colors = corners.map(|v| v.color.to_array().map(|c| f32::from(c) / 255.0));
    let flat = corners[0].color == corners[1].color
        && corners[1].color == corners[2].color
        && corners[0].uv == corners[1].uv
        && corners[1].uv == corners[2].uv;
    let source = |w: [f32; 3]| -> [f32; 4] {
        let mix = |values: [f32; 3]| values[0] * w[0] + values[1] * w[1] + values[2] * w[2];
        let texel = texture.sample(mix(corners.map(|v| v.uv.x)), mix(corners.map(|v| v.uv.y)));
        std::array::from_fn(|i| texel[i] * mix(colors.map(|c| c[i])))
    };
    let flat_source = flat.then(|| source([1.0, 0.0, 0.0]));

    for y in top..bottom {
        let center_y = y * one + one / 2;
        let row = y as usize * image.width;
        for x in left..right {
            let center = (x * one + one / 2, center_y);
            let w = [0, 1, 2].map(|i| edge(edges[i].0, edges[i].1, center));
            if (0..3).any(|i| w[i] + biases[i] < 0) {
                continue;
            }
            let color = flat_source.unwrap_or_else(|| source(w.map(|v| v as f32 / area as f32)));
            let pixel = &mut image.pixels[row + x as usize];
            let below = pixel.to_array();
            let blend = |i: usize| {
                let value = color[i] + f32::from(below[i]) / 255.0 * (1.0 - color[3]);
                (value * 255.0).round().clamp(0.0, 255.0) as u8
            };
            *pixel = Color32::from_rgba_premultiplied(blend(0), blend(1), blend(2), blend(3));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::ClippedPrimitive;
    use egui::{ColorImage, pos2};

    fn quad(rect: Rect, color: Color32) -> ClippedPrimitive {
        let mut mesh = Mesh::default();
        mesh.add_colored_rect(rect, color);
        ClippedPrimitive {
            clip_rect: Rect::EVERYTHING,
            primitive: Primitive::Mesh(mesh),
        }
    }

    fn render(primitives: &[ClippedPrimitive]) -> Image {
        let mut renderer = SoftwareRenderer::new(Color32::BLACK);
        let white = ImageDelta::full(
            ColorImage::filled([1, 1], Color32::WHITE),
            TextureOptions::LINEAR,
        );
        let Ok(()) = renderer.set_texture(TextureId::default(), &white);
        let Ok(()) = renderer.draw(&FrameData {
            size: [8, 8],
            pixels_per_point: 1.0,
            primitives,
        });
        renderer.image
    }

    #[test]
    fn a_half_transparent_quad_blends_each_pixel_once() {
        // The two triangles share a diagonal. A pixel drawn twice would be
        // brighter than the rest.
        let color = Color32::from_rgba_premultiplied(128, 0, 0, 128);
        let image = render(&[quad(
            Rect::from_min_max(pos2(1.0, 1.0), pos2(7.0, 7.0)),
            color,
        )]);
        for y in 0..8 {
            for x in 0..8 {
                let inside = (1..7).contains(&x) && (1..7).contains(&y);
                let expected = if inside { 128 } else { 0 };
                assert_eq!(image.pixel(x, y).r(), expected, "at {x},{y}");
            }
        }
    }

    #[test]
    fn neighbouring_quads_neither_overlap_nor_leave_a_gap() {
        let color = Color32::from_rgba_premultiplied(100, 100, 100, 100);
        let image = render(&[
            quad(Rect::from_min_max(pos2(0.0, 0.0), pos2(3.5, 8.0)), color),
            quad(Rect::from_min_max(pos2(3.5, 0.0), pos2(8.0, 8.0)), color),
        ]);
        assert!(image.pixels.iter().all(|c| c.r() == 100));
    }
}
