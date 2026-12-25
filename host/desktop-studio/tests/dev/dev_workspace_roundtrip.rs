//! Round-trip and fail-closed validation tests for
//! `desktop_studio::project_docs::dev_workspace`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use desktop_studio::DesktopStudioApp;
use desktop_studio::project_docs::dev_workspace::{
    DOC_KEY, FORMAT_TAG, FORMAT_VERSION, MAX_CRATES, MAX_DRAFTS, MAX_PAYLOAD_BYTES, capture,
    dirty_digest, install, prepare, reset,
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
    let temp = TempDirGuard::new("dev-ws-base");
    let fake_forge = temp.path().join("synthetic_forge");
    create_synthetic_forge_root(&fake_forge);

    let mut app = DesktopStudioApp::new_cpu_preview();
    let dev = &mut app.workspace.interactive.dev;
    assert_eq!(dev.scan_workspace(&fake_forge).expect("scan base"), 2);
    // Use real line editing state so `endings` matches `edit_lines` (2 lines, 1 ending).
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

fn create_multi_file_forge_root(root: &Path, files: &[(&str, &[u8])]) {
    let crate_dir = root.join("core").join("multi-crate");
    fs::create_dir_all(crate_dir.join("src")).expect("create multi-crate src");
    fs::write(
        crate_dir.join("Cargo.toml"),
        "[package]\nname = \"multi-crate\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write multi-crate Cargo.toml");
    for &(rel, bytes) in files {
        let full = crate_dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create file parent");
        }
        fs::write(&full, bytes).expect("write fixture file");
    }
}

fn minimal_payload_with_overrides(
    edit_lines: &str,
    endings: &str,
    loaded: &str,
    drafts: &str,
) -> String {
    format!(
        "{{\"crates\":[],\"cursor_col\":0,\"cursor_line\":0,\"dirty\":false,\"drafts\":{drafts},\"edit_lines\":{edit_lines},\"editing\":false,\"endings\":{endings},\"files\":[],\"format\":\"{FORMAT_TAG}\",\"last_command\":\"\",\"last_exit_code\":null,\"last_match_line\":null,\"last_output_lines\":[],\"loaded\":{loaded},\"output_scroll\":0,\"preview_lines\":[],\"save_error\":null,\"search_query\":\"\",\"selected_crate_idx\":0,\"selected_file_idx\":0,\"show_output\":false,\"version\":{FORMAT_VERSION}}}"
    )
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
    // Insert a newline via DevWorkspaceState so `endings` stays consistent.
    let special_line = "let msg = \"key=val\\t\\n\\r\\\"\t日本語 🚀 café=1\";\r\nnext";
    dev.move_cursor(dev.edit_lines.len() as isize);
    dev.cursor_end();
    dev.insert_newline();
    let last_idx = dev.edit_lines.len() - 1;
    dev.edit_lines[last_idx] = special_line.to_owned();
    dev.preview_lines = dev.edit_lines.clone();
    dev.cursor_line = last_idx;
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
            "\"selected_crate_idx\":2",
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
            "\"last_match_line\":9",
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
        "\"crates\":[\"core/smoke-crate\",\"domains/demo/alpha\"]",
        &format!("\"crates\":[{many_crates}]"),
        1,
    );
    assert_ne!(too_many, valid, "crates needle must match base payload");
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

fn file_idx(app: &DesktopStudioApp, rel: &str) -> usize {
    app.workspace
        .interactive
        .dev
        .files
        .iter()
        .position(|f| f == rel)
        .unwrap_or_else(|| {
            panic!(
                "file '{rel}' not found in {:?}",
                app.workspace.interactive.dev.files
            )
        })
}

#[test]
fn restored_buffer_is_editable_and_saves_expected_bytes_to_disk() {
    let temp = TempDirGuard::new("dev-ws-save");
    let fake_forge = temp.path().join("synthetic_forge");
    let original = b"pub fn smoke() -> u32 { 42 }\n";
    create_multi_file_forge_root(&fake_forge, &[("src/lib.rs", original)]);
    let file_path = fake_forge.join("core").join("multi-crate").join("src").join("lib.rs");

    let mut src = DesktopStudioApp::new_cpu_preview();
    src.select_studio(StudioId::DevSelfHost);
    assert_eq!(
        src.workspace
            .interactive
            .dev
            .scan_workspace(&fake_forge)
            .expect("scan"),
        1
    );
    let lib_idx = file_idx(&src, "src/lib.rs");
    let dev = &mut src.workspace.interactive.dev;
    dev.select_file(lib_idx, &fake_forge);
    assert!(dev.can_edit());
    dev.cursor_home();
    dev.insert_char('/');
    dev.insert_char('/');
    dev.insert_char(' ');
    assert!(dev.dirty);

    let payload = capture(&src).expect("capture").expect("non-default payload");
    let prepared = prepare(&payload).expect("prepare");
    let mut dst = DesktopStudioApp::new_cpu_preview();
    install(&mut dst, prepared);

    let got = &mut dst.workspace.interactive.dev;
    assert!(got.can_edit(), "restored buffer must keep loaded state for can_edit()");
    assert!(got.dirty);
    got.insert_char('!');
    let saved_path = got
        .save_current_file(&fake_forge)
        .expect("save_current_file must succeed after restore");
    assert_eq!(saved_path, file_path);
    assert!(!got.dirty);
    assert_eq!(got.save_error, None);

    let on_disk = fs::read(&file_path).expect("read saved file");
    assert_eq!(on_disk, b"// !pub fn smoke() -> u32 { 42 }\n");
}

#[test]
fn crlf_and_mixed_line_endings_roundtrip_and_save_losslessly() {
    let temp = TempDirGuard::new("dev-ws-crlf");
    let fake_forge = temp.path().join("synthetic_forge");
    let crlf_bytes = b"pub fn first() -> u32 { 1 }\r\npub fn second() -> u32 { 2 }\r\n";
    let mixed_bytes = b"alpha\r\nbeta\ngamma\r\ndelta";
    create_multi_file_forge_root(
        &fake_forge,
        &[("src/crlf.rs", crlf_bytes), ("src/mixed.rs", mixed_bytes)],
    );
    let crlf_path = fake_forge.join("core").join("multi-crate").join("src").join("crlf.rs");
    let mixed_path = fake_forge.join("core").join("multi-crate").join("src").join("mixed.rs");

    // 1. Pure CRLF file with trailing CRLF.
    let mut src = DesktopStudioApp::new_cpu_preview();
    assert_eq!(
        src.workspace.interactive.dev.scan_workspace(&fake_forge).expect("scan"),
        1
    );
    let crlf_idx = file_idx(&src, "src/crlf.rs");
    src.workspace.interactive.dev.select_file(crlf_idx, &fake_forge);
    src.workspace.interactive.dev.cursor_home();
    src.workspace.interactive.dev.insert_char('/');
    src.workspace.interactive.dev.insert_char('/');

    let payload = capture(&src).expect("capture crlf").expect("payload");
    let mut dst = DesktopStudioApp::new_cpu_preview();
    install(&mut dst, prepare(&payload).expect("prepare crlf"));
    assert!(dst.workspace.interactive.dev.can_edit());
    dst.workspace.interactive.dev.insert_char(' ');
    dst.workspace
        .interactive
        .dev
        .save_current_file(&fake_forge)
        .expect("save crlf file");
    let saved_crlf = fs::read(&crlf_path).expect("read saved crlf");
    assert_eq!(
        saved_crlf,
        b"// pub fn first() -> u32 { 1 }\r\npub fn second() -> u32 { 2 }\r\n"
    );

    // 2. Mixed CRLF/LF file without trailing newline.
    let mut src_mixed = DesktopStudioApp::new_cpu_preview();
    assert_eq!(
        src_mixed
            .workspace
            .interactive
            .dev
            .scan_workspace(&fake_forge)
            .expect("scan mixed"),
        1
    );
    let mixed_idx = file_idx(&src_mixed, "src/mixed.rs");
    src_mixed
        .workspace
        .interactive
        .dev
        .select_file(mixed_idx, &fake_forge);
    src_mixed.workspace.interactive.dev.move_cursor(1);
    src_mixed.workspace.interactive.dev.cursor_end();
    src_mixed.workspace.interactive.dev.insert_char('!');

    let mixed_payload = capture(&src_mixed).expect("capture mixed").expect("payload");
    let mut dst_mixed = DesktopStudioApp::new_cpu_preview();
    install(&mut dst_mixed, prepare(&mixed_payload).expect("prepare mixed"));
    assert!(dst_mixed.workspace.interactive.dev.can_edit());
    dst_mixed
        .workspace
        .interactive
        .dev
        .save_current_file(&fake_forge)
        .expect("save mixed file");
    let saved_mixed = fs::read(&mixed_path).expect("read saved mixed");
    assert_eq!(saved_mixed, b"alpha\r\nbeta!\ngamma\r\ndelta");
}

#[test]
fn two_file_draft_roundtrip_tracks_digest_sorts_deterministically_and_saves() {
    let temp = TempDirGuard::new("dev-ws-drafts");
    let fake_forge = temp.path().join("synthetic_forge");
    let a_orig = b"fn a() -> u32 { 1 }\r\nfn a2() -> u32 { 2 }\r\n";
    let b_orig = b"fn b() -> u32 { 10 }\n";
    let z_orig = b"fn z() -> u32 { 99 }\n";
    create_multi_file_forge_root(
        &fake_forge,
        &[("src/a.rs", a_orig), ("src/b.rs", b_orig), ("src/z.rs", z_orig)],
    );
    let a_path = fake_forge.join("core").join("multi-crate").join("src").join("a.rs");
    let b_path = fake_forge.join("core").join("multi-crate").join("src").join("b.rs");
    let z_path = fake_forge.join("core").join("multi-crate").join("src").join("z.rs");

    let mut src = DesktopStudioApp::new_cpu_preview();
    assert_eq!(
        src.workspace
            .interactive
            .dev
            .scan_workspace(&fake_forge)
            .expect("scan"),
        1
    );
    let a_idx = file_idx(&src, "src/a.rs");
    let b_idx = file_idx(&src, "src/b.rs");
    let z_idx = file_idx(&src, "src/z.rs");

    // Baseline digest with clean file z.rs selected and no drafts.
    src.workspace.interactive.dev.select_file(z_idx, &fake_forge);
    let digest_no_drafts = dirty_digest(&src).expect("digest clean").expect("non-default");

    // Edit z.rs first, then switch to a.rs (stashing z.rs in drafts).
    src.workspace.interactive.dev.cursor_home();
    src.workspace.interactive.dev.insert_char('/');
    src.workspace.interactive.dev.insert_char('/');
    src.workspace.interactive.dev.insert_char('Z');
    src.workspace.interactive.dev.select_file(a_idx, &fake_forge);
    let digest_one_draft = dirty_digest(&src)
        .expect("digest with z draft")
        .expect("non-default");
    assert_ne!(digest_no_drafts, digest_one_draft);

    // Edit a.rs (CRLF file), then switch to b.rs (stashing a.rs in drafts too).
    src.workspace.interactive.dev.cursor_home();
    src.workspace.interactive.dev.insert_char('/');
    src.workspace.interactive.dev.insert_char('/');
    src.workspace.interactive.dev.insert_char('A');
    src.workspace.interactive.dev.select_file(b_idx, &fake_forge);
    assert!(
        !src.workspace.interactive.dev.dirty,
        "b.rs itself is clean while drafts are stashed"
    );

    let digest_two_drafts = dirty_digest(&src)
        .expect("digest with two drafts")
        .expect("non-default");
    assert_ne!(digest_one_draft, digest_two_drafts);

    // Payload is deterministic and sorts drafts by UTF-8 path (a.rs before z.rs)
    // even though z.rs was stashed first.
    let payload1 = capture(&src).expect("capture drafts 1").expect("payload");
    let payload2 = capture(&src).expect("capture drafts 2").expect("payload");
    assert_eq!(payload1, payload2);
    // Windows separators are escaped in the payload.
    let field = |path: &Path| {
        let path = foundation::json::escape_json_string(path.to_str().expect("UTF-8 path"));
        format!("\"path\":\"{path}\"")
    };
    let pos_a = payload1.find(&field(&a_path)).expect("a.rs draft present");
    let pos_z = payload1.find(&field(&z_path)).expect("z.rs draft present");
    assert!(pos_a < pos_z, "drafts must be sorted deterministically by path");

    // Round-trip into a fresh app.
    let mut dst = DesktopStudioApp::new_cpu_preview();
    install(&mut dst, prepare(&payload1).expect("prepare drafts"));
    assert_eq!(
        dirty_digest(&dst).expect("dst digest"),
        Some(digest_two_drafts)
    );

    // File B is still open, editable, and untouched on disk.
    let got = &mut dst.workspace.interactive.dev;
    assert!(got.can_edit());
    assert!(!got.dirty);
    assert_eq!(fs::read(&b_path).expect("read b"), b_orig);

    // Switching back to file A restores its stashed edits and CRLF endings.
    got.select_file(a_idx, &fake_forge);
    assert!(got.can_edit());
    assert!(got.dirty);
    got.save_current_file(&fake_forge)
        .expect("save restored draft a.rs");
    assert!(!got.dirty);
    assert_eq!(
        fs::read(&a_path).expect("read saved a"),
        b"//Afn a() -> u32 { 1 }\r\nfn a2() -> u32 { 2 }\r\n"
    );

    // Digest updates once draft A is saved (only draft Z remains).
    let digest_after_save_a = dirty_digest(&dst)
        .expect("digest after save a")
        .expect("non-default");
    assert_ne!(digest_two_drafts, digest_after_save_a);
}

#[test]
fn non_default_detection_includes_endings_loaded_and_drafts() {
    // Only `loaded` is non-default.
    let loaded_only = minimal_payload_with_overrides(
        "[]",
        "[]",
        "{\"original\":\"hi\",\"path\":\"/tmp/example/src/lib.rs\"}",
        "[]",
    );
    let mut app_loaded = DesktopStudioApp::new_cpu_preview();
    install(&mut app_loaded, prepare(&loaded_only).expect("prepare loaded-only"));
    assert!(capture(&app_loaded).expect("capture").is_some());
    assert!(dirty_digest(&app_loaded).expect("digest").is_some());

    // Only `drafts` is non-default.
    let drafts_only = minimal_payload_with_overrides(
        "[]",
        "[]",
        "null",
        "[{\"col\":0,\"endings\":[\"\\r\\n\"],\"line\":0,\"lines\":[\"a\",\"b\"],\"original\":\"a\\r\\nb\",\"path\":\"/tmp/example/src/a.rs\"}]",
    );
    let mut app_drafts = DesktopStudioApp::new_cpu_preview();
    install(&mut app_drafts, prepare(&drafts_only).expect("prepare drafts-only"));
    assert!(capture(&app_drafts).expect("capture").is_some());
    assert!(dirty_digest(&app_drafts).expect("digest").is_some());

    // Distinct `endings` with identical `edit_lines` produce distinct digests.
    let lf = minimal_payload_with_overrides("[\"a\",\"b\"]", "[\"\\n\"]", "null", "[]");
    let crlf = minimal_payload_with_overrides("[\"a\",\"b\"]", "[\"\\r\\n\"]", "null", "[]");
    let mut app_lf = DesktopStudioApp::new_cpu_preview();
    let mut app_crlf = DesktopStudioApp::new_cpu_preview();
    install(&mut app_lf, prepare(&lf).expect("prepare lf"));
    install(&mut app_crlf, prepare(&crlf).expect("prepare crlf"));
    let d_lf = dirty_digest(&app_lf).expect("lf digest").expect("some");
    let d_crlf = dirty_digest(&app_crlf).expect("crlf digest").expect("some");
    assert_ne!(d_lf, d_crlf);
}

#[test]
fn corrupt_endings_loaded_and_drafts_fail_closed_without_mutating_app() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.dev.crates = vec!["core/keep-me".to_owned()];
    app.workspace.interactive.dev.dirty = true;
    app.workspace.interactive.dev.edit_lines = vec!["// keep".to_owned()];
    let before_digest = dirty_digest(&app).expect("before digest");

    // Root endings invariant violations and invalid ending strings.
    let bad_payloads: Vec<(&str, String)> = vec![
        (
            "root_too_few_endings",
            minimal_payload_with_overrides("[\"a\",\"b\"]", "[]", "null", "[]"),
        ),
        (
            "root_too_many_endings",
            minimal_payload_with_overrides("[\"a\",\"b\"]", "[\"\\n\",\"\\n\"]", "null", "[]"),
        ),
        (
            "root_endings_with_empty_lines",
            minimal_payload_with_overrides("[]", "[\"\\n\"]", "null", "[]"),
        ),
        (
            "root_invalid_cr_ending",
            minimal_payload_with_overrides("[\"a\",\"b\"]", "[\"\\r\"]", "null", "[]"),
        ),
        (
            "root_invalid_empty_ending",
            minimal_payload_with_overrides("[\"a\",\"b\"]", "[\"\"]", "null", "[]"),
        ),
        (
            "root_invalid_double_ending",
            minimal_payload_with_overrides("[\"a\",\"b\"]", "[\"\\r\\n\\n\"]", "null", "[]"),
        ),
        // Invalid `loaded` paths and schema.
        (
            "loaded_empty_path",
            minimal_payload_with_overrides("[]", "[]", "{\"original\":\"\",\"path\":\"\"}", "[]"),
        ),
        (
            "loaded_parent_traversal",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "{\"original\":\"\",\"path\":\"/tmp/../etc/passwd\"}",
                "[]",
            ),
        ),
        (
            "loaded_backslash_parent",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "{\"original\":\"\",\"path\":\"a\\\\..\\\\b.rs\"}",
                "[]",
            ),
        ),
        (
            "loaded_trailing_slash",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "{\"original\":\"\",\"path\":\"/tmp/dir/\"}",
                "[]",
            ),
        ),
        (
            "loaded_nul_byte",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "{\"original\":\"\",\"path\":\"/tmp/a\\u0000.rs\"}",
                "[]",
            ),
        ),
        (
            "loaded_root_dir",
            minimal_payload_with_overrides("[]", "[]", "{\"original\":\"\",\"path\":\"/\"}", "[]"),
        ),
        (
            "loaded_extra_key",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "{\"extra\":1,\"original\":\"\",\"path\":\"/tmp/a.rs\"}",
                "[]",
            ),
        ),
        (
            "loaded_missing_key",
            minimal_payload_with_overrides("[]", "[]", "{\"path\":\"/tmp/a.rs\"}", "[]"),
        ),
        // Invalid `drafts` paths, duplicates, endings, cursors, and schema.
        (
            "draft_parent_traversal",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[],\"line\":0,\"lines\":[\"x\"],\"original\":\"x\",\"path\":\"../escape.rs\"}]",
            ),
        ),
        (
            "draft_backslash_parent",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[],\"line\":0,\"lines\":[\"x\"],\"original\":\"x\",\"path\":\"src\\\\..\\\\escape.rs\"}]",
            ),
        ),
        (
            "draft_empty_path",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[],\"line\":0,\"lines\":[\"x\"],\"original\":\"x\",\"path\":\"\"}]",
            ),
        ),
        (
            "draft_trailing_slash",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[],\"line\":0,\"lines\":[\"x\"],\"original\":\"x\",\"path\":\"/tmp/dir/\"}]",
            ),
        ),
        (
            "draft_nul_byte",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[],\"line\":0,\"lines\":[\"x\"],\"original\":\"x\",\"path\":\"src/a\\u0000.rs\"}]",
            ),
        ),
        (
            "draft_duplicate_exact_path",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[],\"line\":0,\"lines\":[\"x\"],\"original\":\"x\",\"path\":\"/tmp/a.rs\"},{\"col\":0,\"endings\":[],\"line\":0,\"lines\":[\"y\"],\"original\":\"y\",\"path\":\"/tmp/a.rs\"}]",
            ),
        ),
        (
            "draft_duplicate_normalized_path",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[],\"line\":0,\"lines\":[\"x\"],\"original\":\"x\",\"path\":\"/tmp/./a.rs\"},{\"col\":0,\"endings\":[],\"line\":0,\"lines\":[\"y\"],\"original\":\"y\",\"path\":\"/tmp/a.rs\"}]",
            ),
        ),
        (
            "draft_endings_mismatch_too_few",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[],\"line\":0,\"lines\":[\"a\",\"b\"],\"original\":\"a\\nb\",\"path\":\"/tmp/a.rs\"}]",
            ),
        ),
        (
            "draft_endings_mismatch_non_empty_for_empty_lines",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[\"\\n\"],\"line\":0,\"lines\":[],\"original\":\"\",\"path\":\"/tmp/a.rs\"}]",
            ),
        ),
        (
            "draft_invalid_ending",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[\"\\r\"],\"line\":0,\"lines\":[\"a\",\"b\"],\"original\":\"a\\rb\",\"path\":\"/tmp/a.rs\"}]",
            ),
        ),
        (
            "draft_cursor_line_oob",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[],\"line\":1,\"lines\":[\"a\"],\"original\":\"a\",\"path\":\"/tmp/a.rs\"}]",
            ),
        ),
        (
            "draft_cursor_nonzero_when_empty",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":1,\"endings\":[],\"line\":0,\"lines\":[],\"original\":\"\",\"path\":\"/tmp/a.rs\"}]",
            ),
        ),
        (
            "draft_mid_utf8_cursor",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":1,\"endings\":[],\"line\":0,\"lines\":[\"é\"],\"original\":\"é\",\"path\":\"/tmp/a.rs\"}]",
            ),
        ),
        (
            "draft_missing_key",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[],\"line\":0,\"lines\":[\"a\"],\"path\":\"/tmp/a.rs\"}]",
            ),
        ),
        (
            "draft_extra_key",
            minimal_payload_with_overrides(
                "[]",
                "[]",
                "null",
                "[{\"col\":0,\"endings\":[],\"extra\":true,\"line\":0,\"lines\":[\"a\"],\"original\":\"a\",\"path\":\"/tmp/a.rs\"}]",
            ),
        ),
    ];

    for (label, bad) in bad_payloads {
        assert!(prepare(&bad).is_err(), "expected case `{label}` to fail closed");
    }

    // Excessive draft count (> MAX_DRAFTS).
    let too_many_drafts_items: Vec<String> = (0..=MAX_DRAFTS)
        .map(|i| {
            format!(
                "{{\"col\":0,\"endings\":[],\"line\":0,\"lines\":[\"x\"],\"original\":\"x\",\"path\":\"/tmp/d{i}.rs\"}}"
            )
        })
        .collect();
    let too_many_drafts = minimal_payload_with_overrides(
        "[]",
        "[]",
        "null",
        &format!("[{}]", too_many_drafts_items.join(",")),
    );
    assert!(
        prepare(&too_many_drafts).is_err(),
        "excessive draft count must be rejected"
    );

    // Existing app state must remain completely unchanged.
    assert_eq!(dirty_digest(&app).expect("after digest"), before_digest);
    assert_eq!(app.workspace.interactive.dev.crates, vec!["core/keep-me"]);
    assert_eq!(app.workspace.interactive.dev.edit_lines, vec!["// keep"]);
    assert!(app.workspace.interactive.dev.dirty);
}
