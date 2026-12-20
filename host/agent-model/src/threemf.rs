//! Deterministic 3MF (Core Specification 1.2.3) writer.
//!
//! A 3MF file is an OPC package: a ZIP archive holding `[Content_Types].xml`, `_rels/.rels` and
//! the model part `3D/3dmodel.model`. Entries are STORED (method 0) with IEEE CRC-32 and a fixed
//! DOS timestamp (1980-01-01 00:00:00), in a fixed order, so identical meshes always encode to
//! identical bytes. Everything here is written from the public specifications with the Rust
//! standard library only.

use std::fmt::Write as _;

use crate::error::{ErrorCode, ModelError};
use crate::kernel::Body;

/// One mesh object in the model (mm, outward counter-clockwise triangles).
#[derive(Debug, Clone, PartialEq)]
pub struct MeshPart {
    pub name: String,
    pub vertices: Vec<[f64; 3]>,
    pub triangles: Vec<[usize; 3]>,
}

/// Content type of OPC relationship parts.
pub const RELS_CONTENT_TYPE: &str = "application/vnd.openxmlformats-package.relationships+xml";
/// Content type of the 3MF model part.
pub const MODEL_CONTENT_TYPE: &str = "application/vnd.ms-package.3dmanufacturing-3dmodel+xml";
/// Relationship type of the package's start part.
pub const MODEL_REL_TYPE: &str = "http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel";
/// 3MF core namespace.
pub const CORE_NS: &str = "http://schemas.microsoft.com/3dmanufacturing/core/2015/02";
/// Path of the model part inside the package.
pub const MODEL_PATH: &str = "3D/3dmodel.model";
/// Twice the triangle area (mm^2) at or below which a triangle is degenerate.
pub const DEGENERATE_AREA2_MM2: f64 = 1e-12;
/// Grid (mm) on which tessellation vertices are welded into an indexed mesh.
pub const WELD_GRID_MM: f64 = 1e-6;

/// DOS date for 1980-01-01 (year offset 0, month 1, day 1).
const DOS_DATE: u16 = (1 << 5) | 1;
/// DOS time 00:00:00.
const DOS_TIME: u16 = 0;
/// "Version needed to extract" / "version made by": 2.0.
const ZIP_VERSION: u16 = 20;

fn export_err(msg: impl Into<String>) -> ModelError {
    ModelError::new(ErrorCode::ExportError, msg)
}

/// IEEE 802.3 CRC-32 (reflected polynomial 0xEDB88320), as used by ZIP.
pub fn crc32(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    let mut c = 0xFFFF_FFFFu32;
    for &b in bytes {
        c = TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

fn u32_field(v: usize, what: &str) -> Result<u32, ModelError> {
    u32::try_from(v)
        .ok()
        .filter(|&x| x != u32::MAX)
        .ok_or_else(|| {
            export_err(format!("3mf package {what} exceeds the 32-bit ZIP limit"))
                .with_hint("export fewer or smaller parts")
        })
}

fn u16_field(v: usize, what: &str) -> Result<u16, ModelError> {
    u16::try_from(v)
        .ok()
        .filter(|&x| x != u16::MAX)
        .ok_or_else(|| export_err(format!("3mf package {what} exceeds the ZIP limit")))
}

/// A STORED (uncompressed) ZIP archive of `entries` in the given order, with fixed timestamps.
/// Fails closed when a count, size or offset does not fit classic (non-ZIP64) fields.
pub fn zip_store(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, ModelError> {
    let count = u16_field(entries.len(), "entry count")?;
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        // General-purpose bit 11: the name is UTF-8.
        let flags: u16 = if name.is_ascii() { 0 } else { 0x0800 };
        let name_len = u16_field(name.len(), "entry name length")?;
        let size = u32_field(data.len(), "entry size")?;
        let offset = u32_field(out.len(), "offset")?;
        let crc = crc32(data);
        // Local file header.
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&DOS_TIME.to_le_bytes());
        out.extend_from_slice(&DOS_DATE.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes()); // compressed
        out.extend_from_slice(&size.to_le_bytes()); // uncompressed
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra length
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        // Central directory header.
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&ZIP_VERSION.to_le_bytes()); // made by
        central.extend_from_slice(&ZIP_VERSION.to_le_bytes()); // needed
        central.extend_from_slice(&flags.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        central.extend_from_slice(&DOS_TIME.to_le_bytes());
        central.extend_from_slice(&DOS_DATE.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
        central.extend_from_slice(&0u32.to_le_bytes()); // external attributes
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = u32_field(out.len(), "central directory offset")?;
    let cd_size = u32_field(central.len(), "central directory size")?;
    out.extend_from_slice(&central);
    let total = out
        .len()
        .checked_add(22)
        .ok_or_else(|| export_err("3mf package archive size overflows"))?;
    u32_field(total, "archive size")?;
    // End of central directory record.
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // this disk
    out.extend_from_slice(&0u16.to_le_bytes()); // disk with the central directory
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment length
    Ok(out)
}

/// Escapes the five XML special characters.
pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Whether `c` may appear in an XML 1.0 document (`Char` production; tab, LF and CR allowed).
pub fn xml_char(c: char) -> bool {
    !matches!(c, '\0'..='\u{8}' | '\u{B}' | '\u{C}' | '\u{E}'..='\u{1F}' | '\u{FFFE}' | '\u{FFFF}')
}

/// Deterministic coordinate text: six decimals (1 nm), trailing zeros trimmed, never `-0`.
pub fn fmt_coord(v: f64) -> String {
    let mut s = format!("{v:.6}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".to_string() } else { s }
}

fn area2(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> f64 {
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let n = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt()
}

/// Checks that `part` is a non-empty, finite mesh of in-range, non-degenerate triangles.
pub fn validate(part: &MeshPart) -> Result<(), ModelError> {
    let name = &part.name;
    if let Some(c) = name.chars().find(|&c| !xml_char(c)) {
        return Err(export_err(format!(
            "part name {name:?} has character U+{:04X}, which XML 1.0 forbids",
            u32::from(c)
        ))
        .with_hint("rename the part without control characters"));
    }
    if part.vertices.is_empty() || part.triangles.is_empty() {
        return Err(export_err(format!("part `{name}` has an empty mesh"))
            .with_hint("3mf needs at least one triangle per part"));
    }
    if let Some(i) = part
        .vertices
        .iter()
        .position(|v| v.iter().any(|c| !c.is_finite()))
    {
        return Err(export_err(format!(
            "part `{name}` vertex {i} has a non-finite coordinate"
        )));
    }
    let n = part.vertices.len();
    for (i, t) in part.triangles.iter().enumerate() {
        if t.iter().any(|&v| v >= n) {
            return Err(export_err(format!(
                "part `{name}` triangle {i} indexes past the {n} vertices"
            )));
        }
        let [a, b, c] = t.map(|v| part.vertices[v]);
        if t[0] == t[1] || t[1] == t[2] || t[0] == t[2] || area2(a, b, c) <= DEGENERATE_AREA2_MM2 {
            return Err(export_err(format!(
                "part `{name}` triangle {i} is degenerate (zero area)"
            ))
            .with_hint("inspect what=print lists mesh defects"));
        }
    }
    Ok(())
}

fn content_types_xml() -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" ContentType=\"{RELS_CONTENT_TYPE}\"/>\
<Default Extension=\"model\" ContentType=\"{MODEL_CONTENT_TYPE}\"/>\
</Types>\n"
    )
}

fn rels_xml() -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Target=\"/{MODEL_PATH}\" Id=\"rel0\" Type=\"{MODEL_REL_TYPE}\"/>\
</Relationships>\n"
    )
}

/// The `3D/3dmodel.model` XML for `parts` (already validated and sorted).
fn model_xml(parts: &[&MeshPart]) -> String {
    let mut x = String::new();
    x.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let _ = writeln!(
        x,
        "<model unit=\"millimeter\" xml:lang=\"en-US\" xmlns=\"{CORE_NS}\">"
    );
    x.push_str(" <resources>\n");
    for (i, p) in parts.iter().enumerate() {
        let _ = writeln!(
            x,
            "  <object id=\"{}\" type=\"model\" name=\"{}\">",
            i + 1,
            xml_escape(&p.name)
        );
        x.push_str("   <mesh>\n    <vertices>\n");
        for v in &p.vertices {
            let _ = writeln!(
                x,
                "     <vertex x=\"{}\" y=\"{}\" z=\"{}\"/>",
                fmt_coord(v[0]),
                fmt_coord(v[1]),
                fmt_coord(v[2])
            );
        }
        x.push_str("    </vertices>\n    <triangles>\n");
        for t in &p.triangles {
            let _ = writeln!(
                x,
                "     <triangle v1=\"{}\" v2=\"{}\" v3=\"{}\"/>",
                t[0], t[1], t[2]
            );
        }
        x.push_str("    </triangles>\n   </mesh>\n  </object>\n");
    }
    x.push_str(" </resources>\n <build>\n");
    for i in 0..parts.len() {
        let _ = writeln!(x, "  <item objectid=\"{}\"/>", i + 1);
    }
    x.push_str(" </build>\n</model>\n");
    x
}

/// Encodes `parts` (one object and build item each, ordered by name) as a 3MF package.
pub fn encode(parts: &[MeshPart]) -> Result<Vec<u8>, ModelError> {
    if parts.is_empty() {
        return Err(export_err("3mf export needs at least one part"));
    }
    let mut sorted: Vec<&MeshPart> = parts.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(w) = sorted.windows(2).find(|w| w[0].name == w[1].name) {
        return Err(export_err(format!(
            "duplicate 3mf object name `{}`",
            w[0].name
        )));
    }
    for p in &sorted {
        validate(p)?;
    }
    let ct = content_types_xml();
    let rels = rels_xml();
    let model = model_xml(&sorted);
    zip_store(&[
        ("[Content_Types].xml", ct.as_bytes()),
        ("_rels/.rels", rels.as_bytes()),
        (MODEL_PATH, model.as_bytes()),
    ])
}

/// Welds a triangle soup into an indexed mesh: vertices closer than [`WELD_GRID_MM`] (same grid
/// cell) merge, numbered in order of first appearance; triangles that collapse onto a repeated
/// vertex are tessellation slivers and are dropped.
pub fn weld(soup: &[[[f64; 3]; 3]]) -> (Vec<[f64; 3]>, Vec<[usize; 3]>) {
    let mut index: std::collections::HashMap<[i64; 3], usize> = std::collections::HashMap::new();
    let mut verts = Vec::new();
    let mut tris = Vec::with_capacity(soup.len());
    for t in soup {
        let mut ids = [0usize; 3];
        for (k, p) in t.iter().enumerate() {
            // Non-finite coordinates are kept apart so validation reports them.
            let key = if p.iter().all(|c| c.is_finite()) {
                p.map(|c| (c / WELD_GRID_MM).round() as i64)
            } else {
                [i64::MIN, i64::MIN, verts.len() as i64]
            };
            ids[k] = *index.entry(key).or_insert_with(|| {
                verts.push(p.map(|c| if c == 0.0 { 0.0 } else { c }));
                verts.len() - 1
            });
        }
        if ids[0] != ids[1] && ids[1] != ids[2] && ids[0] != ids[2] {
            tris.push(ids);
        }
    }
    (verts, tris)
}

/// The indexed triangle mesh of a body (OCCT bodies are tessellated at the export deflection).
pub fn body_mesh(name: &str, body: &Body) -> Result<MeshPart, ModelError> {
    let soup = body.triangle_soup(crate::kernel::occt::LIN_DEFLECTION_MM)?;
    let (vertices, triangles) = weld(&soup);
    Ok(MeshPart {
        name: name.to_string(),
        vertices,
        triangles,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn coordinates_are_canonical() {
        assert_eq!(fmt_coord(-0.0), "0");
        assert_eq!(fmt_coord(-1e-9), "0");
        assert_eq!(fmt_coord(10.0), "10");
        assert_eq!(fmt_coord(0.25), "0.25");
        assert_eq!(fmt_coord(-3.5), "-3.5");
    }

    #[test]
    fn escapes_xml() {
        assert_eq!(xml_escape("a&<>\"'b"), "a&amp;&lt;&gt;&quot;&apos;b");
    }
}
