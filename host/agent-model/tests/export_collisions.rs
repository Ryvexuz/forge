//! Exercise the same destination sets through the real forge-model process and MCP dispatcher.
mod common;

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Barrier;

use agent_api::{JsonValue, mcp::json_obj, parse_json};
use agent_model::export::{self, ExportFormat};
use agent_model::{BrepBackend, ErrorCode, EvalOptions, ExportOptions};
use common::{Client, check_binary_stl, check_step, get, s, scratch, session, text};
use foundation::sha256::sha256_hex;

const PAIR: &str = "p = box(5,5,5)\nq = box(3,4,5,at=(20,0,0))";

fn target(part: &str, format: &str, name: Option<&str>) -> JsonValue {
    let mut fields = vec![("part", s(part)), ("format", s(format))];
    if let Some(name) = name {
        fields.push(("name", s(name)));
    }
    json_obj(fields)
}

fn request(code: &str, out: Vec<JsonValue>, preview: bool) -> JsonValue {
    json_obj(vec![
        ("code", s(code)),
        ("out", JsonValue::Array(out)),
        ("preview", JsonValue::Bool(preview)),
    ])
}

fn cli(root: &Path, command: &str, args: &[&str], code: &str) -> (JsonValue, bool) {
    let source = root.join("source.fmodel");
    fs::write(&source, code).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_forge-model"))
        .arg(command)
        .args(args)
        .args(["--brep-backend", "faceted", "--out"])
        .arg(root.join("out"))
        .arg(source)
        .output()
        .unwrap();
    assert!(matches!(o.status.code(), Some(0 | 1)), "{o:?}");
    let diff = parse_json(std::str::from_utf8(&o.stdout).unwrap()).unwrap();
    (diff, !o.status.success())
}

fn refused((v, error): (JsonValue, bool)) {
    assert!(error, "{}", text(&v));
    assert_eq!(
        get(&v, &["code"]).as_str(),
        Some("path_rejected"),
        "{}",
        text(&v)
    );
}

fn verify_record(record: &JsonValue, root: &Path, name: &str) -> Vec<u8> {
    let path = Path::new(get(record, &["path"]).as_str().unwrap());
    assert_eq!(path, foundation::path::canonicalize(root).unwrap().join(name));
    let bytes = fs::read(path).unwrap();
    assert_eq!(get(record, &["bytes"]).as_i64(), Some(bytes.len() as i64));
    assert_eq!(
        get(record, &["sha256"]).as_str().unwrap(),
        sha256_hex(&bytes)
    );
    bytes
}

fn verify_preview(diff: &JsonValue, root: &Path) {
    let path = Path::new(get(diff, &["preview_path"]).as_str().unwrap());
    assert_eq!(path, foundation::path::canonicalize(root).unwrap().join("preview.png"));
    let bytes = fs::read(path).unwrap();
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(
        get(diff, &["preview_sha256"]).as_str().unwrap(),
        sha256_hex(&bytes)
    );
}

#[test]
fn mcp_uses_candidate_labels_and_rejects_the_whole_set_before_commit() {
    let out = scratch("candidate-names");
    let incumbent = out.join("first.stl");
    fs::write(&incumbent, b"earlier output").unwrap();
    let mut client = Client::ready(BrepBackend::Faceted, Some(out.clone()));
    assert!(!client.eval(PAIR).1);
    for label in ["first", "FIRST", "NuL", "lPt9"] {
        let code = format!(
            r#"name(p, "first")
name(q, "{label}")
new_part = box(1,2,3)"#
        );
        refused(client.tool(
            "eval",
            request(
                &code,
                vec![target("p", "stl", None), target("q", "stl", None)],
                false,
            ),
        ));
        assert_eq!(client.server.session().rev(), 1);
        assert!(client.server.session().part("p").unwrap().label.is_none());
        assert!(client.server.session().part("new_part").is_none());
        assert_eq!(fs::read(&incumbent).unwrap(), b"earlier output");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    }
    // Existing labels may also *stop* colliding during this request.
    assert!(!client.eval("name(p,\"first\")\nname(q,\"first\")").1);
    let (v, error) = client.tool(
        "eval",
        request(
            "name(q,\"second\")",
            vec![target("p", "stl", None), target("q", "stl", None)],
            false,
        ),
    );
    assert!(!error, "{}", text(&v));
    assert_eq!(get(&v, &["rev"]).as_i64(), Some(3));
    assert_eq!(client.server.session().rev(), 3);
    let records = get(&v, &["exports"]).as_array().unwrap();
    assert_eq!(records.len(), 2);
    for (record, name, volume) in [
        (&records[0], "first.stl", 125.0),
        (&records[1], "second.stl", 60.0),
    ] {
        let (_, v) = check_binary_stl(&verify_record(record, &out, name));
        assert!((v - volume).abs() < 1e-6);
    }
    fs::remove_dir_all(out).unwrap();
}

#[test]
fn repeated_requests_assembly_alias_and_preview_collide_on_resolved_filenames() {
    let out = scratch("request-names");
    let mut c = Client::ready(BrepBackend::Faceted, Some(out.clone()));
    for targets in [
        vec![target("p", "stl", None), target("p", "stl", None)],
        vec![
            target("p", "stp", Some("Result")),
            target("q", "step", Some("result")),
        ],
        vec![
            target("*", "3mf", None),
            target("p", "3mf", Some("Assembly")),
        ],
        vec![target("p", "png", Some("PREVIEW"))],
    ] {
        refused(c.tool("eval", request(PAIR, targets, true)));
        assert_eq!(c.server.session().rev(), 0);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    }
    // The same stem with distinct extensions is valid.
    let (d, err) = c.tool(
        "eval",
        request(
            PAIR,
            vec![
                target("p", "stl", Some("preview")),
                target("q", "step", Some("preview")),
            ],
            true,
        ),
    );
    assert!(!err, "{}", text(&d));
    assert_eq!(get(&d, &["rev"]).as_i64(), Some(1));
    assert_eq!(c.server.session().rev(), 1);
    let records = get(&d, &["exports"]).as_array().unwrap();
    assert_eq!(records.len(), 2);
    let (_, vol) = check_binary_stl(&verify_record(&records[0], &out, "preview.stl"));
    assert!((vol - 125.0).abs() < 1e-6);
    assert!(
        (check_step(&verify_record(&records[1], &out, "preview.step"), true) - 60.0).abs() < 1e-6
    );
    verify_preview(&d, &out);
    fs::remove_dir_all(out).unwrap();
}

#[test]
fn preview_fields_cannot_replace_part_diffs_but_the_names_remain_legal() {
    let root = scratch("preview-fields");
    let out = root.join("out");
    fs::create_dir(&out).unwrap();
    for name in ["preview_path", "preview_sha256", "preview_error"] {
        let mut c = Client::ready(BrepBackend::Faceted, Some(out.clone()));
        let code = format!("{name} = box(2,3,4)");
        refused(c.tool("eval", request(&code, vec![], true)));
        refused(cli(&root, "eval", &["--render"], &code));
        assert_eq!(c.server.session().rev(), 0);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        let (d, err) = c.eval(&code);
        assert!(!err, "{}", text(&d));
        get(&d, &[name, "bbox_mm"]);
        assert_eq!(c.server.session().rev(), 1);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cli_checks_all_implicit_and_explicit_names_before_any_export() {
    let root = scratch("cli-names");
    let out = root.join("out");
    fs::create_dir(&out).unwrap();
    for label in ["shared", "Shared", "con", "COM2"] {
        let code = format!("{PAIR}\nname(p,\"shared\")\nname(q,\"{label}\")");
        refused(cli(&root, "eval", &["--render"], &code));
        refused(cli(&root, "export", &["--format", "stl"], &code));
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    }
    refused(cli(
        &root,
        "export",
        &["--part", "q", "--format", "stl", "--name", "PRN"],
        PAIR,
    ));
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    let (v, err) = cli(&root, "export", &["--format", "stl"], PAIR);
    assert!(!err, "{}", text(&v));
    let records = get(&v, &["exports"]).as_array().unwrap();
    assert_eq!(records.len(), 2);
    for (record, name, vol) in [(&records[0], "p.stl", 125.0), (&records[1], "q.stl", 60.0)] {
        let (_, v) = check_binary_stl(&verify_record(record, &out, name));
        assert!((v - vol).abs() < 1e-6);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn real_late_failure_keeps_committed_diff_successful_files_and_error() {
    for via_cli in [true, false] {
        let root = scratch("late-output");
        let out = root.join("out");
        let occupied = out.join("q.step");
        fs::create_dir_all(&occupied).unwrap();
        fs::write(occupied.join("keep"), b"untouched").unwrap();
        let mut client = Client::ready(BrepBackend::Faceted, Some(out.clone()));
        let (diff, err) = if via_cli {
            cli(&root, "eval", &["--render"], PAIR)
        } else {
            let ret = client.tool(
                "eval",
                request(
                    PAIR,
                    vec![target("p", "step", None), target("q", "step", None)],
                    true,
                ),
            );
            assert_eq!(client.server.session().rev(), 1);
            assert!(client.server.session().part("q").is_some());
            ret
        };
        assert!(err, "{}", text(&diff));
        assert_eq!(get(&diff, &["rev"]).as_i64(), Some(1));
        assert_eq!(get(&diff, &["ok"]).as_bool(), Some(true));
        for p in ["p", "q"] {
            get(&diff, &[p, "bbox_mm"]);
        }
        let records = get(&diff, &["exports"]).as_array().unwrap();
        assert_eq!(records.len(), 2);
        assert!(
            (check_step(&verify_record(&records[0], &out, "p.step"), true) - 125.0).abs() < 1e-6
        );
        assert_eq!(get(&records[1], &["code"]).as_str(), Some("path_rejected"));
        assert_eq!(fs::read(occupied.join("keep")).unwrap(), b"untouched");
        verify_preview(&diff, &out);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 3);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn unsafe_components_and_device_names_are_rejected_on_portable_paths() {
    let out = scratch("devices");
    let mut c = Client::ready(BrepBackend::Faceted, Some(out.clone()));
    assert!(!c.eval(PAIR).1);
    for name in [
        "CoN", "PRN", "AUX", "nul", "com0", "COM1", "com9", "LPT0", "Lpt1", "lPt9",
    ] {
        refused(c.tool("export", target("p", "stl", Some(name))));
        assert_eq!(
            export::write_sandboxed(&out, name, "stl", b"x")
                .unwrap_err()
                .code,
            ErrorCode::PathRejected
        );
    }
    for extension in ["", "stl:ads", "stl.", "stl ", "stl\\evil", "../bad"] {
        assert_eq!(
            export::write_sandboxed(&out, "ok", extension, b"x")
                .unwrap_err()
                .code,
            ErrorCode::PathRejected
        );
    }
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    assert_eq!(c.server.session().rev(), 1);
    fs::remove_dir_all(out).unwrap();
}

#[test]
fn staging_never_removes_an_incumbent_pid_temp() {
    let out = scratch("pid-temp");
    let old = out.join(format!(".part.stl.{}.tmp", std::process::id()));
    fs::write(&old, b"incumbent").unwrap();
    let mut model = session(BrepBackend::Faceted);
    model.eval(PAIR, &EvalOptions::default()).unwrap();
    let r = export::export_to_with(
        &model,
        &out,
        "p",
        ExportFormat::Stl,
        Some("part"),
        &ExportOptions::default(),
    )
    .unwrap();
    check_binary_stl(&verify_record(&r.to_json(), &out, "part.stl"));
    assert_eq!(fs::read(&old).unwrap(), b"incumbent");
    assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
    fs::remove_dir_all(out).unwrap();
}

#[test]
fn parallel_publications_never_share_staging_or_return_a_partial_file() {
    let out = scratch("parallel");
    let mut model = session(BrepBackend::Faceted);
    model.eval(PAIR, &EvalOptions::default()).unwrap();
    let bytes =
        export::export_bytes_with(&model, "p", ExportFormat::Stl, &ExportOptions::default())
            .unwrap();
    let start = Barrier::new(8);
    let records = std::thread::scope(|scope| {
        let writers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    export::write_record(&out, "part", ExportFormat::Stl, &bytes)
                })
            })
            .collect();
        writers
            .into_iter()
            .map(|w| w.join().unwrap().unwrap())
            .collect::<Vec<_>>()
    });
    for r in records {
        assert_eq!(verify_record(&r.to_json(), &out, "part.stl"), bytes);
    }
    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    fs::remove_dir_all(out).unwrap();
}

#[test]
fn refused_requests_leave_owned_root_lazy_and_preserve_redo() {
    use agent_model::McpServer;
    let root = scratch("lazy-plan");
    let out = root.join("owned");
    let mut c = Client::ready(BrepBackend::Faceted, Some(out.clone()));
    let mut cfg = c.server.config().clone();
    cfg.create_out_root = true;
    cfg.deny.insert("export".into());
    c.server = McpServer::new(session(BrepBackend::Faceted), cfg.clone());
    c.rpc("initialize", json_obj(vec![]));
    let (code, kind) =
        c.tool_rpc_error("eval", request(PAIR, vec![target("p", "stl", None)], true));
    assert_eq!(
        (code, kind.as_str()),
        (agent_model::mcp::POLICY_DENIED, "policy_denied")
    );
    assert_eq!(c.server.session().rev(), 0);
    assert!(!out.exists());

    cfg.deny.clear();
    c.server = McpServer::new(session(BrepBackend::Faceted), cfg);
    c.rpc("initialize", json_obj(vec![]));
    assert!(!c.eval(PAIR).1);
    assert!(!c.tool("tx", json_obj(vec![("op", s("undo"))])).1);
    let before = c.tool("tx", json_obj(vec![("op", s("status"))]));
    refused(c.tool(
        "eval",
        request(PAIR, vec![target("p", "png", Some("PREVIEW"))], true),
    ));
    assert_eq!(c.tool("tx", json_obj(vec![("op", s("status"))])), before);
    assert!(!out.exists());
    assert!(!c.tool("tx", json_obj(vec![("op", s("redo"))])).1);
    assert_eq!(c.server.session().rev(), 3);
    let (r, error) = c.tool("export", target("q", "stl", None));
    assert!(!error, "{}", text(&r));
    let (_, vol) = check_binary_stl(&verify_record(&r, &out, "q.stl"));
    assert!((vol - 60.0).abs() < 1e-6);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn permission_failure_after_eval_preserves_preview_error_and_incumbents() {
    let root = scratch("publish-refused");
    let out = root.join("out");
    fs::create_dir(&out).unwrap();
    let names = ["p.step", "q.step", "preview.png"];
    for name in names {
        fs::write(out.join(name), b"keep").unwrap();
    }
    #[cfg(unix)]
    let permissions = {
        use std::os::unix::fs::PermissionsExt;
        let before = out.metadata().unwrap().permissions();
        fs::set_permissions(&out, fs::Permissions::from_mode(0o555)).unwrap();
        before
    };
    #[cfg(windows)]
    let locked = {
        use std::os::windows::fs::OpenOptionsExt;
        names.map(|name| {
            fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(out.join(name))
                .unwrap()
        })
    };
    let mut c = Client::ready(BrepBackend::Faceted, Some(out.clone()));
    let result = c.tool(
        "eval",
        request(
            PAIR,
            vec![target("p", "step", None), target("q", "step", None)],
            true,
        ),
    );
    let cli_result = cli(&root, "eval", &["--render"], PAIR);
    #[cfg(unix)]
    fs::set_permissions(&out, permissions).unwrap();
    #[cfg(windows)]
    drop(locked);
    for (diff, error) in [result, cli_result] {
        assert!(error, "{}", text(&diff));
        assert_eq!(get(&diff, &["rev"]).as_i64(), Some(1));
        assert_eq!(get(&diff, &["ok"]).as_bool(), Some(true));
        get(&diff, &["p", "bbox_mm"]);
        get(&diff, &["q", "bbox_mm"]);
        let records = get(&diff, &["exports"]).as_array().unwrap();
        assert_eq!(records.len(), 2);
        for err in records.iter().chain([get(&diff, &["preview_error"])]) {
            assert_eq!(get(err, &["code"]).as_str(), Some("export_error"));
            assert_eq!(get(err, &["rolled_back"]).as_bool(), Some(false));
        }
        assert!(diff.get("preview_path").is_none());
        assert!(diff.get("preview_sha256").is_none());
    }
    assert_eq!(c.server.session().rev(), 1);
    assert_eq!(fs::read_dir(&out).unwrap().count(), 3);
    for name in names {
        assert_eq!(fs::read(out.join(name)).unwrap(), b"keep");
    }
    let (r, error) = c.tool("export", target("p", "step", None));
    assert!(!error, "{}", text(&r));
    assert!((check_step(&verify_record(&r, &out, "p.step"), true) - 125.0).abs() < 1e-6);
    fs::remove_dir_all(root).unwrap();
}
