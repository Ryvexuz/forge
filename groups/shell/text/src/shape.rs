use rustybuzz::{Direction, Feature, Script, UnicodeBuffer, script};
use ttf_parser::Tag;

use crate::error::TextError;
use crate::font::FontFace;

/// Text direction for shaping and layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextDirection {
    Ltr,
    Rtl,
}

impl TextDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            TextDirection::Ltr => "ltr",
            TextDirection::Rtl => "rtl",
        }
    }

    pub fn from_str_tag(s: &str) -> Result<Self, TextError> {
        match s {
            "ltr" | "LTR" => Ok(TextDirection::Ltr),
            "rtl" | "RTL" => Ok(TextDirection::Rtl),
            _ => Err(TextError::InvalidArg(format!("unknown direction: {s}"))),
        }
    }
}

/// Supported script classification for run itemization and shaping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScriptTag {
    Latin,
    Arabic,
    Hebrew,
    Devanagari,
    Common,
}

impl ScriptTag {
    pub fn name(self) -> &'static str {
        match self {
            ScriptTag::Latin => "Latin",
            ScriptTag::Arabic => "Arabic",
            ScriptTag::Hebrew => "Hebrew",
            ScriptTag::Devanagari => "Devanagari",
            ScriptTag::Common => "Common",
        }
    }

    pub fn from_name(s: &str) -> Result<Self, TextError> {
        match s.to_ascii_lowercase().as_str() {
            "latin" | "latn" => Ok(ScriptTag::Latin),
            "arabic" | "arab" => Ok(ScriptTag::Arabic),
            "hebrew" | "hebr" => Ok(ScriptTag::Hebrew),
            "devanagari" | "deva" | "dev2" => Ok(ScriptTag::Devanagari),
            "common" | "zyyy" => Ok(ScriptTag::Common),
            _ => Err(TextError::InvalidArg(format!("unknown script: {s}"))),
        }
    }

    pub fn to_rb_script(self) -> Script {
        match self {
            ScriptTag::Latin => script::LATIN,
            ScriptTag::Arabic => script::ARABIC,
            ScriptTag::Hebrew => script::HEBREW,
            ScriptTag::Devanagari => script::DEVANAGARI,
            ScriptTag::Common => script::COMMON,
        }
    }

    pub fn default_direction(self) -> TextDirection {
        match self {
            ScriptTag::Arabic | ScriptTag::Hebrew => TextDirection::Rtl,
            ScriptTag::Latin | ScriptTag::Devanagari | ScriptTag::Common => TextDirection::Ltr,
        }
    }
}

/// OpenType feature toggle (e.g. `liga=0` or `liga=1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeatureSetting {
    pub tag: [u8; 4],
    pub enabled: bool,
}

impl FeatureSetting {
    pub fn new(tag: [u8; 4], enabled: bool) -> Self {
        Self { tag, enabled }
    }

    pub fn from_tag_str(tag_str: &str, enabled: bool) -> Result<Self, TextError> {
        let bytes = tag_str.as_bytes();
        if bytes.len() != 4 || !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b' ') {
            return Err(TextError::InvalidArg(format!(
                "OpenType feature tag must be 4 ASCII chars: {tag_str}"
            )));
        }
        Ok(Self {
            tag: [bytes[0], bytes[1], bytes[2], bytes[3]],
            enabled,
        })
    }
}

/// A shaped glyph in font units (visual order as returned by `rustybuzz`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapedGlyph {
    pub glyph_id: u16,
    pub cluster: u32,
    pub x_advance: i32,
    pub y_advance: i32,
    pub x_offset: i32,
    pub y_offset: i32,
}

/// Shapes a UTF-8 text run using `rustybuzz` with explicit script, direction, and features.
pub fn shape_run(
    font: &FontFace,
    text: &str,
    script_tag: ScriptTag,
    direction: TextDirection,
    features: &[FeatureSetting],
) -> Result<Vec<ShapedGlyph>, TextError> {
    if text.is_empty() {
        return Ok(Vec::new());
    }

    let buzz_face = font.buzz_face()?;
    let mut buffer = UnicodeBuffer::new();
    buffer.push_str(text);
    buffer.set_script(script_tag.to_rb_script());
    buffer.set_direction(match direction {
        TextDirection::Ltr => Direction::LeftToRight,
        TextDirection::Rtl => Direction::RightToLeft,
    });

    let rb_features: Vec<Feature> = features
        .iter()
        .map(|f| Feature::new(Tag::from_bytes(&f.tag), u32::from(f.enabled), ..))
        .collect();

    let glyph_buffer = rustybuzz::shape(&buzz_face, &rb_features, buffer);
    let infos = glyph_buffer.glyph_infos();
    let positions = glyph_buffer.glyph_positions();

    let mut out = Vec::with_capacity(infos.len());
    for (info, pos) in infos.iter().zip(positions.iter()) {
        out.push(ShapedGlyph {
            glyph_id: info.glyph_id as u16,
            cluster: info.cluster,
            x_advance: pos.x_advance,
            y_advance: pos.y_advance,
            x_offset: pos.x_offset,
            y_offset: pos.y_offset,
        });
    }
    Ok(out)
}
