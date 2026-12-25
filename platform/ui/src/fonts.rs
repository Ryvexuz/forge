//! Bundled fonts, and a way to find a system font for everything they lack.
//!
//! Inter and JetBrains Mono are part of the program (both SIL OFL 1.1, licence
//! texts in `assets/fonts`). Together they cover Latin, Greek and Cyrillic. The
//! code font is the one without ligatures: `!=` has to look like the two
//! characters it is, with room for the caret between them.
//! Chinese, Japanese and Korean fonts are far too large to bundle, so the first
//! character that needs one makes [`SystemFonts`] look for an installed font.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::epaint::text::{
    FallbackRequest, FontInsert, FontPriority, FontProvider, InsertFontFamily,
};
use egui::{Context, FontData, FontDefinitions, FontFamily};

use crate::theme;

pub const INTER_REGULAR: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");
pub const INTER_MEDIUM: &[u8] = include_bytes!("../assets/fonts/Inter-Medium.ttf");
pub const INTER_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/Inter-SemiBold.ttf");
pub const JETBRAINS_MONO: &[u8] = include_bytes!("../assets/fonts/JetBrainsMonoNL-Regular.ttf");

/// Every font family the theme uses.
pub fn families() -> [FontFamily; 4] {
    [
        FontFamily::Proportional,
        FontFamily::Monospace,
        theme::medium(),
        theme::semibold(),
    ]
}

/// The bundled fonts. The code font falls back to Inter, and the heavier
/// weights fall back to the regular one.
pub fn definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::empty();
    for (name, data) in [
        ("Inter", INTER_REGULAR),
        ("Inter Medium", INTER_MEDIUM),
        ("Inter SemiBold", INTER_SEMIBOLD),
        ("JetBrains Mono", JETBRAINS_MONO),
    ] {
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_static(data)));
    }
    let chain = |names: &[&str]| names.iter().map(|&n| n.to_owned()).collect::<Vec<_>>();
    fonts
        .families
        .insert(FontFamily::Proportional, chain(&["Inter"]));
    fonts
        .families
        .insert(FontFamily::Monospace, chain(&["JetBrains Mono", "Inter"]));
    fonts
        .families
        .insert(theme::medium(), chain(&["Inter Medium", "Inter"]));
    fonts
        .families
        .insert(theme::semibold(), chain(&["Inter SemiBold", "Inter"]));
    fonts
}

pub fn install(ctx: &Context) {
    ctx.set_fonts(definitions());
    ctx.add_font_provider(Arc::new(SystemFonts::default()));
}

/// Finds an installed font for a character the bundled fonts do not have.
///
/// Reads only the character maps of the installed fonts, a file at a time and
/// best candidates first, so a miss costs milliseconds and not hundreds of
/// megabytes. The font itself is loaded once it is needed.
#[derive(Default)]
pub struct SystemFonts {
    state: Mutex<SystemState>,
}

#[derive(Default)]
struct SystemState {
    /// Font files not looked at yet, best candidates last.
    pending: Option<Vec<PathBuf>>,
    faces: Vec<Face>,
    /// Files already loaded, so four families share one copy.
    loaded: Vec<(PathBuf, Arc<Vec<u8>>)>,
}

struct Face {
    path: PathBuf,
    index: u32,
    /// Faces in the same file.
    siblings: u32,
    /// Sorted, inclusive ranges of characters.
    ranges: Vec<(u32, u32)>,
}

impl Face {
    fn has(&self, character: char) -> bool {
        let code = character as u32;
        let after = self.ranges.partition_point(|&(first, _)| first <= code);
        after > 0 && self.ranges[after - 1].1 >= code
    }
}

impl FontProvider for SystemFonts {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let character = request.cluster.chars().next()?;
        if character.is_control() {
            return None;
        }
        let mut state = self.state.lock().ok()?;
        let (path, index) = state.find(character)?;
        let data = state.load(&path)?;
        Some(FontInsert {
            name: format!("{}#{index}", path.display()),
            data: FontData::from_blob(data, index),
            families: vec![InsertFontFamily {
                family: request.family.clone(),
                priority: FontPriority::Lowest,
            }],
        })
    }
}

impl SystemState {
    fn find(&mut self, character: char) -> Option<(PathBuf, u32)> {
        loop {
            if let Some(face) = self.faces.iter().find(|face| face.has(character)) {
                // Noto and Source Han collections hold Japanese, Korean,
                // Simplified Chinese, Traditional Chinese and Hong Kong faces,
                // in that order.
                let index = if face.siblings >= 5 {
                    let preferred = preferred_cjk_face(character, &system_language());
                    let usable = self.faces.iter().any(|other| {
                        other.path == face.path && other.index == preferred && other.has(character)
                    });
                    if usable { preferred } else { face.index }
                } else {
                    face.index
                };
                return Some((face.path.clone(), index));
            }
            let path = self.pending.get_or_insert_with(system_font_files).pop()?;
            // A damaged font file is passed over, like any other that does not help.
            self.faces.extend(read_faces(&path).unwrap_or_default());
        }
    }

    fn load(&mut self, path: &Path) -> Option<Arc<Vec<u8>>> {
        if let Some((_, data)) = self.loaded.iter().find(|(known, _)| known == path) {
            return Some(data.clone());
        }
        let data = Arc::new(std::fs::read(path).ok()?);
        self.loaded.push((path.to_owned(), data.clone()));
        Some(data)
    }
}

/// Reads the character maps of the upright outline fonts in a file.
fn read_faces(path: &Path) -> std::io::Result<Vec<Face>> {
    let mut file = std::fs::File::open(path)?;
    let mut read = |offset: u64, length: usize| -> std::io::Result<Vec<u8>> {
        // No table this needs is near this size; a larger one is damage.
        if length > 32 << 20 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let mut bytes = vec![0; length];
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    };
    let u32_at = |b: &[u8], at: usize| u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let u16_at = |b: &[u8], at: usize| u16::from_be_bytes([b[at], b[at + 1]]);

    let header = read(0, 12)?;
    let offsets = if &header[0..4] == b"ttcf" {
        let count = u32_at(&header, 8).min(64);
        let table = read(12, count as usize * 4)?;
        (0..count as usize).map(|i| u32_at(&table, i * 4)).collect()
    } else {
        vec![0]
    };

    let siblings = offsets.len() as u32;
    let mut faces = Vec::new();
    for (index, &offset) in offsets.iter().enumerate() {
        let count = u16_at(&read(u64::from(offset) + 4, 2)?, 0) as usize;
        let records = read(u64::from(offset) + 12, count * 16)?;
        let table = |tag: &[u8; 4]| {
            records
                .as_chunks::<16>()
                .0
                .iter()
                .find(|r| &r[0..4] == tag)
                .map(|r| (u64::from(u32_at(r, 8)), u32_at(r, 12) as usize))
        };
        // Colour bitmap fonts cannot be drawn as text.
        let outlines = [b"glyf", b"CFF ", b"CFF2"]
            .iter()
            .any(|t| table(t).is_some());
        let (Some((head, _)), Some((cmap, cmap_length)), true) =
            (table(b"head"), table(b"cmap"), outlines)
        else {
            continue;
        };
        let italic = u16_at(&read(head + 44, 2)?, 0) & 2 != 0;
        if italic {
            continue;
        }
        let ranges = character_ranges(&read(cmap, cmap_length)?);
        faces.push(Face {
            path: path.to_owned(),
            index: index as u32,
            siblings,
            ranges,
        });
    }
    Ok(faces)
}

fn character_ranges(cmap: &[u8]) -> Vec<(u32, u32)> {
    let Some(table) = ttf_parser::cmap::Table::parse(cmap) else {
        return Vec::new();
    };
    let mut codes = Vec::new();
    for subtable in table.subtables {
        if subtable.is_unicode() {
            subtable.codepoints(|code| {
                if subtable.glyph_index(code).is_some_and(|glyph| glyph.0 != 0) {
                    codes.push(code);
                }
            });
        }
    }
    codes.sort_unstable();
    codes.dedup();
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for code in codes {
        match ranges.last_mut() {
            Some((_, last)) if *last + 1 == code => *last = code,
            _ => ranges.push((code, code)),
        }
    }
    ranges
}

fn preferred_cjk_face(character: char, language: &str) -> u32 {
    match character {
        '\u{3040}'..='\u{30ff}' => 0,
        '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{ac00}'..='\u{d7af}' => 1,
        _ if language.starts_with("ja") => 0,
        _ if language.starts_with("ko") => 1,
        _ if language.starts_with("zh_hk") => 4,
        _ if language.starts_with("zh_tw") => 3,
        _ => 2,
    }
}

fn system_language() -> String {
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .to_lowercase()
}

/// All font files on this machine. Fonts known to cover a lot come last, where
/// they are taken from first, so a miss rarely reads more than a file or two.
fn system_font_files() -> Vec<PathBuf> {
    const PREFERRED: [&str; 12] = [
        "NotoSansCJK-Regular",
        "SourceHanSans-Regular",
        "msyh",
        "YuGothM",
        "malgun",
        "meiryo",
        "segoeui",
        "seguisym",
        "NotoSans-Regular",
        "NotoSansSymbols2-Regular",
        "DejaVuSans",
        "FreeSans",
    ];
    let mut roots = Vec::new();
    if cfg!(windows) {
        let windows =
            std::env::var_os("WINDIR").map_or_else(|| "C:\\Windows".into(), PathBuf::from);
        roots.push(windows.join("Fonts"));
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            roots.push(PathBuf::from(local).join("Microsoft\\Windows\\Fonts"));
        }
    } else {
        roots.push("/usr/share/fonts".into());
        roots.push("/usr/local/share/fonts".into());
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(&home).join(".local/share/fonts"));
            roots.push(PathBuf::from(home).join(".fonts"));
        }
    }
    let mut files = Vec::new();
    for root in roots {
        collect_fonts(&root, 0, &mut files);
    }
    let rank = |path: &Path| {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        PREFERRED
            .iter()
            .position(|name| stem.eq_ignore_ascii_case(name))
            .unwrap_or(PREFERRED.len())
    };
    files.sort_by_key(|path| std::cmp::Reverse((rank(path), path.clone())));
    files
}

fn collect_fonts(folder: &Path, depth: usize, files: &mut Vec<PathBuf>) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_fonts(&path, depth + 1, files);
        } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            ["ttf", "otf", "ttc", "otc"]
                .iter()
                .any(|k| e.eq_ignore_ascii_case(k))
        }) {
            files.push(path);
        }
    }
}
