use std::path::Path;
use std::sync::Arc;

use ttf_parser::{Face, GlyphId, OutlineBuilder, name_id};

use crate::error::TextError;

/// A single contour command in a glyph outline (font units, Y-up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OutlineCmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo(f32, f32, f32, f32),
    CubicTo(f32, f32, f32, f32, f32, f32),
    Close,
}

/// Owned, cheaply cloneable TrueType/OpenType font face backed by `ttf-parser`.
#[derive(Clone, Debug)]
pub struct FontFace {
    data: Arc<Vec<u8>>,
    face_index: u32,
    family: String,
    units_per_em: u16,
    num_glyphs: u16,
    ascender: i16,
    descender: i16,
    line_gap: i16,
    weight: u16,
    bold: bool,
    italic: bool,
}

impl FontFace {
    /// Parses a font from raw SFNT bytes.
    pub fn from_bytes(bytes: Vec<u8>, face_index: u32) -> Result<Self, TextError> {
        let face = Face::parse(&bytes, face_index)
            .map_err(|e| TextError::InvalidFont(format!("{e:?}")))?;

        let family = extract_family_name(&face).unwrap_or_else(|| "Unknown".to_string());
        let units_per_em = face.units_per_em();
        if units_per_em == 0 {
            return Err(TextError::InvalidFont("units_per_em is 0".to_string()));
        }
        let num_glyphs = face.number_of_glyphs();
        let ascender = face.ascender();
        let descender = face.descender();
        let line_gap = face.line_gap();
        let weight = face.weight().to_number();
        let bold = face.is_bold() || weight >= 600;
        let italic = face.is_italic();

        Ok(Self {
            data: Arc::new(bytes),
            face_index,
            family,
            units_per_em,
            num_glyphs,
            ascender,
            descender,
            line_gap,
            weight,
            bold,
            italic,
        })
    }

    /// Reads and parses a `.ttf`/`.otf` file from disk.
    pub fn from_file(path: &Path) -> Result<Self, TextError> {
        let bytes = std::fs::read(path)
            .map_err(|e| TextError::Io(format!("failed to read {}: {e}", path.display())))?;
        Self::from_bytes(bytes, 0)
    }

    pub fn raw_bytes(&self) -> &[u8] {
        &self.data
    }

    pub fn face_index(&self) -> u32 {
        self.face_index
    }

    pub fn family(&self) -> &str {
        &self.family
    }

    pub fn units_per_em(&self) -> u16 {
        self.units_per_em
    }

    pub fn num_glyphs(&self) -> u16 {
        self.num_glyphs
    }

    pub fn ascender(&self) -> i16 {
        self.ascender
    }

    pub fn descender(&self) -> i16 {
        self.descender
    }

    pub fn line_gap(&self) -> i16 {
        self.line_gap
    }

    pub fn weight(&self) -> u16 {
        self.weight
    }

    pub fn is_bold(&self) -> bool {
        self.bold
    }

    pub fn is_italic(&self) -> bool {
        self.italic
    }

    /// Creates a `ttf_parser::Face` view borrowing the underlying font bytes.
    pub fn ttf_face(&self) -> Result<Face<'_>, TextError> {
        Face::parse(&self.data, self.face_index)
            .map_err(|e| TextError::InvalidFont(format!("{e:?}")))
    }

    /// Creates a `rustybuzz::Face` view borrowing the underlying font bytes.
    pub fn buzz_face(&self) -> Result<rustybuzz::Face<'_>, TextError> {
        rustybuzz::Face::from_slice(&self.data, self.face_index)
            .ok_or_else(|| TextError::InvalidFont("rustybuzz failed to parse face".to_string()))
    }

    /// Maps a Unicode scalar value to a glyph ID (`0` if unmapped).
    pub fn glyph_index(&self, ch: char) -> Option<u16> {
        let face = self.ttf_face().ok()?;
        face.glyph_index(ch).map(|g| g.0).filter(|&id| id != 0)
    }

    /// Returns horizontal advance width in font units for the given glyph ID.
    pub fn glyph_hor_advance(&self, glyph_id: u16) -> Option<u16> {
        let face = self.ttf_face().ok()?;
        face.glyph_hor_advance(GlyphId(glyph_id))
    }

    /// Extracts the outline commands for a glyph ID (in font units, Y-up).
    pub fn outline_glyph(&self, glyph_id: u16) -> Option<Vec<OutlineCmd>> {
        let face = self.ttf_face().ok()?;
        let mut collector = OutlineCollector { cmds: Vec::new() };
        face.outline_glyph(GlyphId(glyph_id), &mut collector)?;
        Some(collector.cmds)
    }
}

struct OutlineCollector {
    cmds: Vec<OutlineCmd>,
}

impl OutlineBuilder for OutlineCollector {
    fn move_to(&mut self, x: f32, y: f32) {
        self.cmds.push(OutlineCmd::MoveTo(x, y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.cmds.push(OutlineCmd::LineTo(x, y));
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.cmds.push(OutlineCmd::QuadTo(x1, y1, x, y));
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.cmds.push(OutlineCmd::CubicTo(x1, y1, x2, y2, x, y));
    }

    fn close(&mut self) {
        self.cmds.push(OutlineCmd::Close);
    }
}

fn extract_family_name(face: &Face<'_>) -> Option<String> {
    // Prefer Typographic Family (ID 16), then Font Family (ID 1).
    for target_id in [name_id::TYPOGRAPHIC_FAMILY, name_id::FAMILY] {
        for name in face.names() {
            if name.name_id == target_id {
                if let Some(s) = name.to_string() {
                    if !s.trim().is_empty() {
                        return Some(s);
                    }
                }
            }
        }
        // Fallback for Mac Roman ASCII records if `to_string()` returns None.
        for name in face.names() {
            if name.name_id == target_id && name.platform_id == ttf_parser::PlatformId::Macintosh {
                if let Ok(s) = std::str::from_utf8(name.name) {
                    if !s.trim().is_empty() {
                        return Some(s.to_string());
                    }
                }
            }
        }
    }
    None
}
