mod common;

use std::collections::BTreeMap;
use std::path::Path;

use common::sfnt_builder;
use text::font::FontFace;

/// Independent std-only SFNT binary parser (table directory, `head`, `maxp`, `name`, `cmap` format 4).
struct IndependentSfntFacts {
    units_per_em: u16,
    num_glyphs: u16,
    family: String,
    cmap: BTreeMap<u16, u16>,
}

fn read_u16(bytes: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([bytes[off], bytes[off + 1]])
}

fn read_u32(bytes: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn parse_sfnt_independently(bytes: &[u8]) -> IndependentSfntFacts {
    let sfnt_ver = read_u32(bytes, 0);
    assert_eq!(sfnt_ver, 0x0001_0000);
    let num_tables = read_u16(bytes, 4) as usize;
    let mut tables: BTreeMap<[u8; 4], &[u8]> = BTreeMap::new();
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let tag = [bytes[rec], bytes[rec + 1], bytes[rec + 2], bytes[rec + 3]];
        let offset = read_u32(bytes, rec + 8) as usize;
        let length = read_u32(bytes, rec + 12) as usize;
        tables.insert(tag, &bytes[offset..offset + length]);
    }

    let head = tables.get(b"head").expect("missing head");
    let units_per_em = read_u16(head, 18);

    let maxp = tables.get(b"maxp").expect("missing maxp");
    let num_glyphs = read_u16(maxp, 4);

    let name = tables.get(b"name").expect("missing name");
    let name_count = read_u16(name, 2) as usize;
    let str_storage_off = read_u16(name, 4) as usize;
    let mut family = String::new();
    for i in 0..name_count {
        let rec = 6 + i * 12;
        let plat = read_u16(name, rec);
        let nid = read_u16(name, rec + 6);
        let len = read_u16(name, rec + 8) as usize;
        let off = read_u16(name, rec + 10) as usize;
        if plat == 3 && nid == 1 {
            let raw = &name[str_storage_off + off..str_storage_off + off + len];
            let units: Vec<u16> = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            family = String::from_utf16(&units).unwrap();
            break;
        }
    }

    let cmap_tbl = tables.get(b"cmap").expect("missing cmap");
    let sub_count = read_u16(cmap_tbl, 2) as usize;
    let mut format4_off = None;
    for i in 0..sub_count {
        let rec = 4 + i * 8;
        let plat = read_u16(cmap_tbl, rec);
        let enc = read_u16(cmap_tbl, rec + 2);
        let off = read_u32(cmap_tbl, rec + 4) as usize;
        if ((plat == 3 && enc == 1) || (plat == 0 && enc == 3)) && read_u16(cmap_tbl, off) == 4 {
            format4_off = Some(off);
            break;
        }
    }
    let f4 = format4_off.expect("missing cmap format 4 subtable");
    let seg_count = (read_u16(cmap_tbl, f4 + 6) / 2) as usize;
    let end_codes_off = f4 + 14;
    let start_codes_off = end_codes_off + seg_count * 2 + 2;
    let id_delta_off = start_codes_off + seg_count * 2;
    let id_range_off = id_delta_off + seg_count * 2;

    let mut cmap = BTreeMap::new();
    for s in 0..seg_count {
        let end_cp = read_u16(cmap_tbl, end_codes_off + s * 2);
        let start_cp = read_u16(cmap_tbl, start_codes_off + s * 2);
        let delta = read_u16(cmap_tbl, id_delta_off + s * 2);
        let range_off = read_u16(cmap_tbl, id_range_off + s * 2);
        if start_cp == 0xFFFF && end_cp == 0xFFFF {
            continue;
        }
        assert_eq!(range_off, 0, "expected direct idDelta segments");
        for cp in start_cp..=end_cp {
            let gid = cp.wrapping_add(delta);
            if gid != 0 {
                cmap.insert(cp, gid);
            }
        }
    }

    IndependentSfntFacts {
        units_per_em,
        num_glyphs,
        family,
        cmap,
    }
}

#[test]
fn font_facts_match_independent_reader() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fonts_dir = manifest.join("tests/fonts");
    let facts_raw = std::fs::read_to_string(manifest.join("tests/fixtures/font_facts.txt"))
        .expect("missing font_facts.txt");

    let mut checked = 0usize;
    for line in facts_raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        checked += 1;
        let parts: BTreeMap<&str, &str> = line
            .split_ascii_whitespace()
            .filter_map(|t| t.split_once('='))
            .collect();
        let file = parts["file"];
        let exp_family = parts["family"];
        let exp_upem: u16 = parts["units_per_em"].parse().unwrap();
        let exp_glyphs: u16 = parts["glyphs"].parse().unwrap();

        let bytes = std::fs::read(fonts_dir.join(file)).expect("font file missing");
        let indep = parse_sfnt_independently(&bytes);
        let face = FontFace::from_bytes(bytes, 0).expect("FontFace parse failed");

        assert_eq!(face.family(), indep.family);
        assert_eq!(face.family(), exp_family);
        assert_eq!(face.units_per_em(), indep.units_per_em);
        assert_eq!(face.units_per_em(), exp_upem);
        assert_eq!(face.num_glyphs(), indep.num_glyphs);
        assert_eq!(face.num_glyphs(), exp_glyphs);

        for pair in parts["cmap"].split(',') {
            let (cp_s, gid_s) = pair.split_once('=').unwrap();
            let cp = u16::from_str_radix(cp_s.strip_prefix("U+").unwrap(), 16).unwrap();
            let exp_gid: u16 = gid_s.parse().unwrap();
            let ch = char::from_u32(cp as u32).unwrap();
            assert_eq!(indep.cmap.get(&cp).copied(), Some(exp_gid));
            assert_eq!(face.glyph_index(ch), Some(exp_gid));
        }
    }
    assert!(checked >= 5);
}

#[test]
fn fonts_match_deterministic_sfnt_builder() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fonts_dir = manifest.join("tests/fonts");
    for built in sfnt_builder::build_all_fonts() {
        let disk = std::fs::read(fonts_dir.join(built.file_name))
            .expect("checked-in font file missing");
        assert_eq!(
            disk, built.bytes,
            "font {} diverged from deterministic sfnt_builder",
            built.file_name
        );
    }
}

#[test]
fn font_outlines_and_advances_valid() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let latin = FontFace::from_file(&manifest.join("tests/fonts/latin_regular.ttf")).unwrap();
    let gid_f = latin.glyph_index('f').unwrap();
    assert!(latin.glyph_hor_advance(gid_f).unwrap() > 0);
    assert!(!latin.outline_glyph(gid_f).unwrap().is_empty());
    let gid_space = latin.glyph_index(' ').unwrap();
    assert!(latin.glyph_hor_advance(gid_space).unwrap() > 0);
    assert!(latin.outline_glyph(gid_space).is_none());
}
