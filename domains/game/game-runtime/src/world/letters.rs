//! Draws the lines of a [`super::Screen`] into an image that lies over the scene.

use text::draw::{GlyphCache, draw_layout_into_coverage};
use text::font::FontFace;
use text::image::CoverageBuffer;
use text::layout::{LayoutOptions, layout_text};

use super::screen::Line;

/// Letters that several sizes and scripts need at once.
const CACHE: usize = 2048;
/// Darkness of the shadow that keeps letters readable on any background.
const SHADOW: f32 = 0.6;

pub struct Letters {
    /// `None` if the built-in font cannot be read, which a test rules out.
    font: Option<FontFace>,
    cache: GlyphCache,
    /// What `pixels` shows, to draw only changes.
    shown: Vec<Line>,
    size: (usize, usize),
    pixels: Vec<u8>,
}

impl Default for Letters {
    fn default() -> Self {
        Self {
            font: FontFace::from_bytes(text::UI_FONT.to_vec(), 0).ok(),
            cache: GlyphCache::new(CACHE),
            shown: Vec::new(),
            size: (0, 0),
            pixels: Vec::new(),
        }
    }
}

impl Letters {
    /// Premultiplied BGRA pixels of the whole screen, or `None` if there is nothing to read.
    pub fn draw(&mut self, lines: &[Line], width: usize, height: usize) -> Option<&[u8]> {
        if lines.is_empty() {
            return None;
        }
        if self.size != (width, height) || self.shown != lines {
            self.pixels.clear();
            self.pixels.resize(width * height * 4, 0);
            self.size = (width, height);
            for line in lines {
                self.line(line);
            }
            self.shown = lines.to_vec();
        }
        Some(&self.pixels)
    }

    fn line(&mut self, line: &Line) {
        let Some(font) = &self.font else {
            return;
        };
        let (width, height) = self.size;
        let size = line.size * height as f32;
        // Smaller than this is a smudge. Larger than the screen has nothing to see either.
        if !(4.0..=2.0 * height as f32).contains(&size) || line.text.trim().is_empty() {
            return;
        }
        let fonts = std::slice::from_ref(font);
        let options = LayoutOptions {
            default_font_size_px: size,
            ..LayoutOptions::default()
        };
        let Ok(layout) = layout_text(&line.text, &[], fonts, &options) else {
            return;
        };
        // Letters may reach over their own box a little.
        let edge = (size * 0.25).ceil() as usize;
        let mask_width = (layout.width.ceil() as usize + 2 * edge).min(2 * width + 2 * edge);
        let mask_height = (layout.height.ceil() as usize + 2 * edge).min(2 * height + 2 * edge);
        let mut mask = CoverageBuffer::new(mask_width, mask_height);
        let inner = edge as f32;
        draw_layout_into_coverage(&layout, fonts, inner, inner, &mut mask, &mut self.cache);

        let middle = if line.centered {
            layout.width / 2.0
        } else {
            0.0
        };
        let left = (line.x * width as f32 - middle).round() as isize - edge as isize;
        let top = (line.y * height as f32).round() as isize - edge as isize;
        let drop = (size * 0.06).ceil() as isize;
        let [r, g, b, alpha] = line.color.map(|v| v.clamp(0.0, 1.0));
        self.stamp(
            &mask,
            left + drop,
            top + drop,
            [0.0, 0.0, 0.0, alpha * SHADOW],
        );
        self.stamp(&mask, left, top, [b, g, r, alpha]);
    }

    /// Lays a colour (blue, green, red, alpha) over the image where the mask covers it.
    fn stamp(&mut self, mask: &CoverageBuffer, left: isize, top: isize, color: [f32; 4]) {
        let (width, height) = self.size;
        let [b, g, r, alpha] = color;
        for (row, cover) in mask.data.chunks_exact(mask.width).enumerate() {
            let Some(y) = top
                .checked_add_unsigned(row)
                .filter(|y| (0..height as isize).contains(y))
            else {
                continue;
            };
            for (column, cover) in cover.iter().enumerate().filter(|(_, cover)| **cover > 0) {
                let x = left + column as isize;
                if !(0..width as isize).contains(&x) {
                    continue;
                }
                let part = f32::from(*cover) / 255.0 * alpha;
                let at = (y as usize * width + x as usize) * 4;
                for (out, new) in self.pixels[at..at + 4].iter_mut().zip([b, g, r, 1.0]) {
                    *out = (new * part * 255.0 + f32::from(*out) * (1.0 - part)).round() as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Line {
        Line {
            text: text.into(),
            x: 0.5,
            y: 0.4,
            size: 0.2,
            color: [1.0, 0.0, 0.0, 1.0],
            centered: true,
        }
    }

    #[test]
    fn letters_appear_where_the_line_says() {
        let mut letters = Letters::default();
        assert!(letters.font.is_some());
        assert_eq!(letters.draw(&[], 200, 100), None);
        let pixels = letters.draw(&[line("HOH")], 200, 100).unwrap().to_vec();
        assert_eq!(pixels.len(), 200 * 100 * 4);
        let red: Vec<(usize, usize)> = (0..200 * 100)
            .filter(|at| pixels[at * 4 + 2] > 200)
            .map(|at| (at % 200, at / 200))
            .collect();
        let columns = red.iter().map(|(x, _)| *x);
        let (left, right) = (columns.clone().min().unwrap(), columns.max().unwrap());
        assert!((left + right).abs_diff(200) <= 4, "{left} to {right}");
        assert!(red.iter().all(|(_, y)| (38..=66).contains(y)));
        // Premultiplied: no colour is brighter than what covers it.
        assert!(pixels.chunks(4).all(|p| p[..3].iter().all(|c| *c <= p[3])));

        let other = letters.draw(&[line("X")], 200, 100).unwrap();
        assert_ne!(other, pixels);
    }

    #[test]
    fn lines_outside_the_screen_do_no_harm() {
        let mut letters = Letters::default();
        for (x, y, size) in [
            (-3.0, 0.5, 0.2),
            (0.99, 0.95, 0.5),
            (0.5, 9.0, 0.1),
            (0.5, 0.5, 5.0),
        ] {
            let line = Line {
                x,
                y,
                size,
                ..line("Outside")
            };
            letters.draw(&[line], 64, 48).unwrap();
        }
    }
}
