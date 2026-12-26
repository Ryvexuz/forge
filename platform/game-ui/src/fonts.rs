//! Fonts, and letters as small pictures in one large one.

use std::collections::{BTreeMap, HashMap};

use text::breaks::{is_invisible, is_mark};
use text::font::{FontFace, OutlineCmd};
use text::layout::{LayoutOptions, StyleSpan, TextLayout, layout_text};
use text::raster::{RasterCmd, rasterize_coverage};
use words::Language;

use crate::style::TextStyle;

const REGULAR: &[u8] = include_bytes!("../../text/assets/fonts/Inter-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../../text/assets/fonts/Inter-SemiBold.ttf");
/// Letters lie on quarters of a pixel, so that spacing stays even at small sizes.
const PARTS: f32 = 4.0;
/// Letters larger than this are drawn from this size, in pixels.
const LARGEST: f32 = 300.0;

/// The fonts of a game. Texts that name none use the built-in Inter.
pub struct Fonts {
    faces: Vec<FontFace>,
    names: BTreeMap<String, usize>,
    /// Those of the language, which go before the built-in ones.
    first: Vec<usize>,
    /// Its tag, and whether it is read from the right.
    language: (String, bool),
}

impl Default for Fonts {
    fn default() -> Self {
        let faces = [REGULAR, BOLD].map(|bytes| FontFace::from_bytes(bytes.to_vec(), 0));
        Self {
            faces: faces.into_iter().flatten().collect(),
            names: BTreeMap::new(),
            first: Vec::new(),
            language: Default::default(),
        }
    }
}

impl Fonts {
    /// Adds a TrueType or OpenType file under the name that texts use. Characters that a font does
    /// not have come from the others.
    pub fn add(&mut self, name: &str, bytes: Vec<u8>) -> Result<(), String> {
        let face = FontFace::from_bytes(bytes, 0).map_err(|e| e.to_string())?;
        match self.names.get(name) {
            Some(&index) => self.faces[index] = face,
            None => {
                self.names.insert(name.to_owned(), self.faces.len());
                self.faces.push(face);
            }
        }
        Ok(())
    }

    /// Fonts that texts in a language use before the built-in one, the most wanted first. Of those
    /// with the same letters, bold texts take a bold one. Names without a font are left out.
    pub(crate) fn prefer<'a>(
        &mut self,
        names: impl IntoIterator<Item = &'a str>,
        language: &Language,
    ) {
        let known = |name| self.names.get(name).copied();
        self.first = names.into_iter().filter_map(known).collect();
        self.language = (language.as_str().to_owned(), language.is_right_to_left());
    }

    /// Where to look for the letters of a text, the best place first.
    fn order(&self, style: &TextStyle) -> Vec<usize> {
        let bold = style.weight >= 600;
        let mut language = self.first.clone();
        let fits = |&index: &usize| self.faces.get(index).is_some_and(|f| f.is_bold() == bold);
        language.sort_by_key(|index| !fits(index));
        let named = self.names.get(&style.font).copied();
        let mut order: Vec<usize> = named.into_iter().chain(language).collect();
        order.extend([usize::from(bold), usize::from(!bold)]);
        order
    }

    pub fn has(&self, name: &str) -> bool {
        name.is_empty() || self.names.contains_key(name)
    }

    pub(crate) fn face(&self, index: usize) -> Option<&FontFace> {
        self.faces.get(index)
    }

    /// `spans` are pieces of `text` that follow each other: their length and look. `scale` is
    /// pixels per unit. The colour of a run says which span it belongs to.
    pub(crate) fn lay_out(
        &self,
        text: &str,
        spans: &[(usize, &TextStyle)],
        scale: f32,
        width: f32,
    ) -> TextLayout {
        let size = |style: &TextStyle| (style.size * scale).max(1.0);
        let mut out = Vec::new();
        let mut at = 0;
        for (number, &(length, style)) in spans.iter().enumerate() {
            let order = self.order(style);
            let has = |font: usize, c: char| {
                (self.faces.get(font)).is_some_and(|face| face.glyph_index(c).is_some())
            };
            // Letters that none of these has are left to the fallback among all fonts.
            let font_of = |c: char| order.iter().copied().find(|&font| has(font, c));
            let end = at + length;
            let mut font = order.first().copied();
            let mut push = |from: usize, to: usize, font: Option<usize>| {
                if from < to {
                    let mut span = StyleSpan::new(from, to, size(style), [0; 4]);
                    span.color = (number as u32).to_le_bytes();
                    span.font_id = font;
                    span.weight = style.weight;
                    span.italic = style.italic;
                    out.push(span);
                }
            };
            let mut from = at;
            for (offset, c) in text[at..end].char_indices() {
                // Spaces and marks stay with the letter in front of them.
                let stays = c.is_whitespace()
                    || is_invisible(c)
                    || (is_mark(c) && font.is_some_and(|font| has(font, c)));
                let new = if stays { font } else { font_of(c) };
                if new != font {
                    push(from, at + offset, font);
                    (from, font) = (at + offset, new);
                }
            }
            push(from, end, font);
            at = end;
        }
        let options = LayoutOptions {
            max_width: width.max(1.0),
            default_font_size_px: spans.first().map_or(16.0, |(_, style)| size(style)),
            // A text of a language that is read from the right is one, whatever it starts with.
            base_level: self.language.1.then_some(1),
            language: self.language.0.clone(),
            ..LayoutOptions::default()
        };
        // Sizes and ranges are right by construction. A font that breaks shaping shows no text.
        layout_text(text, &out, &self.faces, &options).unwrap_or(TextLayout {
            width: 0.0,
            height: 0.0,
            lines: Vec::new(),
        })
    }
}

/// Where a letter is in the atlas, and how it lies around its place on the line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Glyph {
    /// Pixels in the atlas: left, top, width, height.
    pub place: [u32; 4],
    /// From the pen to the top left corner.
    pub offset: [f32; 2],
    /// Pixels on the screen per pixel in the atlas.
    pub stretch: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    font: usize,
    glyph: u16,
    /// Tenths of a pixel.
    size: u32,
    part: u8,
    outline: u32,
}

/// One picture with a byte of coverage per pixel, which fills up row by row.
pub struct Atlas {
    side: u32,
    most: u32,
    pixels: Vec<u8>,
    glyphs: HashMap<Key, Option<Glyph>>,
    /// Left end, top and height of the row that is being filled.
    row: [u32; 3],
    revision: u64,
    full: bool,
}

impl Default for Atlas {
    fn default() -> Self {
        Self::new(512, 4096)
    }
}

impl Atlas {
    pub fn new(side: u32, most: u32) -> Self {
        Self {
            side,
            most,
            pixels: vec![0; (side * side) as usize],
            glyphs: HashMap::new(),
            row: [0; 3],
            revision: 0,
            full: false,
        }
    }

    /// Width and height.
    pub fn side(&self) -> u32 {
        self.side
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Goes up whenever the picture changes.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether something had no room since the last [`Self::clear`].
    pub(crate) fn full(&self) -> bool {
        self.full
    }

    /// Forgets all letters. Those still in use have to be asked for again.
    pub(crate) fn clear(&mut self) {
        self.pixels.fill(0);
        self.glyphs.clear();
        self.row = [0; 3];
        self.revision += 1;
        self.full = false;
    }

    /// The letter at `size` pixels whose pen is at `x`, a share of a pixel. `None` for one without
    /// a picture, like a space.
    pub(crate) fn glyph(
        &mut self,
        fonts: &Fonts,
        (font, glyph): (usize, u16),
        size: f32,
        x: f32,
        outline: f32,
    ) -> Option<Glyph> {
        let drawn = size.min(LARGEST);
        let stretch = size / drawn;
        // Large letters do not need parts of a pixel.
        let parts = if drawn < 48.0 { PARTS } else { 1.0 };
        let part = (x.rem_euclid(1.0) * parts).floor();
        let outline = outline / stretch;
        let key = Key {
            font,
            glyph,
            size: (drawn * 10.0).round() as u32,
            part: part as u8,
            outline: (outline * 10.0).round() as u32,
        };
        if let Some(known) = self.glyphs.get(&key) {
            return *known;
        }
        let made = fonts.face(font).and_then(|face| {
            let mut picture = draw(face, glyph, key.size as f32 / 10.0, part / parts)?;
            if key.outline > 0 {
                picture = picture.spread(key.outline as f32 / 10.0);
            }
            let place = self.insert(&picture)?;
            Some(Glyph {
                place,
                offset: [picture.left - part / parts, picture.top].map(|v| v * stretch),
                stretch,
            })
        });
        if !self.full {
            self.glyphs.insert(key, made);
        }
        made
    }

    fn insert(&mut self, picture: &Picture) -> Option<[u32; 4]> {
        // An empty column and row between letters keep them from bleeding into each other.
        let (width, height) = (picture.width as u32 + 1, picture.height as u32 + 1);
        loop {
            let [mut left, mut top, mut tall] = self.row;
            if left + width > self.side {
                (left, top, tall) = (0, top + tall, 0);
            }
            if width <= self.side && top + height.max(tall) <= self.side {
                self.row = [left + width, top, tall.max(height)];
                for (y, line) in picture.pixels.chunks(picture.width).enumerate() {
                    let at = (top as usize + y) * self.side as usize + left as usize;
                    self.pixels[at..at + line.len()].copy_from_slice(line);
                }
                self.revision += 1;
                return Some([left, top, width - 1, height - 1]);
            }
            if self.side * 2 > self.most {
                self.full = true;
                return None;
            }
            self.enlarge();
        }
    }

    /// Letters keep their places in the top left quarter.
    fn enlarge(&mut self) {
        let (old, new) = (self.side as usize, self.side as usize * 2);
        let mut pixels = vec![0; new * new];
        for (from, to) in self.pixels.chunks(old).zip(pixels.chunks_mut(new)) {
            to[..old].copy_from_slice(from);
        }
        self.pixels = pixels;
        self.side *= 2;
        self.revision += 1;
    }
}

struct Picture {
    width: usize,
    height: usize,
    /// From the pen, in pixels.
    left: f32,
    top: f32,
    pixels: Vec<u8>,
}

impl Picture {
    /// Every pixel takes the most of what is within `by` pixels.
    fn spread(&self, by: f32) -> Self {
        let edge = by.ceil() as usize + 1;
        let (width, height) = (self.width + 2 * edge, self.height + 2 * edge);
        let mut pixels = vec![0u8; width * height];
        let reach = edge as isize;
        let mut brush = Vec::new();
        for y in -reach..=reach {
            for x in -reach..=reach {
                let share = by + 0.5 - ((x * x + y * y) as f32).sqrt();
                if share > 0.0 {
                    let at = (y + reach) * width as isize + x + reach;
                    brush.push((at as usize, (share.min(1.0) * 255.0) as u32));
                }
            }
        }
        for (y, line) in self.pixels.chunks(self.width).enumerate() {
            for (x, &value) in line.iter().enumerate().filter(|(_, v)| **v > 0) {
                let corner = y * width + x;
                for &(at, share) in &brush {
                    let slot = &mut pixels[corner + at];
                    *slot = (*slot).max((u32::from(value) * share / 255) as u8);
                }
            }
        }
        Self {
            width,
            height,
            left: self.left - edge as f32,
            top: self.top - edge as f32,
            pixels,
        }
    }
}

fn draw(face: &FontFace, glyph: u16, size: f32, part: f32) -> Option<Picture> {
    let outline = face.outline_glyph(glyph)?;
    let scale = size / f32::from(face.units_per_em());
    let at = |x: f32, y: f32| (x * scale + part, -y * scale);
    let (mut low, mut high) = ([f32::MAX; 2], [f32::MIN; 2]);
    let mut see = |(x, y): (f32, f32)| {
        low = [low[0].min(x), low[1].min(y)];
        high = [high[0].max(x), high[1].max(y)];
    };
    for step in &outline {
        match *step {
            OutlineCmd::MoveTo(x, y) | OutlineCmd::LineTo(x, y) => see(at(x, y)),
            OutlineCmd::QuadTo(a, b, x, y) => [at(a, b), at(x, y)].into_iter().for_each(&mut see),
            OutlineCmd::CubicTo(a, b, c, d, x, y) => {
                [at(a, b), at(c, d), at(x, y)]
                    .into_iter()
                    .for_each(&mut see);
            }
            OutlineCmd::Close => {}
        }
    }
    if low[0] >= high[0] || low[1] >= high[1] {
        return None;
    }
    let [left, top] = low.map(f32::floor);
    let [width, height] = [high[0] - left, high[1] - top].map(|v| v.ceil() as usize + 1);
    let here = |x: f32, y: f32| {
        let (x, y) = at(x, y);
        (x - left, y - top)
    };
    let steps: Vec<RasterCmd> = (outline.iter())
        .map(|step| match *step {
            OutlineCmd::MoveTo(x, y) => {
                let (x, y) = here(x, y);
                RasterCmd::MoveTo(x, y)
            }
            OutlineCmd::LineTo(x, y) => {
                let (x, y) = here(x, y);
                RasterCmd::LineTo(x, y)
            }
            OutlineCmd::QuadTo(a, b, x, y) => {
                let ((a, b), (x, y)) = (here(a, b), here(x, y));
                RasterCmd::QuadTo(a, b, x, y)
            }
            OutlineCmd::CubicTo(a, b, c, d, x, y) => {
                let ((a, b), (c, d), (x, y)) = (here(a, b), here(c, d), here(x, y));
                RasterCmd::CubicTo(a, b, c, d, x, y)
            }
            OutlineCmd::Close => RasterCmd::Close,
        })
        .collect();
    Some(Picture {
        width,
        height,
        left,
        top,
        pixels: rasterize_coverage(&steps, width, height),
    })
}
