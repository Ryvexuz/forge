//! Deterministic, std-only OpenType SFNT fixture generator for Node 1.4 (`text`).
//! Produces 5 self-contained, spec-valid `.ttf` fonts with real `GSUB`, `cmap` (format 4),
//! `glyf`, `loca`, `hmtx`, `hhea`, `head`, `maxp`, `OS/2`, `name`, and `post` tables.

use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct Point {
    pub x: i16,
    pub y: i16,
    pub on_curve: bool,
}

#[derive(Debug, Clone)]
pub struct GlyphSpec {
    pub advance: u16,
    pub contours: Vec<Vec<Point>>,
}

#[derive(Debug, Clone)]
pub struct SingleSubRule {
    pub from: u16,
    pub to: u16,
}

#[derive(Debug, Clone)]
pub struct LigatureRule {
    pub components: Vec<u16>, // length >= 2
    pub ligature_glyph: u16,
}

#[derive(Debug, Clone)]
pub enum GsubLookupSpec {
    Single(Vec<SingleSubRule>),
    Ligature(Vec<LigatureRule>),
}

#[derive(Debug, Clone)]
pub struct FontSpec {
    pub file_name: &'static str,
    pub family: &'static str,
    pub subfamily: &'static str,
    pub weight_class: u16,
    pub is_bold: bool,
    pub units_per_em: u16,
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
    pub glyphs: Vec<GlyphSpec>,
    pub cmap: BTreeMap<u16, u16>,
    pub gsub_scripts: Vec<[u8; 4]>,
    /// `(feature_tag, lookup_indices)`
    pub gsub_features: Vec<([u8; 4], Vec<u16>)>,
    pub gsub_lookups: Vec<GsubLookupSpec>,
}

/// Known glyph IDs and codepoints for `latin_regular.ttf` and `latin_bold.ttf`.
#[allow(dead_code)]
pub mod latin_ids {
    pub const GID_NOTDEF: u16 = 0;
    pub const GID_SPACE: u16 = 1;
    // Printable ASCII 0x21..=0x7E -> glyph IDs 2..=95 (gid = cp - 0x21 + 2)
    pub const fn ascii_gid(cp: u16) -> u16 {
        cp - 0x21 + 2
    }
    pub const GID_FI: u16 = 96;
    pub const GID_FFI: u16 = 97;
    pub const GID_FL: u16 = 98;
    pub const TOTAL_GLYPHS: u16 = 99;
}

/// Known glyph IDs for `arabic.ttf`.
#[allow(dead_code)]
pub mod arabic_ids {
    pub const GID_NOTDEF: u16 = 0;
    pub const GID_SPACE: u16 = 1;
    // Digits 0..9 -> 2..=11
    pub const fn digit_gid(d: u16) -> u16 {
        2 + d
    }
    // Base isolated Arabic letters:
    pub const GID_ALEF: u16 = 12; // U+0627 (right-joining)
    pub const GID_BEH: u16 = 13;  // U+0628 (dual)
    pub const GID_TEH: u16 = 14;  // U+062A (dual)
    pub const GID_JEEM: u16 = 15; // U+062C (dual)
    pub const GID_HAH: u16 = 16;  // U+062D (dual)
    pub const GID_DAL: u16 = 17;  // U+062F (right)
    pub const GID_REH: u16 = 18;  // U+0631 (right)
    pub const GID_SEEN: u16 = 19; // U+0633 (dual)
    pub const GID_AIN: u16 = 20;  // U+0639 (dual)
    pub const GID_KAF: u16 = 21;  // U+0643 (dual)
    pub const GID_LAM: u16 = 22;  // U+0644 (dual)
    pub const GID_MEEM: u16 = 23; // U+0645 (dual)
    pub const GID_NOON: u16 = 24; // U+0646 (dual)
    pub const GID_HEH: u16 = 25;  // U+0647 (dual)
    pub const GID_WAW: u16 = 26;  // U+0648 (right)
    pub const GID_YEH: u16 = 27;  // U+064A (dual)

    // Contextual forms:
    pub const GID_ALEF_FINA: u16 = 28;
    pub const GID_BEH_INIT: u16 = 29;
    pub const GID_BEH_MEDI: u16 = 30;
    pub const GID_BEH_FINA: u16 = 31;
    pub const GID_TEH_INIT: u16 = 32;
    pub const GID_TEH_MEDI: u16 = 33;
    pub const GID_TEH_FINA: u16 = 34;
    pub const GID_JEEM_INIT: u16 = 35;
    pub const GID_JEEM_MEDI: u16 = 36;
    pub const GID_JEEM_FINA: u16 = 37;
    pub const GID_HAH_INIT: u16 = 38;
    pub const GID_HAH_MEDI: u16 = 39;
    pub const GID_HAH_FINA: u16 = 40;
    pub const GID_DAL_FINA: u16 = 41;
    pub const GID_REH_FINA: u16 = 42;
    pub const GID_SEEN_INIT: u16 = 43;
    pub const GID_SEEN_MEDI: u16 = 44;
    pub const GID_SEEN_FINA: u16 = 45;
    pub const GID_AIN_INIT: u16 = 46;
    pub const GID_AIN_MEDI: u16 = 47;
    pub const GID_AIN_FINA: u16 = 48;
    pub const GID_KAF_INIT: u16 = 49;
    pub const GID_KAF_MEDI: u16 = 50;
    pub const GID_KAF_FINA: u16 = 51;
    pub const GID_LAM_INIT: u16 = 52;
    pub const GID_LAM_MEDI: u16 = 53;
    pub const GID_LAM_FINA: u16 = 54;
    pub const GID_MEEM_INIT: u16 = 55;
    pub const GID_MEEM_MEDI: u16 = 56;
    pub const GID_MEEM_FINA: u16 = 57;
    pub const GID_NOON_INIT: u16 = 58;
    pub const GID_NOON_MEDI: u16 = 59;
    pub const GID_NOON_FINA: u16 = 60;
    pub const GID_HEH_INIT: u16 = 61;
    pub const GID_HEH_MEDI: u16 = 62;
    pub const GID_HEH_FINA: u16 = 63;
    pub const GID_WAW_FINA: u16 = 64;
    pub const GID_YEH_INIT: u16 = 65;
    pub const GID_YEH_MEDI: u16 = 66;
    pub const GID_YEH_FINA: u16 = 67;

    // Lam-Alef ligatures:
    pub const GID_LAM_ALEF_ISOL: u16 = 68;
    pub const GID_LAM_ALEF_FINA: u16 = 69;

    pub const TOTAL_GLYPHS: u16 = 70;
}

/// Known glyph IDs for `hebrew.ttf`.
#[allow(dead_code)]
pub mod hebrew_ids {
    pub const GID_NOTDEF: u16 = 0;
    pub const GID_SPACE: u16 = 1;
    // Hebrew U+05D0..=U+05EA (27 letters) -> glyph IDs 2..=28
    pub const fn hebrew_gid(cp: u16) -> u16 {
        2 + (cp - 0x05D0)
    }
    pub const TOTAL_GLYPHS: u16 = 29;
}

/// Known glyph IDs for `devanagari.ttf`.
#[allow(dead_code)]
pub mod deva_ids {
    pub const GID_NOTDEF: u16 = 0;
    pub const GID_SPACE: u16 = 1;
    pub const GID_ANUSVARA: u16 = 2; // U+0902
    pub const GID_A: u16 = 3;         // U+0905
    pub const GID_AA: u16 = 4;        // U+0906
    pub const GID_I: u16 = 5;         // U+0907
    pub const GID_U: u16 = 6;         // U+0909
    pub const GID_E: u16 = 7;         // U+090F
    pub const GID_KA: u16 = 8;        // U+0915
    pub const GID_KHA: u16 = 9;       // U+0916
    pub const GID_GA: u16 = 10;       // U+0917
    pub const GID_CHA: u16 = 11;      // U+091A
    pub const GID_JA: u16 = 12;       // U+091C
    pub const GID_TA: u16 = 13;       // U+0924
    pub const GID_DA: u16 = 14;       // U+0926
    pub const GID_NA: u16 = 15;       // U+0928
    pub const GID_PA: u16 = 16;       // U+092A
    pub const GID_BA: u16 = 17;       // U+092C
    pub const GID_BHA: u16 = 18;      // U+092D
    pub const GID_MA: u16 = 19;       // U+092E
    pub const GID_YA: u16 = 20;       // U+092F
    pub const GID_RA: u16 = 21;       // U+0930
    pub const GID_LA: u16 = 22;       // U+0932
    pub const GID_VA: u16 = 23;       // U+0935
    pub const GID_SHA: u16 = 24;      // U+0936
    pub const GID_SSA: u16 = 25;      // U+0937
    pub const GID_SA: u16 = 26;       // U+0938
    pub const GID_HA: u16 = 27;       // U+0939
    pub const GID_MATRA_AA: u16 = 28; // U+093E
    pub const GID_MATRA_I: u16 = 29;  // U+093F
    pub const GID_MATRA_II: u16 = 30; // U+0940
    pub const GID_MATRA_U: u16 = 31;  // U+0941
    pub const GID_MATRA_E: u16 = 32;  // U+0947
    pub const GID_MATRA_O: u16 = 33;  // U+094B
    pub const GID_VIRAMA: u16 = 34;   // U+094D
    // Conjunct ligatures:
    pub const GID_KSSA: u16 = 35;     // Ka + Virama + Ssa
    pub const GID_TRA: u16 = 36;      // Ta + Virama + Ra
    pub const GID_STA: u16 = 37;      // Sa + Virama + Ta
    pub const TOTAL_GLYPHS: u16 = 38;
}

#[allow(dead_code)]
pub struct BuiltFont {
    pub file_name: &'static str,
    pub family: &'static str,
    pub units_per_em: u16,
    pub num_glyphs: u16,
    pub bytes: Vec<u8>,
    pub sample_cmap: Vec<(char, u16)>,
}

pub fn build_all_fonts() -> Vec<BuiltFont> {
    let specs = vec![
        spec_latin(false),
        spec_latin(true),
        spec_arabic(),
        spec_hebrew(),
        spec_devanagari(),
    ];

    specs
        .into_iter()
        .map(|spec| {
            let sample_cmap = pick_sample_cmap(&spec);
            let bytes = encode_sfnt(&spec);
            BuiltFont {
                file_name: spec.file_name,
                family: spec.family,
                units_per_em: spec.units_per_em,
                num_glyphs: spec.glyphs.len() as u16,
                bytes,
                sample_cmap,
            }
        })
        .collect()
}

fn pick_sample_cmap(spec: &FontSpec) -> Vec<(char, u16)> {
    let candidates: &[char] = match spec.file_name {
        "latin_regular.ttf" | "latin_bold.ttf" => &['A', 'f', 'i', 'l', 'z'],
        "arabic.ttf" => &['\u{0627}', '\u{0628}', '\u{0633}', '\u{0644}', '\u{0645}'],
        "hebrew.ttf" => &['\u{05D0}', '\u{05D1}', '\u{05DC}', '\u{05DE}', '\u{05EA}'],
        "devanagari.ttf" => &['\u{0915}', '\u{0924}', '\u{0930}', '\u{0938}', '\u{094D}'],
        _ => &[],
    };
    candidates
        .iter()
        .filter_map(|&ch| spec.cmap.get(&(ch as u16)).map(|&g| (ch, g)))
        .collect()
}

fn rect_contour(x0: i16, y0: i16, x1: i16, y1: i16) -> Vec<Point> {
    // Clockwise outer contour in TrueType Y-up space.
    vec![
        Point { x: x0, y: y0, on_curve: true },
        Point { x: x0, y: y1, on_curve: true },
        Point { x: x1, y: y1, on_curve: true },
        Point { x: x1, y: y0, on_curve: true },
    ]
}

fn ccw_rect_contour(x0: i16, y0: i16, x1: i16, y1: i16) -> Vec<Point> {
    // Counter-clockwise inner cutout contour.
    vec![
        Point { x: x0, y: y0, on_curve: true },
        Point { x: x1, y: y0, on_curve: true },
        Point { x: x1, y: y1, on_curve: true },
        Point { x: x0, y: y1, on_curve: true },
    ]
}

fn make_notdef_glyph(sw: i16) -> GlyphSpec {
    GlyphSpec {
        advance: 600,
        contours: vec![
            rect_contour(60, 0, 540, 700),
            ccw_rect_contour(60 + sw, sw, 540 - sw, 700 - sw),
        ],
    }
}

fn spec_latin(bold: bool) -> FontSpec {
    use latin_ids::*;
    let sw: i16 = if bold { 110 } else { 70 };
    let mut glyphs = Vec::with_capacity(TOTAL_GLYPHS as usize);
    glyphs.push(make_notdef_glyph(sw));
    glyphs.push(GlyphSpec {
        advance: 280,
        contours: Vec::new(),
    });

    let mut cmap = BTreeMap::new();
    cmap.insert(0x0020, GID_SPACE);

    for cp in 0x0021u16..=0x007Eu16 {
        let gid = ascii_gid(cp);
        cmap.insert(cp, gid);
        glyphs.push(make_latin_glyph(cp as u8 as char, sw));
    }

    // Ligature `fi`: connected stem + top arch joining f into i + shared crossbar!
    glyphs.push(GlyphSpec {
        advance: 560,
        contours: vec![
            // Left 'f' stem + arch bridging over to 'i' stem
            vec![
                Point { x: 70, y: 0, on_curve: true },
                Point { x: 70, y: 660, on_curve: true },
                Point { x: 160, y: 740, on_curve: true },
                Point { x: 430, y: 740, on_curve: true },
                Point { x: 430, y: 480, on_curve: true },
                Point { x: 430 - sw, y: 480, on_curve: true },
                Point { x: 430 - sw, y: 660, on_curve: true },
                Point { x: 70 + sw, y: 660, on_curve: true },
                Point { x: 70 + sw, y: 0, on_curve: true },
            ],
            // Lower stem of 'i'
            rect_contour(430 - sw, 0, 430, 460),
            // Continuous crossbar
            rect_contour(30, 400, 480, 400 + sw),
        ],
    });

    // Ligature `ffi`: double-f arch into i
    glyphs.push(GlyphSpec {
        advance: 800,
        contours: vec![
            rect_contour(70, 0, 70 + sw, 720),
            rect_contour(280, 0, 280 + sw, 720),
            rect_contour(70, 650, 670, 720),
            rect_contour(670 - sw, 0, 670, 720),
            rect_contour(30, 400, 720, 400 + sw),
        ],
    });

    // Ligature `fl`: f arch into tall l stem
    glyphs.push(GlyphSpec {
        advance: 580,
        contours: vec![
            rect_contour(70, 0, 70 + sw, 720),
            rect_contour(70, 650, 460, 720),
            rect_contour(460 - sw, 0, 460, 720),
            rect_contour(30, 400, 320, 400 + sw),
        ],
    });

    assert_eq!(glyphs.len(), TOTAL_GLYPHS as usize);

    let gsub_lookups = vec![GsubLookupSpec::Ligature(vec![
        // Longest first per first glyph (`f`).
        LigatureRule {
            components: vec![ascii_gid(b'f' as u16), ascii_gid(b'f' as u16), ascii_gid(b'i' as u16)],
            ligature_glyph: GID_FFI,
        },
        LigatureRule {
            components: vec![ascii_gid(b'f' as u16), ascii_gid(b'i' as u16)],
            ligature_glyph: GID_FI,
        },
        LigatureRule {
            components: vec![ascii_gid(b'f' as u16), ascii_gid(b'l' as u16)],
            ligature_glyph: GID_FL,
        },
    ])];

    FontSpec {
        file_name: if bold { "latin_bold.ttf" } else { "latin_regular.ttf" },
        family: if bold { "ForgeLatinBold" } else { "ForgeLatin" },
        subfamily: if bold { "Bold" } else { "Regular" },
        weight_class: if bold { 700 } else { 400 },
        is_bold: bold,
        units_per_em: 1000,
        ascender: 800,
        descender: -200,
        line_gap: 100,
        glyphs,
        cmap,
        gsub_scripts: vec![*b"DFLT", *b"latn"],
        gsub_features: vec![(*b"liga", vec![0])],
        gsub_lookups,
    }
}

fn make_latin_glyph(ch: char, sw: i16) -> GlyphSpec {
    let mut contours = Vec::new();
    let adv: u16 = match ch {
        'i' | 'l' | '!' | '.' | ',' | ':' | ';' | '|' | '\'' => 300,
        'f' | 'r' | 't' | 'j' => 360,
        'm' | 'w' | 'M' | 'W' => 720,
        _ => 540,
    };

    match ch {
        'f' => {
            contours.push(rect_contour(110, 0, 110 + sw, 720));
            contours.push(rect_contour(110, 650, 310, 720));
            contours.push(rect_contour(50, 400, 290, 400 + sw));
        }
        'i' => {
            contours.push(rect_contour(110, 0, 110 + sw, 480));
            contours.push(rect_contour(110, 560, 110 + sw, 560 + sw));
        }
        'l' => {
            contours.push(rect_contour(110, 0, 110 + sw, 720));
        }
        'o' | 'O' | '0' => {
            let h = if ch == 'o' { 500 } else { 700 };
            contours.push(rect_contour(60, 0, 480, h));
            contours.push(ccw_rect_contour(60 + sw, sw, 480 - sw, h - sw));
        }
        'e' => {
            contours.push(rect_contour(60, 0, 460, 500));
            contours.push(ccw_rect_contour(60 + sw, sw, 460 - sw, 220));
            contours.push(ccw_rect_contour(60 + sw, 220 + sw, 460 - sw, 500 - sw));
            contours.push(rect_contour(380, 70, 460, 160));
        }
        'a' => {
            contours.push(rect_contour(60, 0, 460, 500));
            contours.push(ccw_rect_contour(60 + sw, sw, 460 - sw, 230));
            contours.push(ccw_rect_contour(60, 230 + sw, 460 - sw, 500 - sw));
        }
        'c' | 'C' => {
            let h = if ch == 'c' { 500 } else { 700 };
            contours.push(rect_contour(60, 0, 60 + sw, h));
            contours.push(rect_contour(60, h - sw, 460, h));
            contours.push(rect_contour(60, 0, 460, sw));
        }
        'H' => {
            contours.push(rect_contour(60, 0, 60 + sw, 700));
            contours.push(rect_contour(480 - sw, 0, 480, 700));
            contours.push(rect_contour(60, 310, 480, 310 + sw));
        }
        'A' => {
            contours.push(rect_contour(60, 0, 60 + sw, 700));
            contours.push(rect_contour(480 - sw, 0, 480, 700));
            contours.push(rect_contour(60, 700 - sw, 480, 700));
            contours.push(rect_contour(60, 300, 480, 300 + sw));
        }
        'W' | 'w' => {
            let h = if ch == 'W' { 700 } else { 500 };
            contours.push(rect_contour(50, 0, 50 + sw, h));
            contours.push(rect_contour(320, 0, 320 + sw, h - 140));
            contours.push(rect_contour(650 - sw, 0, 650, h));
            contours.push(rect_contour(50, 0, 650, sw));
        }
        'M' | 'm' => {
            let h = if ch == 'M' { 700 } else { 500 };
            contours.push(rect_contour(50, 0, 50 + sw, h));
            contours.push(rect_contour(320, 140, 320 + sw, h));
            contours.push(rect_contour(650 - sw, 0, 650, h));
            contours.push(rect_contour(50, h - sw, 650, h));
        }
        '.' | ',' => {
            contours.push(rect_contour(90, 0, 90 + sw, sw + 20));
        }
        '-' => {
            contours.push(rect_contour(80, 240, 440, 240 + sw));
        }
        _ => {
            // Distinct deterministic glyph shape per ASCII codepoint so glyphs look distinct.
            let cp = ch as i16;
            let h = if ch.is_ascii_uppercase() || ch.is_ascii_digit() { 700 } else { 500 };
            let r = (adv as i16) - 60;
            contours.push(rect_contour(60, 0, 60 + sw, h));
            if cp % 2 == 0 {
                contours.push(rect_contour(60, h - sw, r, h));
            }
            if cp % 3 == 0 {
                contours.push(rect_contour(r - sw, 0, r, h));
            }
            if cp % 5 == 0 || ch.is_ascii_digit() {
                contours.push(rect_contour(60, 0, r, sw));
            }
            contours.push(rect_contour(60, h / 2 - sw / 2, r - 40, h / 2 + sw / 2));
        }
    }

    GlyphSpec {
        advance: adv,
        contours,
    }
}

fn spec_arabic() -> FontSpec {
    use arabic_ids::*;
    let sw = 65i16;
    let mut glyphs = Vec::with_capacity(TOTAL_GLYPHS as usize);
    glyphs.push(make_notdef_glyph(sw));
    glyphs.push(GlyphSpec {
        advance: 260,
        contours: Vec::new(),
    });

    let mut cmap = BTreeMap::new();
    cmap.insert(0x0020, GID_SPACE);

    // Digits 0..9
    for d in 0..10u16 {
        cmap.insert(0x0030 + d, digit_gid(d));
        glyphs.push(make_latin_glyph((b'0' + d as u8) as char, sw));
    }

    let arabic_cps: &[(u16, u16)] = &[
        (0x0627, GID_ALEF),
        (0x0628, GID_BEH),
        (0x062A, GID_TEH),
        (0x062C, GID_JEEM),
        (0x062D, GID_HAH),
        (0x062F, GID_DAL),
        (0x0631, GID_REH),
        (0x0633, GID_SEEN),
        (0x0639, GID_AIN),
        (0x0643, GID_KAF),
        (0x0644, GID_LAM),
        (0x0645, GID_MEEM),
        (0x0646, GID_NOON),
        (0x0647, GID_HEH),
        (0x0648, GID_WAW),
        (0x064A, GID_YEH),
    ];

    // Resize to TOTAL_GLYPHS first.
    glyphs.resize(
        TOTAL_GLYPHS as usize,
        GlyphSpec {
            advance: 480,
            contours: Vec::new(),
        },
    );

    for &(cp, gid) in arabic_cps {
        cmap.insert(cp, gid);
        glyphs[gid as usize] = make_arabic_glyph(gid, 0);
    }

    let init_rules = vec![
        SingleSubRule { from: GID_BEH, to: GID_BEH_INIT },
        SingleSubRule { from: GID_TEH, to: GID_TEH_INIT },
        SingleSubRule { from: GID_JEEM, to: GID_JEEM_INIT },
        SingleSubRule { from: GID_HAH, to: GID_HAH_INIT },
        SingleSubRule { from: GID_SEEN, to: GID_SEEN_INIT },
        SingleSubRule { from: GID_AIN, to: GID_AIN_INIT },
        SingleSubRule { from: GID_KAF, to: GID_KAF_INIT },
        SingleSubRule { from: GID_LAM, to: GID_LAM_INIT },
        SingleSubRule { from: GID_MEEM, to: GID_MEEM_INIT },
        SingleSubRule { from: GID_NOON, to: GID_NOON_INIT },
        SingleSubRule { from: GID_HEH, to: GID_HEH_INIT },
        SingleSubRule { from: GID_YEH, to: GID_YEH_INIT },
    ];
    let medi_rules = vec![
        SingleSubRule { from: GID_BEH, to: GID_BEH_MEDI },
        SingleSubRule { from: GID_TEH, to: GID_TEH_MEDI },
        SingleSubRule { from: GID_JEEM, to: GID_JEEM_MEDI },
        SingleSubRule { from: GID_HAH, to: GID_HAH_MEDI },
        SingleSubRule { from: GID_SEEN, to: GID_SEEN_MEDI },
        SingleSubRule { from: GID_AIN, to: GID_AIN_MEDI },
        SingleSubRule { from: GID_KAF, to: GID_KAF_MEDI },
        SingleSubRule { from: GID_LAM, to: GID_LAM_MEDI },
        SingleSubRule { from: GID_MEEM, to: GID_MEEM_MEDI },
        SingleSubRule { from: GID_NOON, to: GID_NOON_MEDI },
        SingleSubRule { from: GID_HEH, to: GID_HEH_MEDI },
        SingleSubRule { from: GID_YEH, to: GID_YEH_MEDI },
    ];
    let fina_rules = vec![
        SingleSubRule { from: GID_ALEF, to: GID_ALEF_FINA },
        SingleSubRule { from: GID_BEH, to: GID_BEH_FINA },
        SingleSubRule { from: GID_TEH, to: GID_TEH_FINA },
        SingleSubRule { from: GID_JEEM, to: GID_JEEM_FINA },
        SingleSubRule { from: GID_HAH, to: GID_HAH_FINA },
        SingleSubRule { from: GID_DAL, to: GID_DAL_FINA },
        SingleSubRule { from: GID_REH, to: GID_REH_FINA },
        SingleSubRule { from: GID_SEEN, to: GID_SEEN_FINA },
        SingleSubRule { from: GID_AIN, to: GID_AIN_FINA },
        SingleSubRule { from: GID_KAF, to: GID_KAF_FINA },
        SingleSubRule { from: GID_LAM, to: GID_LAM_FINA },
        SingleSubRule { from: GID_MEEM, to: GID_MEEM_FINA },
        SingleSubRule { from: GID_NOON, to: GID_NOON_FINA },
        SingleSubRule { from: GID_HEH, to: GID_HEH_FINA },
        SingleSubRule { from: GID_WAW, to: GID_WAW_FINA },
        SingleSubRule { from: GID_YEH, to: GID_YEH_FINA },
    ];

    for r in &init_rules {
        glyphs[r.to as usize] = make_arabic_glyph(r.from, 1);
    }
    for r in &medi_rules {
        glyphs[r.to as usize] = make_arabic_glyph(r.from, 2);
    }
    for r in &fina_rules {
        glyphs[r.to as usize] = make_arabic_glyph(r.from, 3);
    }

    // Lam-Alef isolated & final ligature glyphs (crossed diagonal strokes).
    glyphs[GID_LAM_ALEF_ISOL as usize] = GlyphSpec {
        advance: 560,
        contours: vec![
            rect_contour(80, 120, 480, 190),
            rect_contour(110, 190, 180, 680),
            rect_contour(360, 190, 430, 680),
            rect_contour(180, 320, 360, 390),
        ],
    };
    glyphs[GID_LAM_ALEF_FINA as usize] = GlyphSpec {
        advance: 560,
        contours: vec![
            rect_contour(80, 120, 560, 190),
            rect_contour(110, 190, 180, 680),
            rect_contour(360, 190, 430, 680),
            rect_contour(180, 320, 360, 390),
        ],
    };

    let gsub_lookups = vec![
        GsubLookupSpec::Single(init_rules),
        GsubLookupSpec::Single(medi_rules),
        GsubLookupSpec::Single(fina_rules),
        GsubLookupSpec::Ligature(vec![
            LigatureRule {
                components: vec![GID_LAM_INIT, GID_ALEF_FINA],
                ligature_glyph: GID_LAM_ALEF_ISOL,
            },
            LigatureRule {
                components: vec![GID_LAM_MEDI, GID_ALEF_FINA],
                ligature_glyph: GID_LAM_ALEF_FINA,
            },
            LigatureRule {
                components: vec![GID_LAM, GID_ALEF],
                ligature_glyph: GID_LAM_ALEF_ISOL,
            },
        ]),
    ];

    FontSpec {
        file_name: "arabic.ttf",
        family: "ForgeArabic",
        subfamily: "Regular",
        weight_class: 400,
        is_bold: false,
        units_per_em: 1000,
        ascender: 800,
        descender: -200,
        line_gap: 100,
        glyphs,
        cmap,
        gsub_scripts: vec![*b"DFLT", *b"arab"],
        // Alphabetically sorted by tag!
        gsub_features: vec![
            (*b"fina", vec![2]),
            (*b"init", vec![0]),
            (*b"medi", vec![1]),
            (*b"rlig", vec![3]),
        ],
        gsub_lookups,
    }
}

fn make_arabic_glyph(base_gid: u16, pos_kind: u8) -> GlyphSpec {
    use arabic_ids::*;
    // pos_kind: 0=isol, 1=init (connects left), 2=medi (connects both), 3=fina (connects right)
    let adv = 480u16;
    let mut contours = Vec::new();
    let baseline_y = 140i16;
    let x_left = if pos_kind == 1 || pos_kind == 2 { 0 } else { 70 };
    let x_right = if pos_kind == 2 || pos_kind == 3 { adv as i16 } else { 410 };

    match base_gid {
        GID_ALEF => {
            contours.push(rect_contour(200, baseline_y, 270, 680));
            if pos_kind == 3 {
                contours.push(rect_contour(200, baseline_y, x_right, baseline_y + 65));
            }
        }
        GID_LAM => {
            contours.push(rect_contour(x_left, baseline_y, x_right, baseline_y + 65));
            contours.push(rect_contour(280, baseline_y, 350, 680));
        }
        GID_SEEN => {
            contours.push(rect_contour(x_left, baseline_y, x_right, baseline_y + 65));
            contours.push(rect_contour(120, baseline_y + 65, 175, 340));
            contours.push(rect_contour(220, baseline_y + 65, 275, 340));
            contours.push(rect_contour(320, baseline_y + 65, 375, 340));
        }
        GID_BEH => {
            contours.push(rect_contour(x_left, baseline_y, x_right, baseline_y + 65));
            contours.push(rect_contour(90, baseline_y + 65, 150, 290));
            contours.push(rect_contour(330, baseline_y + 65, 390, 290));
            // Dot below
            contours.push(rect_contour(210, 20, 270, 80));
        }
        GID_TEH => {
            contours.push(rect_contour(x_left, baseline_y, x_right, baseline_y + 65));
            contours.push(rect_contour(90, baseline_y + 65, 150, 290));
            contours.push(rect_contour(330, baseline_y + 65, 390, 290));
            // Two dots above
            contours.push(rect_contour(170, 350, 225, 405));
            contours.push(rect_contour(255, 350, 310, 405));
        }
        GID_MEEM => {
            contours.push(rect_contour(x_left, baseline_y, x_right, baseline_y + 65));
            contours.push(rect_contour(160, baseline_y, 320, 360));
            contours.push(ccw_rect_contour(210, baseline_y + 65, 270, 300));
        }
        _ => {
            contours.push(rect_contour(x_left, baseline_y, x_right, baseline_y + 65));
            let h = 280 + ((base_gid as i16 % 4) * 70);
            contours.push(rect_contour(140, baseline_y + 65, 340, h));
        }
    }

    GlyphSpec {
        advance: adv,
        contours,
    }
}

fn spec_hebrew() -> FontSpec {
    use hebrew_ids::*;
    let sw = 70i16;
    let mut glyphs = Vec::with_capacity(TOTAL_GLYPHS as usize);
    glyphs.push(make_notdef_glyph(sw));
    glyphs.push(GlyphSpec {
        advance: 260,
        contours: Vec::new(),
    });

    let mut cmap = BTreeMap::new();
    cmap.insert(0x0020, GID_SPACE);

    for cp in 0x05D0u16..=0x05EAu16 {
        let gid = hebrew_gid(cp);
        cmap.insert(cp, gid);
        glyphs.push(make_hebrew_glyph(cp));
    }

    FontSpec {
        file_name: "hebrew.ttf",
        family: "ForgeHebrew",
        subfamily: "Regular",
        weight_class: 400,
        is_bold: false,
        units_per_em: 1000,
        ascender: 800,
        descender: -200,
        line_gap: 100,
        glyphs,
        cmap,
        gsub_scripts: Vec::new(),
        gsub_features: Vec::new(),
        gsub_lookups: Vec::new(),
    }
}

fn make_hebrew_glyph(cp: u16) -> GlyphSpec {
    let sw = 70i16;
    let mut contours = Vec::new();
    match cp {
        // Alef (0x05D0)
        0x05D0 => {
            contours.push(rect_contour(80, 0, 80 + sw, 420));
            contours.push(rect_contour(380 - sw, 180, 380, 620));
            contours.push(rect_contour(80, 280, 380, 280 + sw));
        }
        // Bet (0x05D1)
        0x05D1 => {
            contours.push(rect_contour(80, 620 - sw, 400, 620));
            contours.push(rect_contour(360 - sw, 0, 360, 620));
            contours.push(rect_contour(60, 0, 440, sw));
        }
        // Lamed (0x05DC)
        0x05DC => {
            contours.push(rect_contour(80, 420, 80 + sw, 740));
            contours.push(rect_contour(80, 420, 400, 420 + sw));
            contours.push(rect_contour(330, 80, 400, 420));
        }
        // Shin (0x05E9)
        0x05E9 => {
            contours.push(rect_contour(60, 0, 440, sw));
            contours.push(rect_contour(60, 0, 60 + sw, 560));
            contours.push(rect_contour(215, 0, 215 + sw, 520));
            contours.push(rect_contour(370, 0, 440, 560));
        }
        _ => {
            let k = (cp - 0x05D0) as i16;
            contours.push(rect_contour(80, 620 - sw, 400, 620));
            contours.push(rect_contour(330, 0, 400, 620));
            if k % 2 == 0 {
                contours.push(rect_contour(80, 0, 80 + sw, 460));
            }
            if k % 3 == 0 {
                contours.push(rect_contour(80, 0, 400, sw));
            }
        }
    }
    GlyphSpec {
        advance: 500,
        contours,
    }
}

fn spec_devanagari() -> FontSpec {
    use deva_ids::*;
    let sw = 65i16;
    let mut glyphs = vec![
        GlyphSpec {
            advance: 540,
            contours: Vec::new(),
        };
        TOTAL_GLYPHS as usize
    ];
    glyphs[GID_NOTDEF as usize] = make_notdef_glyph(sw);
    glyphs[GID_SPACE as usize] = GlyphSpec {
        advance: 260,
        contours: Vec::new(),
    };

    let mapping: &[(u16, u16)] = &[
        (0x0902, GID_ANUSVARA),
        (0x0905, GID_A),
        (0x0906, GID_AA),
        (0x0907, GID_I),
        (0x0909, GID_U),
        (0x090F, GID_E),
        (0x0915, GID_KA),
        (0x0916, GID_KHA),
        (0x0917, GID_GA),
        (0x091A, GID_CHA),
        (0x091C, GID_JA),
        (0x0924, GID_TA),
        (0x0926, GID_DA),
        (0x0928, GID_NA),
        (0x092A, GID_PA),
        (0x092C, GID_BA),
        (0x092D, GID_BHA),
        (0x092E, GID_MA),
        (0x092F, GID_YA),
        (0x0930, GID_RA),
        (0x0932, GID_LA),
        (0x0935, GID_VA),
        (0x0936, GID_SHA),
        (0x0937, GID_SSA),
        (0x0938, GID_SA),
        (0x0939, GID_HA),
        (0x093E, GID_MATRA_AA),
        (0x093F, GID_MATRA_I),
        (0x0940, GID_MATRA_II),
        (0x0941, GID_MATRA_U),
        (0x0947, GID_MATRA_E),
        (0x094B, GID_MATRA_O),
        (0x094D, GID_VIRAMA),
    ];

    let mut cmap = BTreeMap::new();
    cmap.insert(0x0020, GID_SPACE);

    for &(cp, gid) in mapping {
        cmap.insert(cp, gid);
        glyphs[gid as usize] = make_deva_glyph(gid);
    }
    glyphs[GID_KSSA as usize] = make_deva_conjunct(0);
    glyphs[GID_TRA as usize] = make_deva_conjunct(1);
    glyphs[GID_STA as usize] = make_deva_conjunct(2);

    let gsub_lookups = vec![GsubLookupSpec::Ligature(vec![
        LigatureRule {
            components: vec![GID_KA, GID_VIRAMA, GID_SSA],
            ligature_glyph: GID_KSSA,
        },
        LigatureRule {
            components: vec![GID_TA, GID_VIRAMA, GID_RA],
            ligature_glyph: GID_TRA,
        },
        LigatureRule {
            components: vec![GID_SA, GID_VIRAMA, GID_TA],
            ligature_glyph: GID_STA,
        },
    ])];

    FontSpec {
        file_name: "devanagari.ttf",
        family: "ForgeDevanagari",
        subfamily: "Regular",
        weight_class: 400,
        is_bold: false,
        units_per_em: 1000,
        ascender: 800,
        descender: -200,
        line_gap: 100,
        glyphs,
        cmap,
        gsub_scripts: vec![*b"DFLT", *b"dev2", *b"deva"],
        gsub_features: vec![(*b"akhn", vec![0]), (*b"liga", vec![0])],
        gsub_lookups,
    }
}

fn make_deva_glyph(gid: u16) -> GlyphSpec {
    use deva_ids::*;
    // Shirorekha top bar for consonants/vowels, zero-advance combining marks for matras/virama.
    match gid {
        GID_VIRAMA => GlyphSpec {
            advance: 0,
            contours: vec![rect_contour(-140, -100, -40, -40)],
        },
        GID_ANUSVARA => GlyphSpec {
            advance: 0,
            contours: vec![rect_contour(-180, 680, -100, 760)],
        },
        GID_MATRA_U => GlyphSpec {
            advance: 0,
            contours: vec![rect_contour(-200, -120, -40, -40)],
        },
        GID_MATRA_E => GlyphSpec {
            advance: 0,
            contours: vec![rect_contour(-200, 620, -60, 760)],
        },
        GID_MATRA_AA | GID_MATRA_I | GID_MATRA_II | GID_MATRA_O => GlyphSpec {
            advance: 240,
            contours: vec![
                rect_contour(0, 560, 240, 620),
                rect_contour(90, 60, 150, 560),
            ],
        },
        _ => {
            let mut contours = vec![
                // Shirorekha top horizontal bar + vertical stem
                rect_contour(0, 560, 540, 620),
                rect_contour(340, 60, 405, 560),
            ];
            let k = (gid as i16) % 5;
            contours.push(rect_contour(110, 220 + k * 25, 340, 420));
            if gid.is_multiple_of(2) {
                contours.push(ccw_rect_contour(165, 275 + k * 25, 285, 365));
            }
            GlyphSpec {
                advance: 540,
                contours,
            }
        }
    }
}

fn make_deva_conjunct(kind: u8) -> GlyphSpec {
    let mut contours = vec![
        rect_contour(0, 560, 680, 620),
        rect_contour(500, 60, 565, 560),
        rect_contour(90, 200, 280, 460),
        rect_contour(310, 140, 500, 420),
    ];
    if kind == 0 {
        contours.push(rect_contour(160, 60, 320, 140));
    } else if kind == 1 {
        contours.push(rect_contour(120, 60, 480, 120));
    }
    GlyphSpec {
        advance: 680,
        contours,
    }
}

// ============================================================================
// SFNT Binary Encoder
// ============================================================================

fn encode_sfnt(spec: &FontSpec) -> Vec<u8> {
    let (glyf_bytes, loca_offsets, bbox) = build_glyf_and_loca(&spec.glyphs);
    let head_table = build_head(spec, bbox);
    let hhea_table = build_hhea(spec, bbox);
    let maxp_table = build_maxp(spec);
    let os2_table = build_os2(spec);
    let hmtx_table = build_hmtx(&spec.glyphs);
    let loca_table = build_loca(&loca_offsets);
    let cmap_table = build_cmap_format4(&spec.cmap);
    let name_table = build_name(spec);
    let post_table = build_post();

    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();
    if !spec.gsub_lookups.is_empty() && !spec.gsub_scripts.is_empty() {
        tables.push((*b"GSUB", build_gsub(spec)));
    }
    tables.push((*b"OS/2", os2_table));
    tables.push((*b"cmap", cmap_table));
    tables.push((*b"glyf", glyf_bytes));
    tables.push((*b"head", head_table));
    tables.push((*b"hhea", hhea_table));
    tables.push((*b"hmtx", hmtx_table));
    tables.push((*b"loca", loca_table));
    tables.push((*b"maxp", maxp_table));
    tables.push((*b"name", name_table));
    tables.push((*b"post", post_table));

    // Table records MUST be sorted ascending by 4-byte tag.
    tables.sort_by_key(|(tag, _)| *tag);

    let num_tables = tables.len() as u16;
    let max_pow2 = (1u16 << (15 - num_tables.leading_zeros())).max(1);
    let search_range = max_pow2 * 16;
    let entry_selector = max_pow2.trailing_zeros() as u16;
    let range_shift = num_tables * 16 - search_range;

    let mut out = Vec::new();
    push_u32(&mut out, 0x0001_0000);
    push_u16(&mut out, num_tables);
    push_u16(&mut out, search_range);
    push_u16(&mut out, entry_selector);
    push_u16(&mut out, range_shift);

    let header_end = 12 + tables.len() * 16;
    let mut cur_offset = header_end;
    let mut head_file_offset = 0usize;

    for (tag, data) in &tables {
        let csum = table_checksum(data);
        out.extend_from_slice(tag);
        push_u32(&mut out, csum);
        push_u32(&mut out, cur_offset as u32);
        push_u32(&mut out, data.len() as u32);
        if tag == b"head" {
            head_file_offset = cur_offset;
        }
        let padded = (data.len() + 3) & !3;
        cur_offset += padded;
    }

    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }

    let whole_checksum = table_checksum(&out);
    let adj = 0xB1B0_AFBAu32.wrapping_sub(whole_checksum);
    out[head_file_offset + 8..head_file_offset + 12].copy_from_slice(&adj.to_be_bytes());
    out
}

fn build_glyf_and_loca(glyphs: &[GlyphSpec]) -> (Vec<u8>, Vec<u32>, [i16; 4]) {
    let mut glyf = Vec::new();
    let mut loca = Vec::with_capacity(glyphs.len() + 1);
    let mut global_xmin = 0i16;
    let mut global_ymin = 0i16;
    let mut global_xmax = 0i16;
    let mut global_ymax = 0i16;
    let mut has_bounds = false;

    for g in glyphs {
        loca.push(glyf.len() as u32);
        if g.contours.is_empty() {
            continue;
        }
        let mut xmin = i16::MAX;
        let mut ymin = i16::MAX;
        let mut xmax = i16::MIN;
        let mut ymax = i16::MIN;
        for c in &g.contours {
            for p in c {
                xmin = xmin.min(p.x);
                ymin = ymin.min(p.y);
                xmax = xmax.max(p.x);
                ymax = ymax.max(p.y);
            }
        }
        if !has_bounds {
            global_xmin = xmin;
            global_ymin = ymin;
            global_xmax = xmax;
            global_ymax = ymax;
            has_bounds = true;
        } else {
            global_xmin = global_xmin.min(xmin);
            global_ymin = global_ymin.min(ymin);
            global_xmax = global_xmax.max(xmax);
            global_ymax = global_ymax.max(ymax);
        }

        push_i16(&mut glyf, g.contours.len() as i16);
        push_i16(&mut glyf, xmin);
        push_i16(&mut glyf, ymin);
        push_i16(&mut glyf, xmax);
        push_i16(&mut glyf, ymax);

        let mut end_pt = -1i32;
        let mut flat_pts = Vec::new();
        for c in &g.contours {
            end_pt += c.len() as i32;
            push_u16(&mut glyf, end_pt as u16);
            flat_pts.extend(c.iter().cloned());
        }
        // instructionLength = 0
        push_u16(&mut glyf, 0);

        // Flags (1 byte per point: 0x01 on-curve, 0x00 off-curve; 2-byte signed deltas).
        for p in &flat_pts {
            glyf.push(if p.on_curve { 0x01 } else { 0x00 });
        }

        let mut prev_x = 0i16;
        for p in &flat_pts {
            push_i16(&mut glyf, p.x - prev_x);
            prev_x = p.x;
        }
        let mut prev_y = 0i16;
        for p in &flat_pts {
            push_i16(&mut glyf, p.y - prev_y);
            prev_y = p.y;
        }
        while glyf.len() % 4 != 0 {
            glyf.push(0);
        }
    }
    loca.push(glyf.len() as u32);
    (glyf, loca, [global_xmin, global_ymin, global_xmax, global_ymax])
}

fn build_head(spec: &FontSpec, bbox: [i16; 4]) -> Vec<u8> {
    let mut b = Vec::with_capacity(54);
    push_u16(&mut b, 1); // majorVersion
    push_u16(&mut b, 0); // minorVersion
    push_u32(&mut b, 0x0001_0000); // fontRevision
    push_u32(&mut b, 0); // checkSumAdjustment
    push_u32(&mut b, 0x5F0F_3CF5); // magicNumber
    push_u16(&mut b, 0x000B); // flags
    push_u16(&mut b, spec.units_per_em);
    push_u32(&mut b, 0);
    push_u32(&mut b, 0);
    push_u32(&mut b, 0);
    push_u32(&mut b, 0);
    push_i16(&mut b, bbox[0]);
    push_i16(&mut b, bbox[1]);
    push_i16(&mut b, bbox[2]);
    push_i16(&mut b, bbox[3]);
    push_u16(&mut b, if spec.is_bold { 1 } else { 0 }); // macStyle
    push_u16(&mut b, 8); // lowestRecPPEM
    push_i16(&mut b, 2); // fontDirectionHint
    push_i16(&mut b, 1); // indexToLocFormat = long (32-bit)
    push_i16(&mut b, 0); // glyphDataFormat
    b
}

fn build_hhea(spec: &FontSpec, bbox: [i16; 4]) -> Vec<u8> {
    let max_adv = spec.glyphs.iter().map(|g| g.advance).max().unwrap_or(0);
    let mut b = Vec::with_capacity(36);
    push_u32(&mut b, 0x0001_0000);
    push_i16(&mut b, spec.ascender);
    push_i16(&mut b, spec.descender);
    push_i16(&mut b, spec.line_gap);
    push_u16(&mut b, max_adv);
    push_i16(&mut b, bbox[0]);
    push_i16(&mut b, 0);
    push_i16(&mut b, bbox[2]);
    push_i16(&mut b, 1);
    push_i16(&mut b, 0);
    push_i16(&mut b, 0);
    push_i16(&mut b, 0);
    push_i16(&mut b, 0);
    push_i16(&mut b, 0);
    push_i16(&mut b, 0);
    push_i16(&mut b, 0);
    push_u16(&mut b, spec.glyphs.len() as u16);
    b
}

fn build_maxp(spec: &FontSpec) -> Vec<u8> {
    let max_pts = spec
        .glyphs
        .iter()
        .map(|g| g.contours.iter().map(|c| c.len()).sum::<usize>())
        .max()
        .unwrap_or(0) as u16;
    let max_contours = spec
        .glyphs
        .iter()
        .map(|g| g.contours.len())
        .max()
        .unwrap_or(0) as u16;

    let mut b = Vec::with_capacity(32);
    push_u32(&mut b, 0x0001_0000);
    push_u16(&mut b, spec.glyphs.len() as u16);
    push_u16(&mut b, max_pts);
    push_u16(&mut b, max_contours);
    push_u16(&mut b, 0);
    push_u16(&mut b, 0);
    push_u16(&mut b, 1);
    push_u16(&mut b, 0);
    push_u16(&mut b, 0);
    push_u16(&mut b, 0);
    push_u16(&mut b, 0);
    push_u16(&mut b, 0);
    push_u16(&mut b, 0);
    push_u16(&mut b, 0);
    push_u16(&mut b, 0);
    b
}

fn build_os2(spec: &FontSpec) -> Vec<u8> {
    let mut b = vec![0u8; 96];
    write_u16_at(&mut b, 0, 4); // version 4
    write_i16_at(&mut b, 2, 500); // xAvgCharWidth
    write_u16_at(&mut b, 4, spec.weight_class);
    write_u16_at(&mut b, 6, 5); // usWidthClass Medium
    write_u16_at(&mut b, 62, if spec.is_bold { 0x0020 } else { 0x0040 }); // fsSelection
    let min_cp = spec.cmap.keys().copied().min().unwrap_or(0x20);
    let max_cp = spec.cmap.keys().copied().max().unwrap_or(0x20);
    write_u16_at(&mut b, 64, min_cp);
    write_u16_at(&mut b, 66, max_cp);
    write_i16_at(&mut b, 68, spec.ascender);
    write_i16_at(&mut b, 70, spec.descender);
    write_i16_at(&mut b, 72, spec.line_gap);
    write_u16_at(&mut b, 74, spec.ascender.max(0) as u16);
    write_u16_at(&mut b, 76, (-spec.descender).max(0) as u16);
    write_i16_at(&mut b, 86, 500); // sxHeight
    write_i16_at(&mut b, 88, 700); // sCapHeight
    b
}

fn build_hmtx(glyphs: &[GlyphSpec]) -> Vec<u8> {
    let mut b = Vec::with_capacity(glyphs.len() * 4);
    for g in glyphs {
        let lsb = g
            .contours
            .iter()
            .flat_map(|c| c.iter())
            .map(|p| p.x)
            .min()
            .unwrap_or(0);
        push_u16(&mut b, g.advance);
        push_i16(&mut b, lsb);
    }
    b
}

fn build_loca(offsets: &[u32]) -> Vec<u8> {
    let mut b = Vec::with_capacity(offsets.len() * 4);
    for &off in offsets {
        push_u32(&mut b, off);
    }
    b
}

fn build_cmap_format4(cmap: &BTreeMap<u16, u16>) -> Vec<u8> {
    // Group contiguous codepoints with contiguous glyph IDs into format 4 segments.
    let mut segments: Vec<(u16, u16, u16)> = Vec::new(); // (start, end, idDelta)
    for (&cp, &gid) in cmap {
        if cp == 0xFFFF {
            continue;
        }
        let delta = gid.wrapping_sub(cp);
        if let Some(last) = segments.last_mut() {
            if last.1 + 1 == cp && last.2 == delta {
                last.1 = cp;
                continue;
            }
        }
        segments.push((cp, cp, delta));
    }
    // Sentinel segment 0xFFFF -> 0xFFFF (idDelta = 1 wraps to glyph 0).
    segments.push((0xFFFF, 0xFFFF, 1));

    let seg_count = segments.len() as u16;
    let seg_count_x2 = seg_count * 2;
    let max_pow2 = 1u16 << (15 - seg_count.leading_zeros());
    let search_range = max_pow2 * 2;
    let entry_selector = max_pow2.trailing_zeros() as u16;
    let range_shift = seg_count_x2 - search_range;

    let mut sub = Vec::new();
    push_u16(&mut sub, 4); // format
    let sub_len = 14 + (seg_count as usize) * 8 + 2;
    push_u16(&mut sub, sub_len as u16);
    push_u16(&mut sub, 0); // language
    push_u16(&mut sub, seg_count_x2);
    push_u16(&mut sub, search_range);
    push_u16(&mut sub, entry_selector);
    push_u16(&mut sub, range_shift);

    for &(_, end, _) in &segments {
        push_u16(&mut sub, end);
    }
    push_u16(&mut sub, 0); // reservedPad
    for &(start, _, _) in &segments {
        push_u16(&mut sub, start);
    }
    for &(_, _, delta) in &segments {
        push_u16(&mut sub, delta);
    }
    for _ in &segments {
        push_u16(&mut sub, 0); // idRangeOffset = 0
    }

    // Wrap in cmap header with 2 encoding records: (0, 3) and (3, 1) pointing to same subtable.
    let mut b = Vec::new();
    push_u16(&mut b, 0); // version
    push_u16(&mut b, 2); // numTables
    let sub_offset = 4 + 2 * 8;
    // Platform 0 (Unicode), Encoding 3 (BMP)
    push_u16(&mut b, 0);
    push_u16(&mut b, 3);
    push_u32(&mut b, sub_offset as u32);
    // Platform 3 (Windows), Encoding 1 (Unicode BMP)
    push_u16(&mut b, 3);
    push_u16(&mut b, 1);
    push_u32(&mut b, sub_offset as u32);
    b.extend_from_slice(&sub);
    b
}

fn build_name(spec: &FontSpec) -> Vec<u8> {
    let full = format!("{} {}", spec.family, spec.subfamily);
    let ps = format!("{}-{}", spec.family, spec.subfamily);
    let entries: &[(u16, &str)] = &[
        (1, spec.family),
        (2, spec.subfamily),
        (4, &full),
        (6, &ps),
    ];

    let mut storage = Vec::new();
    let mut records = Vec::new();
    for &(name_id, text) in entries {
        let mut utf16_be = Vec::with_capacity(text.len() * 2);
        for cu in text.encode_utf16() {
            utf16_be.extend_from_slice(&cu.to_be_bytes());
        }
        let off = storage.len() as u16;
        let len = utf16_be.len() as u16;
        storage.extend_from_slice(&utf16_be);
        records.push((3u16, 1u16, 0x0409u16, name_id, len, off));
    }

    let count = records.len() as u16;
    let string_offset = 6 + (records.len() * 12) as u16;
    let mut b = Vec::new();
    push_u16(&mut b, 0); // format 0
    push_u16(&mut b, count);
    push_u16(&mut b, string_offset);
    for (plat, enc, lang, nid, len, off) in records {
        push_u16(&mut b, plat);
        push_u16(&mut b, enc);
        push_u16(&mut b, lang);
        push_u16(&mut b, nid);
        push_u16(&mut b, len);
        push_u16(&mut b, off);
    }
    b.extend_from_slice(&storage);
    b
}

fn build_post() -> Vec<u8> {
    let mut b = vec![0u8; 32];
    write_u32_at(&mut b, 0, 0x0003_0000); // version 3.0 (no glyph names)
    write_i16_at(&mut b, 8, -100);
    write_i16_at(&mut b, 10, 50);
    b
}

fn build_gsub(spec: &FontSpec) -> Vec<u8> {
    let mut scripts = spec.gsub_scripts.clone();
    scripts.sort();
    let mut features = spec.gsub_features.clone();
    features.sort_by_key(|(tag, _)| *tag);

    let all_feat_indices: Vec<u16> = (0..features.len() as u16).collect();
    let script_list = build_script_list(&scripts, &all_feat_indices);
    let feature_list = build_feature_list(&features);
    let lookup_list = build_lookup_list(&spec.gsub_lookups);

    let header_len = 10u16;
    let script_off = header_len;
    let feat_off = script_off + script_list.len() as u16;
    let lookup_off = feat_off + feature_list.len() as u16;

    let mut b = Vec::new();
    push_u16(&mut b, 1); // major
    push_u16(&mut b, 0); // minor
    push_u16(&mut b, script_off);
    push_u16(&mut b, feat_off);
    push_u16(&mut b, lookup_off);
    b.extend_from_slice(&script_list);
    b.extend_from_slice(&feature_list);
    b.extend_from_slice(&lookup_list);
    b
}

fn build_script_list(scripts: &[[u8; 4]], feat_indices: &[u16]) -> Vec<u8> {
    let mut lang_sys = Vec::new();
    push_u16(&mut lang_sys, 0); // lookupOrderOffset
    push_u16(&mut lang_sys, 0xFFFF); // requiredFeatureIndex
    push_u16(&mut lang_sys, feat_indices.len() as u16);
    for &fi in feat_indices {
        push_u16(&mut lang_sys, fi);
    }

    let mut script_tbl = Vec::new();
    push_u16(&mut script_tbl, 4); // defaultLangSysOffset = 4
    push_u16(&mut script_tbl, 0); // langSysCount = 0
    script_tbl.extend_from_slice(&lang_sys);

    let rec_start = 2 + scripts.len() * 6;
    let mut b = Vec::new();
    push_u16(&mut b, scripts.len() as u16);
    for tag in scripts {
        b.extend_from_slice(tag);
        push_u16(&mut b, rec_start as u16);
    }
    b.extend_from_slice(&script_tbl);
    b
}

fn build_feature_list(features: &[([u8; 4], Vec<u16>)]) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, features.len() as u16);
    let mut tables = Vec::new();
    let base_off = 2 + features.len() * 6;
    for (tag, lookups) in features {
        let off = base_off + tables.len();
        b.extend_from_slice(tag);
        push_u16(&mut b, off as u16);

        push_u16(&mut tables, 0); // featureParamsOffset
        push_u16(&mut tables, lookups.len() as u16);
        for &lu in lookups {
            push_u16(&mut tables, lu);
        }
    }
    b.extend_from_slice(&tables);
    b
}

fn build_lookup_list(lookups: &[GsubLookupSpec]) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, lookups.len() as u16);
    let base_off = 2 + lookups.len() * 2;
    let mut bodies = Vec::new();

    for spec in lookups {
        let off = base_off + bodies.len();
        push_u16(&mut b, off as u16);

        let subtable = match spec {
            GsubLookupSpec::Single(rules) => build_single_sub(rules),
            GsubLookupSpec::Ligature(rules) => build_ligature_sub(rules),
        };
        let lookup_type: u16 = match spec {
            GsubLookupSpec::Single(_) => 1,
            GsubLookupSpec::Ligature(_) => 4,
        };
        push_u16(&mut bodies, lookup_type);
        push_u16(&mut bodies, 0); // lookupFlag
        push_u16(&mut bodies, 1); // subTableCount
        push_u16(&mut bodies, 8); // subtableOffset (relative to lookup start)
        bodies.extend_from_slice(&subtable);
    }

    b.extend_from_slice(&bodies);
    b
}

fn build_coverage_format1(glyphs: &[u16]) -> Vec<u8> {
    let mut b = Vec::with_capacity(4 + glyphs.len() * 2);
    push_u16(&mut b, 1); // coverageFormat = 1
    push_u16(&mut b, glyphs.len() as u16);
    for &g in glyphs {
        push_u16(&mut b, g);
    }
    b
}

fn build_single_sub(rules: &[SingleSubRule]) -> Vec<u8> {
    let mut sorted = rules.to_vec();
    sorted.sort_by_key(|r| r.from);
    let cov_glyphs: Vec<u16> = sorted.iter().map(|r| r.from).collect();
    let cov = build_coverage_format1(&cov_glyphs);

    let cov_off = 6 + sorted.len() * 2;
    let mut b = Vec::new();
    push_u16(&mut b, 2); // substFormat = 2
    push_u16(&mut b, cov_off as u16);
    push_u16(&mut b, sorted.len() as u16);
    for r in &sorted {
        push_u16(&mut b, r.to);
    }
    b.extend_from_slice(&cov);
    b
}

fn build_ligature_sub(rules: &[LigatureRule]) -> Vec<u8> {
    let mut grouped: BTreeMap<u16, Vec<LigatureRule>> = BTreeMap::new();
    for r in rules {
        grouped.entry(r.components[0]).or_default().push(r.clone());
    }
    // Sort each group longest component sequence first.
    for list in grouped.values_mut() {
        list.sort_by_key(|a| std::cmp::Reverse(a.components.len()));
    }

    let cov_glyphs: Vec<u16> = grouped.keys().copied().collect();
    let cov = build_coverage_format1(&cov_glyphs);

    let set_count = grouped.len();
    let cov_off = 6 + set_count * 2;
    let mut sets_buf = Vec::new();
    let sets_base = cov_off + cov.len();

    let mut set_offsets = Vec::with_capacity(set_count);
    for list in grouped.values() {
        set_offsets.push((sets_base + sets_buf.len()) as u16);
        let lig_count = list.len();
        let mut ligs_buf = Vec::new();
        let lig_base = 2 + lig_count * 2;
        push_u16(&mut sets_buf, lig_count as u16);
        for lig in list {
            push_u16(&mut sets_buf, (lig_base + ligs_buf.len()) as u16);
            push_u16(&mut ligs_buf, lig.ligature_glyph);
            push_u16(&mut ligs_buf, lig.components.len() as u16);
            for &comp in &lig.components[1..] {
                push_u16(&mut ligs_buf, comp);
            }
        }
        sets_buf.extend_from_slice(&ligs_buf);
    }

    let mut b = Vec::new();
    push_u16(&mut b, 1); // substFormat = 1
    push_u16(&mut b, cov_off as u16);
    push_u16(&mut b, set_count as u16);
    for off in set_offsets {
        push_u16(&mut b, off);
    }
    b.extend_from_slice(&cov);
    b.extend_from_slice(&sets_buf);
    b
}

fn table_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut i = 0usize;
    while i < data.len() {
        let mut w = [0u8; 4];
        let take = (data.len() - i).min(4);
        w[..take].copy_from_slice(&data[i..i + take]);
        sum = sum.wrapping_add(u32::from_be_bytes(w));
        i += 4;
    }
    sum
}

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_i16(buf: &mut Vec<u8>, v: i16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn write_u16_at(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_be_bytes());
}

fn write_i16_at(buf: &mut [u8], off: usize, v: i16) {
    buf[off..off + 2].copy_from_slice(&v.to_be_bytes());
}

fn write_u32_at(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_be_bytes());
}
