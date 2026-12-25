//! Phase 3: CPU 4-view preview, DXF blueprints, assembly contacts, staleness, and the Phase 2
//! follow-ups (hole spacing across heights, local-wall fillet lint, blend error spans, thin-plate
//! faceted fillets).

mod common;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use agent_model::contacts::{ContactKind, ContactOptions, classify};
use agent_model::export::{ExportOptions, export_bytes_with};
use agent_model::inspect::inspect;
use agent_model::mcp::POLICY_DENIED;
use agent_model::preview::{self, PreviewOptions, Scene, View};
use agent_model::{
    BrepBackend, ErrorCode, EvalOptions, ExportFormat, InspectRequest, ModelSession, TxOp,
};
use common::{Client, backends, get, s, scratch, session, text};

const ASSEMBLY: &str = "\
base = box(40, 30, 5)
lid = box(40, 30, 3, at=(0, 0, 5))
pin = cylinder(d=6, h=10, at=(20, 15, 2))
near = box(5, 5, 5, at=(40.5, 0, 0))
far = box(5, 5, 5, at=(100, 0, 0))
";

fn png_dims(bytes: &[u8]) -> (u32, u32) {
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "PNG signature");
    assert_eq!(&bytes[12..16], b"IHDR");
    let be = |o: usize| u32::from_be_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    (be(16), be(20))
}

fn decode(bytes: &[u8]) -> mediaio::png::DecodedPng {
    mediaio::png::decode_png_raw(bytes, &mediaio::limits::DecodeLimits::standard_4k())
        .expect("preview decodes")
}

fn dxf_check(bytes: &[u8]) -> String {
    let text = String::from_utf8(bytes.to_vec()).expect("DXF is ASCII");
    for want in ["SECTION", "ENTITIES", "ENDSEC", "AC1009"] {
        assert!(text.contains(want), "DXF misses {want}");
    }
    assert_eq!(text.lines().last().map(str::trim), Some("EOF"));
    assert!(text.lines().any(|l| l.trim() == "LINE"), "DXF has no LINE");
    assert_eq!(text.matches("\r").count(), 0);
    text
}

fn eval(s: &mut ModelSession, code: &str) {
    s.eval(code, &EvalOptions::default())
        .unwrap_or_else(|e| panic!("{e}\n{code}"));
}

// ---------------------------------------------------------------------------------------------
// Preview

#[test]
fn preview_png_is_valid_deterministic_and_covers_every_kernel() {
    for b in backends() {
        let code = format!(
            "{}m = box(6, 6, 6, at=(0, 40, 0)) | to_mesh()\n",
            common::FLANGED_PLATE
        );
        let mut a = session(b);
        eval(&mut a, &code);
        let mut c = session(b);
        eval(&mut c, &code);
        let opts = PreviewOptions::default();
        let pa = preview::session_png(&a, &[], &opts).unwrap();
        let pc = preview::session_png(&c, &[], &opts).unwrap();
        assert_eq!(pa, pc, "{b:?}: preview bytes differ across sessions");
        assert_eq!(png_dims(&pa), (512, 512));
        let img = decode(&pa);
        assert_eq!((img.width, img.height), (512, 512));
        // Shaded part pixels, background and dark silhouette lines are all present.
        let px: Vec<&[u8]> = img.data.chunks(4).collect();
        let distinct: std::collections::BTreeSet<&[u8]> = px.iter().copied().collect();
        assert!(
            distinct.len() > 20,
            "{b:?}: flat image ({})",
            distinct.len()
        );
        assert!(
            px.iter().any(|p| p[..3] == [32, 34, 42]),
            "{b:?}: no edge lines"
        );
        // A single mesh part renders too.
        let pm = preview::session_png(&a, &["m".to_string()], &opts).unwrap();
        assert_ne!(pm, pa);
        assert_eq!(png_dims(&pm), (512, 512));
    }
}

#[test]
fn preview_bounds_views_and_inputs() {
    let mut a = session(BrepBackend::Faceted);
    eval(&mut a, "p = box(10, 20, 30)");
    for (w, h) in [(32, 512), (512, 8192), (0, 0)] {
        let o = PreviewOptions {
            width: w,
            height: h,
            ..PreviewOptions::default()
        };
        assert_eq!(
            preview::session_png(&a, &[], &o).unwrap_err().code,
            ErrorCode::BadArgument
        );
    }
    let small = PreviewOptions {
        width: preview::MIN_SIZE,
        height: 96,
        views: vec![View::Top, View::Iso],
    };
    assert_eq!(
        png_dims(&preview::session_png(&a, &[], &small).unwrap()),
        (64, 96)
    );
    assert!(preview::session_png(&a, &["zz".into()], &small).is_err());
    // The raw rasterizer takes a mesh_kernel Mesh directly.
    let mut scene = Scene::new();
    let m = agent_model::kernel::mesh::sphere_mesh([0.0; 3], 5.0).unwrap();
    scene.add_mesh(&m).unwrap();
    let img = preview::render(&scene, &PreviewOptions::default()).unwrap();
    assert_eq!(img.rgba.len(), 512 * 512 * 4);
    assert!(preview::render(&Scene::new(), &PreviewOptions::default()).is_err());
}

#[test]
fn preview_through_eval_export_and_cli() {
    for b in backends() {
        let out = scratch("p3-preview");
        let mut c = Client::ready(b, Some(out.clone()));
        let (d, err) = c.tool(
            "eval",
            json_obj(vec![
                ("code", s(ASSEMBLY)),
                ("preview", JsonValue::Bool(true)),
            ]),
        );
        assert!(!err, "{}", text(&d));
        let path = get(&d, &["preview_path"]).as_str().unwrap().to_string();
        assert_eq!(
            std::path::Path::new(&path),
            foundation::path::canonicalize(&out).unwrap().join("preview.png")
        );
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(png_dims(&bytes), (512, 512));
        assert_eq!(
            get(&d, &["preview_sha256"]).as_str().unwrap(),
            foundation::sha256::sha256_hex(&bytes)
        );
        // export format=png with a view subset.
        let (r, err) = c.tool(
            "export",
            json_obj(vec![
                ("part", s("base")),
                ("format", s("png")),
                ("views", JsonValue::Array(vec![s("front"), s("iso")])),
            ]),
        );
        assert!(!err, "{}", text(&r));
        let png = std::fs::read(get(&r, &["path"]).as_str().unwrap()).unwrap();
        assert_eq!(png_dims(&png), (512, 512));
        let (r, err) = c.tool(
            "export",
            json_obj(vec![
                ("part", s("base")),
                ("format", s("png")),
                ("views", JsonValue::Array(vec![s("side")])),
            ]),
        );
        assert!(err, "{}", text(&r));
        assert_eq!(get(&r, &["code"]).as_str(), Some("bad_argument"));
    }
    // Without an export root, preview is refused before anything commits.
    let mut c = Client::ready(BrepBackend::Faceted, None);
    let (code, kind) = c.tool_rpc_error(
        "eval",
        json_obj(vec![
            ("code", s("a = box(1,1,1)")),
            ("preview", JsonValue::Bool(true)),
        ]),
    );
    assert_eq!((code, kind.as_str()), (POLICY_DENIED, "policy_denied"));
    assert_eq!(c.server.session().rev(), 0);

    // CLI: eval --render and export --format png|dxf.
    let out = scratch("p3-cli");
    let file = out.join("a.fmodel");
    std::fs::write(&file, "p = box(10, 20, 5)\n").unwrap();
    let f = file.display().to_string();
    let o = out.display().to_string();
    let run = |v: &[&str]| {
        let mut a: Vec<String> = v.iter().map(|x| x.to_string()).collect();
        a.extend([
            "--brep-backend".to_string(),
            "faceted".to_string(),
            f.clone(),
        ]);
        agent_model::cli::run(&a)
    };
    assert_eq!(run(&["eval", "--out", &o, "--render"]), 0);
    assert_eq!(
        png_dims(&std::fs::read(out.join("preview.png")).unwrap()),
        (512, 512)
    );
    assert_eq!(run(&["eval", "--render"]), 2);
    for fmt in ["png", "dxf"] {
        assert_eq!(
            run(&["export", "--out", &o, "--format", fmt, "--name", "cli"]),
            0,
            "{fmt}"
        );
        assert!(out.join(format!("cli.{fmt}")).is_file());
    }
    dxf_check(&std::fs::read(out.join("cli.dxf")).unwrap());
}

// ---------------------------------------------------------------------------------------------
// DXF

#[test]
fn dxf_blueprints_for_brep_and_mesh_parts() {
    for b in backends() {
        let mut ses = session(b);
        eval(
            &mut ses,
            "p = box(30, 20, 6) | holes(d=5, at=[(10, 10)], through=true)\nm = box(5, 5, 5, at=(50, 0, 0)) | to_mesh()",
        );
        let all =
            export_bytes_with(&ses, "p", ExportFormat::Dxf, &ExportOptions::default()).unwrap();
        let text = dxf_check(&all);
        let one = ExportOptions {
            views: vec![View::Top],
            ..ExportOptions::default()
        };
        let top = dxf_check(&export_bytes_with(&ses, "p", ExportFormat::Dxf, &one).unwrap());
        assert!(top.len() < text.len(), "{b:?}: one view is not smaller");
        // Deterministic and parseable by the drawings crate.
        let again =
            export_bytes_with(&ses, "p", ExportFormat::Dxf, &ExportOptions::default()).unwrap();
        assert_eq!(all, again, "{b:?}");
        let doc = assemblies_drawings::parse_dxf_r12(&text).expect("R12 parses");
        assert!(!doc.entities.is_empty());
        if ses.part("p").unwrap().body.engine().backend_name() == "occt" {
            assert!(
                text.lines().any(|l| matches!(l.trim(), "CIRCLE" | "ARC")),
                "OCCT hole projects to an exact circle"
            );
        }
        // Mesh-kernel parts use the crease/silhouette fallback.
        let m = export_bytes_with(&ses, "m", ExportFormat::Dxf, &ExportOptions::default()).unwrap();
        dxf_check(&m);
    }
}

#[test]
fn dxf_through_mcp_and_fused_eval() {
    let out = scratch("p3-dxf");
    let mut c = Client::ready(BrepBackend::Faceted, Some(out.clone()));
    let views = JsonValue::Array(vec![s("front"), s("top")]);
    let (d, err) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s("bracket = box(20, 10, 4)")),
            (
                "out",
                JsonValue::Array(vec![json_obj(vec![
                    ("part", s("bracket")),
                    ("format", s("dxf")),
                    ("views", views.clone()),
                ])]),
            ),
        ]),
    );
    assert!(!err, "{}", text(&d));
    let rec = &get(&d, &["exports"]).as_array().unwrap()[0];
    assert_eq!(get(rec, &["format"]).as_str(), Some("dxf"));
    let bytes = std::fs::read(out.join("bracket.dxf")).unwrap();
    dxf_check(&bytes);
    let (r, err) = c.tool(
        "export",
        json_obj(vec![
            ("part", s("bracket")),
            ("format", s("dxf")),
            ("name", s("b2")),
            ("views", views),
        ]),
    );
    assert!(!err, "{}", text(&r));
    assert_eq!(std::fs::read(out.join("b2.dxf")).unwrap(), bytes);
}

// ---------------------------------------------------------------------------------------------
// Contacts

fn kinds(ses: &ModelSession, opts: &ContactOptions) -> Vec<(String, String, ContactKind)> {
    classify(&ses.state().parts, &[], None, opts)
        .unwrap()
        .into_iter()
        .map(|p| (p.a, p.b, p.kind))
        .collect()
}

#[test]
fn contacts_classify_every_pair_on_every_backend() {
    use ContactKind::*;
    let expect = [
        ("base", "far", Disjoint),
        ("base", "lid", Contact),
        ("base", "near", NearGap),
        ("base", "pin", Interfering),
        ("far", "lid", Disjoint),
        ("far", "near", Disjoint),
        ("far", "pin", Disjoint),
        ("lid", "near", NearGap),
        ("lid", "pin", Interfering),
        ("near", "pin", Disjoint),
    ];
    let want: Vec<(String, String, ContactKind)> = expect
        .iter()
        .map(|(a, b, k)| (a.to_string(), b.to_string(), *k))
        .collect();
    let mesh_code = format!("kernel mesh\n{ASSEMBLY}");
    for (code, b) in [
        (ASSEMBLY, BrepBackend::Auto),
        (ASSEMBLY, BrepBackend::Faceted),
        (mesh_code.as_str(), BrepBackend::Auto),
    ] {
        let mut ses = session(b);
        eval(&mut ses, code);
        let got = kinds(&ses, &ContactOptions::default());
        assert_eq!(got, want, "{b:?}\n{code}");
        let pairs = classify(&ses.state().parts, &[], None, &ContactOptions::default()).unwrap();
        let pin = pairs
            .iter()
            .find(|p| p.a == "base" && p.b == "pin")
            .unwrap();
        let v = pin.volume_mm3.expect("overlap volume");
        // Pin d=6 sinks 3 mm into the 5 mm base: pi * 9 * 3.
        assert!(
            (v - 9.0 * std::f64::consts::PI * 3.0).abs() < 1.5,
            "{b:?}: {v}"
        );
        let near = pairs
            .iter()
            .find(|p| p.a == "base" && p.b == "near")
            .unwrap();
        assert!((near.gap_mm.unwrap() - 0.5).abs() < 1e-6);
        // A wider near-gap threshold turns the 0.5 mm gaps into... still NEAR_GAP; a tighter one
        // makes them DISJOINT.
        let tight = ContactOptions {
            near_gap_mm: 0.25,
            ..ContactOptions::default()
        };
        let g = kinds(&ses, &tight);
        assert!(
            g.contains(&("base".into(), "near".into(), Disjoint)),
            "{g:?}"
        );
        // Determinism.
        assert_eq!(kinds(&ses, &ContactOptions::default()), want);
    }
}

#[test]
fn coincident_solids_interfere_on_faceted_and_mesh() {
    use ContactKind::*;
    let cases = [
        ("a = box(10, 10, 10)\nb = box(10, 10, 10)", Interfering),
        (
            "a = cylinder(d=10, h=10)\nb = cylinder(d=10, h=10)",
            Interfering,
        ),
        ("a = sphere(d=10)\nb = sphere(d=10)", Interfering),
        // Partly coincident: b fills the lower half of a, sharing five faces.
        ("a = box(10, 10, 10)\nb = box(10, 10, 5)", Interfering),
        (
            "a = box(10, 10, 10)\nb = box(10, 10, 10, at=(10, 0, 0))",
            Contact,
        ),
        (
            "a = box(10, 10, 10)\nb = box(10, 10, 10, at=(10, 10, 10))",
            Contact,
        ),
    ];
    for (kernel, backend) in [
        ("", BrepBackend::Faceted),
        ("kernel mesh\n", BrepBackend::Auto),
    ] {
        for (code, want) in cases {
            let mut ses = session(backend);
            let code = format!("{kernel}{code}");
            eval(&mut ses, &code);
            let pairs =
                classify(&ses.state().parts, &[], None, &ContactOptions::default()).unwrap();
            assert_eq!(pairs.len(), 1);
            let p = &pairs[0];
            assert_eq!(p.kind, want, "{code}: {p:?}");
            match want {
                Interfering => {
                    assert!(p.gap_mm.is_none(), "{code}: {p:?}");
                    let v = p.volume_mm3.unwrap_or_else(|| panic!("{code}: {p:?}"));
                    assert!(v > 0.0, "{code}: {p:?}");
                }
                _ => assert_eq!(p.gap_mm, Some(0.0), "{code}: {p:?}"),
            }
            // The same verdict through `inspect what=contacts`.
            let v = inspect(
                &ses,
                &InspectRequest {
                    what: Some("contacts".into()),
                    ..InspectRequest::default()
                },
            )
            .unwrap();
            assert_eq!(
                get(&v, &["counts", want.as_str()]).as_i64(),
                Some(1),
                "{code}"
            );
        }
        // check_interference rolls a duplicate solid back in strict mode.
        let mut ses = session(backend);
        eval(&mut ses, &format!("{kernel}a = cylinder(d=10, h=10)"));
        let opts = EvalOptions {
            check_interference: true,
            ..EvalOptions::default()
        };
        let e = ses
            .eval(&format!("{kernel}b = cylinder(d=10, h=10)"), &opts)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::GateFailed, "{kernel}: {e}");
        assert!(e.gate.iter().any(|g| g.contains("a/b: interfering")), "{e}");
        assert_eq!(ses.part_names(), ["a"]);
        // Touching is still fine.
        ses.eval(
            &format!("{kernel}c = box(10, 10, 10, at=(5, -5, 10))"),
            &opts,
        )
        .unwrap();
    }
}

#[test]
fn contacts_inspect_focus_and_validation() {
    let mut c = Client::ready(BrepBackend::Faceted, None);
    let (d, err) = c.eval(ASSEMBLY);
    assert!(!err, "{}", text(&d));
    let (r, err) = c.tool("inspect", json_obj(vec![("what", s("contacts"))]));
    assert!(!err, "{}", text(&r));
    assert_eq!(get(&r, &["pairs"]).as_array().unwrap().len(), 10);
    assert_eq!(get(&r, &["counts", "INTERFERING"]).as_i64(), Some(2));
    assert_eq!(get(&r, &["counts", "CONTACT"]).as_i64(), Some(1));
    assert_eq!(get(&r, &["counts", "NEAR_GAP"]).as_i64(), Some(2));
    assert_eq!(get(&r, &["counts", "DISJOINT"]).as_i64(), Some(5));
    let (r, _) = c.tool(
        "inspect",
        json_obj(vec![("what", s("contacts")), ("part", s("pin"))]),
    );
    let pairs = get(&r, &["pairs"]).as_array().unwrap();
    assert_eq!(pairs.len(), 4);
    assert!(pairs.iter().all(|p| text(p).contains("\"pin\"")));
    let (r, err) = c.tool(
        "inspect",
        json_obj(vec![
            ("what", s("contacts")),
            ("near_gap", JsonValue::Float(-1.0)),
        ]),
    );
    assert!(err);
    assert_eq!(get(&r, &["code"]).as_str(), Some("bad_argument"));
    let (r, err) = c.tool(
        "inspect",
        json_obj(vec![("what", s("contacts")), ("part", s("nope"))]),
    );
    assert!(err, "{}", text(&r));
    // A single part has no pairs.
    let mut one = session(BrepBackend::Faceted);
    eval(&mut one, "a = box(1,1,1)");
    let v = inspect(
        &one,
        &InspectRequest {
            what: Some("contacts".into()),
            ..InspectRequest::default()
        },
    )
    .unwrap();
    assert_eq!(get(&v, &["pairs"]).as_array().unwrap().len(), 0);
}

#[test]
fn check_interference_gates_eval() {
    for b in backends() {
        let mut ses = session(b);
        eval(&mut ses, "base = box(40, 30, 5)");
        let opts = EvalOptions {
            check_interference: true,
            ..EvalOptions::default()
        };
        // Touching is fine.
        ses.eval("lid = box(40, 30, 3, at=(0, 0, 5))", &opts)
            .unwrap();
        // Overlap rolls back in strict mode.
        let e = ses
            .eval("pin = cylinder(d=6, h=10, at=(20, 15, 2))", &opts)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::GateFailed, "{b:?}: {e}");
        assert!(
            e.gate.iter().any(|g| g.contains("base/pin: interfering")),
            "{e}"
        );
        assert_eq!(e.stmt, Some(1));
        assert_eq!(ses.part_names(), ["base", "lid"]);
        assert_eq!(ses.rev(), 2);
        // Without the flag the same edit commits.
        let mut other = ses.clone();
        other
            .eval(
                "pin = cylinder(d=6, h=10, at=(20, 15, 2))",
                &EvalOptions::default(),
            )
            .unwrap();
        // Non-strict: commits and warns.
        let lax = EvalOptions {
            strict: false,
            ..opts
        };
        let d = ses
            .eval("pin = cylinder(d=6, h=10, at=(20, 15, 2))", &lax)
            .unwrap();
        let warn = text(get(&d, &["warn"]));
        assert!(warn.contains("lid/pin: interfering"), "{warn}");
    }
    // Through MCP.
    let mut c = Client::ready(BrepBackend::Faceted, None);
    c.eval("a = box(10, 10, 10)");
    let (r, err) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s("b = box(10, 10, 10, at=(5, 0, 0))")),
            ("check_interference", JsonValue::Bool(true)),
        ]),
    );
    assert!(err);
    assert_eq!(get(&r, &["code"]).as_str(), Some("gate_failed"));
    assert_eq!(get(&r, &["rolled_back"]), &JsonValue::Bool(true));
}

// ---------------------------------------------------------------------------------------------
// Staleness

#[test]
fn expected_rev_refuses_stale_eval_and_tx_with_structured_errors() {
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, "a = box(1, 1, 1)");
    let e = ses
        .eval(
            "a = box(2, 2, 2)",
            &EvalOptions {
                expected_rev: Some(0),
                ..EvalOptions::default()
            },
        )
        .unwrap_err();
    assert_eq!(e.stale.as_deref(), Some(&(0, 1)));
    let j = e.to_json(true);
    assert_eq!(get(&j, &["stale"]), &JsonValue::Bool(true));
    assert_eq!(get(&j, &["expected_rev"]).as_i64(), Some(0));
    assert_eq!(get(&j, &["current_rev"]).as_i64(), Some(1));
    for op in [TxOp::Undo, TxOp::Reset, TxOp::Checkpoint] {
        let e = ses.tx(op, None, Some(5)).unwrap_err();
        assert_eq!(e.stale.as_deref(), Some(&(5, 1)), "{op:?}");
    }
    // Status is read-only and ignores expected_rev.
    ses.tx(TxOp::Status, None, Some(99)).unwrap();
    assert_eq!(ses.rev(), 1);
    assert_eq!(ses.part("a").unwrap().summary.volume_mm3, 1.0);
    ses.tx(TxOp::Undo, None, Some(1)).unwrap();
    assert_eq!(ses.rev(), 2);

    let mut c = Client::ready(BrepBackend::Faceted, None);
    c.eval("a = box(1, 1, 1)");
    let (r, err) = c.tool(
        "tx",
        json_obj(vec![("op", s("undo")), ("expected_rev", JsonValue::Int(0))]),
    );
    assert!(err);
    assert_eq!(get(&r, &["stale"]), &JsonValue::Bool(true));
    assert_eq!(get(&r, &["current_rev"]).as_i64(), Some(1));
    assert_eq!(c.server.session().rev(), 1);
}

// ---------------------------------------------------------------------------------------------
// Phase 2 follow-ups

fn lint_rules(ses: &ModelSession, part: &str) -> Vec<(String, f64)> {
    let v = inspect(
        ses,
        &InspectRequest {
            what: Some("lint".into()),
            part: Some(part.into()),
            ..InspectRequest::default()
        },
    )
    .unwrap();
    match v.get("findings") {
        Some(JsonValue::Array(f)) => f
            .iter()
            .map(|x| {
                (
                    get(x, &["rule"]).as_str().unwrap().to_string(),
                    x.get("value")
                        .and_then(JsonValue::as_f64)
                        .unwrap_or(f64::NAN),
                )
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[test]
fn holes_at_different_heights_are_not_too_close() {
    for b in backends() {
        // Two vertical bores 4 mm apart (0 mm radial ligament) but 30 mm apart in Z.
        let mut ses = session(b);
        eval(
            &mut ses,
            "p = box(20, 20, 40) | cut(cylinder(d=4, h=6, at=(8, 10, -1))) | cut(cylinder(d=4, h=6, at=(12, 10, 35)))",
        );
        let rules = lint_rules(&ses, "p");
        assert!(
            !rules.iter().any(|(r, _)| r == "holes_too_close"),
            "{b:?}: {rules:?}"
        );
        // The same holes at overlapping heights are flagged.
        let mut ses = session(b);
        eval(
            &mut ses,
            "p = box(20, 20, 40) | cut(cylinder(d=4, h=6, at=(8, 10, -1))) | cut(cylinder(d=4, h=6, at=(12.5, 10, -1)))",
        );
        let rules = lint_rules(&ses, "p");
        let hit = rules.iter().find(|(r, _)| r == "holes_too_close");
        assert!(hit.is_some(), "{b:?}: {rules:?}");
        assert!((hit.unwrap().1 - 0.5).abs() < 0.05, "{b:?}: {rules:?}");
        // Stacked but only 0.5 mm apart in Z: the 3D ligament is still too small.
        let mut ses = session(b);
        eval(
            &mut ses,
            "p = box(20, 20, 40) | cut(cylinder(d=4, h=6, at=(8, 10, -1))) | cut(cylinder(d=4, h=6, at=(12, 10, 5.5)))",
        );
        let rules = lint_rules(&ses, "p");
        let hit = rules.iter().find(|(r, _)| r == "holes_too_close");
        assert!(hit.is_some(), "{b:?}: {rules:?}");
        assert!((hit.unwrap().1 - 0.5).abs() < 0.05, "{b:?}: {rules:?}");
    }
}

#[test]
fn fillet_too_large_uses_the_local_wall() {
    for b in backends() {
        // A 2 mm fin on a 40 mm base: a 3 mm root fillet exceeds the fin's 2 mm wall even though
        // the part is 40 mm wide.
        let mut ses = session(b);
        eval(
            &mut ses,
            "base = box(40, 30, 5)\nfin = box(2, 30, 20, at=(19, 0, 5))\np = base | union(fin) | fillet(r=3, edges=feature(\"fin\").base_junction)",
        );
        let rules = lint_rules(&ses, "p");
        let hit = rules.iter().find(|(r, _)| r == "fillet_too_large");
        assert!(hit.is_some(), "{b:?}: {rules:?}");
        // A 1 mm root fillet fits the wall.
        let mut ses = session(b);
        eval(
            &mut ses,
            "base = box(40, 30, 5)\nfin = box(2, 30, 20, at=(19, 0, 5))\np = base | union(fin) | fillet(r=1, edges=feature(\"fin\").base_junction)",
        );
        let rules = lint_rules(&ses, "p");
        assert!(
            !rules.iter().any(|(r, _)| r == "fillet_too_large"),
            "{b:?}: {rules:?}"
        );
    }
}

#[test]
fn blend_failures_point_at_the_size_argument() {
    for b in backends() {
        let mut ses = session(b);
        // Two 6 mm fillets cannot share a 10 mm face: the error points at the `6`.
        let code = "p = box(10, 10, 2) | fillet(r=6, edges=vertical)";
        let e = ses.eval(code, &EvalOptions::default()).unwrap_err();
        assert_eq!(
            e.pos.map(|p| p.col),
            Some(code.find("r=6").unwrap() + 3),
            "{b:?}: {e}"
        );
        let code = "p = box(10, 10, 2) | chamfer(d=6, edges=top.outer_rim)";
        let e = ses.eval(code, &EvalOptions::default()).unwrap_err();
        assert_eq!(
            e.pos.map(|p| p.col),
            Some(code.find("d=6").unwrap() + 3),
            "{b:?}: {e}"
        );
        assert!(e.hint.as_deref().unwrap_or("").contains("smaller d"), "{e}");
        // Selector problems still point at `edges=`.
        let code = "p = box(10, 10, 2) | fillet(r=1, edges=bore)";
        let e = ses.eval(code, &EvalOptions::default()).unwrap_err();
        assert_eq!(
            e.pos.map(|p| p.col),
            Some(code.find("bore").unwrap() + 1),
            "{b:?}: {e}"
        );
    }
}

#[test]
fn thin_plate_faceted_blends_pass_the_gate() {
    let mut ses = session(BrepBackend::Faceted);
    for (code, n) in [
        (
            "p = box(20, 20, 0.0005) | fillet(r=0.0001, edges=near(10, 0, 0.0005, tol=0.0001))",
            1,
        ),
        (
            "p = box(20, 20, 0.0005) | chamfer(d=0.0001, edges=near(10, 0, 0.0005, tol=0.0001))",
            1,
        ),
        (
            "p = box(20, 20, 0.0005) | fillet(r=0.0001, edges=vertical)",
            4,
        ),
        (
            "p = box(20, 20, 0.0005) | fillet(r=0.0003, edges=vertical)",
            4,
        ),
        (
            "p = box(20, 20, 0.0005) | chamfer(d=0.0001, edges=top.outer_rim)",
            4,
        ),
        (
            "p = box(20, 20, 5) | chamfer(d=0.001, edges=top.outer_rim)",
            4,
        ),
        ("p = box(20, 20, 5) | fillet(r=0.0003, edges=vertical)", 4),
    ] {
        let d = ses
            .eval(code, &EvalOptions::default())
            .unwrap_or_else(|e| panic!("{code}: {e}"));
        let p = ses.part("p").unwrap();
        assert!(p.summary.gate_findings().is_empty(), "{code}");
        assert_eq!(p.summary.degenerate, 0, "{code}");
        let blends = p
            .prov
            .feats
            .iter()
            .filter(|f| f.op == "fillet" || f.op == "chamfer")
            .count();
        assert_eq!(blends, n, "{code}: {}", text(&d));
        // The result still exports as a valid faceted STEP solid.
        agent_model::export::export_bytes(
            &ses,
            "p",
            ExportFormat::Step,
            brep_kernel::occt_native::StepWriteSchema::Ap214Is,
        )
        .unwrap_or_else(|e| panic!("{code}: {e}"));
    }
}

#[test]
fn tools_list_advertises_phase3_within_budget() {
    let list = agent_model::mcp::tools_list();
    let body = text(&list);
    for want in [
        "dxf",
        "png",
        "contacts",
        "preview",
        "check_interference",
        "views",
        "near_gap",
    ] {
        assert!(body.contains(want), "tools/list misses {want}");
    }
    let t = agent_model::diff::estimate_tokens(&agent_model::diff::to_text(&list));
    eprintln!("tools/list ~{t} tokens");
    assert!(t <= 900, "tools/list ~{t} tokens");
    // Topics document the new surface.
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, "a = box(1,1,1)");
    for (topic, want) in [
        ("export", "dxf"),
        ("contacts", "NEAR_GAP"),
        ("lint_rules", "local wall"),
    ] {
        let v = inspect(
            &ses,
            &InspectRequest {
                topic: Some(topic.into()),
                ..InspectRequest::default()
            },
        )
        .unwrap();
        assert!(
            get(&v, &["doc"]).as_str().unwrap().contains(want),
            "{topic}"
        );
    }
}
