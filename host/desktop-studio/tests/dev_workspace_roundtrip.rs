//! Round-trip and fail-closed validation tests for
//! `desktop_studio::project_docs::dev_workspace`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use desktop_studio::DesktopStudioApp;
use desktop_studio::project_docs::dev_workspace::{
    DOC_KEY, FORMAT_TAG, FORMAT_VERSION, MAX_CRATES, MAX_PAYLOAD_BYTES, capture, dirty_digest,
    install, prepare, reset,
};
use desktop_studio::studio_shell::StudioId;

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)
            .unwrap_or_else(|e| panic!("failed to create temp dir {}: {e}", path.display()));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn create_synthetic_forge_root(root: &Path) {
    let crate_a = root.join("core").join("smoke-crate").join("src");
    let crate_b = root.join("domains").join("demo").join("alpha").join("src");
    fs::create_dir_all(&crate_a).expect("create crate_a src");
    fs::create_dir_all(&crate_b).expect("create crate_b src");
    fs::write(
        root.join("core").join("smoke-crate").join("Cargo.toml"),
        "[package]\nname = \"smoke-crate\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write crate_a Cargo.toml");
    fs::write(crate_a.join("lib.rs"), "pub fn smoke() -> u32 { 42 }\n").expect("write lib.rs");
    fs::write(
        root.join("domains")
            .join("demo")
            .join("alpha")
            .join("Cargo.toml"),
        "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write crate_b Cargo.toml");
    fs::write(crate_b.join("lib.rs"), "pub fn alpha() -> i32 { -1 }\n").expect("write alpha lib");
}

fn base_valid_payload() -> String {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let dev = &mut app.workspace.interactive.dev;
    dev.crates = vec!["core/smoke-crate".to_owned()];
    dev.selected_crate_idx = 0;
    dev.files = vec!["src/lib.rs".to_owned()];
    dev.selected_file_idx = 0;
    dev.edit_lines = vec!["pub fn smoke() -> u32 { 42 }".to_owned(), String::new()];
    dev.preview_lines = dev.edit_lines.clone();
    dev.cursor_line = 0;
    dev.cursor_col = 4;
    dev.search_query = "smoke".to_owned();
    dev.last_match_line = Some(0);
    dev.editing = true;
    dev.dirty = true;
    dev.last_command = "cargo check -p smoke-crate".to_owned();
    dev.last_exit_code = Some(0);
    dev.last_output_lines = vec!["Finished dev profile".to_owned()];
    dev.output_scroll = 0;
    capture(&app)
        .expect("capture base payload")
        .expect("non-default payload")
}

#[test]
fn default_app_captures_none_and_has_no_dirty_digest() {
    let app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(DOC_KEY, "dev_workspace");
    assert_eq!(capture(&app).expect("capture default"), None);
    assert_eq!(dirty_digest(&app).expect("digest default"), None);
}

#[test]
fn roundtrip_preserves_scanned_workspace_edit_buffer_special_chars_and_state() {
    let temp = TempDirGuard::new("dev-ws-roundtrip");
    let fake_forge = temp.path().join("synthetic_forge");
    create_synthetic_forge_root(&fake_forge);

    let mut src = DesktopStudioApp::new_cpu_preview();
    src.select_studio(StudioId::DevSelfHost);
    let dev = &mut src.workspace.interactive.dev;
    assert_eq!(
        dev.scan_workspace(&fake_forge).expect("scan synthetic"),
        2
    );
    dev.toggle_editing();
    dev.insert_char('/');
    dev.insert_char('/');
    dev.insert_char(' ');
    assert!(dev.dirty);

    // Inject special characters that exercise lossless escaping:
    // embedded newlines, carriage return, tabs, unicode (emoji + CJK + accented),
    // '=', quotes, backslashes.
    let special_line = "let msg = \"key=val\\t\\n\\r\\\"\t日本語 🚀 café=1\";\r\nnext";
    dev.edit_lines.push(special_line.to_owned());
    dev.preview_lines = dev.edit_lines.clone();
    dev.cursor_line = dev.edit_lines.len() - 1;
    // Place cursor at a valid multibyte UTF-8 boundary inside special_line.
    dev.cursor_col = special_line
        .find('日')
        .expect("unicode marker present");
    dev.search_query = "café=1".to_owned();
    dev.last_match_line = Some(dev.cursor_line);
    dev.show_output = true;
    dev.last_command = "broadsword run forge -- cargo test -p smoke-crate".to_owned();
    dev.last_exit_code = Some(101);
    dev.last_output_lines = vec![
        "compiling smoke-crate".to_owned(),
        "error[E0308]: mismatched types\t(expected=u32)".to_owned(),
    ];
    dev.output_scroll = 1;
    dev.save_error = Some("conflict: disk=changed\nline2".to_owned());

    let expected = src.workspace.interactive.dev.clone();
    let payload = capture(&src)
        .expect("capture edited dev workspace")
        .expect("edited state must emit payload");
    assert!(payload.contains(FORMAT_TAG));
    assert!(payload.contains(&format!("\"version\":{FORMAT_VERSION}")));

    // Confirm payload is deterministic and fits within StudioSessionData limits.
    let payload_again = capture(&src)
        .expect("second capture")
        .expect("payload again");
    assert_eq!(payload, payload_again);
    let mut session = src.capture_project().expect("capture project");
    session
        .set_studio_doc(DOC_KEY, payload.clone())
        .expect("session accepts dev_workspace payload");
    assert_eq!(session.studio_doc(DOC_KEY), Some(payload.as_str()));

    let prepared = prepare(&payload).expect("prepare captured payload");
    let p = prepared.state();
    assert_eq!(p.crates, expected.crates);
    assert_eq!(p.selected_crate_idx, expected.selected_crate_idx);
    assert_eq!(p.files, expected.files);
    assert_eq!(p.selected_file_idx, expected.selected_file_idx);
    assert_eq!(p.edit_lines, expected.edit_lines);
    assert_eq!(p.preview_lines, expected.preview_lines);
    assert_eq!(p.cursor_line, expected.cursor_line);
    assert_eq!(p.cursor_col, expected.cursor_col);
    assert_eq!(p.search_query, expected.search_query);
    assert_eq!(p.last_match_line, expected.last_match_line);
    assert_eq!(p.editing, expected.editing);
    assert_eq!(p.dirty, expected.dirty);
    assert_eq!(p.show_output, expected.show_output);
    assert_eq!(p.output_scroll, expected.output_scroll);
    assert_eq!(p.last_command, expected.last_command);
    assert_eq!(p.last_exit_code, expected.last_exit_code);
    assert_eq!(p.last_output_lines, expected.last_output_lines);
    assert_eq!(p.save_error, expected.save_error);

    let mut dst = DesktopStudioApp::new_cpu_preview();
    install(&mut dst, prepared);
    let got = &dst.workspace.interactive.dev;
    assert!(got.crates.iter().any(|c| c == "core/smoke-crate"));
    assert!(got.crates.iter().any(|c| c == "domains/demo/alpha"));
    assert!(got.dirty);
    assert!(got.edit_lines.first().is_some_and(|l| l.starts_with("// ")));
    assert_eq!(got.edit_lines, expected.edit_lines);
    assert_eq!(got.cursor_line, expected.cursor_line);
    assert_eq!(got.cursor_col, expected.cursor_col);
    assert_eq!(got.editing, expected.editing);
    assert_eq!(got.search_query, expected.search_query);
    assert_eq!(got.last_match_line, expected.last_match_line);
    assert_eq!(got.show_output, expected.show_output);
    assert_eq!(got.output_scroll, expected.output_scroll);
    assert_eq!(got.last_command, expected.last_command);
    assert_eq!(got.last_exit_code, expected.last_exit_code);
    assert_eq!(got.last_output_lines, expected.last_output_lines);
    assert_eq!(got.save_error, expected.save_error);

    // reset restores untouched default state.
    reset(&mut dst);
    assert_eq!(capture(&dst).expect("capture after reset"), None);
    assert_eq!(dirty_digest(&dst).expect("digest after reset"), None);
    assert!(dst.workspace.interactive.dev.crates.is_empty());
    assert!(dst.workspace.interactive.dev.edit_lines.is_empty());
    assert!(!dst.workspace.interactive.dev.dirty);
    assert!(!dst.workspace.interactive.dev.editing);
}

#[test]
fn prepare_fails_closed_without_mutating_existing_app() {
    let valid = base_valid_payload();

    // Existing app state must stay completely untouched on failed prepare calls.
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.dev.crates = vec!["core/keep-me".to_owned()];
    app.workspace.interactive.dev.dirty = true;
    app.workspace.interactive.dev.edit_lines = vec!["// keep".to_owned()];
    let before_digest = dirty_digest(&app).expect("before digest");

    // Empty, malformed, non-object, trailing garbage.
    for bad in [
        "",
        "   \n\t",
        "{not json",
        "[]",
        "null",
        "42",
        "\"dev_workspace\"",
        &format!("{valid} trailing"),
        &format!("{valid}{valid}"),
    ] {
        assert!(prepare(bad).is_err(), "expected rejection for {bad:?}");
    }

    // Truncated prefixes.
    for cut in [1, 10, valid.len() / 2, valid.len() - 1] {
        assert!(
            prepare(&valid[..cut]).is_err(),
            "expected truncated payload (len={cut}) to fail"
        );
    }

    // Oversized payload (> MAX_PAYLOAD_BYTES).
    let oversized = " ".repeat(MAX_PAYLOAD_BYTES + 1);
    let err = prepare(&oversized).expect_err("oversized payload must fail");
    assert!(err.contains("exceeds max size"), "unexpected err: {err}");

    // Unknown format, bad version, duplicate key, unknown key, missing key.
    let mutated: &[(&str, &str, &str)] = &[
        (
            "bad_format",
            "\"format\":\"broadsword.dev_workspace\"",
            "\"format\":\"broadsword.other\"",
        ),
        ("version_0", "\"version\":1", "\"version\":0"),
        ("version_2", "\"version\":1", "\"version\":2"),
        ("version_float", "\"version\":1", "\"version\":1.0"),
        ("version_str", "\"version\":1", "\"version\":\"1\""),
        (
            "duplicate_key",
            "\"dirty\":true,",
            "\"dirty\":true,\"dirty\":true,",
        ),
        (
            "unknown_key",
            "\"dirty\":true,",
            "\"dirty\":true,\"extra_field\":true,",
        ),
        (
            "missing_key",
            "\"dirty\":true,",
            "",
        ),
        (
            "oob_crate_idx",
            "\"selected_crate_idx\":0",
            "\"selected_crate_idx\":1",
        ),
        (
            "oob_file_idx",
            "\"selected_file_idx\":0",
            "\"selected_file_idx\":5",
        ),
        (
            "oob_cursor_line",
            "\"cursor_line\":0",
            "\"cursor_line\":9",
        ),
        (
            "oob_cursor_col",
            "\"cursor_col\":4",
            "\"cursor_col\":999",
        ),
        (
            "oob_last_match_line",
            "\"last_match_line\":0",
            "\"last_match_line\":2",
        ),
        (
            "oob_output_scroll",
            "\"output_scroll\":0",
            "\"output_scroll\":1",
        ),
        (
            "float_cursor",
            "\"cursor_col\":4",
            "\"cursor_col\":4.0",
        ),
        (
            "unsafe_crate_parent",
            "\"core/smoke-crate\"",
            "\"../escape\"",
        ),
        (
            "unsafe_crate_abs",
            "\"core/smoke-crate\"",
            "\"/etc/passwd\"",
        ),
        (
            "unsafe_file_parent",
            "\"src/lib.rs\"",
            "\"src/../../lib.rs\"",
        ),
        (
            "empty_crate_path",
            "\"core/smoke-crate\"",
            "\"\"",
        ),
        (
            "nul_file_path",
            "\"src/lib.rs\"",
            "\"src/lib\\u0000.rs\"",
        ),
        (
            "exit_code_overflow",
            "\"last_exit_code\":0",
            "\"last_exit_code\":9999999999",
        ),
    ];

    for &(label, needle, replacement) in mutated {
        assert!(
            valid.contains(needle),
            "{label}: needle `{needle}` not found in {valid}"
        );
        let bad = valid.replacen(needle, replacement, 1);
        assert!(prepare(&bad).is_err(), "expected case `{label}` to fail");
    }

    // Excessive crate count (> MAX_CRATES).
    let many_crates = vec!["\"core/a\""; MAX_CRATES + 1].join(",");
    let too_many = valid.replacen(
        "\"crates\":[\"core/smoke-crate\"]",
        &format!("\"crates\":[{many_crates}]"),
        1,
    );
    assert!(
        prepare(&too_many).is_err(),
        "excessive crate count must be rejected"
    );

    // Mid-UTF-8 cursor column must fail closed.
    let unicode_line = "let s = \"é\";";
    let mut u_app = DesktopStudioApp::new_cpu_preview();
    u_app.workspace.interactive.dev.edit_lines = vec![unicode_line.to_owned()];
    u_app.workspace.interactive.dev.cursor_line = 0;
    u_app.workspace.interactive.dev.cursor_col = 0;
    let u_payload = capture(&u_app).expect("capture unicode").expect("payload");
    let mid_utf8_col = unicode_line.find('é').expect("accented char") + 1;
    let bad_utf8_cursor = u_payload.replacen(
        "\"cursor_col\":0",
        &format!("\"cursor_col\":{mid_utf8_col}"),
        1,
    );
    assert!(
        prepare(&bad_utf8_cursor).is_err(),
        "mid-UTF-8 cursor_col must be rejected"
    );

    // Confirm existing app remained unchanged.
    assert_eq!(dirty_digest(&app).expect("after digest"), before_digest);
    assert_eq!(app.workspace.interactive.dev.crates, vec!["core/keep-me"]);
    assert_eq!(app.workspace.interactive.dev.edit_lines, vec!["// keep"]);
}

#[test]
fn dirty_digest_is_deterministic_and_tracks_state_changes() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(dirty_digest(&app).expect("default digest"), None);

    app.workspace.interactive.dev.crates = vec!["core/smoke-crate".to_owned()];
    let d1 = dirty_digest(&app)
        .expect("digest 1")
        .expect("non-default digest");
    let d2 = dirty_digest(&app)
        .expect("digest 2")
        .expect("non-default digest");
    assert_eq!(d1, d2);

    app.workspace.interactive.dev.dirty = true;
    let d3 = dirty_digest(&app)
        .expect("digest 3")
        .expect("dirty digest");
    assert_ne!(d1, d3);

    app.workspace.interactive.dev.edit_lines = vec!["// edited".to_owned()];
    let d4 = dirty_digest(&app)
        .expect("digest 4")
        .expect("edit digest");
    assert_ne!(d3, d4);

    app.workspace.interactive.dev.cursor_col = 3;
    let d5 = dirty_digest(&app)
        .expect("digest 5")
        .expect("cursor digest");
    assert_ne!(d4, d5);

    reset(&mut app);
    assert_eq!(dirty_digest(&app).expect("reset digest"), None);
}
