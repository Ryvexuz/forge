//! Deterministic OpenUSD assembly export: an ASCII layer (`.usda`) and a USDZ package.
//!
//! Written from the public OpenUSD file-format and USDZ specifications with the Rust standard
//! library only. The layer is millimetres, Z up (`metersPerUnit = 0.001`, `upAxis = "Z"`):
//!
//! ```text
//! /Assembly                 Xform, kind = "assembly" (defaultPrim)
//!   /<prim>                 Xform, kind = "component", xformOp:translate (0, 0, 0)
//!     /mesh                 Mesh: extent, triangles, points, faceVarying flat normals,
//!                           primvars:st (indexed, faceVarying) when the LSCM unwrap succeeds,
//!                           subdivisionScheme "none", material:binding
//!   /Looks                  Scope
//!     /M_<prim>             Material -> PreviewSurface (UsdPreviewSurface)
//! ```
//!
//! Parts are written in the given order (sessions pass name order). Prim names are part labels
//! (else names) reduced to `[A-Za-z_][A-Za-z0-9_]*`; collisions (and the reserved `Looks`) get
//! `_2`, `_3`, ... Numbers use fixed decimals with trailing zeros trimmed and never `-0`; lines
//! end in LF with no trailing spaces.
//!
//! A USDZ package is a STORED ZIP whose first entry is the root layer and whose every file's
//! data starts on a 64-byte boundary, reached by padding each local header's extra field.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::error::{ErrorCode, ModelError};
use crate::session::ModelSession;
use crate::threemf::{MeshPart, crc32, fmt_coord};
use crate::uv::{UvOptions, fmt_uv, unwrap_meshes};

/// Name of the root prim (the layer's `defaultPrim`).
pub const ROOT_PRIM: &str = "Assembly";
/// Name of the material scope under the root.
pub const LOOKS_SCOPE: &str = "Looks";
/// USDZ file data alignment (bytes).
pub const USDZ_ALIGN: usize = 64;
/// Header id of the padding extra field in USDZ local headers.
pub const PAD_EXTRA_ID: u16 = 0x1986;
/// `inputs:roughness` of every preview material.
pub const ROUGHNESS: f64 = 0.4;
/// Per-part diffuse colours (cycled by part index), linear RGB.
pub const PALETTE: [[f64; 3]; 6] = [
    [0.55, 0.66, 0.80],
    [0.80, 0.62, 0.45],
    [0.56, 0.76, 0.56],
    [0.78, 0.56, 0.70],
    [0.82, 0.78, 0.50],
    [0.52, 0.74, 0.76],
];

/// Local file header size without name and extra field.
const LFH_LEN: usize = 30;
/// DOS date 1980-01-01 and time 00:00:00 (as in the 3MF writer).
const DOS_DATE: u16 = (1 << 5) | 1;
const DOS_TIME: u16 = 0;
const ZIP_VERSION: u16 = 20;

fn export_err(msg: impl Into<String>) -> ModelError {
    ModelError::new(ErrorCode::ExportError, msg)
}

// ---------------------------------------------------------------------------------------------
// Names.

/// `s` as a USD identifier: invalid characters become `_`, a leading digit gets a `_` prefix,
/// an empty result becomes `part`.
pub fn sanitize_identifier(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if out.is_empty() {
        return "part".to_string();
    }
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

/// Whether `s` matches `[A-Za-z_][A-Za-z0-9_]*`.
pub fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Unique prim names for `names`, in order: sanitized, then `_2`, `_3`, ... on collision with
/// an earlier name or with [`LOOKS_SCOPE`].
pub fn prim_names<S: AsRef<str>>(names: &[S]) -> Vec<String> {
    let mut used: BTreeSet<String> = BTreeSet::from([LOOKS_SCOPE.to_string()]);
    names
        .iter()
        .map(|n| {
            let base = sanitize_identifier(n.as_ref());
            let mut name = base.clone();
            let mut k = 2usize;
            while used.contains(&name) {
                name = format!("{base}_{k}");
                k += 1;
            }
            used.insert(name.clone());
            name
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Geometry.

/// Checks that `part` is a non-empty, finite (`float`-representable) mesh with in-range
/// indices that fit USD's `int`.
pub fn validate(part: &MeshPart) -> Result<(), ModelError> {
    let name = &part.name;
    if part.vertices.is_empty() || part.triangles.is_empty() {
        return Err(export_err(format!("part `{name}` has no triangles"))
            .with_hint("usd export needs at least one triangle per part"));
    }
    if part.vertices.len() > i32::MAX as usize
        || part.triangles.len().saturating_mul(3) > i32::MAX as usize
    {
        return Err(export_err(format!(
            "part `{name}` is too large for USD int indices"
        )));
    }
    let limit = f64::from(f32::MAX);
    if let Some(i) = part
        .vertices
        .iter()
        .position(|v| v.iter().any(|c| !c.is_finite() || c.abs() > limit))
    {
        return Err(export_err(format!(
            "part `{name}` vertex {i} has a non-finite coordinate"
        ))
        .with_hint("inspect what=print lists mesh defects"));
    }
    let n = part.vertices.len();
    if let Some(i) = part
        .triangles
        .iter()
        .position(|t| t.iter().any(|&v| v >= n))
    {
        return Err(export_err(format!(
            "part `{name}` triangle {i} indexes past the {n} vertices"
        )));
    }
    Ok(())
}

/// Unit face normal of a triangle; degenerate (or overflowing) triangles get `+Z`.
pub fn face_normal(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> [f64; 3] {
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let n = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if len.is_finite() && len > 1e-300 {
        let out = n.map(|x| x / len);
        if out.iter().all(|x| x.is_finite()) {
            return out;
        }
    }
    [0.0, 0.0, 1.0]
}

/// Indexed faceVarying UVs `(st, per-corner indices)` from the LSCM unwrap, or `None` when the
/// mesh cannot be unwrapped (degenerate, non-manifold, too large).
fn part_uvs(part: &MeshPart, opts: &UvOptions) -> Option<(Vec<[f64; 2]>, Vec<usize>)> {
    let atlas = unwrap_meshes(std::slice::from_ref(part), opts).ok()?;
    let p = atlas.parts.into_iter().next()?;
    if p.triangles != part.triangles || p.tri_uv.len() != part.triangles.len() {
        return None;
    }
    if p.uvs
        .iter()
        .any(|q| !(q[0].is_finite() && q[1].is_finite()))
    {
        return None;
    }
    let idx: Vec<usize> = p.tri_uv.iter().flatten().copied().collect();
    if idx.iter().any(|&i| i >= p.uvs.len()) {
        return None;
    }
    Some((p.uvs, idx))
}

// ---------------------------------------------------------------------------------------------
// USDA text.

fn tuple(vals: &[f64], fmt: fn(f64) -> String) -> String {
    let items: Vec<String> = vals.iter().map(|&v| fmt(v)).collect();
    format!("({})", items.join(", "))
}

fn list<I: IntoIterator<Item = String>>(items: I) -> String {
    let items: Vec<String> = items.into_iter().collect();
    format!("[{}]", items.join(", "))
}

fn write_mesh(x: &mut String, part: &MeshPart, prim: &str, opts: &UvOptions) {
    let ind = "            ";
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for v in &part.vertices {
        for k in 0..3 {
            lo[k] = lo[k].min(v[k]);
            hi[k] = hi[k].max(v[k]);
        }
    }
    x.push_str("        def Mesh \"mesh\" (\n");
    x.push_str("            prepend apiSchemas = [\"MaterialBindingAPI\"]\n");
    x.push_str("        )\n        {\n");
    let _ = writeln!(
        x,
        "{ind}float3[] extent = [{}, {}]",
        tuple(&lo, fmt_coord),
        tuple(&hi, fmt_coord)
    );
    let _ = writeln!(
        x,
        "{ind}int[] faceVertexCounts = {}",
        list(part.triangles.iter().map(|_| "3".to_string()))
    );
    let _ = writeln!(
        x,
        "{ind}int[] faceVertexIndices = {}",
        list(part.triangles.iter().flatten().map(|i| i.to_string()))
    );
    let _ = writeln!(
        x,
        "{ind}rel material:binding = </{ROOT_PRIM}/{LOOKS_SCOPE}/M_{prim}>"
    );
    let normals = part.triangles.iter().flat_map(|t| {
        let n = face_normal(
            part.vertices[t[0]],
            part.vertices[t[1]],
            part.vertices[t[2]],
        );
        let s = tuple(&n, fmt_coord);
        [s.clone(), s.clone(), s]
    });
    let _ = writeln!(x, "{ind}normal3f[] normals = {} (", list(normals));
    let _ = writeln!(x, "{ind}    interpolation = \"faceVarying\"\n{ind})");
    let _ = writeln!(
        x,
        "{ind}point3f[] points = {}",
        list(part.vertices.iter().map(|v| tuple(v, fmt_coord)))
    );
    if let Some((st, idx)) = part_uvs(part, opts) {
        let _ = writeln!(
            x,
            "{ind}texCoord2f[] primvars:st = {} (",
            list(st.iter().map(|q| tuple(q, fmt_uv)))
        );
        let _ = writeln!(x, "{ind}    interpolation = \"faceVarying\"\n{ind})");
        let _ = writeln!(
            x,
            "{ind}int[] primvars:st:indices = {}",
            list(idx.iter().map(|i| i.to_string()))
        );
    }
    let _ = writeln!(x, "{ind}uniform token subdivisionScheme = \"none\"");
    x.push_str("        }\n");
}

fn write_material(x: &mut String, prim: &str, color: [f64; 3]) {
    let mat = format!("M_{prim}");
    let _ = writeln!(x, "        def Material \"{mat}\"\n        {{");
    let _ = writeln!(
        x,
        "            token outputs:surface.connect = </{ROOT_PRIM}/{LOOKS_SCOPE}/{mat}/PreviewSurface.outputs:surface>"
    );
    x.push('\n');
    x.push_str("            def Shader \"PreviewSurface\"\n            {\n");
    let ind = "                ";
    let _ = writeln!(x, "{ind}uniform token info:id = \"UsdPreviewSurface\"");
    let _ = writeln!(
        x,
        "{ind}color3f inputs:diffuseColor = {}",
        tuple(&color, fmt_coord)
    );
    let _ = writeln!(x, "{ind}float inputs:metallic = 0");
    let _ = writeln!(x, "{ind}float inputs:roughness = {}", fmt_coord(ROUGHNESS));
    let _ = writeln!(x, "{ind}token outputs:surface");
    x.push_str("            }\n        }\n");
}

/// The `.usda` layer for `parts` (prim names from `MeshPart::name`, in the given order).
/// UVs come from the LSCM unwrap with `uv` and are omitted for parts that cannot be unwrapped.
pub fn encode_usda(parts: &[MeshPart], uv: &UvOptions) -> Result<String, ModelError> {
    uv.validate()?;
    if parts.is_empty() {
        return Err(export_err("usd export needs at least one part")
            .with_hint("create one with eval first"));
    }
    for p in parts {
        validate(p)?;
    }
    let prims = prim_names(&parts.iter().map(|p| p.name.as_str()).collect::<Vec<_>>());
    let mut x = String::new();
    x.push_str("#usda 1.0\n(\n");
    let _ = writeln!(x, "    defaultPrim = \"{ROOT_PRIM}\"");
    x.push_str("    doc = \"forge-model assembly (mm)\"\n");
    x.push_str("    metersPerUnit = 0.001\n");
    x.push_str("    upAxis = \"Z\"\n)\n\n");
    let _ = writeln!(
        x,
        "def Xform \"{ROOT_PRIM}\" (\n    kind = \"assembly\"\n)\n{{"
    );
    for (p, prim) in parts.iter().zip(&prims) {
        let _ = writeln!(
            x,
            "    def Xform \"{prim}\" (\n        kind = \"component\"\n    )\n    {{"
        );
        x.push_str("        double3 xformOp:translate = (0, 0, 0)\n");
        x.push_str("        uniform token[] xformOpOrder = [\"xformOp:translate\"]\n\n");
        write_mesh(&mut x, p, prim, uv);
        x.push_str("    }\n\n");
    }
    let _ = writeln!(x, "    def Scope \"{LOOKS_SCOPE}\"\n    {{");
    for (i, prim) in prims.iter().enumerate() {
        if i > 0 {
            x.push('\n');
        }
        write_material(&mut x, prim, PALETTE[i % PALETTE.len()]);
    }
    x.push_str("    }\n}\n");
    Ok(x)
}

// ---------------------------------------------------------------------------------------------
// USDZ package.

fn u32_field(v: usize, what: &str) -> Result<u32, ModelError> {
    u32::try_from(v)
        .ok()
        .filter(|&x| x != u32::MAX)
        .ok_or_else(|| {
            export_err(format!("usdz package {what} exceeds the 32-bit ZIP limit"))
                .with_hint("export fewer or smaller parts")
        })
}

fn u16_field(v: usize, what: &str) -> Result<u16, ModelError> {
    u16::try_from(v)
        .ok()
        .filter(|&x| x != u16::MAX)
        .ok_or_else(|| export_err(format!("usdz package {what} exceeds the ZIP limit")))
}

/// Extra-field length that moves file data starting at `base` (local header offset + 30 +
/// name length) onto a 64-byte boundary: 0 when already aligned, else the gap, widened by 64
/// when it is too short for the 4-byte extra-field header.
pub fn pad_len(base: usize) -> usize {
    let rem = base % USDZ_ALIGN;
    if rem == 0 {
        return 0;
    }
    let pad = USDZ_ALIGN - rem;
    if pad < 4 { pad + USDZ_ALIGN } else { pad }
}

/// A USDZ package of `entries` in order: STORED, CRC-32, fixed timestamps, every file's data at
/// a 64-byte aligned offset. The first entry must be a USD layer (`.usda`, `.usdc` or `.usd`).
pub fn usdz_package(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, ModelError> {
    let Some((first, _)) = entries.first() else {
        return Err(export_err("usdz package needs at least one file"));
    };
    if ![".usda", ".usdc", ".usd"]
        .iter()
        .any(|e| first.ends_with(e))
    {
        return Err(export_err(format!(
            "usdz root `{first}` is not a USD layer"
        )));
    }
    let count = u16_field(entries.len(), "entry count")?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        if name.is_empty() || !seen.insert(*name) {
            return Err(export_err(format!(
                "usdz entry name `{name}` is empty or repeated"
            )));
        }
        let flags: u16 = if name.is_ascii() { 0 } else { 0x0800 };
        let name_len = u16_field(name.len(), "entry name length")?;
        let size = u32_field(data.len(), "entry size")?;
        let offset = u32_field(out.len(), "offset")?;
        let extra = pad_len(out.len() + LFH_LEN + name.len());
        let crc = crc32(data);
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&DOS_TIME.to_le_bytes());
        out.extend_from_slice(&DOS_DATE.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&(extra as u16).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        if extra > 0 {
            out.extend_from_slice(&PAD_EXTRA_ID.to_le_bytes());
            out.extend_from_slice(&((extra - 4) as u16).to_le_bytes());
            out.resize(out.len() + extra - 4, 0);
        }
        if !out.len().is_multiple_of(USDZ_ALIGN) {
            return Err(export_err("usdz entry data is not 64-byte aligned"));
        }
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&ZIP_VERSION.to_le_bytes());
        central.extend_from_slice(&ZIP_VERSION.to_le_bytes());
        central.extend_from_slice(&flags.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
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
        .ok_or_else(|| export_err("usdz package size overflows"))?;
    u32_field(total, "archive size")?;
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Session.

/// Meshes of `part` ([`crate::export::ALL_PARTS`]: every part in name order), each named by its
/// label, else its part name.
pub fn session_meshes(session: &ModelSession, part: &str) -> Result<Vec<MeshPart>, ModelError> {
    let names = if part == crate::export::ALL_PARTS {
        session.part_names()
    } else {
        vec![part.to_string()]
    };
    if names.is_empty() {
        return Err(export_err("the session has no parts").with_hint("create one with eval first"));
    }
    names
        .iter()
        .map(|n| {
            let p = session.part(n).ok_or_else(|| {
                ModelError::new(ErrorCode::UnknownName, format!("unknown part `{n}`"))
                    .with_hint(format!("parts: {}", session.part_names().join(", ")))
            })?;
            let mut mesh = crate::threemf::body_mesh(n, &p.body)?;
            if let Some(label) = &p.label {
                mesh.name.clone_from(label);
            }
            Ok(mesh)
        })
        .collect()
}

/// `.usda` bytes of `part` (or every part) of the session.
pub fn session_usda(
    session: &ModelSession,
    part: &str,
    uv: &UvOptions,
) -> Result<Vec<u8>, ModelError> {
    encode_usda(&session_meshes(session, part)?, uv).map(String::into_bytes)
}

/// `.usdz` bytes of `part` (or every part): one root layer named `<stem>.usda`.
pub fn session_usdz(
    session: &ModelSession,
    part: &str,
    stem: &str,
    uv: &UvOptions,
) -> Result<Vec<u8>, ModelError> {
    let layer = session_usda(session, part, uv)?;
    usdz_package(&[(&format!("{stem}.usda"), &layer)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_lands_on_64_with_room_for_the_header() {
        for base in 0..512 {
            let p = pad_len(base);
            assert_eq!((base + p) % USDZ_ALIGN, 0, "base {base}");
            assert!(p == 0 || p >= 4, "base {base} pad {p}");
            assert!(p < USDZ_ALIGN + 4);
        }
    }

    #[test]
    fn identifiers() {
        assert_eq!(sanitize_identifier("flanged-plate"), "flanged_plate");
        assert_eq!(sanitize_identifier("3d"), "_3d");
        assert_eq!(sanitize_identifier(""), "part");
        assert_eq!(sanitize_identifier("é"), "_");
        assert_eq!(
            prim_names(&["a-b", "a_b", "a_b_2", "Looks"]),
            ["a_b", "a_b_2", "a_b_2_2", "Looks_2"]
        );
        assert!(is_identifier("_x1") && !is_identifier("1x") && !is_identifier(""));
    }

    #[test]
    fn degenerate_normal_is_unit() {
        let n = face_normal([0.0; 3], [0.0; 3], [1.0, 0.0, 0.0]);
        assert_eq!(n, [0.0, 0.0, 1.0]);
    }
}
