//! Tests for the replaceable `SyntaxBackend` facade (GAP3-10):
//! 1. Drives `CstIndex` with a custom non-`tree-sitter` `SyntaxBackend`.
//! 2. Verifies `TreeSitterBackend` parity through `CstIndex`.
//! 3. Asserts zero `tree_sitter` imports or symbol references outside `src/syntax.rs`.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use semantic_index::{
    CstIndex, Lang, SemanticIndex, SymbolKind, SyntaxBackend, SyntaxNodeSpec, SyntaxSpan,
    SyntaxTree, SyntaxTreeBuilder, TreeSitterBackend,
};

/// Minimal hand-written Rust syntax backend that never touches `tree-sitter`.
///
/// Recognizes `pub fn <name>() { <callee>(); }` and `fn <name>() { <callee>(); }`
/// declarations and call expressions, emitting Broadsword-owned [`SyntaxTree`]
/// nodes via [`SyntaxTreeBuilder`].
struct MiniRustBackend {
    parse_calls: AtomicUsize,
}

impl MiniRustBackend {
    fn new() -> Self {
        Self {
            parse_calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.parse_calls.load(Ordering::SeqCst)
    }
}

impl SyntaxBackend for MiniRustBackend {
    fn name(&self) -> &'static str {
        "mini-rust-custom"
    }

    fn supports_lang(&self, lang: Lang) -> bool {
        lang == Lang::Rust
    }

    fn parse(&self, lang: Lang, src: &str) -> Result<SyntaxTree, String> {
        if lang != Lang::Rust {
            return Err(format!("unsupported lang {lang:?}"));
        }
        self.parse_calls.fetch_add(1, Ordering::SeqCst);

        let mut b = SyntaxTreeBuilder::new(self.name());
        b.start_node(SyntaxNodeSpec::named(
            "source_file",
            SyntaxSpan::from_bytes(src, 0, src.len()),
        ));

        let mut pos = 0;
        let bytes = src.as_bytes();
        while pos < bytes.len() {
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() {
                break;
            }

            let item_start = pos;
            let is_pub = src[pos..].starts_with("pub ")
                && bytes.get(pos + 3).is_some_and(u8::is_ascii_whitespace);
            let pub_span = if is_pub {
                let s = (pos, pos + 3);
                pos += 3;
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                Some(s)
            } else {
                None
            };

            if src[pos..].starts_with("fn ") {
                pos += 2;
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                let name_start = pos;
                while pos < bytes.len()
                    && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_')
                {
                    pos += 1;
                }
                let name_end = pos;

                let body_open = src[pos..]
                    .find('{')
                    .map(|off| pos + off)
                    .ok_or("missing '{' in fn")?;
                let body_close = src[body_open..]
                    .find('}')
                    .map(|off| body_open + off)
                    .ok_or("missing '}' in fn")?;

                b.start_node(SyntaxNodeSpec::named(
                    "function_item",
                    SyntaxSpan::from_bytes(src, item_start, body_close + 1),
                ));
                if let Some((ps, pe)) = pub_span {
                    b.leaf(SyntaxNodeSpec::named(
                        "visibility_modifier",
                        SyntaxSpan::from_bytes(src, ps, pe),
                    ));
                }
                b.leaf(
                    SyntaxNodeSpec::named(
                        "identifier",
                        SyntaxSpan::from_bytes(src, name_start, name_end),
                    )
                    .with_field("name"),
                );

                // Parse simple `callee()` calls inside the function body.
                b.start_node(
                    SyntaxNodeSpec::named(
                        "block",
                        SyntaxSpan::from_bytes(src, body_open, body_close + 1),
                    )
                    .with_field("body"),
                );
                let mut cur = body_open + 1;
                while cur < body_close {
                    if bytes[cur].is_ascii_alphabetic() || bytes[cur] == b'_' {
                        let id_start = cur;
                        while cur < body_close
                            && (bytes[cur].is_ascii_alphanumeric() || bytes[cur] == b'_')
                        {
                            cur += 1;
                        }
                        let id_end = cur;
                        let mut look = cur;
                        while look < body_close && bytes[look].is_ascii_whitespace() {
                            look += 1;
                        }
                        if look < body_close && bytes[look] == b'(' {
                            let call_end = src[look..body_close]
                                .find(')')
                                .map_or(look + 1, |off| look + off + 1);
                            b.start_node(SyntaxNodeSpec::named(
                                "call_expression",
                                SyntaxSpan::from_bytes(src, id_start, call_end),
                            ));
                            b.leaf(
                                SyntaxNodeSpec::named(
                                    "identifier",
                                    SyntaxSpan::from_bytes(src, id_start, id_end),
                                )
                                .with_field("function"),
                            );
                            b.finish_node();
                            cur = call_end;
                        } else {
                            b.leaf(SyntaxNodeSpec::named(
                                "identifier",
                                SyntaxSpan::from_bytes(src, id_start, id_end),
                            ));
                        }
                    } else {
                        cur += 1;
                    }
                }
                b.finish_node(); // block
                b.finish_node(); // function_item
                pos = body_close + 1;
            } else {
                pos += 1;
            }
        }

        b.finish_node(); // source_file
        b.finish()
    }
}

#[test]
fn cst_index_runs_with_custom_non_tree_sitter_backend() {
    let src = "\
pub fn entry_point() { live_worker(); }
fn live_worker() { leaf_op(); }
fn leaf_op() {}
fn unused_orphan() {}
";
    let cst = CstIndex::new(MiniRustBackend::new());
    assert_eq!(cst.backend().name(), "mini-rust-custom");

    let idx = cst.build(&[("src/demo.rs", src, Lang::Rust)]);
    assert_eq!(cst.backend().calls(), 1);

    let fn_names: Vec<&str> = idx
        .definitions
        .iter()
        .filter(|d| d.kind == SymbolKind::Function)
        .map(|d| d.name.as_str())
        .collect();
    assert_eq!(
        fn_names,
        ["entry_point", "live_worker", "leaf_op", "unused_orphan"]
    );
    assert!(idx.definitions_named("entry_point")[0].is_entry);
    assert!(!idx.definitions_named("live_worker")[0].is_entry);
    assert!(!idx.definitions_named("unused_orphan")[0].is_entry);

    assert!(idx.call_edges["entry_point"].contains("live_worker"));
    assert!(idx.call_edges["live_worker"].contains("leaf_op"));

    let dead: Vec<&str> = idx
        .dead_functions()
        .into_iter()
        .map(|d| d.name.as_str())
        .collect();
    assert_eq!(dead, ["unused_orphan"]);

    // Verify default TreeSitterBackend through CstIndex agrees on the exact same source.
    let ts_idx =
        CstIndex::<TreeSitterBackend>::default().build(&[("src/demo.rs", src, Lang::Rust)]);
    let ts_dead: Vec<&str> = ts_idx
        .dead_functions()
        .into_iter()
        .map(|d| d.name.as_str())
        .collect();
    assert_eq!(ts_dead, dead);
    assert_eq!(
        ts_idx.call_edges["entry_point"],
        idx.call_edges["entry_point"]
    );
    assert_eq!(
        SemanticIndex::build(&[("src/demo.rs", src, Lang::Rust)])
            .definitions
            .len(),
        ts_idx.definitions.len()
    );
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Strips `//` line comments and string literals from a single Rust line so
/// doc-comments or test descriptions mentioning `tree_sitter` don't cause false
/// positives, while any real `use tree_sitter...` or `tree_sitter::` code
/// outside `src/syntax.rs` is caught immediately.
fn strip_line_comment_and_strings(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    while i < bytes.len() {
        if !in_str && i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        if bytes[i] == b'"' {
            in_str = !in_str;
            out.push(' ');
            i += 1;
            continue;
        }
        if in_str {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

#[test]
fn zero_tree_sitter_imports_outside_syntax_module() {
    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let allowed = crate_root.join("src").join("syntax.rs");
    assert!(allowed.is_file(), "expected {}", allowed.display());

    let mut files = Vec::new();
    for sub in ["src", "tests", "examples"] {
        collect_rs_files(&crate_root.join(sub), &mut files);
    }
    assert!(
        files.len() >= 8,
        "expected semantic-index source/test files, found {}",
        files.len()
    );

    let forbidden = [
        "tree_sitter::",
        "tree_sitter_rust",
        "tree_sitter_python",
        "tree_sitter_json",
        "use tree_sitter",
        "extern crate tree_sitter",
    ];

    let mut violations = Vec::new();
    for path in files {
        if path == allowed {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        for (idx, raw_line) in text.lines().enumerate() {
            let code = strip_line_comment_and_strings(raw_line);
            for pat in forbidden {
                if code.contains(pat) {
                    violations.push(format!(
                        "{}:{}: forbidden `{pat}` outside src/syntax.rs ({})",
                        path.display(),
                        idx + 1,
                        raw_line.trim()
                    ));
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "tree_sitter leaked outside src/syntax.rs:\n{}",
        violations.join("\n")
    );
}
