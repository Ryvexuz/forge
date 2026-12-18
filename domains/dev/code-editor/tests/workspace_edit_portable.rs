//! Platform-neutral `WorkspaceEdit` tests (no child process, no symlinks), so Windows CI
//! exercises URI-to-path confinement as well as Unix.
//!
//! On Windows `fs::canonicalize` returns `\\?\C:\...` roots while `file:///C:/...` URIs decode to
//! `C:/...`; these tests build URIs exactly as LSP servers emit them (plain and percent-encoded,
//! upper- and lower-case drive letters) and require that they parse and apply.

use code_editor::{
    EditorError, JsonValue, LspPosition, LspRange, LspSession, PositionEncoding,
    WorkspaceEditLimits, apply_workspace_edit_to_disk, parse_workspace_edit, sha256_hex,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const FILE_A: &str = "// 🦀 café\nfn old_name() {}\nfn main() { old_name(); }\n";
const FILE_B: &str = "use crate::old_name;\r\n// naïve 🦀\r\nfn b() { old_name() }\r\n";
const FILE_A_NEW: &str = "// 🦀 café\nfn new_nom_é() {}\nfn main() { new_nom_é(); }\n";
const FILE_B_NEW: &str = "use crate::new_nom_é;\r\n// naïve 🦀\r\nfn b() { new_nom_é() }\r\n";

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// `base/{ws/{a.rs,src/b.rs}, outside.rs}`, removed on drop. `root_given` is the uncanonicalized
/// path handed to `parse_workspace_edit`; `root_canon` its canonical form.
struct Tree {
    base: PathBuf,
    root_given: PathBuf,
    root_canon: PathBuf,
}

impl Tree {
    fn new(tag: &str) -> Self {
        let n = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!(
            "forge-wsedit-portable-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("ws").join("src")).unwrap();
        let root_given = base.join("ws");
        fs::write(root_given.join("a.rs"), FILE_A).unwrap();
        fs::write(root_given.join("src").join("b.rs"), FILE_B).unwrap();
        fs::write(base.join("outside.rs"), "fn old_name() {}\n").unwrap();
        let root_canon = fs::canonicalize(&root_given).unwrap();
        Self {
            base,
            root_given,
            root_canon,
        }
    }

    fn a(&self) -> PathBuf {
        self.root_canon.join("a.rs")
    }

    fn b(&self) -> PathBuf {
        self.root_canon.join("src").join("b.rs")
    }

    fn listing(&self) -> Vec<String> {
        fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                out.push(path.strip_prefix(base).unwrap().display().to_string());
                if fs::symlink_metadata(&path).unwrap().is_dir() {
                    walk(&path, base, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.base, &self.base, &mut out);
        out.sort();
        out
    }

    fn assert_untouched(&self, listing: &[String]) {
        assert_eq!(fs::read(self.a()).unwrap(), FILE_A.as_bytes());
        assert_eq!(fs::read(self.b()).unwrap(), FILE_B.as_bytes());
        assert_eq!(
            fs::read(self.base.join("outside.rs")).unwrap(),
            b"fn old_name() {}\n"
        );
        assert_eq!(self.listing(), listing, "leftover or unexpected entries");
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[derive(Clone, Copy)]
enum UriStyle {
    /// `file:///C:/dir/a.rs` (Unix: `file:///dir/a.rs`).
    Plain,
    /// `file:///c%3A/dir/a.rs`, as VS Code-style clients and many servers emit it.
    LowerEncodedDrive,
}

/// Builds a `file://` URI the way LSP peers write it: no `\\?\` verbatim prefix, forward slashes,
/// non-ASCII and reserved bytes percent-encoded.
fn file_uri(path: &Path, style: UriStyle) -> String {
    let raw = path.to_str().expect("test paths are UTF-8");
    let plain = raw.strip_prefix(r"\\?\").unwrap_or(raw).replace('\\', "/");
    let mut out = String::from("file://");
    let bytes = plain.as_bytes();
    let mut rest = plain.as_str();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = bytes[0] as char;
        out.push('/');
        match style {
            UriStyle::Plain => {
                out.push(drive.to_ascii_uppercase());
                out.push(':');
            }
            UriStyle::LowerEncodedDrive => {
                out.push(drive.to_ascii_lowercase());
                out.push_str("%3A");
            }
        }
        rest = &plain[2..];
    }
    for b in rest.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn obj(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<BTreeMap<_, _>>(),
    )
}

fn s(v: &str) -> JsonValue {
    JsonValue::String(v.to_string())
}

/// Every `old_name` in `text` replaced by `new_nom_é`, ranges in `enc` code units.
fn rename_edits(text: &str, enc: PositionEncoding) -> JsonValue {
    let col = |line: &str, byte: usize| -> u32 {
        match enc {
            PositionEncoding::Utf8 => byte as u32,
            PositionEncoding::Utf16 => line[..byte].encode_utf16().count() as u32,
        }
    };
    let mut edits = Vec::new();
    for (ln, line) in text.split('\n').enumerate() {
        for (byte, _) in line.match_indices("old_name") {
            let r = LspRange {
                start: LspPosition {
                    line: ln as u32,
                    character: col(line, byte),
                },
                end: LspPosition {
                    line: ln as u32,
                    character: col(line, byte + "old_name".len()),
                },
            };
            edits.push(obj(vec![
                (
                    "range",
                    obj(vec![("start", r.start.to_json()), ("end", r.end.to_json())]),
                ),
                ("newText", s("new_nom_é")),
            ]));
        }
    }
    assert!(!edits.is_empty());
    JsonValue::Array(edits)
}

fn session(enc: PositionEncoding) -> LspSession {
    let mut session = LspSession::new();
    let (id, _) = session.begin_initialize(None);
    session
        .handle_message(&obj(vec![
            ("jsonrpc", s("2.0")),
            ("id", JsonValue::Integer(id)),
            (
                "result",
                obj(vec![(
                    "capabilities",
                    obj(vec![("positionEncoding", s(enc.as_wire()))]),
                )]),
            ),
        ]))
        .unwrap();
    assert_eq!(session.encoding(), enc);
    session
}

fn assert_renamed(tree: &Tree) {
    assert_eq!(fs::read(tree.a()).unwrap(), FILE_A_NEW.as_bytes());
    assert_eq!(fs::read(tree.b()).unwrap(), FILE_B_NEW.as_bytes());
    assert_eq!(
        fs::read(tree.base.join("outside.rs")).unwrap(),
        b"fn old_name() {}\n"
    );
}

#[test]
fn drive_letter_uris_against_canonical_root_apply_for_every_style_and_root_form() {
    for style in [UriStyle::Plain, UriStyle::LowerEncodedDrive] {
        let tree = Tree::new("styles");
        let listing = tree.listing();
        let enc = PositionEncoding::Utf16;
        let edit = obj(vec![
            // A nullable serializer's `"documentChanges": null` must fall back to `changes`.
            ("documentChanges", JsonValue::Null),
            (
                "changes",
                obj(vec![
                    (
                        file_uri(&tree.a(), style).as_str(),
                        rename_edits(FILE_A, enc),
                    ),
                    (
                        file_uri(&tree.b(), style).as_str(),
                        rename_edits(FILE_B, enc),
                    ),
                ]),
            ),
        ]);
        let limits = WorkspaceEditLimits::default();
        // Both the as-given root and its canonical (`\\?\` on Windows) form must work.
        for root in [&tree.root_given, &tree.root_canon] {
            let parsed = parse_workspace_edit(&edit, root, &limits)
                .unwrap_or_else(|e| panic!("rejected valid URIs under root {root:?}: {e:?}"));
            assert_eq!(parsed.files.len(), 2);
            assert_eq!(parsed.files[0].path, tree.a());
            assert_eq!(parsed.files[1].path, tree.b());
        }
        let parsed = parse_workspace_edit(&edit, &tree.root_given, &limits).unwrap();
        let report = apply_workspace_edit_to_disk(&parsed, &session(enc), &limits).unwrap();
        assert_eq!(report.total_edits, 4);
        assert_eq!(
            report.files[0].sha256_after,
            sha256_hex(FILE_A_NEW.as_bytes())
        );
        assert_eq!(
            report.files[1].sha256_after,
            sha256_hex(FILE_B_NEW.as_bytes())
        );
        assert_renamed(&tree);
        assert_eq!(tree.listing(), listing, "temp files left behind");
    }
}

#[test]
fn versioned_document_changes_with_drive_letter_uris_apply_and_reject_stale() {
    let tree = Tree::new("versioned");
    let listing = tree.listing();
    let enc = PositionEncoding::Utf8;
    let uri_a = file_uri(&tree.a(), UriStyle::LowerEncodedDrive);
    let uri_b = file_uri(&tree.b(), UriStyle::Plain);
    let edit = |ver_b: i64| {
        obj(vec![(
            "documentChanges",
            JsonValue::Array(vec![
                obj(vec![
                    (
                        "textDocument",
                        obj(vec![("uri", s(&uri_a)), ("version", JsonValue::Integer(3))]),
                    ),
                    ("edits", rename_edits(FILE_A, enc)),
                ]),
                obj(vec![
                    (
                        "textDocument",
                        obj(vec![
                            ("uri", s(&uri_b)),
                            ("version", JsonValue::Integer(ver_b)),
                        ]),
                    ),
                    ("edits", rename_edits(FILE_B, enc)),
                ]),
            ]),
        )])
    };
    let mut session = session(enc);
    session.did_open(&uri_a, "rust", 3, FILE_A).unwrap();
    session.did_open(&uri_b, "rust", 7, FILE_B).unwrap();
    let limits = WorkspaceEditLimits::default();

    let stale = parse_workspace_edit(&edit(6), &tree.root_given, &limits).unwrap();
    let err = apply_workspace_edit_to_disk(&stale, &session, &limits).unwrap_err();
    assert!(
        matches!(&err, EditorError::ProtocolError(m) if m.contains("stale")),
        "{err:?}"
    );
    tree.assert_untouched(&listing);

    let parsed = parse_workspace_edit(&edit(7), &tree.root_given, &limits).unwrap();
    apply_workspace_edit_to_disk(&parsed, &session, &limits).unwrap();
    assert_renamed(&tree);
    assert_eq!(tree.listing(), listing);
}

#[test]
fn drive_letter_uris_outside_or_escaping_root_are_rejected() {
    let tree = Tree::new("escape");
    let listing = tree.listing();
    let limits = WorkspaceEditLimits::default();
    let enc = PositionEncoding::Utf16;
    let outside = fs::canonicalize(tree.base.join("outside.rs")).unwrap();
    let root_uri = file_uri(&tree.root_canon, UriStyle::Plain);
    let hostile = [
        file_uri(&outside, UriStyle::Plain),
        file_uri(&outside, UriStyle::LowerEncodedDrive),
        format!("{root_uri}/../outside.rs"),
        format!("{root_uri}/src/../../outside.rs"),
        format!("{root_uri}/%2E%2E/outside.rs"),
        format!("{root_uri}/src"),
        root_uri.clone(),
        format!("{root_uri}/missing.rs"),
        // A sibling directory whose name extends the root's must not match by string prefix.
        format!("{root_uri}x/a.rs"),
    ];
    for uri in &hostile {
        let edit = obj(vec![(
            "changes",
            obj(vec![
                (
                    file_uri(&tree.a(), UriStyle::Plain).as_str(),
                    rename_edits(FILE_A, enc),
                ),
                (uri.as_str(), rename_edits("fn old_name() {}\n", enc)),
            ]),
        )]);
        assert!(
            parse_workspace_edit(&edit, &tree.root_given, &limits).is_err(),
            "accepted hostile URI {uri}"
        );
        tree.assert_untouched(&listing);
    }
}

#[test]
fn unchanged_targets_are_validated_but_not_rewritten() {
    let tree = Tree::new("noop");
    let enc = PositionEncoding::Utf16;
    // A hard link outside the root aliases b.rs; if b.rs were replaced by rename it would stop
    // sharing contents with the link.
    let alias = tree.base.join("b.alias");
    fs::hard_link(tree.b(), &alias).unwrap();
    let listing = tree.listing();
    let edit = obj(vec![(
        "changes",
        obj(vec![
            (
                file_uri(&tree.a(), UriStyle::Plain).as_str(),
                rename_edits(FILE_A, enc),
            ),
            (
                file_uri(&tree.b(), UriStyle::Plain).as_str(),
                JsonValue::Array(Vec::new()),
            ),
        ]),
    )]);
    let limits = WorkspaceEditLimits::default();
    let parsed = parse_workspace_edit(&edit, &tree.root_given, &limits).unwrap();
    let report = apply_workspace_edit_to_disk(&parsed, &session(enc), &limits).unwrap();
    assert_eq!(report.files.len(), 2);
    assert_eq!(report.files[1].edits_applied, 0);
    assert_eq!(report.files[1].sha256_before, report.files[1].sha256_after);
    assert_eq!(fs::read(tree.a()).unwrap(), FILE_A_NEW.as_bytes());
    assert_eq!(fs::read(tree.b()).unwrap(), FILE_B.as_bytes());
    assert_eq!(tree.listing(), listing);

    fs::write(&alias, "changed through the alias\n").unwrap();
    assert_eq!(
        fs::read(tree.b()).unwrap(),
        b"changed through the alias\n",
        "b.rs was rewritten even though its contents did not change"
    );
}

#[test]
fn edits_whose_target_changes_before_apply_leave_files_untouched() {
    let tree = Tree::new("changed");
    let enc = PositionEncoding::Utf16;
    let edit = obj(vec![(
        "changes",
        obj(vec![
            (
                file_uri(&tree.a(), UriStyle::LowerEncodedDrive).as_str(),
                rename_edits(FILE_A, enc),
            ),
            (
                file_uri(&tree.b(), UriStyle::Plain).as_str(),
                rename_edits(FILE_B, enc),
            ),
        ]),
    )]);
    let limits = WorkspaceEditLimits::default();
    let parsed = parse_workspace_edit(&edit, &tree.root_given, &limits).unwrap();
    // b.rs shrinks to one line, so its third-line range is now out of bounds.
    fs::write(tree.b(), "use crate::old_name;\r\n").unwrap();
    let listing = tree.listing();
    let err = apply_workspace_edit_to_disk(&parsed, &session(enc), &limits).unwrap_err();
    assert!(
        matches!(
            err,
            EditorError::OutOfBounds { .. } | EditorError::InvalidRange { .. }
        ),
        "{err:?}"
    );
    assert_eq!(fs::read(tree.a()).unwrap(), FILE_A.as_bytes());
    assert_eq!(fs::read(tree.b()).unwrap(), b"use crate::old_name;\r\n");
    assert_eq!(tree.listing(), listing);
}
