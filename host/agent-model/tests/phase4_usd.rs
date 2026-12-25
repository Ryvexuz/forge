//! Phase 4D: pure-Rust OpenUSD assembly export (USDA layer and 64-byte aligned USDZ package).

use foundation::path::Canonical as _;
mod common;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use agent_model::export::{
    ALL_PARTS, ExportFormat, ExportOptions, export_bytes_named, export_bytes_with, export_to,
    export_to_with,
};
use agent_model::threemf::{MeshPart, crc32};
use agent_model::usd::{self, encode_usda, is_identifier, pad_len, usdz_package};
use agent_model::{BrepBackend, ErrorCode, EvalOptions, ModelError, ModelSession, UvOptions};
use brep_kernel::occt_native::StepWriteSchema;
use common::{Client, backends, get, s, scratch, session, text};

// ---------------------------------------------------------------------------------------------
// Helpers

const ASSEMBLY: &str = "\
a = box(10, 20, 30)
b = cylinder(d=10, h=10, at=(30, 0, 0))
kernel mesh
m = box(8, 8, 8, at=(0, 40, 0))
";

fn eval(ses: &mut ModelSession, code: &str) {
    ses.eval(code, &EvalOptions::default())
        .unwrap_or_else(|e| panic!("eval failed: {e}\n{code}"));
}

fn assembly(backend: BrepBackend) -> ModelSession {
    let mut ses = session(backend);
    eval(&mut ses, ASSEMBLY);
    ses
}

fn usda(ses: &ModelSession, part: &str) -> String {
    let bytes = export_bytes_with(ses, part, ExportFormat::Usda, &ExportOptions::default())
        .unwrap_or_else(|e| panic!("usda export of {part}: {e}"));
    String::from_utf8(bytes).expect("usda is UTF-8")
}

fn mesh(name: &str, vertices: Vec<[f64; 3]>, triangles: Vec<[usize; 3]>) -> MeshPart {
    MeshPart {
        name: name.into(),
        vertices,
        triangles,
    }
}

fn tetra(name: &str) -> MeshPart {
    mesh(
        name,
        vec![
            [0.0, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            [0.0, 10.0, 0.0],
            [0.0, 0.0, 10.0],
        ],
        vec![[0, 2, 1], [0, 1, 3], [1, 2, 3], [0, 3, 2]],
    )
}

/// Text of every `def <ty> "<name>"` block start, in order.
fn defs(text: &str, ty: &str) -> Vec<String> {
    let key = format!("def {ty} \"");
    text.lines()
        .filter_map(|l| l.trim_start().strip_prefix(&key))
        .map(|r| r.split('"').next().unwrap().to_string())
        .collect()
}

/// The bracketed array after `<decl> = ` on each line containing it (one per mesh).
fn arrays<'a>(text: &'a str, decl: &str) -> Vec<&'a str> {
    let key = format!("{decl} = [");
    text.lines()
        .filter_map(|l| {
            let i = l.find(&key)?;
            let rest = &l[i + key.len() - 1..];
            let end = rest.rfind(']')?;
            Some(&rest[1..end])
        })
        .collect()
}

fn ints(arr: &str) -> Vec<i64> {
    arr.split(',')
        .map(|v| v.trim().parse().expect("int"))
        .collect()
}

fn tuples(arr: &str, n: usize) -> Vec<Vec<f64>> {
    let out: Vec<Vec<f64>> = arr
        .split(')')
        .map(|t| t.trim_start_matches([',', ' ', '(']))
        .filter(|t| !t.is_empty())
        .map(|t| {
            t.split(',')
                .map(|v| v.trim().parse::<f64>().expect("float"))
                .collect()
        })
        .collect();
    assert!(out.iter().all(|t| t.len() == n), "tuple arity {n}: {arr}");
    out
}

fn sha(bytes: &[u8]) -> String {
    foundation::sha256::sha256_hex(bytes)
}

fn le16(b: &[u8], at: usize) -> usize {
    u16::from_le_bytes([b[at], b[at + 1]]) as usize
}

fn le32(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize
}

/// One parsed ZIP entry: `(name, data offset, data)`.
type Entry = (String, usize, Vec<u8>);

/// Parses a stored ZIP via its EOCD and central directory, cross-checking each local header,
/// and asserts the USDZ rules (method 0, CRC, sizes, 64-byte aligned data).
fn parse_usdz(z: &[u8]) -> Vec<Entry> {
    assert!(z.len() >= 22);
    let eocd = z.len() - 22;
    assert_eq!(le32(z, eocd), 0x0605_4b50, "EOCD signature (no comment)");
    let count = le16(z, eocd + 10);
    assert_eq!(le16(z, eocd + 8), count);
    let cd_size = le32(z, eocd + 12);
    let cd_off = le32(z, eocd + 16);
    assert_eq!(cd_off + cd_size, eocd, "central directory ends at EOCD");
    let mut p = cd_off;
    let mut out = Vec::new();
    let mut next_local = 0;
    for _ in 0..count {
        assert_eq!(le32(z, p), 0x0201_4b50, "central header signature");
        assert_eq!(le16(z, p + 10), 0, "central: stored");
        let crc = le32(z, p + 16) as u32;
        let csize = le32(z, p + 20);
        let usize_ = le32(z, p + 24);
        assert_eq!(csize, usize_);
        let nlen = le16(z, p + 28);
        let elen = le16(z, p + 30);
        let clen = le16(z, p + 32);
        let lho = le32(z, p + 42);
        let name = String::from_utf8(z[p + 46..p + 46 + nlen].to_vec()).unwrap();
        p += 46 + nlen + elen + clen;
        // Local header.
        assert_eq!(lho, next_local, "entries are contiguous");
        assert_eq!(le32(z, lho), 0x0403_4b50, "local header signature");
        assert_eq!(le16(z, lho + 6) & 0x0008, 0, "no data descriptor");
        assert_eq!(le16(z, lho + 8), 0, "local: stored");
        assert_eq!(le32(z, lho + 14) as u32, crc);
        assert_eq!(le32(z, lho + 18), csize);
        assert_eq!(le32(z, lho + 22), csize);
        assert_eq!(le16(z, lho + 26), nlen);
        let lext = le16(z, lho + 28);
        assert_eq!(&z[lho + 30..lho + 30 + nlen], name.as_bytes());
        if lext > 0 {
            // A well-formed extra field: 4-byte header + payload filling it exactly.
            let ext = &z[lho + 30 + nlen..lho + 30 + nlen + lext];
            assert!(lext >= 4, "extra field fits its header");
            assert_eq!(le16(ext, 2) + 4, lext, "extra payload length");
            assert_eq!(le16(ext, 0), usd::PAD_EXTRA_ID as usize);
        }
        let data_off = lho + 30 + nlen + lext;
        assert_eq!(
            data_off % 64,
            0,
            "`{name}` data at {data_off} is 64-byte aligned"
        );
        let data = z[data_off..data_off + csize].to_vec();
        assert_eq!(crc32(&data), crc, "CRC of `{name}`");
        next_local = data_off + csize;
        out.push((name, data_off, data));
    }
    assert_eq!(
        next_local, cd_off,
        "central directory follows the last file"
    );
    assert_eq!(p, eocd);
    out
}

/// Structural lint of a `.usda` layer.
fn check_syntax(t: &str) {
    assert!(t.starts_with("#usda 1.0\n"), "header");
    assert!(!t.contains('\r'), "LF only");
    assert!(t.ends_with("}\n"));
    for (i, l) in t.lines().enumerate() {
        assert_eq!(l, l.trim_end(), "trailing whitespace on line {}", i + 1);
        assert!(!l.contains('\t'), "tab on line {}", i + 1);
    }
    for (o, c) in [('{', '}'), ('[', ']'), ('(', ')')] {
        let mut depth = 0i64;
        let mut in_str = false;
        for ch in t.chars() {
            if ch == '"' {
                in_str = !in_str;
            }
            if in_str {
                continue;
            }
            if ch == o {
                depth += 1;
            } else if ch == c {
                depth -= 1;
                assert!(depth >= 0, "unbalanced {c}");
            }
        }
        assert_eq!(depth, 0, "unbalanced {o}{c}");
        assert!(!in_str, "unterminated string");
    }
    for w in t.split(|c: char| !c.is_ascii_alphanumeric()) {
        let w = w.to_ascii_lowercase();
        assert!(
            !matches!(w.as_str(), "nan" | "inf" | "infinity"),
            "non-finite `{w}`"
        );
    }
    // No negative zero anywhere a number starts.
    for w in t.split(|c: char| !(c.is_ascii_digit() || c == '-' || c == '.')) {
        if let Ok(v) = w.parse::<f64>() {
            assert!(!(v == 0.0 && w.starts_with('-')), "negative zero `{w}`");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// 1. Syntax and stage metadata

#[test]
fn usda_header_metadata_and_syntax() {
    for backend in backends() {
        let ses = assembly(backend);
        let t = usda(&ses, ALL_PARTS);
        check_syntax(&t);
        let head: Vec<&str> = t.lines().take(7).collect();
        assert_eq!(head[0], "#usda 1.0");
        assert_eq!(head[1], "(");
        assert!(t.contains("\n    defaultPrim = \"Assembly\"\n"));
        assert!(t.contains("\n    metersPerUnit = 0.001\n"));
        assert!(t.contains("\n    upAxis = \"Z\"\n"));
        // Stage metadata closes before the root prim.
        let meta_end = t.find("\n)\n").unwrap();
        assert!(meta_end < t.find("def Xform \"Assembly\"").unwrap());
        // Single-part export is just as well formed.
        check_syntax(&usda(&ses, "b"));
    }
}

// ---------------------------------------------------------------------------------------------
// 2. Hierarchy and materials

#[test]
fn usda_hierarchy_and_materials() {
    let ses = assembly(BrepBackend::Faceted);
    let t = usda(&ses, ALL_PARTS);
    assert!(t.contains("def Xform \"Assembly\" (\n    kind = \"assembly\"\n)\n{\n"));
    assert_eq!(defs(&t, "Xform"), ["Assembly", "a", "b", "m"]);
    assert_eq!(defs(&t, "Mesh"), ["mesh", "mesh", "mesh"]);
    assert_eq!(t.matches("kind = \"component\"").count(), 3);
    assert_eq!(
        t.matches("double3 xformOp:translate = (0, 0, 0)").count(),
        3
    );
    assert_eq!(
        t.matches("uniform token[] xformOpOrder = [\"xformOp:translate\"]")
            .count(),
        3
    );
    assert_eq!(
        t.matches("uniform token subdivisionScheme = \"none\"")
            .count(),
        3
    );
    assert_eq!(arrays(&t, "float3[] extent").len(), 3);
    assert_eq!(defs(&t, "Scope"), ["Looks"]);
    assert_eq!(defs(&t, "Material"), ["M_a", "M_b", "M_m"]);
    assert_eq!(defs(&t, "Shader"), ["PreviewSurface"; 3]);
    assert_eq!(
        t.matches("uniform token info:id = \"UsdPreviewSurface\"")
            .count(),
        3
    );
    assert_eq!(t.matches("color3f inputs:diffuseColor = (").count(), 3);
    assert_eq!(t.matches("float inputs:roughness = 0.4\n").count(), 3);
    assert_eq!(t.matches("float inputs:metallic = 0\n").count(), 3);
    assert_eq!(t.matches("token outputs:surface\n").count(), 3);
    for m in ["a", "b", "m"] {
        assert!(t.contains(&format!("rel material:binding = </Assembly/Looks/M_{m}>")));
        assert!(t.contains(&format!(
            "token outputs:surface.connect = </Assembly/Looks/M_{m}/PreviewSurface.outputs:surface>"
        )));
    }
    assert_eq!(
        t.matches("prepend apiSchemas = [\"MaterialBindingAPI\"]")
            .count(),
        3
    );
    // Looks sits inside /Assembly, after the parts.
    assert!(t.find("def Scope \"Looks\"").unwrap() > t.find("def Xform \"m\"").unwrap());
    assert!(t.contains("    def Scope \"Looks\"\n    {\n"));
}

// ---------------------------------------------------------------------------------------------
// 3. Geometry and UVs

fn check_geometry(t: &str, expected_tris: &[usize]) {
    let counts = arrays(t, "int[] faceVertexCounts");
    let indices = arrays(t, "int[] faceVertexIndices");
    let points = arrays(t, "point3f[] points");
    let normals = arrays(t, "normal3f[] normals");
    let extents = arrays(t, "float3[] extent");
    assert_eq!(counts.len(), expected_tris.len());
    for k in 0..counts.len() {
        let c = ints(counts[k]);
        assert_eq!(c.len(), expected_tris[k], "mesh {k} triangle count");
        assert!(c.iter().all(|&n| n == 3));
        let pts = tuples(points[k], 3);
        assert!(pts.iter().flatten().all(|v| v.is_finite()));
        let idx = ints(indices[k]);
        assert_eq!(idx.len(), 3 * c.len());
        assert!(idx.iter().all(|&i| i >= 0 && (i as usize) < pts.len()));
        let ns = tuples(normals[k], 3);
        assert_eq!(ns.len(), idx.len(), "faceVarying normals");
        for n in &ns {
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            assert!((len - 1.0).abs() < 1e-5, "normal length {len}");
        }
        // Normals agree with the winding of each triangle.
        for (tri, n) in idx.chunks(3).zip(ns.chunks(3)) {
            let [a, b, c] = [0, 1, 2].map(|j| &pts[tri[j] as usize]);
            let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
            let cr = [
                u[1] * v[2] - u[2] * v[1],
                u[2] * v[0] - u[0] * v[2],
                u[0] * v[1] - u[1] * v[0],
            ];
            let d = cr[0] * n[0][0] + cr[1] * n[0][1] + cr[2] * n[0][2];
            assert!(d > 0.0, "normal follows winding");
            assert_eq!(n[0], n[1]);
            assert_eq!(n[1], n[2]);
        }
        let ext = tuples(extents[k], 3);
        assert_eq!(ext.len(), 2);
        for axis in 0..3 {
            let lo = pts.iter().map(|p| p[axis]).fold(f64::INFINITY, f64::min);
            let hi = pts
                .iter()
                .map(|p| p[axis])
                .fold(f64::NEG_INFINITY, f64::max);
            assert_eq!(ext[0][axis], lo);
            assert_eq!(ext[1][axis], hi);
        }
    }
}

#[test]
fn usda_geometry_normals_and_uvs() {
    for backend in backends() {
        let ses = assembly(backend);
        let t = usda(&ses, ALL_PARTS);
        let tris: Vec<usize> = ["a", "b", "m"]
            .iter()
            .map(|n| {
                agent_model::threemf::body_mesh(n, &ses.part(n).unwrap().body)
                    .unwrap()
                    .triangles
                    .len()
            })
            .collect();
        assert_eq!(tris[0], 12, "box");
        check_geometry(&t, &tris);
        // Box points span the box.
        let ext = tuples(arrays(&t, "float3[] extent")[0], 3);
        assert_eq!(ext, [vec![0.0, 0.0, 0.0], vec![10.0, 20.0, 30.0]]);
        // UVs: every part unwraps, indexed faceVarying, in [0, 1].
        let st = arrays(&t, "texCoord2f[] primvars:st");
        let sti = arrays(&t, "int[] primvars:st:indices");
        assert_eq!(st.len(), 3);
        assert_eq!(sti.len(), 3);
        assert_eq!(t.matches("interpolation = \"faceVarying\"").count(), 6);
        for k in 0..3 {
            let uv = tuples(st[k], 2);
            let idx = ints(sti[k]);
            assert_eq!(idx.len(), 3 * tris[k]);
            assert!(idx.iter().all(|&i| i >= 0 && (i as usize) < uv.len()));
            assert!(uv.iter().flatten().all(|&c| (0.0..=1.0).contains(&c)));
        }
        // The box's UVs match the OBJ export's (same unwrap).
        let atlas =
            agent_model::uv::unwrap_session(&ses, Some("a"), &UvOptions::default()).unwrap();
        assert_eq!(tuples(st[0], 2).len(), atlas.parts[0].uvs.len());
    }
}

#[test]
fn non_unwrappable_mesh_omits_st_and_degenerate_normals_stay_finite() {
    // Two triangles share an edge three ways (non-manifold) and one is degenerate.
    let part = mesh(
        "odd",
        vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
            [2.0, 0.0, 0.0],
        ],
        vec![[0, 1, 2], [1, 0, 3], [0, 1, 4], [0, 1, 5]],
    );
    let t = encode_usda(&[part], &UvOptions::default()).unwrap();
    check_syntax(&t);
    assert!(!t.contains("primvars:st"), "unwrap fails -> st omitted");
    let ns = tuples(arrays(&t, "normal3f[] normals")[0], 3);
    assert_eq!(ns.len(), 12);
    assert_eq!(ns[9], [0.0, 0.0, 1.0], "degenerate triangle gets +Z");
    for n in &ns {
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        assert!((len - 1.0).abs() < 1e-5);
    }
}

// ---------------------------------------------------------------------------------------------
// 4. Multi-part assembly, ordering and names

#[test]
fn assembly_exports_brep_and_mesh_parts_in_name_order() {
    let mut ses = session(BrepBackend::Faceted);
    eval(
        &mut ses,
        "zeta = box(5, 5, 5)\nkernel mesh\nalpha = box(4, 4, 4, at=(20, 0, 0))\nkernel brep\nmid = cylinder(d=6, h=3, at=(0, 20, 0))",
    );
    let t = usda(&ses, ALL_PARTS);
    assert_eq!(defs(&t, "Xform"), ["Assembly", "alpha", "mid", "zeta"]);
    assert_eq!(defs(&t, "Material"), ["M_alpha", "M_mid", "M_zeta"]);
    // Single-part export carries just that part under /Assembly.
    let one = usda(&ses, "mid");
    assert_eq!(defs(&one, "Xform"), ["Assembly", "mid"]);
    assert_eq!(defs(&one, "Material"), ["M_mid"]);
    // Re-evaluating in another order gives the same layer.
    let mut other = session(BrepBackend::Faceted);
    eval(
        &mut other,
        "mid = cylinder(d=6, h=3, at=(0, 20, 0))\nkernel mesh\nalpha = box(4, 4, 4, at=(20, 0, 0))\nkernel brep\nzeta = box(5, 5, 5)",
    );
    assert_eq!(usda(&other, ALL_PARTS), t);
}

#[test]
fn prim_names_are_sanitized_and_disambiguated() {
    let mut ses = session(BrepBackend::Faceted);
    eval(
        &mut ses,
        "a = box(1, 1, 1)\nb = box(1, 1, 1, at=(5, 0, 0))\nc = box(1, 1, 1, at=(10, 0, 0))\n\
d = box(1, 1, 1, at=(15, 0, 0))\ne = box(1, 1, 1, at=(20, 0, 0))\n\
name(a, \"my-part\")\nname(b, \"my_part\")\nname(c, \"3d-print\")\nname(d, \"my-part\")\n\
name(e, \"Looks\")",
    );
    let t = usda(&ses, ALL_PARTS);
    // Part name order a..e; labels collide with each other and with the Looks scope.
    let xf = defs(&t, "Xform");
    assert_eq!(
        xf,
        [
            "Assembly",
            "my_part",
            "my_part_2",
            "_3d_print",
            "my_part_3",
            "Looks_2"
        ]
    );
    assert!(xf.iter().all(|n| is_identifier(n)));
    let mut uniq = xf.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(uniq.len(), xf.len(), "no duplicate prim names");
    assert_eq!(defs(&t, "Scope"), ["Looks"]);
    for m in defs(&t, "Material") {
        assert!(is_identifier(&m));
        assert!(t.contains(&format!("</Assembly/Looks/{m}>")));
    }
    // Library-level edge cases.
    assert_eq!(
        usd::prim_names(&["", "", "9", "a b", "a_b"]),
        ["part", "part_2", "_9", "a_b", "a_b_2"]
    );
    assert_eq!(usd::sanitize_identifier("über"), "_ber");
}

// ---------------------------------------------------------------------------------------------
// 5. USDZ structure and alignment

#[test]
fn usdz_wraps_the_exact_usda_bytes() {
    for backend in backends() {
        let ses = assembly(backend);
        let layer = usda(&ses, ALL_PARTS);
        let z = export_bytes_with(
            &ses,
            ALL_PARTS,
            ExportFormat::Usdz,
            &ExportOptions::default(),
        )
        .unwrap();
        let entries = parse_usdz(&z);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "assembly.usda");
        assert_eq!(entries[0].2, layer.as_bytes());
        // Single part: the root layer is named after the part (label, else name).
        let z =
            export_bytes_with(&ses, "b", ExportFormat::Usdz, &ExportOptions::default()).unwrap();
        let entries = parse_usdz(&z);
        assert_eq!(entries[0].0, "b.usda");
        assert_eq!(entries[0].2, usda(&ses, "b").as_bytes());
    }
}

#[test]
fn usdz_alignment_covers_every_padding_remainder() {
    let ses = assembly(BrepBackend::Faceted);
    let layer = usda(&ses, "a");
    let root = scratch("usdz-align");
    // First entry: data base = 30 + (stem + 5); stems of 26..=32 characters hit 61, 62, 63, 0,
    // 1, 2 and 3 mod 64.
    let mut seen = std::collections::BTreeSet::new();
    for len in [26usize, 27, 28, 29, 30, 31, 32, 1, 33, 64] {
        let stem: String = "s".repeat(len);
        let rem = (30 + len + 5) % 64;
        seen.insert(rem);
        let rec = export_to(
            &ses,
            &root,
            "a",
            ExportFormat::Usdz,
            Some(&stem),
            StepWriteSchema::Ap214Is,
        )
        .unwrap();
        assert_eq!(
            rec.path,
            root.canonical().unwrap().join(format!("{stem}.usdz"))
        );
        let z = std::fs::read(&rec.path).unwrap();
        let entries = parse_usdz(&z);
        assert_eq!(entries[0].0, format!("{stem}.usda"));
        assert_eq!(entries[0].2, layer.as_bytes());
        let extra = entries[0].1 - (30 + len + 5);
        assert_eq!(extra, pad_len(30 + len + 5));
        assert!(extra == 0 || extra >= 4, "rem {rem}: extra {extra}");
        assert_eq!(rec.sha256, sha(&z));
    }
    for rem in [0, 1, 2, 3, 61, 62, 63] {
        assert!(seen.contains(&rem), "remainder {rem} exercised");
    }
    // Multi-entry packages: later entries start at arbitrary offsets; sweep many name lengths.
    for a in 1..=70usize {
        let first = format!("{}.usda", "r".repeat(a));
        let mut names = vec![first];
        for k in 0..6usize {
            names.push(format!("tex/{}{}.png", "t".repeat(k * 11 + a % 7), k));
        }
        let blobs: Vec<Vec<u8>> = (0..names.len())
            .map(|i| {
                (0..(i * 37 + a) % 200)
                    .map(|j| (j * 31 + i) as u8)
                    .collect()
            })
            .collect();
        let entries: Vec<(&str, &[u8])> = names
            .iter()
            .zip(&blobs)
            .map(|(n, b)| (n.as_str(), b.as_slice()))
            .collect();
        let z = usdz_package(&entries).unwrap();
        let parsed = parse_usdz(&z);
        assert_eq!(parsed.len(), names.len());
        for ((n, off, d), (en, eb)) in parsed.iter().zip(&entries) {
            assert_eq!(n, en);
            assert_eq!(d.as_slice(), *eb);
            assert_eq!(off % 64, 0);
        }
    }
    // Remainders 1..=3 need a pad widened by 64 to fit the 4-byte extra header.
    for base in [1usize, 2, 3, 61, 62, 63, 64, 65, 128] {
        let p = pad_len(base);
        assert_eq!((base + p) % 64, 0);
        assert!(p == 0 || p >= 4);
    }
    assert_eq!(pad_len(63), 65);
    assert_eq!(pad_len(61), 67);
    assert_eq!(pad_len(60), 4);
    assert_eq!(pad_len(64), 0);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn usdz_package_refuses_bad_entries() {
    let e = usdz_package(&[]).unwrap_err();
    assert_eq!(e.code, ErrorCode::ExportError);
    let e = usdz_package(&[("a.png", b"x".as_slice())]).unwrap_err();
    assert_eq!(e.code, ErrorCode::ExportError, "root must be a USD layer");
    let e = usdz_package(&[("a.usda", b"x".as_slice()), ("a.usda", b"y".as_slice())]).unwrap_err();
    assert_eq!(e.code, ErrorCode::ExportError, "duplicate names");
}

// ---------------------------------------------------------------------------------------------
// 6. Determinism

#[test]
fn usd_exports_are_byte_deterministic() {
    for backend in backends() {
        let mut shas = Vec::new();
        for _ in 0..2 {
            let ses = assembly(backend);
            let a = usda(&ses, ALL_PARTS);
            let b = usda(&ses, ALL_PARTS);
            assert_eq!(a, b);
            let z1 = export_bytes_with(
                &ses,
                ALL_PARTS,
                ExportFormat::Usdz,
                &ExportOptions::default(),
            )
            .unwrap();
            let z2 = export_bytes_with(
                &ses,
                ALL_PARTS,
                ExportFormat::Usdz,
                &ExportOptions::default(),
            )
            .unwrap();
            assert_eq!(z1, z2);
            shas.push((sha(a.as_bytes()), sha(&z1)));
        }
        assert_eq!(shas[0], shas[1], "fresh sessions encode identically");
        // Named export: the inner layer follows the file stem; the package is stable too.
        let ses = assembly(backend);
        let n1 = export_bytes_named(
            &ses,
            ALL_PARTS,
            ExportFormat::Usdz,
            &ExportOptions::default(),
            "kit",
        )
        .unwrap();
        let n2 = export_bytes_named(
            &ses,
            ALL_PARTS,
            ExportFormat::Usdz,
            &ExportOptions::default(),
            "kit",
        )
        .unwrap();
        assert_eq!(sha(&n1), sha(&n2));
        assert_eq!(parse_usdz(&n1)[0].0, "kit.usda");
    }
}

// ---------------------------------------------------------------------------------------------
// 7. Fail closed

#[test]
fn usd_export_fails_closed() {
    let empty = session(BrepBackend::Faceted);
    for fmt in [ExportFormat::Usda, ExportFormat::Usdz] {
        let e = export_bytes_with(&empty, ALL_PARTS, fmt, &ExportOptions::default()).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExportError, "{e}");
        assert!(e.hint.is_some());
    }
    let ses = assembly(BrepBackend::Faceted);
    for fmt in [ExportFormat::Usda, ExportFormat::Usdz] {
        let e = export_bytes_with(&ses, "nope", fmt, &ExportOptions::default()).unwrap_err();
        assert_eq!(e.code, ErrorCode::UnknownName, "{e}");
        assert!(e.hint.is_some());
    }
    let uv = UvOptions::default();
    let cases: Vec<(&str, MeshPart)> = vec![
        ("no triangles", mesh("z", vec![[0.0; 3]], vec![])),
        ("no vertices", mesh("z", vec![], vec![])),
        ("index", mesh("z", vec![[0.0; 3]; 3], vec![[0, 1, 3]])),
        ("nan", {
            let mut m = tetra("z");
            m.vertices[2][1] = f64::NAN;
            m
        }),
        ("inf", {
            let mut m = tetra("z");
            m.vertices[1][0] = f64::INFINITY;
            m
        }),
        ("-inf", {
            let mut m = tetra("z");
            m.vertices[3][2] = f64::NEG_INFINITY;
            m
        }),
        ("beyond f32", {
            let mut m = tetra("z");
            m.vertices[0][0] = 1e39;
            m
        }),
    ];
    for (what, m) in &cases {
        let e: ModelError = encode_usda(std::slice::from_ref(m), &uv).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExportError, "{what}: {e}");
        // A bad part fails the whole assembly too.
        let e = encode_usda(&[tetra("ok"), m.clone()], &uv).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExportError, "{what} in assembly");
    }
    assert_eq!(
        encode_usda(&[], &uv).unwrap_err().code,
        ErrorCode::ExportError
    );
    let bad_uv = UvOptions {
        margin: 0.5,
        ..UvOptions::default()
    };
    assert_eq!(
        encode_usda(&[tetra("t")], &bad_uv).unwrap_err().code,
        ErrorCode::BadArgument
    );
    // Bad stems and traversal never reach the filesystem.
    let root = scratch("usd-bad-stem");
    for stem in ["../x", "a/b", "", ".", "x.y", "/abs", "..\\x"] {
        for fmt in [ExportFormat::Usda, ExportFormat::Usdz] {
            let e = export_to_with(
                &ses,
                &root,
                ALL_PARTS,
                fmt,
                Some(stem),
                &ExportOptions::default(),
            )
            .unwrap_err();
            assert_eq!(e.code, ErrorCode::PathRejected, "{stem:?}");
        }
        let e = export_bytes_named(
            &ses,
            "a",
            ExportFormat::Usdz,
            &ExportOptions::default(),
            stem,
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::PathRejected, "{stem:?}");
    }
    assert!(
        std::fs::read_dir(&root).unwrap().next().is_none(),
        "nothing written"
    );
    let _ = std::fs::remove_dir_all(&root);
    // gltf stays unsupported; usda/usdz parse.
    assert_eq!(
        ExportFormat::parse("gltf").unwrap_err().code,
        ErrorCode::Unsupported
    );
    assert_eq!(ExportFormat::parse("usda").unwrap().extension(), "usda");
    assert_eq!(ExportFormat::parse("usdz").unwrap().extension(), "usdz");
}

// ---------------------------------------------------------------------------------------------
// 8. MCP end to end

#[test]
fn mcp_export_and_fused_eval_write_usd() {
    let root = scratch("usd-mcp");
    let canon = root.canonical().unwrap();
    let mut c = Client::ready(BrepBackend::Faceted, Some(root.clone()));
    assert!(!c.eval(ASSEMBLY).1);
    for (fmt, part, file) in [
        ("usda", "*", "assembly.usda"),
        ("usdz", "*", "assembly.usdz"),
        ("usda", "b", "b.usda"),
        ("usdz", "m", "m.usdz"),
    ] {
        let (v, err) = c.tool(
            "export",
            json_obj(vec![("part", s(part)), ("format", s(fmt))]),
        );
        assert!(!err, "{}", text(&v));
        let path = std::path::PathBuf::from(get(&v, &["path"]).as_str().unwrap());
        assert_eq!(path, canon.join(file));
        assert_eq!(get(&v, &["format"]).as_str(), Some(fmt));
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(get(&v, &["bytes"]).as_i64(), Some(bytes.len() as i64));
        assert_eq!(get(&v, &["sha256"]).as_str(), Some(sha(&bytes).as_str()));
        let layer = if fmt == "usdz" {
            let e = parse_usdz(&bytes);
            assert_eq!(e[0].0, file.replace(".usdz", ".usda"));
            e[0].2.clone()
        } else {
            bytes
        };
        let expect = usda(c.server.session(), part);
        assert_eq!(layer, expect.as_bytes());
    }
    // Fused eval out[] with both formats and a custom name.
    let (v, err) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s("n = box(3, 3, 3, at=(0, 0, 50))")),
            (
                "out",
                JsonValue::Array(vec![
                    json_obj(vec![
                        ("part", s("*")),
                        ("format", s("usda")),
                        ("name", s("kit")),
                    ]),
                    json_obj(vec![("part", s("n")), ("format", s("usdz"))]),
                ]),
            ),
        ]),
    );
    assert!(!err, "{}", text(&v));
    let ex = get(&v, &["exports"]).as_array().unwrap();
    assert_eq!(ex.len(), 2);
    let kit = std::fs::read_to_string(canon.join("kit.usda")).unwrap();
    assert_eq!(defs(&kit, "Xform"), ["Assembly", "a", "b", "m", "n"]);
    assert_eq!(
        get(&ex[0], &["path"]).as_str().unwrap(),
        canon.join("kit.usda").display().to_string()
    );
    let nz = std::fs::read(canon.join("n.usdz")).unwrap();
    assert_eq!(parse_usdz(&nz)[0].0, "n.usda");
    // Traversal in a fused export is refused before commit.
    let rev = c.server.session().rev();
    let (e, err) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s("q = box(1, 1, 1)")),
            (
                "out",
                JsonValue::Array(vec![json_obj(vec![
                    ("part", s("q")),
                    ("format", s("usdz")),
                    ("name", s("../q")),
                ])]),
            ),
        ]),
    );
    assert!(err);
    assert_eq!(get(&e, &["code"]).as_str(), Some("path_rejected"));
    assert_eq!(c.server.session().rev(), rev);
    // Unknown part over MCP is a structured unknown_name error.
    let (e, err) = c.tool(
        "export",
        json_obj(vec![("part", s("nope")), ("format", s("usda"))]),
    );
    assert!(err);
    assert_eq!(get(&e, &["code"]).as_str(), Some("unknown_name"));
    // Both enums advertise the formats.
    let list = agent_model::mcp::tools_list();
    let txt = text(&list);
    assert_eq!(txt.matches("\"usda\",\"usdz\"").count(), 2, "{txt}");
    let mut files: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(
        files,
        [
            "assembly.usda",
            "assembly.usdz",
            "b.usda",
            "kit.usda",
            "m.usdz",
            "n.usdz"
        ]
    );
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------------------------
// 9. Budgets

#[test]
fn budgets_hold() {
    let list = agent_model::mcp::tools_list();
    let t = agent_model::diff::estimate_tokens(&text(&list));
    eprintln!("tools/list ~{t} tokens");
    assert!(t <= 880, "tools/list ~{t} tokens (target 880, budget 900)");
    let size = std::mem::size_of::<ModelError>();
    eprintln!("ModelError is {size} bytes");
    assert!(size <= 128, "ModelError is {size} bytes");
    assert!(std::mem::size_of::<Result<(), ModelError>>() <= 128);
    // Four tools, unchanged names.
    let names: Vec<String> = agent_model::mcp::tool_specs()
        .into_iter()
        .map(|(n, _, _)| n.to_string())
        .collect();
    assert_eq!(names, ["eval", "inspect", "tx", "export"]);
}
