use std::cell::RefCell;

use rustybuzz::{Direction, Feature, Language, Script, UnicodeBuffer, script};
use ttf_parser::Tag;

use crate::error::TextError;
use crate::font::FontFace;

thread_local! {
    static SHAPE_BUFFER: RefCell<Option<UnicodeBuffer>> = const { RefCell::new(None) };
}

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
    /// Signs that every script uses.
    Common,
    /// Any other script. Its name is that of the Unicode standard.
    Other(unicode_script::Script),
}

impl ScriptTag {
    pub fn name(self) -> &'static str {
        match self {
            ScriptTag::Latin => "Latin",
            ScriptTag::Arabic => "Arabic",
            ScriptTag::Hebrew => "Hebrew",
            ScriptTag::Devanagari => "Devanagari",
            ScriptTag::Common => "Common",
            ScriptTag::Other(script) => script.full_name(),
        }
    }

    pub fn from_name(s: &str) -> Result<Self, TextError> {
        match s.to_ascii_lowercase().as_str() {
            "latin" | "latn" => Ok(ScriptTag::Latin),
            "arabic" | "arab" => Ok(ScriptTag::Arabic),
            "hebrew" | "hebr" => Ok(ScriptTag::Hebrew),
            "devanagari" | "deva" | "dev2" => Ok(ScriptTag::Devanagari),
            "common" | "zyyy" => Ok(ScriptTag::Common),
            _ => unicode_script::Script::from_full_name(s)
                .or_else(|| unicode_script::Script::from_short_name(s))
                .map(ScriptTag::Other)
                .ok_or_else(|| TextError::InvalidArg(format!("unknown script: {s}"))),
        }
    }

    pub fn to_rb_script(self) -> Script {
        match self {
            ScriptTag::Latin => script::LATIN,
            ScriptTag::Arabic => script::ARABIC,
            ScriptTag::Hebrew => script::HEBREW,
            ScriptTag::Devanagari => script::DEVANAGARI,
            ScriptTag::Common => script::COMMON,
            ScriptTag::Other(other) => {
                let tag = Tag(other.as_iso15924_tag());
                Script::from_iso15924_tag(tag).unwrap_or(script::COMMON)
            }
        }
    }

    pub fn default_direction(self) -> TextDirection {
        match self {
            ScriptTag::Arabic | ScriptTag::Hebrew => TextDirection::Rtl,
            ScriptTag::Other(other) if is_right_to_left(other) => TextDirection::Rtl,
            _ => TextDirection::Ltr,
        }
    }
}

/// Scripts besides Arabic and Hebrew that games may meet and that run to the left.
fn is_right_to_left(script: unicode_script::Script) -> bool {
    use unicode_script::Script::{Adlam, Hanifi_Rohingya, Nko, Samaritan, Syriac, Thaana};
    matches!(
        script,
        Adlam | Hanifi_Rohingya | Nko | Samaritan | Syriac | Thaana
    )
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
        if bytes.len() != 4
            || !bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b' ')
        {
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
    shape_run_in(font, text, (script_tag, ""), direction, features)
}

/// Like [`shape_run`], in the forms that a language prefers where a font has several: Chinese and
/// Japanese write some letters differently, and so do Serbian and Russian. `language` is a tag like
/// `zh-Hant`, or empty.
pub fn shape_run_in(
    font: &FontFace,
    text: &str,
    (script_tag, language): (ScriptTag, &str),
    direction: TextDirection,
    features: &[FeatureSetting],
) -> Result<Vec<ShapedGlyph>, TextError> {
    if text.is_empty() {
        return Ok(Vec::new());
    }

    let buzz_face = font.buzz_face_ref()?;
    let rb_script = script_tag.to_rb_script();
    let rb_dir = match direction {
        TextDirection::Ltr => Direction::LeftToRight,
        TextDirection::Rtl => Direction::RightToLeft,
    };
    let parsed_lang: Option<Language> = if language.is_empty() {
        None
    } else {
        language.parse().ok()
    };

    let mut buffer = SHAPE_BUFFER
        .with(|cell| cell.borrow_mut().take())
        .unwrap_or_default();
    buffer.push_str(text);
    buffer.set_script(rb_script);
    if let Some(ref lang) = parsed_lang {
        buffer.set_language(lang.clone());
    }
    buffer.set_direction(rb_dir);

    let glyph_buffer = if features.is_empty() {
        let plan = font.default_shape_plan(rb_dir, rb_script, parsed_lang.as_ref())?;
        rustybuzz::shape_with_plan(buzz_face, &plan, buffer)
    } else {
        let rb_features: Vec<Feature> = features
            .iter()
            .map(|f| Feature::new(Tag::from_bytes(&f.tag), u32::from(f.enabled), ..))
            .collect();
        rustybuzz::shape(buzz_face, &rb_features, buffer)
    };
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
    let cleared = glyph_buffer.clear();
    SHAPE_BUFFER.with(|cell| {
        *cell.borrow_mut() = Some(cleared);
    });
    Ok(out)
}
