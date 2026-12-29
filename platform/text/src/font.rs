use std::collections::HashMap;
use std::fmt;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};

use ttf_parser::{Face, GlyphId, OutlineBuilder, name_id};

use crate::error::TextError;

/// Compile-time guarantee that cached faces and plans are safe to share across threads.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Face<'static>>();
    assert_send_sync::<rustybuzz::Face<'static>>();
    assert_send_sync::<rustybuzz::ShapePlan>();
};

type PlanKey = (u8, u32, Option<String>);

/// Owns heap-allocated font bytes alongside cached parsed `ttf_parser` and `rustybuzz` faces.
///
/// Field drop order in [`Drop`] guarantees `buzz` and `ttf` are dropped BEFORE `bytes_ptr`
/// is freed, and `bytes_ptr` is never mutated after construction.
struct OwnedFaces {
    buzz: OnceLock<Option<rustybuzz::Face<'static>>>,
    latin_ltr_plan: OnceLock<Option<Arc<rustybuzz::ShapePlan>>>,
    plans: RwLock<HashMap<PlanKey, Arc<rustybuzz::ShapePlan>>>,
    ttf: ManuallyDrop<Face<'static>>,
    bytes_ptr: *mut [u8],
    face_index: u32,
}

// SAFETY: `OwnedFaces` never mutates `bytes_ptr` after construction; `ttf_parser::Face<'static>`
// and `rustybuzz::Face<'static>` are both `Send + Sync` (asserted at compile time above).
unsafe impl Send for OwnedFaces {}
// SAFETY: All reads through `bytes_ptr`, `ttf`, and `buzz` (`OnceLock`) are immutable/synchronized.
unsafe impl Sync for OwnedFaces {}

impl OwnedFaces {
    fn new(bytes: Vec<u8>, face_index: u32) -> Result<Self, TextError> {
        let boxed: Box<[u8]> = bytes.into_boxed_slice();
        let bytes_ptr = Box::into_raw(boxed);
        // SAFETY: `bytes_ptr` is valid, heap-pinned, never mutated, and kept alive until `Drop`
        // after both `buzz` and `ttf` have been dropped.
        let slice: &'static [u8] = unsafe { &*bytes_ptr };
        let ttf = match Face::parse(slice, face_index) {
            Ok(face) => face,
            Err(e) => {
                // SAFETY: Parsing failed before any reference escaped; reclaim the allocation.
                unsafe {
                    drop(Box::from_raw(bytes_ptr));
                }
                return Err(TextError::InvalidFont(format!("{e:?}")));
            }
        };
        Ok(Self {
            buzz: OnceLock::new(),
            latin_ltr_plan: OnceLock::new(),
            plans: RwLock::new(HashMap::new()),
            ttf: ManuallyDrop::new(ttf),
            bytes_ptr,
            face_index,
        })
    }

    #[inline]
    fn raw_bytes(&self) -> &[u8] {
        // SAFETY: `bytes_ptr` remains valid and immutable for the lifetime of `&self`.
        unsafe { &*self.bytes_ptr }
    }

    #[inline]
    fn ttf(&self) -> &Face<'_> {
        &self.ttf
    }

    #[inline]
    fn buzz(&self) -> Option<&rustybuzz::Face<'_>> {
        self.buzz
            .get_or_init(|| {
                // SAFETY: `bytes_ptr` remains valid and immutable until `Drop`, which drops
                // `self.buzz` before freeing `bytes_ptr`.
                let slice: &'static [u8] = unsafe { &*self.bytes_ptr };
                rustybuzz::Face::from_slice(slice, self.face_index)
            })
            .as_ref()
    }

    #[inline]
    fn default_plan(
        &self,
        direction: rustybuzz::Direction,
        script: rustybuzz::Script,
        language: Option<&rustybuzz::Language>,
    ) -> Option<Arc<rustybuzz::ShapePlan>> {
        let face = self.buzz()?;
        if direction == rustybuzz::Direction::LeftToRight
            && script == rustybuzz::script::LATIN
            && language.is_none()
        {
            return self
                .latin_ltr_plan
                .get_or_init(|| {
                    Some(Arc::new(rustybuzz::ShapePlan::new(
                        face,
                        direction,
                        Some(script),
                        None,
                        &[],
                    )))
                })
                .clone();
        }
        let dir_key = match direction {
            rustybuzz::Direction::LeftToRight => 0_u8,
            rustybuzz::Direction::RightToLeft => 1_u8,
            rustybuzz::Direction::TopToBottom => 2_u8,
            rustybuzz::Direction::BottomToTop => 3_u8,
            rustybuzz::Direction::Invalid => 4_u8,
        };
        let key: PlanKey = (
            dir_key,
            script.tag().0,
            language.map(|l| l.as_str().to_owned()),
        );
        if let Ok(guard) = self.plans.read()
            && let Some(plan) = guard.get(&key)
        {
            return Some(Arc::clone(plan));
        }
        let plan = Arc::new(rustybuzz::ShapePlan::new(
            face,
            direction,
            Some(script),
            language,
            &[],
        ));
        if let Ok(mut guard) = self.plans.write() {
            guard.entry(key).or_insert_with(|| Arc::clone(&plan));
        }
        Some(plan)
    }
}

impl Drop for OwnedFaces {
    fn drop(&mut self) {
        // Drop both borrowing faces strictly before freeing the underlying byte slice.
        let _ = self.buzz.take();
        // SAFETY: `self.ttf` was initialized in `new` and is dropped here exactly once.
        unsafe {
            ManuallyDrop::drop(&mut self.ttf);
        }
        // SAFETY: No references to `bytes_ptr` remain after `buzz` and `ttf` are dropped.
        unsafe {
            drop(Box::from_raw(self.bytes_ptr));
        }
    }
}

impl fmt::Debug for OwnedFaces {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedFaces")
            .field("bytes_len", &self.raw_bytes().len())
            .field("face_index", &self.face_index)
            .finish()
    }
}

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
    inner: Arc<OwnedFaces>,
    face_index: u32,
    family: String,
    family_lower: String,
    ascii_glyphs: [u16; 128],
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
        let inner = Arc::new(OwnedFaces::new(bytes, face_index)?);
        let face = inner.ttf();

        let family = extract_family_name(face).unwrap_or_else(|| "Unknown".to_string());
        let family_lower = family.to_ascii_lowercase();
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

        let mut ascii_glyphs = [0_u16; 128];
        for (b, slot) in ascii_glyphs.iter_mut().enumerate() {
            if let Some(gid) = face.glyph_index(b as u8 as char) {
                *slot = gid.0;
            }
        }

        Ok(Self {
            inner,
            face_index,
            family,
            family_lower,
            ascii_glyphs,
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
        self.inner.raw_bytes()
    }

    pub fn face_index(&self) -> u32 {
        self.face_index
    }

    pub fn family(&self) -> &str {
        &self.family
    }

    #[inline]
    pub(crate) fn family_lower(&self) -> &str {
        &self.family_lower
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
        Ok(self.inner.ttf().clone())
    }

    /// Creates a `rustybuzz::Face` view borrowing the underlying font bytes.
    pub fn buzz_face(&self) -> Result<rustybuzz::Face<'_>, TextError> {
        rustybuzz::Face::from_slice(self.inner.raw_bytes(), self.face_index)
            .ok_or_else(|| TextError::InvalidFont("rustybuzz failed to parse face".to_string()))
    }

    /// Returns a cached `rustybuzz::Face` borrowing this font face.
    #[inline]
    pub(crate) fn buzz_face_ref(&self) -> Result<&rustybuzz::Face<'_>, TextError> {
        self.inner
            .buzz()
            .ok_or_else(|| TextError::InvalidFont("rustybuzz failed to parse face".to_string()))
    }

    /// Returns a cached `rustybuzz::ShapePlan` for default (empty) OpenType features.
    #[inline]
    pub(crate) fn default_shape_plan(
        &self,
        direction: rustybuzz::Direction,
        script: rustybuzz::Script,
        language: Option<&rustybuzz::Language>,
    ) -> Result<Arc<rustybuzz::ShapePlan>, TextError> {
        self.inner
            .default_plan(direction, script, language)
            .ok_or_else(|| TextError::InvalidFont("rustybuzz failed to parse face".to_string()))
    }

    /// Maps a Unicode scalar value to a glyph ID (`0` if unmapped).
    #[inline]
    pub fn glyph_index(&self, ch: char) -> Option<u16> {
        if ch.is_ascii() {
            let id = self.ascii_glyphs[ch as usize];
            return (id != 0).then_some(id);
        }
        self.inner
            .ttf()
            .glyph_index(ch)
            .map(|g| g.0)
            .filter(|&id| id != 0)
    }

    /// Returns horizontal advance width in font units for the given glyph ID.
    #[inline]
    pub fn glyph_hor_advance(&self, glyph_id: u16) -> Option<u16> {
        self.inner.ttf().glyph_hor_advance(GlyphId(glyph_id))
    }

    /// Extracts the outline commands for a glyph ID (in font units, Y-up).
    pub fn outline_glyph(&self, glyph_id: u16) -> Option<Vec<OutlineCmd>> {
        let mut collector = OutlineCollector { cmds: Vec::new() };
        self.inner
            .ttf()
            .outline_glyph(GlyphId(glyph_id), &mut collector)?;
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
            if name.name_id == target_id
                && let Some(s) = name.to_string()
                && !s.trim().is_empty()
            {
                return Some(s);
            }
        }
        // Fallback for Mac Roman ASCII records if `to_string()` returns None.
        for name in face.names() {
            if name.name_id == target_id
                && name.platform_id == ttf_parser::PlatformId::Macintosh
                && let Ok(s) = std::str::from_utf8(name.name)
                && !s.trim().is_empty()
            {
                return Some(s.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTER: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");

    #[test]
    fn cached_face_and_ascii_lut_match_fresh_ttf_parser() {
        let font = FontFace::from_bytes(INTER.to_vec(), 0).unwrap();
        let fresh = Face::parse(INTER, 0).unwrap();
        for b in 0_u8..128 {
            let ch = b as char;
            let want = fresh.glyph_index(ch).map(|g| g.0).filter(|&id| id != 0);
            assert_eq!(font.glyph_index(ch), want, "ASCII mismatch for byte {b}");
            if let Some(gid) = want {
                assert_eq!(
                    font.glyph_hor_advance(gid),
                    fresh.glyph_hor_advance(GlyphId(gid))
                );
            }
        }
        // Cloned FontFace shares cached faces cleanly and survives drop of original.
        let cloned = font.clone();
        drop(font);
        assert!(cloned.buzz_face_ref().is_ok());
        assert_eq!(
            cloned.glyph_index('é'),
            fresh.glyph_index('é').map(|g| g.0).filter(|&id| id != 0)
        );
    }
}
