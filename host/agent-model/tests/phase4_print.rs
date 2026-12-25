//! Phase 4A: deterministic 3MF export and 3D-printability checks.

mod common;

use agent_api::mcp::json_obj;
use agent_api::{JsonValue, PermissionScope};
use agent_model::export::{ExportFormat, export_bytes, export_to};
use agent_model::inspect::inspect;
use agent_model::print_check::{PrintCheckOptions, check_meshes};
use agent_model::threemf::{self, MeshPart};
use agent_model::{
    BrepBackend, ErrorCode, EvalOptions, InspectRequest, McpServer, ModelError, ModelSession,
    ServerConfig,
};
use brep_kernel::occt_native::StepWriteSchema;
use common::{Client, backends, f, get, s, scratch, session, text};

// ---------------------------------------------------------------------------------------------
// Helpers

fn eval(ses: &mut ModelSession, code: &str) {
    ses.eval(code, &EvalOptions::default())
        .unwrap_or_else(|e| panic!("eval failed: {e}\n{code}"));
}

/// Bitwise CRC-32 (independent of the crate's table-driven one).
fn crc32_ref(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 == 1 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            };
        }
    }
    !c
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// Parses a STORED ZIP through its EOCD and central directory, checking every local header and
/// CRC; returns `(name, data)` in central-directory order.
fn unzip(b: &[u8]) -> Vec<(String, Vec<u8>)> {
    assert_eq!(&b[..4], b"PK\x03\x04", "local file header magic");
    assert!(b.len() >= 22);
    let eocd = b.len() - 22;
    assert_eq!(u32_at(b, eocd), 0x0605_4b50, "EOCD signature at the end");
    assert_eq!(u16_at(b, eocd + 20), 0, "no archive comment");
    let count = u16_at(b, eocd + 10) as usize;
    assert_eq!(count, u16_at(b, eocd + 8) as usize);
    let cd_size = u32_at(b, eocd + 12) as usize;
    let cd_off = u32_at(b, eocd + 16) as usize;
    assert_eq!(cd_off + cd_size, eocd, "central directory ends at the EOCD");
    let mut out = Vec::new();
    let mut p = cd_off;
    for _ in 0..count {
        assert_eq!(u32_at(b, p), 0x0201_4b50, "central header signature");
        assert_eq!(u16_at(b, p + 10), 0, "stored");
        assert_eq!(u16_at(b, p + 12), 0, "DOS time 00:00:00");
        assert_eq!(u16_at(b, p + 14), 0x21, "DOS date 1980-01-01");
        let crc = u32_at(b, p + 16);
        let csize = u32_at(b, p + 20) as usize;
        assert_eq!(csize, u32_at(b, p + 24) as usize);
        let nlen = u16_at(b, p + 28) as usize;
        let elen = u16_at(b, p + 30) as usize;
        let clen = u16_at(b, p + 32) as usize;
        let lho = u32_at(b, p + 42) as usize;
        let name = String::from_utf8(b[p + 46..p + 46 + nlen].to_vec()).unwrap();
        // Local header agrees with the central one.
        assert_eq!(u32_at(b, lho), 0x0403_4b50);
        assert_eq!(u16_at(b, lho + 8), 0);
        assert_eq!(u32_at(b, lho + 14), crc);
        assert_eq!(u32_at(b, lho + 18) as usize, csize);
        let lnlen = u16_at(b, lho + 26) as usize;
        let lelen = u16_at(b, lho + 28) as usize;
        assert_eq!(&b[lho + 30..lho + 30 + lnlen], name.as_bytes());
        let start = lho + 30 + lnlen + lelen;
        let data = b[start..start + csize].to_vec();
        assert_eq!(crc32_ref(&data), crc, "CRC-32 of {name}");
        out.push((name, data));
        p += 46 + nlen + elen + clen;
    }
    assert_eq!(p, eocd);
    out
}

/// Unzips a 3MF and returns the model XML after checking the OPC parts.
fn model_xml(bytes: &[u8]) -> String {
    let entries = unzip(bytes);
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        ["[Content_Types].xml", "_rels/.rels", "3D/3dmodel.model"]
    );
    let ct = String::from_utf8(entries[0].1.clone()).unwrap();
    assert!(ct.contains(
        "<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>"
    ));
    assert!(ct.contains(
        "<Default Extension=\"model\" ContentType=\"application/vnd.ms-package.3dmanufacturing-3dmodel+xml\"/>"
    ));
    let rels = String::from_utf8(entries[1].1.clone()).unwrap();
    assert!(rels.contains("Target=\"/3D/3dmodel.model\""));
    assert!(rels.contains("Type=\"http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel\""));
    let model = String::from_utf8(entries[2].1.clone()).unwrap();
    assert!(model.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    assert!(model.contains("unit=\"millimeter\""));
    assert!(model.contains("xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\""));
    model
}

fn attr(tag: &str, name: &str) -> String {
    let key = format!(" {name}=\"");
    let tag = format!(" {tag}");
    let i = tag.find(&key).unwrap_or_else(|| panic!("{name} in {tag}")) + key.len();
    tag[i..i + tag[i..].find('"').unwrap()].to_string()
}

/// `(name, vertices, triangles)` per `<object>`, in document order.
#[allow(clippy::type_complexity)]
fn objects(model: &str) -> Vec<(String, Vec<[f64; 3]>, Vec<[usize; 3]>)> {
    let mut out = Vec::new();
    for chunk in model.split("<object ").skip(1) {
        let head = &chunk[..chunk.find('>').unwrap()];
        assert_eq!(attr(head, "type"), "model");
        let body = &chunk[..chunk.find("</object>").unwrap()];
        let verts: Vec<[f64; 3]> = body
            .split("<vertex ")
            .skip(1)
            .map(|t| ["x", "y", "z"].map(|k| attr(t, k).parse::<f64>().unwrap()))
            .collect();
        let tris: Vec<[usize; 3]> = body
            .split("<triangle ")
            .skip(1)
            .map(|t| ["v1", "v2", "v3"].map(|k| attr(t, k).parse::<usize>().unwrap()))
            .collect();
        for t in &tris {
            assert!(t.iter().all(|&i| i < verts.len()));
        }
        assert!(!body.contains("\"-0\""), "no negative zero");
        out.push((attr(head, "name"), verts, tris));
    }
    out
}

fn volume(verts: &[[f64; 3]], tris: &[[usize; 3]]) -> f64 {
    tris.iter()
        .map(|t| {
            let [a, b, c] = t.map(|i| verts[i]);
            a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
                + a[2] * (b[0] * c[1] - b[1] * c[0])
        })
        .sum::<f64>()
        / 6.0
}

/// Axis-aligned box mesh with outward counter-clockwise triangles.
fn box_part(name: &str, lo: [f64; 3], size: [f64; 3]) -> MeshPart {
    let v = |i: usize| {
        [
            lo[0] + if i & 1 != 0 { size[0] } else { 0.0 },
            lo[1] + if i & 2 != 0 { size[1] } else { 0.0 },
            lo[2] + if i & 4 != 0 { size[2] } else { 0.0 },
        ]
    };
    MeshPart {
        name: name.into(),
        vertices: (0..8).map(v).collect(),
        triangles: vec![
            [0, 2, 3],
            [0, 3, 1], // bottom (-z)
            [4, 5, 7],
            [4, 7, 6], // top (+z)
            [0, 1, 5],
            [0, 5, 4], // front (-y)
            [2, 6, 7],
            [2, 7, 3], // back (+y)
            [0, 4, 6],
            [0, 6, 2], // left (-x)
            [1, 3, 7],
            [1, 7, 5], // right (+x)
        ],
    }
}

fn rules(v: &JsonValue) -> Vec<String> {
    get(v, &["findings"])
        .as_array()
        .unwrap()
        .iter()
        .map(|x| get(x, &["rule"]).as_str().unwrap().to_string())
        .collect()
}

fn finding<'a>(v: &'a JsonValue, rule: &str) -> &'a JsonValue {
    get(v, &["findings"])
        .as_array()
        .unwrap()
        .iter()
        .find(|x| get(x, &["rule"]).as_str() == Some(rule))
        .unwrap_or_else(|| panic!("no {rule} finding in {}", text(v)))
}

fn print_req(part: Option<&str>) -> InspectRequest {
    InspectRequest {
        what: Some("print".into()),
        part: part.map(str::to_string),
        ..Default::default()
    }
}

fn print_of(code: &str, part: Option<&str>) -> JsonValue {
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, code);
    inspect(&ses, &print_req(part)).unwrap()
}

fn printable(v: &JsonValue) -> bool {
    get(v, &["printable"]).as_bool().unwrap()
}

// ---------------------------------------------------------------------------------------------
// 3MF

#[test]
fn threemf_package_is_valid_opc_zip_with_exact_mesh() {
    for backend in backends() {
        let mut ses = session(backend);
        eval(&mut ses, "b = box(10, 20, 5)");
        let bytes = export_bytes(&ses, "b", ExportFormat::ThreeMf, StepWriteSchema::Ap214Is)
            .unwrap_or_else(|e| panic!("{backend:?}: {e}"));
        let model = model_xml(&bytes);
        let objs = objects(&model);
        assert_eq!(objs.len(), 1);
        let (name, verts, tris) = &objs[0];
        assert_eq!(name, "b");
        assert!(model.contains("<item objectid=\"1\"/>"));
        assert!(model.contains("<object id=\"1\" type=\"model\" name=\"b\">"));
        assert!(tris.len() >= 12, "{backend:?}: {} triangles", tris.len());
        assert!(verts.len() >= 8);
        let vol = volume(verts, tris);
        assert!((vol - 1000.0).abs() < 1e-3, "{backend:?}: volume {vol}");
        let (lo, hi) = verts.iter().fold(
            ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]),
            |(mut lo, mut hi), p| {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
                (lo, hi)
            },
        );
        assert_eq!((lo, hi), ([0.0; 3], [10.0, 20.0, 5.0]));
    }
    // Mesh kernel parts export too (exact 8 vertices / 12 triangles box).
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, "kernel mesh\nm = box(4, 4, 4)");
    let bytes = export_bytes(&ses, "m", ExportFormat::ThreeMf, StepWriteSchema::Ap214Is).unwrap();
    let objs = objects(&model_xml(&bytes));
    assert_eq!((objs[0].1.len(), objs[0].2.len()), (8, 12));
}

#[test]
fn threemf_bytes_are_deterministic() {
    let code = "plate = box(80, 50, 8) | holes(d=6.6, at=[(10,10), (70,40)])\nboss = cylinder(d=12, h=10, at=(40, 25, 8))";
    let run = || {
        let mut ses = session(BrepBackend::Faceted);
        eval(&mut ses, code);
        (
            export_bytes(
                &ses,
                "plate",
                ExportFormat::ThreeMf,
                StepWriteSchema::Ap214Is,
            )
            .unwrap(),
            export_bytes(&ses, "*", ExportFormat::ThreeMf, StepWriteSchema::Ap214Is).unwrap(),
        )
    };
    let a = run();
    let b = run();
    assert_eq!(a, b, "byte-for-byte identical across sessions");
    // Repeated export from the same session too.
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, code);
    let x = export_bytes(
        &ses,
        "boss",
        ExportFormat::ThreeMf,
        StepWriteSchema::Ap214Is,
    )
    .unwrap();
    let y = export_bytes(
        &ses,
        "boss",
        ExportFormat::ThreeMf,
        StepWriteSchema::Ap214Is,
    )
    .unwrap();
    assert_eq!(x, y);
    model_xml(&a.1);
}

#[test]
fn threemf_multi_part_assembly() {
    let mut ses = session(BrepBackend::Faceted);
    eval(
        &mut ses,
        "zeta = box(10, 10, 10)\nalpha = box(5, 5, 5, at=(20, 0, 0))\nmid = cylinder(d=6, h=4, at=(40, 0, 0))",
    );
    let bytes = export_bytes(&ses, "*", ExportFormat::ThreeMf, StepWriteSchema::Ap214Is).unwrap();
    let model = model_xml(&bytes);
    let objs = objects(&model);
    let names: Vec<&str> = objs.iter().map(|o| o.0.as_str()).collect();
    assert_eq!(names, ["alpha", "mid", "zeta"], "sorted by part name");
    for (i, (name, v, t)) in objs.iter().enumerate() {
        assert!(model.contains(&format!(
            "<object id=\"{}\" type=\"model\" name=\"{name}\">",
            i + 1
        )));
        assert!(model.contains(&format!("<item objectid=\"{}\"/>", i + 1)));
        assert!(volume(v, t) > 0.0, "{name} is outward");
    }
    assert!((volume(&objs[0].1, &objs[0].2) - 125.0).abs() < 1e-6);
    assert!((volume(&objs[2].1, &objs[2].2) - 1000.0).abs() < 1e-6);
    assert_eq!(model.matches("<item ").count(), 3);

    // File export defaults to assembly.3mf.
    let root = scratch("3mf-asm");
    let rec = agent_model::export::export_to(
        &ses,
        &root,
        "*",
        ExportFormat::ThreeMf,
        None,
        StepWriteSchema::Ap214Is,
    )
    .unwrap();
    assert_eq!(
        rec.path,
        foundation::path::canonicalize(&root).unwrap().join("assembly.3mf")
    );
    assert_eq!(std::fs::read(&rec.path).unwrap(), bytes);
    // "*" is 3MF only.
    let e = export_bytes(&ses, "*", ExportFormat::Stl, StepWriteSchema::Ap214Is).unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownName);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn threemf_escapes_names_and_formats_coordinates() {
    let mut p = box_part("a&<b>\"c'", [-0.0, -1.5, 0.0], [1.0, 2.25, 1e-3]);
    p.vertices[0][0] = -0.0;
    let bytes = threemf::encode(&[p]).unwrap();
    let model = model_xml(&bytes);
    assert!(model.contains("name=\"a&amp;&lt;b&gt;&quot;c&apos;\""));
    assert!(model.contains("<vertex x=\"0\" y=\"-1.5\" z=\"0\"/>"));
    assert!(model.contains("z=\"0.001\""));
    assert!(model.contains("y=\"0.75\""));
    assert!(!model.contains("\"-0\""));
}

#[test]
fn threemf_fails_closed_on_bad_meshes() {
    let good = box_part("g", [0.0; 3], [1.0; 3]);
    let code = |parts: &[MeshPart]| threemf::encode(parts).unwrap_err().code;
    assert_eq!(code(&[]), ErrorCode::ExportError);
    let empty = MeshPart {
        name: "e".into(),
        vertices: vec![],
        triangles: vec![],
    };
    assert_eq!(code(&[empty]), ErrorCode::ExportError);
    let mut nan = good.clone();
    nan.vertices[3][1] = f64::NAN;
    assert_eq!(code(&[nan]), ErrorCode::ExportError);
    let mut inf = good.clone();
    inf.vertices[0][2] = f64::INFINITY;
    assert_eq!(code(&[inf]), ErrorCode::ExportError);
    let mut oob = good.clone();
    oob.triangles[5] = [0, 1, 8];
    assert_eq!(code(&[oob]), ErrorCode::ExportError);
    let mut rep = good.clone();
    rep.triangles[0] = [0, 0, 1];
    assert_eq!(code(&[rep]), ErrorCode::ExportError);
    let mut flat = good.clone();
    flat.vertices.push([0.5, 0.0, 0.0]);
    flat.triangles.push([0, 1, 8]); // collinear: zero area
    assert_eq!(code(&[flat]), ErrorCode::ExportError);
    assert_eq!(code(&[good.clone(), good.clone()]), ErrorCode::ExportError);
    for bad in ["a\u{0}b", "tab\u{B}", "x\u{1F}", "\u{FFFE}", "\u{FFFF}"] {
        let mut ctl = good.clone();
        ctl.name = bad.into();
        let e = threemf::encode(&[ctl]).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExportError, "{bad:?}");
        assert!(e.message.contains("XML 1.0"), "{e:?}");
    }
    // Tab, LF, CR and non-ASCII text are legal XML.
    let mut ok = good.clone();
    ok.name = "t\tn\nr\r gr\u{fc}n".into();
    assert!(threemf::encode(&[ok]).is_ok());
    assert!(threemf::encode(&[good]).is_ok());
}

#[test]
fn threemf_zip_writer_limits_and_crc() {
    assert_eq!(
        threemf::crc32(b"The quick brown fox jumps over the lazy dog"),
        0x414F_A339
    );
    let names: Vec<String> = (0..70_000).map(|i| format!("{i}")).collect();
    let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b""[..])).collect();
    let e = threemf::zip_store(&entries).unwrap_err();
    assert_eq!(e.code, ErrorCode::ExportError);
    let z = threemf::zip_store(&[("a.txt", b"hello")]).unwrap();
    let back = unzip(&z);
    assert_eq!(back, vec![("a.txt".to_string(), b"hello".to_vec())]);
    assert_eq!(u16_at(&z, 6), 0, "ASCII name: no flags");
    // Non-ASCII names carry the UTF-8 flag (bit 11) in both headers.
    let z = threemf::zip_store(&[("gr\u{fc}n.txt", b"x")]).unwrap();
    assert_eq!(u16_at(&z, 6), 0x0800, "local header UTF-8 flag");
    let cd = u32_at(&z, z.len() - 22 + 16) as usize;
    assert_eq!(u16_at(&z, cd + 8), 0x0800, "central header UTF-8 flag");
    assert_eq!(unzip(&z)[0].0, "gr\u{fc}n.txt");
}

#[test]
fn threemf_export_respects_sandbox_and_symlinks() {
    let root = scratch("3mf-sandbox");
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, "a = box(10, 10, 10)");
    for bad in ["../escape", "/etc/passwd", "a/b", "", "x.3mf", "..", "*"] {
        let e = export_to(
            &ses,
            &root,
            "a",
            ExportFormat::ThreeMf,
            Some(bad),
            StepWriteSchema::Ap214Is,
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::PathRejected, "`{bad}`: {e}");
    }
    assert!(std::fs::read_dir(&root).unwrap().next().is_none());
    #[cfg(unix)]
    {
        let victim = scratch("3mf-victim").join("victim.txt");
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, root.join("a.3mf")).unwrap();
        let rec = export_to(
            &ses,
            &root,
            "a",
            ExportFormat::ThreeMf,
            None,
            StepWriteSchema::Ap214Is,
        )
        .unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert!(
            !std::fs::symlink_metadata(&rec.path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        model_xml(&std::fs::read(&rec.path).unwrap());
        let _ = std::fs::remove_dir_all(victim.parent().unwrap());
    }

    // Same guards through MCP `export` and the fused `eval` `out`.
    let mut c = Client::ready(BrepBackend::Faceted, Some(root.clone()));
    assert!(!c.eval("a = box(10, 10, 10)").1);
    let (e, err) = c.tool(
        "export",
        json_obj(vec![
            ("part", s("a")),
            ("format", s("3mf")),
            ("name", s("../../x")),
        ]),
    );
    assert!(err && get(&e, &["code"]).as_str() == Some("path_rejected"));
    let rev = c.server.session().rev();
    let (e, err) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s("b = box(1, 1, 1)")),
            (
                "out",
                JsonValue::Array(vec![json_obj(vec![
                    ("part", s("b")),
                    ("format", s("3mf")),
                    ("name", s("../b")),
                ])]),
            ),
        ]),
    );
    assert!(err && get(&e, &["code"]).as_str() == Some("path_rejected"));
    assert_eq!(c.server.session().rev(), rev, "refused before commit");
    let _ = std::fs::remove_dir_all(&root);
}

fn denied_server(out: std::path::PathBuf) -> Client {
    let mut c = Client::ready(BrepBackend::Faceted, Some(out.clone()));
    let mut cfg = ServerConfig {
        scopes: [PermissionScope::ReadOnly, PermissionScope::SceneMutate]
            .into_iter()
            .collect(),
        out_root: Some(out),
        ..ServerConfig::default()
    };
    cfg.deny.insert("export".into());
    c.server = McpServer::new(session(BrepBackend::Faceted), cfg);
    c.rpc("initialize", json_obj(vec![]));
    c
}

#[test]
fn threemf_honours_deny_export_on_export_and_eval() {
    let root = scratch("3mf-deny");
    let mut c = denied_server(root.clone());
    assert!(!c.eval("a = box(10, 10, 10)").1);
    let (code, _) = c.tool_rpc_error(
        "export",
        json_obj(vec![("part", s("a")), ("format", s("3mf"))]),
    );
    assert_eq!(code, agent_model::mcp::POLICY_DENIED);
    let rev = c.server.session().rev();
    let (code, _) = c.tool_rpc_error(
        "eval",
        json_obj(vec![
            ("code", s("b = box(2, 2, 2)")),
            (
                "out",
                JsonValue::Array(vec![json_obj(vec![("part", s("b")), ("format", s("3mf"))])]),
            ),
        ]),
    );
    assert_eq!(code, agent_model::mcp::POLICY_DENIED);
    assert_eq!(c.server.session().rev(), rev, "denied eval does not commit");
    assert!(c.server.session().part("b").is_none());
    assert!(
        std::fs::read_dir(&root).unwrap().next().is_none(),
        "nothing written"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn mcp_export_and_eval_out_write_3mf() {
    let root = scratch("3mf-mcp");
    let mut c = Client::ready(BrepBackend::Faceted, Some(root.clone()));
    assert!(
        !c.eval("a = box(10, 10, 10)\nb = box(4, 4, 4, at=(20, 0, 0))")
            .1
    );
    let (r, err) = c.tool(
        "export",
        json_obj(vec![("part", s("a")), ("format", s("3mf"))]),
    );
    assert!(!err, "{}", text(&r));
    assert_eq!(get(&r, &["format"]).as_str(), Some("3mf"));
    let path = get(&r, &["path"]).as_str().unwrap().to_string();
    assert!(path.ends_with("a.3mf"));
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(f(get(&r, &["bytes"])) as usize, bytes.len());
    assert_eq!(
        get(&r, &["sha256"]).as_str().unwrap(),
        foundation::sha256::sha256_hex(&bytes)
    );
    assert_eq!(objects(&model_xml(&bytes)).len(), 1);

    let (r, err) = c.tool(
        "export",
        json_obj(vec![
            ("part", s("*")),
            ("format", s("3mf")),
            ("name", s("plate")),
        ]),
    );
    assert!(!err, "{}", text(&r));
    let bytes = std::fs::read(root.join("plate.3mf")).unwrap();
    assert_eq!(objects(&model_xml(&bytes)).len(), 2);

    let (r, err) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s("c = box(3, 3, 3, at=(40, 0, 0))")),
            (
                "out",
                JsonValue::Array(vec![
                    json_obj(vec![("part", s("c")), ("format", s("3mf"))]),
                    json_obj(vec![("part", s("*")), ("format", s("3mf"))]),
                ]),
            ),
        ]),
    );
    assert!(!err, "{}", text(&r));
    assert_eq!(get(&r, &["exports"]).as_array().unwrap().len(), 2);
    assert!(root.join("c.3mf").is_file());
    let asm = std::fs::read(root.join("assembly.3mf")).unwrap();
    assert_eq!(objects(&model_xml(&asm)).len(), 3);
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------------------------
// Printability (pure mesh API)

#[test]
fn clean_box_is_printable() {
    let r = check_meshes(
        &[box_part("b", [0.0; 3], [20.0; 3])],
        &PrintCheckOptions::default(),
    )
    .unwrap();
    assert!(r.printable && r.watertight && r.manifold, "{r:?}");
    assert!(r.findings.is_empty(), "{:?}", r.findings);
    assert_eq!(r.component_count, 1);
    assert_eq!(r.floating_components, 0);
    assert_eq!(r.overhang_triangles, 0);
    assert!((r.bed_contact_area_mm2 - 400.0).abs() < 1e-9);
    assert!((r.min_wall_mm.unwrap() - 20.0).abs() < 1e-9);
    assert_eq!(r.bounds_mm, [20.0; 3]);
}

fn mesh_rules(p: MeshPart) -> Vec<&'static str> {
    let r = check_meshes(&[p], &PrintCheckOptions::default()).unwrap();
    assert!(!r.printable, "{r:?}");
    r.findings
        .iter()
        .filter(|f| f.severity == "error")
        .map(|f| f.rule)
        .collect()
}

#[test]
fn broken_meshes_fail() {
    // Open: one triangle missing.
    let mut open = box_part("o", [0.0; 3], [10.0; 3]);
    open.triangles.pop();
    let r = check_meshes(&[open.clone()], &PrintCheckOptions::default()).unwrap();
    assert!(!r.watertight && !r.printable);
    assert!(mesh_rules(open).contains(&"not_watertight"));

    // Non-manifold: a fin on an existing edge.
    let mut fin = box_part("n", [0.0; 3], [10.0; 3]);
    fin.vertices.push([5.0, -5.0, 0.0]);
    fin.triangles.push([0, 1, 8]);
    let rules = mesh_rules(fin.clone());
    assert!(rules.contains(&"non_manifold"), "{rules:?}");
    assert!(
        !check_meshes(&[fin], &PrintCheckOptions::default())
            .unwrap()
            .manifold
    );

    // Degenerate: a collinear triangle.
    let mut deg = box_part("d", [0.0; 3], [10.0; 3]);
    deg.vertices.push([5.0, 0.0, 0.0]);
    deg.triangles.push([0, 8, 1]);
    assert!(mesh_rules(deg).contains(&"degenerate_triangles"));
    let mut nan = box_part("d", [0.0; 3], [10.0; 3]);
    nan.vertices.push([f64::NAN, 0.0, 0.0]);
    nan.triangles.push([0, 8, 1]);
    assert!(mesh_rules(nan).contains(&"degenerate_triangles"));

    // Inverted: every triangle reversed.
    let mut inv = box_part("i", [0.0; 3], [10.0; 3]);
    for t in &mut inv.triangles {
        t.swap(1, 2);
    }
    let rules = mesh_rules(inv);
    assert_eq!(rules, ["inverted_shell"]);

    // One flipped triangle: inconsistent winding.
    let mut flip = box_part("w", [0.0; 3], [10.0; 3]);
    flip.triangles[3].swap(1, 2);
    assert!(mesh_rules(flip).contains(&"inconsistent_winding"));
}

#[test]
fn internal_void_is_not_an_inverted_shell() {
    let outer = box_part("h", [0.0; 3], [20.0; 3]);
    let mut inner = box_part("h", [5.0; 3], [10.0; 3]);
    for t in &mut inner.triangles {
        t.swap(1, 2);
    }
    let mut hollow = outer.clone();
    let off = hollow.vertices.len();
    hollow.vertices.extend(inner.vertices);
    hollow
        .triangles
        .extend(inner.triangles.iter().map(|t| t.map(|i| i + off)));
    let r = check_meshes(&[hollow], &PrintCheckOptions::default()).unwrap();
    assert!(r.printable, "{:?}", r.findings);
    assert_eq!(r.component_count, 2);
    assert_eq!(r.floating_components, 0);
    // Walls of the hollow box are 5 mm.
    assert!((r.min_wall_mm.unwrap() - 5.0).abs() < 1e-9);
    // The void's ceiling is a bridge: overhang.
    assert!(r.findings.iter().any(|f| f.rule == "overhang"));
}

/// `parts` merged into one mesh part named `name` (vertex-disjoint shells).
fn merged(name: &str, parts: &[MeshPart]) -> MeshPart {
    let mut out = MeshPart {
        name: name.into(),
        vertices: vec![],
        triangles: vec![],
    };
    for p in parts {
        let off = out.vertices.len();
        out.vertices.extend(&p.vertices);
        out.triangles
            .extend(p.triangles.iter().map(|t| t.map(|i| i + off)));
    }
    out
}

fn reversed(mut p: MeshPart) -> MeshPart {
    for t in &mut p.triangles {
        t.swap(1, 2);
    }
    p
}

/// Square frame `[0, 30]^2` with a vertical through-hole `[10, 20]^2`, `z` in `[0, 10]`: a
/// closed genus-1 shell with outward counter-clockwise triangles.
fn frame_part(name: &str) -> MeshPart {
    let outer = [[0.0, 0.0], [30.0, 0.0], [30.0, 30.0], [0.0, 30.0]];
    let inner = [[10.0, 10.0], [20.0, 10.0], [20.0, 20.0], [10.0, 20.0]];
    ring_frame(name, &outer, &inner)
}

/// Frame between two counter-clockwise convex quads (`inner` inside `outer`, vertex `k` of each
/// facing the other), `z` in `[0, 10]`: a closed genus-1 shell with outward triangles.
fn ring_frame(name: &str, outer: &[[f64; 2]; 4], inner: &[[f64; 2]; 4]) -> MeshPart {
    let mut vertices = Vec::new();
    for (ring, z) in [(outer, 0.0), (outer, 10.0), (inner, 0.0), (inner, 10.0)] {
        vertices.extend(ring.iter().map(|p| [p[0], p[1], z]));
    }
    let (ob, ot, ib, it) = (
        |k: usize| k % 4,
        |k: usize| 4 + k % 4,
        |k: usize| 8 + k % 4,
        |k: usize| 12 + k % 4,
    );
    let mut triangles = Vec::new();
    let mut quad = |a: usize, b: usize, c: usize, d: usize| {
        triangles.push([a, b, c]);
        triangles.push([a, c, d]);
    };
    for k in 0..4 {
        quad(ob(k), ob(k + 1), ot(k + 1), ot(k)); // outer wall
        quad(ib(k + 1), ib(k), it(k), it(k + 1)); // hole wall
        quad(ot(k), ot(k + 1), it(k + 1), it(k)); // top
        quad(ob(k + 1), ob(k), ib(k), ib(k + 1)); // bottom
    }
    MeshPart {
        name: name.into(),
        vertices,
        triangles,
    }
}

fn error_rules(r: &agent_model::print_check::PrintReport) -> Vec<&'static str> {
    r.findings
        .iter()
        .filter(|f| f.severity == "error")
        .map(|f| f.rule)
        .collect()
}

#[test]
fn solid_in_frame_through_hole_floats_and_is_not_a_void() {
    let opts = PrintCheckOptions::default();
    let frame = frame_part("f");
    let r = check_meshes(std::slice::from_ref(&frame), &opts).unwrap();
    assert!(
        r.printable && r.watertight && r.manifold,
        "{:?}",
        r.findings
    );

    // A cube hanging in the hole: inside the frame's bounding box but outside its material.
    let cube = box_part("f", [13.0, 13.0, 3.0], [4.0; 3]);
    let r = check_meshes(&[merged("f", &[frame, cube])], &opts).unwrap();
    let errs = error_rules(&r);
    assert!(!errs.contains(&"inverted_shell"), "{:?}", r.findings);
    assert_eq!(errs, ["floating_component"], "{:?}", r.findings);
    assert_eq!(r.component_count, 2);
    assert_eq!(r.floating_components, 1);
    let fl = r
        .findings
        .iter()
        .find(|f| f.rule == "floating_component")
        .unwrap();
    assert_eq!(fl.value, Some(3.0));
}

#[test]
fn solid_in_diamond_through_hole_floats() {
    let opts = PrintCheckOptions::default();
    // A 45-degree rotated (diamond) frame: |x-15| + |y-15| in [8, 15]. Its diagonal hole walls
    // span the cube's bottom level and their XY boxes overlap the cube's, but at z = 3 they are
    // (8 - 4) / sqrt(2) = 2.83 mm from the cube's corners.
    let outer = [[15.0, 0.0], [30.0, 15.0], [15.0, 30.0], [0.0, 15.0]];
    let inner = [[15.0, 7.0], [23.0, 15.0], [15.0, 23.0], [7.0, 15.0]];
    let frame = ring_frame("d", &outer, &inner);
    let r = check_meshes(std::slice::from_ref(&frame), &opts).unwrap();
    assert!(
        r.printable && r.watertight && r.manifold,
        "{:?}",
        r.findings
    );

    let cube = box_part("d", [13.0, 13.0, 3.0], [4.0; 3]);
    let r = check_meshes(&[merged("d", &[frame.clone(), cube])], &opts).unwrap();
    let errs = error_rules(&r);
    assert!(!errs.contains(&"inverted_shell"), "{:?}", r.findings);
    assert_eq!(errs, ["floating_component"], "{:?}", r.findings);
    assert_eq!(r.component_count, 2);
    assert_eq!(r.floating_components, 1);

    // A cube sitting on the ring's top face is supported (flat contact at its lowest level).
    let on_top = box_part("d", [14.0, 3.0, 10.0], [2.0; 3]);
    let r = check_meshes(&[merged("d", &[frame.clone(), on_top])], &opts).unwrap();
    assert_eq!(r.floating_components, 0, "{:?}", r.findings);

    // Edge and point contacts at the lowest level still support.
    let base = box_part("e", [0.0; 3], [10.0; 3]);
    for lo in [[10.0, 0.0, 10.0], [10.0, 10.0, 10.0]] {
        let top = box_part("e", lo, [10.0; 3]);
        let r = check_meshes(&[merged("e", &[base.clone(), top])], &opts).unwrap();
        assert_eq!(r.floating_components, 0, "{lo:?}: {:?}", r.findings);
    }
    // A cube beside the base, a hair apart, is not.
    let beside = box_part("e", [10.5, 0.0, 10.0], [10.0; 3]);
    let r = check_meshes(&[merged("e", &[base, beside])], &opts).unwrap();
    assert_eq!(r.floating_components, 1, "{:?}", r.findings);
}

#[test]
fn solid_island_in_void_is_solid() {
    let opts = PrintCheckOptions::default();
    let outer = box_part("h", [0.0; 3], [20.0; 3]);
    let void = reversed(box_part("h", [5.0; 3], [10.0; 3]));

    // Nesting depth 2: an outward island hanging in the void is a solid that floats.
    let island = box_part("h", [8.0; 3], [4.0; 3]);
    let r = check_meshes(
        &[merged("h", &[outer.clone(), void.clone(), island])],
        &opts,
    )
    .unwrap();
    assert_eq!(r.component_count, 3);
    assert_eq!(error_rules(&r), ["floating_component"], "{:?}", r.findings);
    assert_eq!(r.floating_components, 1);

    // Resting on the void's floor it is supported by the material around the void.
    let resting = box_part("h", [8.0, 8.0, 5.0], [4.0; 3]);
    let r = check_meshes(
        &[merged("h", &[outer.clone(), void.clone(), resting])],
        &opts,
    )
    .unwrap();
    assert!(r.printable, "{:?}", r.findings);
    assert_eq!(r.floating_components, 0);

    // An inward-wound island is inside out.
    let inv = reversed(box_part("h", [8.0; 3], [4.0; 3]));
    let r = check_meshes(&[merged("h", &[outer, void, inv])], &opts).unwrap();
    assert!(
        error_rules(&r).contains(&"inverted_shell"),
        "{:?}",
        r.findings
    );
}

#[test]
fn void_in_floating_island_is_not_supported_by_outer_shell() {
    // Depth 3: outer (on the bed) -> void1 -> floating island -> void2 -> core on void2's floor.
    let outer = box_part("n", [0.0; 3], [40.0; 3]);
    let void1 = reversed(box_part("n", [5.0; 3], [30.0; 3]));
    let island = box_part("n", [10.0; 3], [20.0; 3]);
    let void2 = reversed(box_part("n", [15.0; 3], [10.0; 3]));
    let core = box_part("n", [18.0, 18.0, 15.0], [4.0; 3]);
    let r = check_meshes(
        &[merged("n", &[outer, void1, island, void2, core])],
        &PrintCheckOptions::default(),
    )
    .unwrap();
    assert_eq!(r.component_count, 5);
    let errs = error_rules(&r);
    assert!(!errs.contains(&"inverted_shell"), "{:?}", r.findings);
    assert_eq!(
        errs,
        ["floating_component", "floating_component"],
        "{:?}",
        r.findings
    );
    assert_eq!(r.floating_components, 2);
    let mut lows: Vec<f64> = r
        .findings
        .iter()
        .filter(|f| f.rule == "floating_component")
        .map(|f| f.value.unwrap())
        .collect();
    lows.sort_by(f64::total_cmp);
    assert_eq!(lows, [10.0, 15.0]);
}

#[test]
fn solid_inside_open_shell_is_not_a_void() {
    let mut open = box_part("o", [0.0; 3], [20.0; 3]);
    open.triangles.remove(2); // a hole in the top
    let cube = box_part("o", [5.0; 3], [10.0; 3]);
    let r = check_meshes(&[merged("o", &[open, cube])], &PrintCheckOptions::default()).unwrap();
    let errs = error_rules(&r);
    assert!(errs.contains(&"not_watertight"), "{:?}", r.findings);
    assert!(!errs.contains(&"inverted_shell"), "{:?}", r.findings);
    // The cube is a solid (not a void), so it is reported as floating.
    assert_eq!(r.floating_components, 1, "{:?}", r.findings);
}

#[test]
fn print_options_are_validated() {
    let p = [box_part("b", [0.0; 3], [1.0; 3])];
    for bad in [
        PrintCheckOptions {
            overhang_deg: 91.0,
            ..Default::default()
        },
        PrintCheckOptions {
            min_wall_mm: f64::NAN,
            ..Default::default()
        },
        PrintCheckOptions {
            build_volume_mm: [100.0, 0.0, 100.0],
            ..Default::default()
        },
    ] {
        assert_eq!(
            check_meshes(&p, &bad).unwrap_err().code,
            ErrorCode::BadArgument
        );
    }
    assert_eq!(
        check_meshes(&[], &PrintCheckOptions::default())
            .unwrap_err()
            .code,
        ErrorCode::BadArgument
    );
}

// ---------------------------------------------------------------------------------------------
// Printability (sessions)

#[test]
fn session_box_is_printable_on_every_backend() {
    for backend in backends() {
        let mut ses = session(backend);
        eval(&mut ses, "b = box(30, 20, 10) | holes(d=5, at=[(15, 10)])");
        let v = inspect(&ses, &print_req(None)).unwrap();
        assert!(printable(&v), "{backend:?}: {}", text(&v));
        assert_eq!(get(&v, &["watertight"]), &JsonValue::Bool(true));
        assert_eq!(get(&v, &["manifold"]), &JsonValue::Bool(true));
        assert_eq!(f(get(&v, &["floating_components"])), 0.0);
        assert_eq!(f(get(&v, &["overhang_triangles"])), 0.0);
        let contact = f(get(&v, &["bed_contact_area_mm2"]));
        let want = 600.0 - std::f64::consts::PI * 6.25;
        assert!(
            (contact - want).abs() < 0.5,
            "{backend:?}: contact {contact}"
        );
        let b: Vec<f64> = get(&v, &["bounds_mm"])
            .as_array()
            .unwrap()
            .iter()
            .map(f)
            .collect();
        assert_eq!(b, [30.0, 20.0, 10.0]);
        assert_eq!(get(&v, &["parts"]).as_array().unwrap().len(), 1);
    }
}

#[test]
fn overhang_flags_shelf_not_bed_face() {
    let plain = print_of("b = box(20, 20, 10)", None);
    assert!(
        !rules(&plain).contains(&"overhang".to_string()),
        "{}",
        text(&plain)
    );
    assert_eq!(f(get(&plain, &["overhang_area_mm2"])), 0.0);

    let t = print_of(
        "t = box(10, 10, 20) | union(box(30, 10, 5, at=(-10, 0, 20)))",
        Some("t"),
    );
    let o = finding(&t, "overhang");
    assert_eq!(get(o, &["severity"]).as_str(), Some("warn"));
    assert_eq!(get(o, &["part"]).as_str(), Some("t"));
    assert!((f(get(o, &["value"])) - 90.0).abs() < 1e-6);
    assert_eq!(f(get(o, &["limit"])), 45.0);
    assert!((f(get(&t, &["overhang_area_mm2"])) - 200.0).abs() < 1e-6);
    assert!((f(get(&t, &["worst_overhang_deg"])) - 90.0).abs() < 1e-6);
    assert!(f(&get(o, &["where"]).as_array().unwrap()[2]) > 19.0);
    assert!(printable(&t), "overhang is a warning");

    // Tilted 30 deg about x: the old bottom overhangs 60 deg, the old side 30 deg.
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, "r = box(10, 10, 10) | rotate(x, 30)");
    let v = inspect(&ses, &print_req(None)).unwrap();
    assert!(
        (f(get(&v, &["worst_overhang_deg"])) - 60.0).abs() < 1e-6,
        "{}",
        text(&v)
    );
    assert!((f(get(&v, &["overhang_area_mm2"])) - 100.0).abs() < 1e-6);
    let relaxed = InspectRequest {
        overhang_deg: Some(65.0),
        ..print_req(None)
    };
    let v = inspect(&ses, &relaxed).unwrap();
    assert_eq!(f(get(&v, &["overhang_triangles"])), 0.0);
    assert!(!rules(&v).contains(&"overhang".to_string()));
}

#[test]
fn thin_wall_flags_plate_not_thick_box() {
    let thin = print_of("p = box(40, 40, 0.5)", None);
    let w = finding(&thin, "thin_wall");
    assert_eq!(get(w, &["severity"]).as_str(), Some("warn"));
    assert!((f(get(w, &["value"])) - 0.5).abs() < 1e-9);
    assert_eq!(f(get(w, &["limit"])), 0.8);
    assert!((f(get(&thin, &["min_wall_mm"])) - 0.5).abs() < 1e-9);

    let thick = print_of("b = box(20, 20, 20)", None);
    assert!(
        !rules(&thick).contains(&"thin_wall".to_string()),
        "{}",
        text(&thick)
    );
    assert!((f(get(&thick, &["min_wall_mm"])) - 20.0).abs() < 1e-9);

    // An L-bracket's inside corner is not a thin wall.
    let l = print_of("l = box(30, 20, 3) | union(box(3, 20, 30))", None);
    assert!(
        (f(get(&l, &["min_wall_mm"])) - 3.0).abs() < 1e-9,
        "{}",
        text(&l)
    );
    assert!(!rules(&l).contains(&"thin_wall".to_string()));

    // A custom limit below the plate passes it.
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, "p = box(40, 40, 0.5)");
    let v = inspect(
        &ses,
        &InspectRequest {
            min_wall_mm: Some(0.4),
            ..print_req(None)
        },
    )
    .unwrap();
    assert!(!rules(&v).contains(&"thin_wall".to_string()));
}

#[test]
fn build_volume_and_floating_parts() {
    let big = print_of("big = box(300, 20, 10)", None);
    let e = finding(&big, "exceeds_build_volume");
    assert_eq!(get(e, &["severity"]).as_str(), Some("error"));
    assert_eq!(f(get(e, &["value"])), 300.0);
    assert_eq!(f(get(e, &["limit"])), 256.0);
    assert!(!printable(&big));
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, "big = box(300, 20, 10)");
    let v = inspect(
        &ses,
        &InspectRequest {
            build_volume_mm: Some([350.0, 350.0, 350.0]),
            ..print_req(None)
        },
    )
    .unwrap();
    assert!(printable(&v), "{}", text(&v));

    // A second part hanging in the air.
    let fl = print_of(
        "a = box(10, 10, 10)\nb = box(10, 10, 10, at=(30, 0, 20))",
        None,
    );
    let e = finding(&fl, "floating_component");
    assert_eq!(get(e, &["part"]).as_str(), Some("b"));
    assert_eq!(f(get(e, &["value"])), 20.0);
    assert_eq!(f(get(&fl, &["floating_components"])), 1.0);
    assert_eq!(f(get(&fl, &["component_count"])), 2.0);
    assert!(!printable(&fl));
    // Its underside is an overhang off the bed; the bed faces are not.
    let oh = finding(&fl, "overhang");
    assert_eq!(get(oh, &["part"]).as_str(), Some("b"));

    // Stacked parts rest on each other: nothing floats.
    let st = print_of("a = box(10, 10, 10)\nb = box(6, 6, 6, at=(2, 2, 10))", None);
    assert_eq!(f(get(&st, &["floating_components"])), 0.0, "{}", text(&st));
    assert!(printable(&st));

    // Sphere: no flat face on the bed.
    let sp = print_of("s = sphere(d=20)", None);
    assert!(
        rules(&sp).contains(&"no_bed_contact".to_string()),
        "{}",
        text(&sp)
    );
    // Tall needle: little contact for its height.
    let needle = print_of("n = box(2, 2, 60)", None);
    assert!(rules(&needle).contains(&"low_bed_contact".to_string()));
}

#[test]
fn print_report_is_deterministic_and_sorted() {
    let code = "a = box(10, 10, 10)\nb = box(10, 10, 0.4, at=(30, 0, 20))\nc = box(300, 5, 5, at=(0, 40, 0))";
    let x = print_of(code, None);
    let y = print_of(code, None);
    assert_eq!(text(&x), text(&y));
    let sev: Vec<String> = get(&x, &["findings"])
        .as_array()
        .unwrap()
        .iter()
        .map(|v| get(v, &["severity"]).as_str().unwrap().to_string())
        .collect();
    let rank = |s: &str| {
        ["error", "warn", "info"]
            .iter()
            .position(|x| *x == s)
            .unwrap()
    };
    assert!(
        sev.windows(2).all(|w| rank(&w[0]) <= rank(&w[1])),
        "{sev:?}"
    );
    for want in [
        "exceeds_build_volume",
        "floating_component",
        "thin_wall",
        "overhang",
    ] {
        assert!(
            rules(&x).contains(&want.to_string()),
            "{want}: {}",
            text(&x)
        );
    }
    for v in get(&x, &["findings"]).as_array().unwrap() {
        for k in ["rule", "severity", "part", "hint"] {
            get(v, &[k]);
        }
    }
}

#[test]
fn inspect_print_unknown_part_and_empty_session() {
    let ses = session(BrepBackend::Faceted);
    let e = inspect(&ses, &print_req(None)).unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownName);
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, "a = box(1, 1, 1)");
    let e = inspect(&ses, &print_req(Some("nope"))).unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownName);
}

// ---------------------------------------------------------------------------------------------
// MCP and CLI

#[test]
fn mcp_inspect_print() {
    let mut c = Client::ready(BrepBackend::Faceted, None);
    assert!(
        !c.eval("p = box(40, 40, 0.5)\nq = box(10, 10, 10, at=(50, 0, 0))")
            .1
    );
    let (v, err) = c.tool("inspect", json_obj(vec![("what", s("print"))]));
    assert!(!err, "{}", text(&v));
    assert!(rules(&v).contains(&"thin_wall".to_string()));
    assert_eq!(get(&v, &["parts"]).as_array().unwrap().len(), 2);
    let (v, err) = c.tool(
        "inspect",
        json_obj(vec![
            ("what", s("print")),
            ("part", s("q")),
            ("overhang_deg", JsonValue::Float(30.0)),
            ("min_wall_mm", JsonValue::Float(0.4)),
            (
                "build_volume_mm",
                JsonValue::Array(vec![
                    JsonValue::Int(5),
                    JsonValue::Int(200),
                    JsonValue::Int(200),
                ]),
            ),
        ]),
    );
    assert!(!err);
    assert!(!printable(&v));
    assert_eq!(f(get(&v, &["limits", "overhang_deg"])), 30.0);
    let e = finding(&v, "exceeds_build_volume");
    assert_eq!(f(get(e, &["limit"])), 5.0);
    // Bad options: invalid params / bad_argument.
    let (code, _) = c.tool_rpc_error(
        "inspect",
        json_obj(vec![
            ("what", s("print")),
            ("build_volume_mm", JsonValue::Array(vec![JsonValue::Int(5)])),
        ]),
    );
    assert_eq!(code, agent_api::mcp::INVALID_PARAMS);
    let (e, err) = c.tool(
        "inspect",
        json_obj(vec![
            ("what", s("print")),
            ("overhang_deg", JsonValue::Int(120)),
        ]),
    );
    assert!(err && get(&e, &["code"]).as_str() == Some("bad_argument"));
    // Topic doc exists and fits.
    let (doc, err) = c.tool("inspect", json_obj(vec![("topic", s("print"))]));
    assert!(!err);
    let d = get(&doc, &["doc"]).as_str().unwrap();
    assert!(d.contains("thin_wall") && d.contains("floating_component"));
    assert!(agent_model::diff::estimate_tokens(d) <= 700);
}

#[test]
fn cli_export_3mf_and_inspect_print() {
    let exe = env!("CARGO_BIN_EXE_forge-model");
    let dir = scratch("3mf-cli");
    let script = dir.join("parts.fmodel");
    std::fs::write(
        &script,
        "a = box(10, 10, 10)\nb = box(40, 40, 0.5, at=(20, 0, 0))\n",
    )
    .unwrap();
    let out = dir.join("out");
    std::fs::create_dir(&out).unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(exe)
            .args(args)
            .args(["--brep-backend", "faceted"])
            .arg(&script)
            .output()
            .unwrap()
    };
    let o = out.display().to_string();
    let r = run(&["export", "--out", &o, "--format", "3mf"]);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let a = std::fs::read(out.join("a.3mf")).unwrap();
    assert_eq!(objects(&model_xml(&a)).len(), 1);
    assert!(out.join("b.3mf").is_file());
    let r = run(&["export", "--out", &o, "--format", "3mf", "--part", "*"]);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let asm = std::fs::read(out.join("assembly.3mf")).unwrap();
    assert_eq!(objects(&model_xml(&asm)).len(), 2);
    // Deterministic across processes.
    let r = run(&["export", "--out", &o, "--format", "3mf", "--part", "*"]);
    assert!(r.status.success());
    assert_eq!(std::fs::read(out.join("assembly.3mf")).unwrap(), asm);

    let r = run(&["inspect", "--what", "print"]);
    assert!(r.status.success());
    let v = agent_api::parse_json(&String::from_utf8_lossy(&r.stdout)).unwrap();
    assert!(rules(&v).contains(&"thin_wall".to_string()));
    let r = run(&[
        "inspect",
        "--what",
        "print",
        "--part",
        "b",
        "--min-wall",
        "0.3",
        "--overhang-deg",
        "50",
        "--build-volume",
        "30,300,300",
    ]);
    assert!(r.status.success());
    let v = agent_api::parse_json(&String::from_utf8_lossy(&r.stdout)).unwrap();
    assert!(
        !rules(&v).contains(&"thin_wall".to_string()),
        "{}",
        text(&v)
    );
    assert_eq!(
        f(get(finding(&v, "exceeds_build_volume"), &["limit"])),
        30.0
    );
    let r = run(&["inspect", "--what", "print", "--build-volume", "1,2"]);
    assert_eq!(r.status.code(), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn budgets_hold() {
    let t = agent_model::diff::estimate_tokens(&agent_model::diff::to_text(
        &agent_model::mcp::tools_list(),
    ));
    assert!(t <= 900, "tools/list ~{t} tokens");
    let list = text(&agent_model::mcp::tools_list());
    assert!(list.contains("3mf") && list.contains("print"));
    assert!(
        std::mem::size_of::<ModelError>() <= 128,
        "ModelError is {} bytes",
        std::mem::size_of::<ModelError>()
    );
    assert!(std::mem::size_of::<Result<(), ModelError>>() <= 128);
}
