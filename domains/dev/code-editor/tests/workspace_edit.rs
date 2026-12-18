//! Transactional LSP `WorkspaceEdit` rename application against real files, driven by a real
//! Unix child process speaking framed LSP over stdio through `ChildSupervisor`.
#![cfg(unix)]

use code_editor::{
    ChildSupervisor, EditorConfig, EditorError, JsonValue, LspPosition, LspRange, LspSession,
    LspWireDecoder, PositionEncoding, WorkspaceEditLimits, apply_workspace_edit_to_disk,
    encode_lsp_message, parse_workspace_edit, sha256_file, sha256_hex,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const OLD: &str = "old_name";
const NEW: &str = "nouveau_nom_é";

/// File #1: LF endings, emoji and accents before and after the identifier.
const FILE_A: &str =
    "// 🦀 module café\npub fn old_name() -> &'static str {\n    \"🦀🦀 naïve\"\n}\n";
/// File #2: CRLF endings, the second occurrence sits after an emoji and an accented char.
const FILE_B: &str =
    "use crate::a::old_name;\r\n// résumé 🦀\r\nfn b() { let 🦀 = \"é\"; old_name(); }\r\n";
/// File #3: mixed CRLF/LF endings, two occurrences on one line split by an emoji.
const FILE_C: &str =
    "fn c() {\r\n    // ünïcödé 🦀\n    let x = old_name(); let y = \"🦀\"; old_name()\r\n}\n";

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Scratch tree `base/{ws/{a.rs,src/b.rs,src/nested/c.rs}, outside.rs, outdir/x.rs}`,
/// removed on drop.
struct Workspace {
    base: PathBuf,
    root: PathBuf,
    a: PathBuf,
    b: PathBuf,
    c: PathBuf,
    outside: PathBuf,
}

impl Workspace {
    fn new(tag: &str) -> Self {
        let n = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!(
            "forge-wsedit-test-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("ws/src/nested")).unwrap();
        fs::create_dir_all(base.join("outdir")).unwrap();
        let base = fs::canonicalize(&base).unwrap();
        let root = base.join("ws");
        let a = root.join("a.rs");
        let b = root.join("src/b.rs");
        let c = root.join("src/nested/c.rs");
        let outside = base.join("outside.rs");
        fs::write(&a, FILE_A).unwrap();
        fs::write(&b, FILE_B).unwrap();
        fs::write(&c, FILE_C).unwrap();
        fs::write(&outside, "fn old_name() {}\n").unwrap();
        fs::write(base.join("outdir/x.rs"), "fn old_name() {}\n").unwrap();
        Self {
            base,
            root,
            a,
            b,
            c,
            outside,
        }
    }

    fn uri(path: &Path) -> String {
        format!("file://{}", path.display())
    }

    /// Every entry under `base`, relative, without following symlinks.
    fn listing(&self) -> Vec<String> {
        fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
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

    fn assert_untouched(&self, expected_listing: &[String]) {
        assert_eq!(
            fs::read(&self.a).unwrap(),
            FILE_A.as_bytes(),
            "file #1 changed"
        );
        assert_eq!(sha256_file(&self.a).unwrap(), sha256_hex(FILE_A.as_bytes()));
        assert_eq!(
            fs::read(&self.b).unwrap(),
            FILE_B.as_bytes(),
            "file #2 changed"
        );
        assert_eq!(
            fs::read(&self.c).unwrap(),
            FILE_C.as_bytes(),
            "file #3 changed"
        );
        assert_eq!(fs::read(&self.outside).unwrap(), b"fn old_name() {}\n");
        assert_eq!(
            self.listing(),
            expected_listing,
            "leftover temp files or unexpected entries"
        );
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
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

fn pos(line: u32, character: u32) -> JsonValue {
    LspPosition { line, character }.to_json()
}

fn range_json(r: LspRange) -> JsonValue {
    obj(vec![("start", r.start.to_json()), ("end", r.end.to_json())])
}

fn text_edit(r: LspRange, new_text: &str) -> JsonValue {
    obj(vec![("range", range_json(r)), ("newText", s(new_text))])
}

/// Every occurrence of `needle` as an LSP range, with columns computed independently of
/// `TextBuffer`: UTF-8 code units (bytes) or UTF-16 code units of the line prefix.
fn ranges_of(text: &str, needle: &str, enc: PositionEncoding) -> Vec<LspRange> {
    let col = |line: &str, byte: usize| -> u32 {
        match enc {
            PositionEncoding::Utf8 => byte as u32,
            PositionEncoding::Utf16 => line[..byte].encode_utf16().count() as u32,
        }
    };
    let mut out = Vec::new();
    for (ln, line) in text.split('\n').enumerate() {
        for (byte, _) in line.match_indices(needle) {
            out.push(LspRange {
                start: LspPosition {
                    line: ln as u32,
                    character: col(line, byte),
                },
                end: LspPosition {
                    line: ln as u32,
                    character: col(line, byte + needle.len()),
                },
            });
        }
    }
    out
}

fn rename_edits(text: &str, enc: PositionEncoding) -> JsonValue {
    JsonValue::Array(
        ranges_of(text, OLD, enc)
            .into_iter()
            .map(|r| text_edit(r, NEW))
            .collect(),
    )
}

fn response(id: i64, result: JsonValue) -> JsonValue {
    obj(vec![
        ("jsonrpc", s("2.0")),
        ("id", JsonValue::Integer(id)),
        ("result", result),
    ])
}

/// POSIX sh LSP peer: for each `(expected_body, reply)` argument pair it reads one framed
/// message, requires the body to equal `expected_body` byte for byte, then sends `reply`
/// framed (nothing when empty). Finally it requires an `exit` notification.
const SCRIPTED_SERVER: &str = concat!(
    "set -eu\n",
    "cr=$(printf '\\r')\n",
    "read_frame() {\n",
    "  len=\n",
    "  while IFS= read -r line; do\n",
    "    line=${line%\"$cr\"}\n",
    "    [ -z \"$line\" ] && break\n",
    "    case \"$line\" in\n",
    "      Content-Length:*) len=${line#Content-Length:}; len=${len# } ;;\n",
    "    esac\n",
    "  done\n",
    "  [ -n \"$len\" ] || exit 11\n",
    "  body=$(dd bs=1 count=\"$len\" 2>/dev/null)\n",
    "  got=$(printf '%s' \"$body\" | wc -c)\n",
    "  [ \"$got\" -eq \"$len\" ] || exit 12\n",
    "}\n",
    "send_frame() {\n",
    "  n=$(printf '%s' \"$1\" | wc -c)\n",
    "  printf 'Content-Length: %d\\r\\n\\r\\n%s' \"$n\" \"$1\"\n",
    "}\n",
    "while [ \"$#\" -ge 2 ]; do\n",
    "  read_frame\n",
    "  [ \"$body\" = \"$1\" ] || exit 21\n",
    "  if [ -n \"$2\" ]; then send_frame \"$2\"; fi\n",
    "  shift 2\n",
    "done\n",
    "read_frame\n",
    "case \"$body\" in *'\"method\":\"exit\"'*) ;; *) exit 25 ;; esac\n",
);

struct RenameRun {
    session: LspSession,
    result: JsonValue,
}

/// Drives a real child process: `initialize` (negotiating `enc`), `initialized`, `didOpen`
/// for all three files at `versions`, `textDocument/rename` at `old_name` in file #1 answered
/// by `make_edit(...)`, optional `didChange` notifications after the reply (`bump_after`),
/// then `shutdown`/`exit`.
fn rename_over_child(
    ws: &Workspace,
    enc: PositionEncoding,
    versions: [i64; 3],
    bump_after: &[(&Path, i64)],
    make_edit: impl FnOnce() -> JsonValue,
) -> RenameRun {
    let cfg = EditorConfig::default();
    let mut session = LspSession::new();
    let root_uri = Workspace::uri(&ws.root);
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut outgoing: Vec<JsonValue> = Vec::new();

    let (init_id, init_req) = session.begin_initialize(Some(&root_uri));
    let caps = obj(vec![
        ("positionEncoding", s(enc.as_wire())),
        ("renameProvider", JsonValue::Bool(true)),
    ]);
    let init_resp = response(init_id, obj(vec![("capabilities", caps)]));
    pairs.push((
        init_req.to_json_string().unwrap(),
        init_resp.to_json_string().unwrap(),
    ));
    outgoing.push(init_req);

    let initialized = session.initialized_notification();
    pairs.push((initialized.to_json_string().unwrap(), String::new()));
    outgoing.push(initialized);

    for ((path, text), ver) in [(&ws.a, FILE_A), (&ws.b, FILE_B), (&ws.c, FILE_C)]
        .into_iter()
        .zip(versions)
    {
        let open = session
            .did_open(&Workspace::uri(path), "rust", ver, text)
            .unwrap();
        pairs.push((open.to_json_string().unwrap(), String::new()));
        outgoing.push(open);
    }

    // `old_name` on line 1 of file #1 starts at column 7 in both encodings (ASCII prefix).
    let (rename_id, rename_req) = session
        .begin_rename(
            &Workspace::uri(&ws.a),
            LspPosition {
                line: 1,
                character: 7,
            },
            NEW,
        )
        .unwrap();
    let rename_body = rename_req.to_json_string().unwrap();
    assert!(rename_body.contains("\"method\":\"textDocument/rename\""));
    assert!(rename_body.contains(&format!("\"newName\":\"{NEW}\"")));
    pairs.push((
        rename_body,
        response(rename_id, make_edit()).to_json_string().unwrap(),
    ));

    let mut post_reply = Vec::new();
    for &(path, ver) in bump_after {
        let text = fs::read_to_string(path).unwrap();
        // Generated now so the script can check it; applied to `session` after the reply.
        let mut probe = session.clone();
        let change = probe.did_change(&Workspace::uri(path), ver, &text).unwrap();
        pairs.push((change.to_json_string().unwrap(), String::new()));
        post_reply.push((path.to_path_buf(), ver, text));
    }

    let shutdown_id = rename_id + 1;
    pairs.push((
        format!(
            "{{\"id\":{shutdown_id},\"jsonrpc\":\"2.0\",\"method\":\"shutdown\",\"params\":null}}"
        ),
        response(shutdown_id, JsonValue::Null)
            .to_json_string()
            .unwrap(),
    ));

    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(SCRIPTED_SERVER).arg("forge-scripted-lsp");
    for (expected, reply) in &pairs {
        cmd.arg(expected).arg(reply);
    }
    let mut sup = ChildSupervisor::spawn(cmd, &cfg).unwrap();
    let timeout = Duration::from_secs(15);

    sup.send_message(&outgoing[0]).unwrap();
    sup.recv_response(&mut session, init_id, timeout).unwrap();
    assert!(session.is_initialized());
    assert_eq!(session.encoding(), enc);
    for msg in &outgoing[1..] {
        sup.send_message(msg).unwrap();
    }
    sup.send_message(&rename_req).unwrap();
    let result = sup.recv_response(&mut session, rename_id, timeout).unwrap();

    for (path, ver, text) in post_reply {
        let change = session
            .did_change(&Workspace::uri(&path), ver, &text)
            .unwrap();
        sup.send_message(&change).unwrap();
    }
    sup.shutdown_and_wait(&mut session, timeout).unwrap();
    RenameRun { session, result }
}

fn assert_renamed(ws: &Workspace) {
    for (path, original) in [(&ws.a, FILE_A), (&ws.b, FILE_B), (&ws.c, FILE_C)] {
        let expected = original.replace(OLD, NEW);
        let on_disk = fs::read(path).unwrap();
        assert_eq!(on_disk, expected.as_bytes(), "{}", path.display());
        assert_eq!(sha256_file(path).unwrap(), sha256_hex(expected.as_bytes()));
        assert_eq!(
            on_disk.windows(2).filter(|w| w == b"\r\n").count(),
            original.matches("\r\n").count(),
            "line endings must be preserved in {}",
            path.display()
        );
    }
}

fn applied_ok(ws: &Workspace, run: &RenameRun) {
    let limits = WorkspaceEditLimits::default();
    let listing_before = ws.listing();
    let parsed = parse_workspace_edit(&run.result, &ws.root, &limits).unwrap();
    assert_eq!(parsed.root, ws.root);
    assert_eq!(
        parsed
            .files
            .iter()
            .map(|f| f.path.clone())
            .collect::<Vec<_>>(),
        vec![ws.a.clone(), ws.b.clone(), ws.c.clone()]
    );
    assert_eq!(parsed.total_edits(), 5);

    let report = apply_workspace_edit_to_disk(&parsed, &run.session, &limits).unwrap();
    assert_eq!(report.total_edits, 5);
    let summary: Vec<_> = report
        .files
        .iter()
        .map(|f| (f.path.clone(), f.edits_applied))
        .collect();
    assert_eq!(
        summary,
        vec![(ws.a.clone(), 1), (ws.b.clone(), 2), (ws.c.clone(), 2)]
    );
    for (f, original) in report.files.iter().zip([FILE_A, FILE_B, FILE_C]) {
        let expected = original.replace(OLD, NEW);
        assert_eq!(f.bytes_before, original.len());
        assert_eq!(f.bytes_after, expected.len());
        assert_eq!(f.sha256_before, sha256_hex(original.as_bytes()));
        assert_eq!(f.sha256_after, sha256_hex(expected.as_bytes()));
        assert_eq!(sha256_file(&f.path).unwrap(), f.sha256_after);
    }
    assert_renamed(ws);
    assert_eq!(ws.listing(), listing_before, "no temp files may remain");
}

#[test]
fn rename_changes_map_utf16_over_real_child_applies_atomically() {
    let ws = Workspace::new("utf16");
    let enc = PositionEncoding::Utf16;
    // Sanity: the UTF-16 columns really differ from UTF-8 on the multibyte lines.
    assert_ne!(
        ranges_of(FILE_B, OLD, PositionEncoding::Utf16),
        ranges_of(FILE_B, OLD, PositionEncoding::Utf8)
    );
    let (ua, ub, uc) = (
        Workspace::uri(&ws.a),
        Workspace::uri(&ws.b),
        Workspace::uri(&ws.c),
    );
    let run = rename_over_child(&ws, enc, [1, 1, 1], &[], || {
        obj(vec![(
            "changes",
            obj(vec![
                (ua.as_str(), rename_edits(FILE_A, enc)),
                (ub.as_str(), rename_edits(FILE_B, enc)),
                (uc.as_str(), rename_edits(FILE_C, enc)),
            ]),
        )])
    });
    // `changes` is a map, so files arrive in URI order: a.rs, src/b.rs, src/nested/c.rs.
    applied_ok(&ws, &run);
}

#[test]
fn rename_versioned_document_changes_utf8_over_real_child_applies_atomically() {
    let ws = Workspace::new("utf8");
    let enc = PositionEncoding::Utf8;
    let docs = [(&ws.a, FILE_A, 3), (&ws.b, FILE_B, 5), (&ws.c, FILE_C, 7)]
        .into_iter()
        .map(|(p, text, ver)| {
            obj(vec![
                (
                    "textDocument",
                    obj(vec![
                        ("uri", s(&Workspace::uri(p))),
                        ("version", JsonValue::Integer(ver)),
                    ]),
                ),
                ("edits", rename_edits(text, enc)),
            ])
        })
        .collect::<Vec<_>>();
    let run = rename_over_child(&ws, enc, [3, 5, 7], &[], || {
        // `changes` must be ignored when `documentChanges` is present.
        obj(vec![
            ("documentChanges", JsonValue::Array(docs)),
            (
                "changes",
                obj(vec![(
                    Workspace::uri(&ws.outside).as_str(),
                    JsonValue::Array(vec![]),
                )]),
            ),
        ])
    });
    applied_ok(&ws, &run);
}

/// Changes map with a valid edit for file #1 and file #3 plus the given edits for file #2.
fn changes_with_file2(ws: &Workspace, enc: PositionEncoding, file2: JsonValue) -> JsonValue {
    obj(vec![(
        "changes",
        obj(vec![
            (Workspace::uri(&ws.a).as_str(), rename_edits(FILE_A, enc)),
            (Workspace::uri(&ws.b).as_str(), file2),
            (Workspace::uri(&ws.c).as_str(), rename_edits(FILE_C, enc)),
        ]),
    )])
}

#[test]
fn overlapping_edits_in_file2_leave_all_files_untouched() {
    for enc in [PositionEncoding::Utf16, PositionEncoding::Utf8] {
        let ws = Workspace::new("overlap");
        let listing = ws.listing();
        let r = ranges_of(FILE_B, OLD, enc)[1];
        let overlapping = LspRange {
            start: LspPosition {
                line: r.start.line,
                character: r.start.character + 2,
            },
            end: LspPosition {
                line: r.end.line,
                character: r.end.character + 2,
            },
        };
        let file2 = JsonValue::Array(vec![text_edit(r, NEW), text_edit(overlapping, "zz")]);
        let run = rename_over_child(&ws, enc, [1, 1, 1], &[], || {
            changes_with_file2(&ws, enc, file2)
        });
        let limits = WorkspaceEditLimits::default();
        let parsed = parse_workspace_edit(&run.result, &ws.root, &limits).unwrap();
        let err = apply_workspace_edit_to_disk(&parsed, &run.session, &limits).unwrap_err();
        assert!(
            matches!(&err, EditorError::ProtocolError(m) if m.contains("overlapping")),
            "{err:?}"
        );
        ws.assert_untouched(&listing);
    }
}

#[test]
fn out_of_bounds_range_in_file2_leaves_all_files_untouched() {
    let enc = PositionEncoding::Utf16;
    // Column past the end of line 2, a line past EOF, and a column between CR and LF.
    let line2_utf16 = FILE_B.split('\n').nth(2).unwrap().trim_end_matches('\r');
    let line2_len = line2_utf16.encode_utf16().count() as u32;
    let bad_ranges = [
        (2, line2_len + 2, 2, line2_len + 3),
        (9, 0, 9, 1),
        (2, line2_len + 1, 2, line2_len + 1),
    ];
    for (sl, sc, el, ec) in bad_ranges {
        let ws = Workspace::new("oob");
        let listing = ws.listing();
        let bad = obj(vec![
            (
                "range",
                obj(vec![("start", pos(sl, sc)), ("end", pos(el, ec))]),
            ),
            ("newText", s(NEW)),
        ]);
        let mut file2 = match rename_edits(FILE_B, enc) {
            JsonValue::Array(a) => a,
            _ => unreachable!(),
        };
        file2.push(bad);
        let run = rename_over_child(&ws, enc, [1, 1, 1], &[], || {
            changes_with_file2(&ws, enc, JsonValue::Array(file2))
        });
        let limits = WorkspaceEditLimits::default();
        let parsed = parse_workspace_edit(&run.result, &ws.root, &limits).unwrap();
        let err = apply_workspace_edit_to_disk(&parsed, &run.session, &limits).unwrap_err();
        assert!(
            matches!(err, EditorError::OutOfBounds { .. }),
            "range ({sl},{sc})-({el},{ec}): {err:?}"
        );
        ws.assert_untouched(&listing);
    }

    // A UTF-16 column that splits the 🦀 surrogate pair on line 2 of file #2.
    let ws = Workspace::new("surrogate");
    let listing = ws.listing();
    let crab_col = line2_utf16[..line2_utf16.find('🦀').unwrap()]
        .encode_utf16()
        .count() as u32;
    let split = obj(vec![
        (
            "range",
            obj(vec![
                ("start", pos(2, crab_col + 1)),
                ("end", pos(2, crab_col + 2)),
            ]),
        ),
        ("newText", s("x")),
    ]);
    let run = rename_over_child(&ws, enc, [1, 1, 1], &[], || {
        changes_with_file2(&ws, enc, JsonValue::Array(vec![split]))
    });
    let limits = WorkspaceEditLimits::default();
    let parsed = parse_workspace_edit(&run.result, &ws.root, &limits).unwrap();
    assert!(apply_workspace_edit_to_disk(&parsed, &run.session, &limits).is_err());
    ws.assert_untouched(&listing);
}

#[test]
fn stale_document_version_leaves_all_files_untouched() {
    let ws = Workspace::new("stale");
    let listing = ws.listing();
    let enc = PositionEncoding::Utf8;
    let docs = [(&ws.a, FILE_A, 1), (&ws.b, FILE_B, 1), (&ws.c, FILE_C, 1)]
        .into_iter()
        .map(|(p, text, ver)| {
            obj(vec![
                (
                    "textDocument",
                    obj(vec![
                        ("uri", s(&Workspace::uri(p))),
                        ("version", JsonValue::Integer(ver)),
                    ]),
                ),
                ("edits", rename_edits(text, enc)),
            ])
        })
        .collect::<Vec<_>>();
    // The user edits file #2 (version 1 -> 2) after the server computed the rename.
    let run = rename_over_child(&ws, enc, [1, 1, 1], &[(&ws.b, 2)], || {
        obj(vec![("documentChanges", JsonValue::Array(docs))])
    });
    assert_eq!(
        run.session.document_version(&Workspace::uri(&ws.b)),
        Some(2)
    );
    let limits = WorkspaceEditLimits::default();
    let parsed = parse_workspace_edit(&run.result, &ws.root, &limits).unwrap();
    let err = apply_workspace_edit_to_disk(&parsed, &run.session, &limits).unwrap_err();
    assert!(
        matches!(&err, EditorError::ProtocolError(m) if m.contains("stale")),
        "{err:?}"
    );
    ws.assert_untouched(&listing);

    // A version for a document the session never opened is rejected too.
    let mut unopened = LspSession::new();
    let (id, _) = unopened.begin_initialize(None);
    unopened
        .handle_message(&response(
            id,
            obj(vec![(
                "capabilities",
                obj(vec![("positionEncoding", s("utf-8"))]),
            )]),
        ))
        .unwrap();
    let err = apply_workspace_edit_to_disk(&parsed, &unopened, &limits).unwrap_err();
    assert!(matches!(err, EditorError::ProtocolError(_)), "{err:?}");
    ws.assert_untouched(&listing);
}

#[test]
fn path_escape_and_symlinks_outside_root_are_rejected() {
    let ws = Workspace::new("escape");
    std::os::unix::fs::symlink(&ws.outside, ws.root.join("link.rs")).unwrap();
    std::os::unix::fs::symlink(ws.base.join("outdir"), ws.root.join("linkdir")).unwrap();
    let listing = ws.listing();
    let enc = PositionEncoding::Utf16;
    let outside_edit = JsonValue::Array(vec![text_edit(
        ranges_of("fn old_name() {}\n", OLD, enc)[0],
        NEW,
    )]);
    let escape_uri = format!("file://{}/../outside.rs", ws.root.display());

    // Through the real child: file #1 valid, then `../outside.rs`.
    let run = rename_over_child(&ws, enc, [1, 1, 1], &[], || {
        obj(vec![(
            "documentChanges",
            JsonValue::Array(vec![
                obj(vec![
                    (
                        "textDocument",
                        obj(vec![
                            ("uri", s(&Workspace::uri(&ws.a))),
                            ("version", JsonValue::Null),
                        ]),
                    ),
                    ("edits", rename_edits(FILE_A, enc)),
                ]),
                obj(vec![
                    (
                        "textDocument",
                        obj(vec![("uri", s(&escape_uri)), ("version", JsonValue::Null)]),
                    ),
                    ("edits", outside_edit.clone()),
                ]),
            ]),
        )])
    });
    let limits = WorkspaceEditLimits::default();
    let err = parse_workspace_edit(&run.result, &ws.root, &limits).unwrap_err();
    assert!(matches!(err, EditorError::ProtocolError(_)), "{err:?}");
    ws.assert_untouched(&listing);

    let hostile_uris = [
        escape_uri.clone(),
        format!("file://{}/src/../../outside.rs", ws.root.display()),
        format!("file://{}", ws.outside.display()),
        format!("file://{}/outdir/x.rs", ws.base.display()),
        format!("file://{}/link.rs", ws.root.display()),
        format!("file://{}/linkdir/x.rs", ws.root.display()),
        format!("file://{}/src", ws.root.display()),
        format!("file://{}", ws.root.display()),
        format!("file://{}/missing.rs", ws.root.display()),
        format!("file://{}/%2E%2E/outside.rs", ws.root.display()),
        "file://relative/a.rs".to_string(),
        format!("http://{}/a.rs", ws.root.display()),
    ];
    for uri in &hostile_uris {
        let edit = obj(vec![(
            "changes",
            obj(vec![
                (Workspace::uri(&ws.a).as_str(), rename_edits(FILE_A, enc)),
                (uri.as_str(), outside_edit.clone()),
            ]),
        )]);
        assert!(
            parse_workspace_edit(&edit, &ws.root, &limits).is_err(),
            "accepted hostile URI {uri}"
        );
        ws.assert_untouched(&listing);
    }

    // A file swapped for a symlink after parsing is caught again at apply time.
    let edit = obj(vec![(
        "changes",
        obj(vec![
            (Workspace::uri(&ws.a).as_str(), rename_edits(FILE_A, enc)),
            (Workspace::uri(&ws.c).as_str(), rename_edits(FILE_C, enc)),
        ]),
    )]);
    let parsed = parse_workspace_edit(&edit, &ws.root, &limits).unwrap();
    let c_saved = ws.base.join("c.saved");
    fs::rename(&ws.c, &c_saved).unwrap();
    std::os::unix::fs::symlink(&ws.outside, &ws.c).unwrap();
    let err = apply_workspace_edit_to_disk(&parsed, &run.session, &limits).unwrap_err();
    assert!(matches!(err, EditorError::ProtocolError(_)), "{err:?}");
    fs::remove_file(&ws.c).unwrap();
    fs::rename(&c_saved, &ws.c).unwrap();
    ws.assert_untouched(&listing);
}

#[test]
fn unsupported_shapes_and_limits_fail_before_any_write() {
    let ws = Workspace::new("limits");
    let listing = ws.listing();
    let enc = PositionEncoding::Utf16;
    let all_three = || {
        obj(vec![(
            "changes",
            obj(vec![
                (Workspace::uri(&ws.a).as_str(), rename_edits(FILE_A, enc)),
                (Workspace::uri(&ws.b).as_str(), rename_edits(FILE_B, enc)),
                (Workspace::uri(&ws.c).as_str(), rename_edits(FILE_C, enc)),
            ]),
        )])
    };
    let tight = |max_files, max_edits, max_file_bytes| WorkspaceEditLimits {
        max_files,
        max_edits,
        max_file_bytes,
    };
    assert!(matches!(
        parse_workspace_edit(&all_three(), &ws.root, &tight(2, 100, 4096)),
        Err(EditorError::BudgetExceeded(_))
    ));
    assert!(matches!(
        parse_workspace_edit(&all_three(), &ws.root, &tight(8, 4, 4096)),
        Err(EditorError::BudgetExceeded(_))
    ));

    // Session negotiated UTF-16 with all three files open.
    let mut session = LspSession::new();
    let (id, _) = session.begin_initialize(None);
    session
        .handle_message(&response(
            id,
            obj(vec![(
                "capabilities",
                obj(vec![("positionEncoding", s("utf-16"))]),
            )]),
        ))
        .unwrap();
    let parsed =
        parse_workspace_edit(&all_three(), &ws.root, &WorkspaceEditLimits::default()).unwrap();
    // Every input fits the cap, but renaming grows the files past it: rejected before writing.
    let cap = FILE_A.len().max(FILE_B.len()).max(FILE_C.len());
    assert!(FILE_C.replace(OLD, NEW).len() > cap);
    assert!(matches!(
        apply_workspace_edit_to_disk(&parsed, &session, &tight(8, 100, cap)),
        Err(EditorError::BudgetExceeded(_))
    ));
    // An input above the cap is refused on read.
    assert!(matches!(
        apply_workspace_edit_to_disk(&parsed, &session, &tight(8, 100, FILE_A.len() - 1)),
        Err(EditorError::InsertTooLarge { .. })
    ));
    ws.assert_untouched(&listing);

    // Resource operations and snippet edits are not supported.
    let create = obj(vec![(
        "documentChanges",
        JsonValue::Array(vec![obj(vec![
            ("kind", s("create")),
            ("uri", s(&Workspace::uri(&ws.root.join("new.rs")))),
        ])]),
    )]);
    assert!(matches!(
        parse_workspace_edit(&create, &ws.root, &WorkspaceEditLimits::default()),
        Err(EditorError::UnsupportedCase(_))
    ));
    let snippet = obj(vec![(
        "changes",
        obj(vec![(
            Workspace::uri(&ws.a).as_str(),
            JsonValue::Array(vec![obj(vec![
                ("range", range_json(ranges_of(FILE_A, OLD, enc)[0])),
                ("newText", s("x")),
                ("snippet", obj(vec![("value", s("${1:x}"))])),
            ])]),
        )]),
    )]);
    assert!(matches!(
        parse_workspace_edit(&snippet, &ws.root, &WorkspaceEditLimits::default()),
        Err(EditorError::UnsupportedCase(_))
    ));
    // `null` is "no change": nothing to apply, nothing written.
    let empty =
        parse_workspace_edit(&JsonValue::Null, &ws.root, &WorkspaceEditLimits::default()).unwrap();
    assert!(empty.files.is_empty());
    let report =
        apply_workspace_edit_to_disk(&empty, &session, &WorkspaceEditLimits::default()).unwrap();
    assert_eq!(report.total_edits, 0);
    ws.assert_untouched(&listing);

    // `begin_rename` refuses unopened documents and empty names.
    assert!(
        session
            .begin_rename(
                &Workspace::uri(&ws.a),
                LspPosition {
                    line: 0,
                    character: 0
                },
                NEW
            )
            .is_err()
    );
    session
        .did_open(&Workspace::uri(&ws.a), "rust", 1, FILE_A)
        .unwrap();
    assert!(
        session
            .begin_rename(
                &Workspace::uri(&ws.a),
                LspPosition {
                    line: 0,
                    character: 0
                },
                ""
            )
            .is_err()
    );
}

/// The framing helpers the child test relies on round-trip a multibyte rename reply.
#[test]
fn rename_reply_with_multibyte_text_round_trips_the_wire() {
    let edit = obj(vec![(
        "changes",
        obj(vec![(
            "file:///w/a.rs",
            rename_edits(FILE_B, PositionEncoding::Utf16),
        )]),
    )]);
    let msg = response(7, edit);
    let wire = encode_lsp_message(&msg).unwrap();
    let cfg = EditorConfig::default();
    let mut dec = LspWireDecoder::new(cfg.header_bytes, cfg.message_bytes);
    let mut out = Vec::new();
    for chunk in wire.chunks(3) {
        out.extend(dec.feed_json(chunk, cfg.json_depth).unwrap());
    }
    dec.finish().unwrap();
    assert_eq!(out, vec![msg]);
}
