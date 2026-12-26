//! Node `1.4` (`text`): font loading, OpenType shaping, UAX #9 bidi, deterministic
//! glyph outline coverage rasterization, rich-text layout, 1M-line virtualized viewport,
//! versioned `bwtext 1` wire format, and opaque-handle C ABI.

pub mod bidi;
pub mod breaks;
pub mod doc;
pub mod draw;
pub mod edit_distance;
pub mod error;
pub mod fallback;
pub mod ffi;
pub mod font;
pub mod hyphenate;
pub mod image;
pub mod layout;
pub mod list_numbering;
pub mod ngram_similarity;
pub mod raster;
pub mod shape;
pub mod soundex;
pub mod tab_stops;
pub mod viewport;
pub mod wire;

/// Studio Grid, a plain font with the characters of ASCII, for interfaces.
pub const UI_FONT: &[u8] = include_bytes!("../ui.ttf");
