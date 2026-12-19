//! Compact diff size and determinism, dual kernels, one-way tessellation, units, export sandbox, CLI.

mod common;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use agent_model::diff::{estimate_tokens, to_text};
use agent_model::export::{ExportFormat, export_bytes, export_to, write_sandboxed};
use agent_model::{BrepBackend, ErrorCode, EvalOptions, KernelTag};
use brep_kernel::occt_native::StepWriteSchema;
use common::{
    Client, FLANGED_PLATE, backends, check_binary_stl, check_step, f, get, s, scratch, session,
    text,
};

#[test]
fn single_feature_diff_is_about_100_tokens_and_omits_zero_deltas() {
    for backend in backends() {
        let mut ses = session(backend);
        let first = ses
            .eval("plate = box(80, 50, 8)", &EvalOptions::default())
            .unwrap();
        assert!(
            first.get("warn").is_none(),
            "empty warn omitted: {}",
            text(&first)
        );
        assert!(
            get(&first, &["plate"]).get("d_volume_mm3").is_none(),
            "no deltas for new parts"
        );

        let d = ses
            .eval(
                "plate = plate | holes(d=6.6, at=[(10,10), (70,10), (10,40), (70,40)])",
                &EvalOptions::default(),
            )
            .unwrap();
        let t = to_text(&d);
        let tokens = estimate_tokens(&t);
        assert!(
            tokens <= 100,
            "single-feature diff is ~{tokens} tokens: {t}"
        );
        let p = get(&d, &["plate"]);
        assert!(f(get(p, &["d_volume_mm3"])) < 0.0);
        assert!(p.get("d_bbox_mm").is_none(), "unchanged bbox omitted: {t}");
        assert_eq!(
            get(p, &["features_added"]).as_array().unwrap(),
            &[s("holes")]
        );
        // 3 decimals for mm, 1 for mm^3.
        let v = f(get(p, &["volume_mm3"]));
        assert_eq!((v * 10.0).round() / 10.0, v);

        let moved = ses
            .eval("plate = plate | move(0, 0, 5)", &EvalOptions::default())
            .unwrap();
        let mp = get(&moved, &["plate"]);
        assert!(
            mp.get("d_volume_mm3").is_none() && mp.get("d_faces").is_none(),
            "{}",
            text(&moved)
        );
        let grown = ses
            .eval(
                "plate = plate | union(box(80, 50, 20, at=(0, 0, 5)))",
                &EvalOptions::default(),
            )
            .unwrap();
        let dz = get(&grown, &["plate", "d_bbox_mm"]).as_array().unwrap();
        assert_eq!(f(&dz[2]), 12.0, "{}", text(&grown));
    }
}

#[test]
fn diffs_are_deterministic_across_runs_and_sessions() {
    for backend in backends() {
        let run = || {
            let mut ses = session(backend);
            let a = to_text(&ses.eval(FLANGED_PLATE, &EvalOptions::default()).unwrap());
            let b = to_text(
                &ses.eval(
                    "part = part | holes(d=4, at=[(60, 25)])",
                    &EvalOptions::default(),
                )
                .unwrap(),
            );
            let stl =
                export_bytes(&ses, "part", ExportFormat::Stl, StepWriteSchema::Ap214Is).unwrap();
            (a, b, foundation::sha256::sha256_hex(&stl))
        };
        let first = run();
        for _ in 0..2 {
            assert_eq!(run(), first, "{backend:?} is deterministic");
        }
    }
}

#[test]
fn large_batches_truncate_with_a_marker() {
    let mut ses = session(BrepBackend::Faceted);
    let code: String = (0..40)
        .map(|i| format!("p{i} = box(1, 1, 1, at=({i}, 0, 0))\n"))
        .collect();
    let d = ses.eval(&code, &EvalOptions::default()).unwrap();
    let t = to_text(&d);
    assert!(
        estimate_tokens(&t) <= agent_model::diff::HARD_CAP_TOKENS + 20,
        "{t}"
    );
    assert_eq!(get(&d, &["changed"]).as_array().unwrap().len(), 40);
    assert!(get(&d, &["truncated"]).as_i64().unwrap() > 0);
    assert_eq!(ses.part_names().len(), 40);
}

#[test]
fn brep_and_mesh_kernels_and_one_way_tessellation() {
    for backend in backends() {
        let mut ses = session(backend);
        let d = ses
            .eval(
                "b = box(20, 20, 10) | cut(cylinder(d=8, h=30, at=(10, 10, -5)))\n\
                 m = b | to_mesh(tol=0.05)\n\
                 kernel mesh\n\
                 n = box(20, 20, 10) | cut(cylinder(d=8, h=30, at=(10, 10, -5)))\n\
                 s = sphere(d=10, at=(30, 0, 0)) | union(box(4, 4, 4, at=(33, -2, -2)))",
                &EvalOptions::default(),
            )
            .unwrap();
        assert_eq!(get(&d, &["b", "kernel"]).as_str(), Some("brep"));
        assert_eq!(get(&d, &["m", "kernel"]).as_str(), Some("mesh"));
        assert_eq!(get(&d, &["n", "kernel"]).as_str(), Some("mesh"));
        for name in ["b", "m", "n", "s"] {
            let sum = ses.part(name).unwrap().summary;
            assert!(
                sum.closed && sum.valid && sum.volume_mm3 > 0.0,
                "{name}: {sum:?}"
            );
        }
        let vb = ses.part("b").unwrap().summary.volume_mm3;
        let vm = ses.part("m").unwrap().summary.volume_mm3;
        let vn = ses.part("n").unwrap().summary.volume_mm3;
        let exact = 4000.0 - std::f64::consts::PI * 16.0 * 10.0;
        for (name, v) in [("b", vb), ("m", vm), ("n", vn)] {
            assert!((v - exact).abs() / exact < 0.01, "{name}: {v} vs {exact}");
        }
        assert_eq!(ses.part("m").unwrap().body.kernel(), KernelTag::Mesh);
        assert!(ses.part("m").unwrap().summary.euler.is_some());

        // Mesh parts export STL but not STEP; brep parts export both.
        let stl = export_bytes(&ses, "m", ExportFormat::Stl, StepWriteSchema::Ap214Is).unwrap();
        let (_, stl_vol) = check_binary_stl(&stl);
        assert!((stl_vol - vm).abs() / vm < 1e-4);
        let e = export_bytes(&ses, "m", ExportFormat::Step, StepWriteSchema::Ap214Is).unwrap_err();
        assert_eq!(e.code, ErrorCode::RequiresBrep);
        let step = export_bytes(&ses, "b", ExportFormat::Step, StepWriteSchema::Ap214Is).unwrap();
        let faceted = ses.part("b").unwrap().summary.engine == agent_model::kernel::Engine::Faceted;
        let sv = check_step(&step, faceted);
        assert!((sv - vb).abs() / vb < 1e-3);
        for schema in [StepWriteSchema::Ap203, StepWriteSchema::Ap242Dis] {
            let r = export_bytes(&ses, "b", ExportFormat::Step, schema);
            if faceted {
                assert_eq!(r.unwrap_err().code, ErrorCode::Unsupported);
            } else {
                check_step(&r.unwrap(), false);
            }
        }

        // No mesh -> brep; mixing kernels names the fix.
        let e = ses
            .eval("x = m | union(b)", &EvalOptions::default())
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::KernelMismatch);
        assert!(e.hint.unwrap().contains("to_mesh"));
        let ok = ses.eval("y = m | union(b | to_mesh())", &EvalOptions::default());
        assert!(ok.is_ok(), "{ok:?}");
        let e = ses
            .eval(
                "kernel mesh\nr = revolve([(0,0),(5,0),(5,5)], 360)",
                &EvalOptions::default(),
            )
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::RequiresBrep);
    }
}

#[test]
fn extrude_revolve_units_and_arithmetic() {
    for backend in backends() {
        let mut ses = session(backend);
        let d = ses
            .eval(
                "w = 4cm\n\
                 h = 2 * 5mm\n\
                 l = extrude([(0,0), (w,0), (w,1cm), (1cm,1cm), (1cm,w), (0,w)], h)\n\
                 units in\n\
                 r = revolve([(0in, 0in), (0.5, 0), (0.5, 1), (0.25, 1.2), (0, 1.2)], 360deg)\n\
                 q = box(1, 1, 1) | rotate(z, 0.5rad / 2, about=(0.5in, 0.5in, 0)) | move(by=(2, 0, 0))",
                &EvalOptions::default(),
            )
            .unwrap();
        let l = ses.part("l").unwrap().summary;
        let area = 40.0 * 10.0 + 10.0 * 30.0;
        assert!((l.volume_mm3 - area * 10.0).abs() < 1e-3, "{l:?}");
        let r = ses.part("r").unwrap().summary;
        // Cylinder r 12.7 mm, h 25.4 mm with a frustum cap up to z 30.48 (top radius 6.35).
        assert!(
            (r.bbox_max[2] - 30.48).abs() < 1e-6 && (r.bbox_max[0] - 12.7).abs() < 0.01,
            "{r:?}"
        );
        let pi = std::f64::consts::PI;
        let rv =
            pi * 12.7 * 12.7 * 25.4 + pi * 5.08 / 3.0 * (12.7 * 12.7 + 12.7 * 6.35 + 6.35 * 6.35);
        assert!(
            (r.volume_mm3 - rv).abs() / rv < 0.01,
            "{} vs {rv}",
            r.volume_mm3
        );
        let q = ses.part("q").unwrap().summary;
        assert!((q.volume_mm3 - 25.4f64.powi(3)).abs() / 25.4f64.powi(3) < 1e-6);
        assert!(q.bbox_min[0] > 25.4, "{}", text(&d));
        let st = ses.status_json();
        assert_eq!(get(&st, &["units"]).as_str(), Some("in"));

        for (code, want) in [
            ("a = 1mm + 1deg", ErrorCode::UnitError),
            ("a = 2mm * 3mm", ErrorCode::UnitError),
            ("a = box(1, 1, 1) + 1", ErrorCode::BadArgument),
            ("a = 1 / 0", ErrorCode::BadArgument),
            ("a = revolve([(-1,0),(5,0),(5,5)])", ErrorCode::BadArgument),
            (
                "a = extrude([(0,0),(1,1),(1,0),(0,1)], 1)",
                ErrorCode::BadArgument,
            ),
            ("a = box(1, 1, 1, colour=(1,0,0))", ErrorCode::UnknownKey),
            ("a = cylinder(d=2, r=1, h=1)", ErrorCode::BadArgument),
            (
                "a = box(1, 1, 1)\nname(a, \"../evil\")",
                ErrorCode::BadArgument,
            ),
            ("a = holes(d=1, at=[(0,0)])", ErrorCode::BadArgument),
        ] {
            let e = ses.eval(code, &EvalOptions::default()).unwrap_err();
            assert_eq!(e.code, want, "`{code}`: {e}");
            assert!(e.pos.is_some(), "`{code}` has a position");
        }
    }
}

#[test]
fn export_sandbox_rejects_escapes_and_replaces_symlinks() {
    let root = scratch("sandbox");
    let mut ses = session(BrepBackend::Faceted);
    ses.eval("a = box(10, 10, 10)", &EvalOptions::default())
        .unwrap();
    for bad in [
        "../escape",
        "..",
        "/etc/passwd",
        "a/b",
        "a\\b",
        "",
        "C:evil",
        "x.step",
        "-rf",
        &"n".repeat(65),
    ] {
        let e = export_to(
            &ses,
            &root,
            "a",
            ExportFormat::Stl,
            Some(bad),
            StepWriteSchema::Ap214Is,
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::PathRejected, "`{bad}`: {e}");
    }
    assert!(
        std::fs::read_dir(&root).unwrap().next().is_none(),
        "nothing written"
    );
    assert!(!root.parent().unwrap().join("escape.stl").exists());

    // A planted symlink at the destination is replaced, never followed.
    #[cfg(unix)]
    {
        let victim = scratch("victim").join("victim.txt");
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, root.join("a.stl")).unwrap();
        let rec = export_to(
            &ses,
            &root,
            "a",
            ExportFormat::Stl,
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
        let _ = std::fs::remove_dir_all(victim.parent().unwrap());
    }
    // Directory at destination is refused.
    std::fs::create_dir(root.join("d.stl")).unwrap();
    let e = write_sandboxed(&root, "d", "stl", b"x").unwrap_err();
    assert_eq!(e.code, ErrorCode::PathRejected);

    // Same rules through MCP.
    let mut c = Client::ready(BrepBackend::Faceted, Some(root.clone()));
    assert!(!c.eval("a = box(10, 10, 10)").1);
    let (e, err) = c.tool(
        "export",
        json_obj(vec![
            ("part", s("a")),
            ("format", s("stl")),
            ("name", s("../../x")),
        ]),
    );
    assert!(err);
    assert_eq!(get(&e, &["code"]).as_str(), Some("path_rejected"));
    let (e, err) = c.tool(
        "export",
        json_obj(vec![("part", s("zz")), ("format", s("stl"))]),
    );
    assert!(err && get(&e, &["code"]).as_str() == Some("unknown_name"));
    let (e, err) = c.tool(
        "export",
        json_obj(vec![("part", s("a")), ("format", s("gltf"))]),
    );
    assert!(err && get(&e, &["code"]).as_str() == Some("unsupported"));
    let (ok, err) = c.tool(
        "export",
        json_obj(vec![
            ("part", s("a")),
            ("format", s("stl")),
            ("name", s("cube_1")),
        ]),
    );
    assert!(!err, "{}", text(&ok));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cli_eval_and_serve() {
    let exe = env!("CARGO_BIN_EXE_forge-model");
    let dir = scratch("cli");
    let script = dir.join("plate.fmodel");
    std::fs::write(&script, FLANGED_PLATE).unwrap();
    let out_dir = dir.join("out");
    std::fs::create_dir(&out_dir).unwrap();
    let o = std::process::Command::new(exe)
        .args(["eval", "--brep-backend", "faceted", "--out"])
        .arg(&out_dir)
        .arg(&script)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let diff = agent_api::parse_json(&String::from_utf8_lossy(&o.stdout)).unwrap();
    assert_eq!(get(&diff, &["ok"]), &JsonValue::Bool(true));
    assert_eq!(get(&diff, &["exports"]).as_array().unwrap().len(), 4);
    assert!(out_dir.join("flanged_plate.step").is_file());

    let bad = dir.join("bad.fmodel");
    std::fs::write(&bad, "a = box(1, 1)\n").unwrap();
    let o = std::process::Command::new(exe)
        .args(["eval"])
        .arg(&bad)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    let e = agent_api::parse_json(&String::from_utf8_lossy(&o.stdout)).unwrap();
    assert_eq!(get(&e, &["code"]).as_str(), Some("bad_argument"));

    let o = std::process::Command::new(exe)
        .args([
            "inspect",
            "--what",
            "part",
            "--part",
            "part",
            "--brep-backend",
            "faceted",
        ])
        .arg(&script)
        .output()
        .unwrap();
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("flanged_plate"));

    // serve --mcp over real stdio.
    use std::io::Write;
    let mut child = std::process::Command::new(exe)
        .args([
            "serve",
            "--mcp",
            "--grant",
            "scene_mutate",
            "--brep-backend",
            "faceted",
            "--out",
        ])
        .arg(&out_dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        for line in [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"eval","arguments":{"code":"c = box(5, 5, 5)"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"export","arguments":{"part":"c","format":"step"}}}"#,
        ] {
            writeln!(stdin, "{line}").unwrap();
        }
    }
    drop(child.stdin.take());
    let o = child.wait_with_output().unwrap();
    let lines: Vec<String> = String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(
        lines[2].contains("c.step") && lines[2].contains("\"isError\":false"),
        "{}",
        lines[2]
    );
    check_step(&std::fs::read(out_dir.join("c.step")).unwrap(), true);
    let _ = std::fs::remove_dir_all(&dir);
}
