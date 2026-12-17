//! Tests for the replaceable `EditorSyntaxBackend` facade (GAP4-06):
//! 1. Drives `CstDocument::with_backend` end-to-end with a custom non-`tree-sitter`
//!    `EditorSyntaxBackend` (`parse_full`, `apply_edit`, `collect_errors`,
//!    `fold_ranges`, `highlight_range`, `clone`, fail-closed language check).
//! 2. Verifies default `TreeSitterEditorBackend` parity across Rust, Python, and JSON
//!    (including parent/grandparent field-sensitive highlights and legacy escape hatches).
//! 3. Statically asserts zero `tree_sitter` imports anywhere in `code-editor`
//!    outside `src/syntax.rs`.

use std::any::Any;
use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use code_editor::syntax::{
    EditorSyntaxBackend, EditorSyntaxCursor, EditorSyntaxNode, EditorSyntaxPoint, EditorSyntaxTree,
    TreeSitterEditorBackend,
};
use code_editor::{
    CaptureKind, CstDocument, CstEdit, EditorError, FoldKind, SyntaxLanguage, TextBuffer,
};

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CstDocument>();
    assert_send_sync::<TreeSitterEditorBackend>();
};

#[derive(Debug, Default)]
struct BackendStats {
    full_parses: AtomicUsize,
    incremental_parses: AtomicUsize,
    tree_edits: AtomicUsize,
    last_edit: Mutex<Option<CstEdit>>,
}

#[derive(Debug, Clone)]
struct MiniNode {
    kind: &'static str,
    field_name: Option<&'static str>,
    start_byte: usize,
    end_byte: usize,
    start_position: EditorSyntaxPoint,
    end_position: EditorSyntaxPoint,
    is_named: bool,
    is_error: bool,
    is_missing: bool,
    has_error: bool,
    parent: Option<usize>,
    first_child: Option<usize>,
    last_child: Option<usize>,
    next_sibling: Option<usize>,
    child_count: usize,
}

#[derive(Debug, Clone)]
struct MiniSyntaxTree {
    nodes: Vec<MiniNode>,
    stats: Arc<BackendStats>,
}

struct MiniNodeSpec {
    kind: &'static str,
    field_name: Option<&'static str>,
    start_byte: usize,
    end_byte: usize,
    is_named: bool,
    is_error: bool,
    is_missing: bool,
}

impl MiniNodeSpec {
    const fn named(kind: &'static str, start_byte: usize, end_byte: usize) -> Self {
        Self {
            kind,
            field_name: None,
            start_byte,
            end_byte,
            is_named: true,
            is_error: false,
            is_missing: false,
        }
    }

    const fn token(kind: &'static str, start_byte: usize, end_byte: usize) -> Self {
        Self {
            kind,
            field_name: None,
            start_byte,
            end_byte,
            is_named: false,
            is_error: false,
            is_missing: false,
        }
    }

    const fn with_field(mut self, field: &'static str) -> Self {
        self.field_name = Some(field);
        self
    }

    const fn error(start_byte: usize, end_byte: usize) -> Self {
        Self {
            kind: "ERROR",
            field_name: None,
            start_byte,
            end_byte,
            is_named: false,
            is_error: true,
            is_missing: false,
        }
    }

    const fn missing(kind: &'static str, offset: usize) -> Self {
        Self {
            kind,
            field_name: None,
            start_byte: offset,
            end_byte: offset,
            is_named: false,
            is_error: false,
            is_missing: true,
        }
    }
}

impl MiniSyntaxTree {
    fn new(stats: Arc<BackendStats>) -> Self {
        Self {
            nodes: Vec::new(),
            stats,
        }
    }

    fn push_node(&mut self, parent: Option<usize>, src: &str, spec: MiniNodeSpec) -> usize {
        let id = self.nodes.len();
        let start_position = byte_to_point(src, spec.start_byte);
        let end_position = byte_to_point(src, spec.end_byte);
        let has_err = spec.is_error || spec.is_missing;
        self.nodes.push(MiniNode {
            kind: spec.kind,
            field_name: spec.field_name,
            start_byte: spec.start_byte,
            end_byte: spec.end_byte,
            start_position,
            end_position,
            is_named: spec.is_named,
            is_error: spec.is_error,
            is_missing: spec.is_missing,
            has_error: has_err,
            parent,
            first_child: None,
            last_child: None,
            next_sibling: None,
            child_count: 0,
        });
        if let Some(p) = parent {
            if let Some(prev) = self.nodes[p].last_child {
                self.nodes[prev].next_sibling = Some(id);
            } else {
                self.nodes[p].first_child = Some(id);
            }
            self.nodes[p].last_child = Some(id);
            self.nodes[p].child_count += 1;
            if has_err {
                let mut ancestor = Some(p);
                while let Some(anc) = ancestor {
                    self.nodes[anc].has_error = true;
                    ancestor = self.nodes[anc].parent;
                }
            }
        }
        id
    }

    fn node_view(&self, id: usize) -> EditorSyntaxNode<'_> {
        let n = &self.nodes[id];
        EditorSyntaxNode {
            id,
            kind: Cow::Borrowed(n.kind),
            field_name: n.field_name.map(Cow::Borrowed),
            start_byte: n.start_byte,
            end_byte: n.end_byte,
            start_position: n.start_position,
            end_position: n.end_position,
            is_named: n.is_named,
            is_error: n.is_error,
            is_missing: n.is_missing,
            has_error: n.has_error,
            child_count: n.child_count,
        }
    }
}

struct MiniSyntaxCursor<'a> {
    tree: &'a MiniSyntaxTree,
    current: usize,
}

impl<'a> EditorSyntaxCursor<'a> for MiniSyntaxCursor<'a> {
    fn node(&self) -> EditorSyntaxNode<'a> {
        self.tree.node_view(self.current)
    }

    fn goto_first_child(&mut self) -> bool {
        if let Some(child) = self.tree.nodes[self.current].first_child {
            self.current = child;
            true
        } else {
            false
        }
    }

    fn goto_next_sibling(&mut self) -> bool {
        if let Some(next) = self.tree.nodes[self.current].next_sibling {
            self.current = next;
            true
        } else {
            false
        }
    }

    fn goto_parent(&mut self) -> bool {
        if let Some(parent) = self.tree.nodes[self.current].parent {
            self.current = parent;
            true
        } else {
            false
        }
    }
}

impl EditorSyntaxTree for MiniSyntaxTree {
    fn root_node(&self) -> EditorSyntaxNode<'_> {
        self.node_view(0)
    }

    fn walk(&self) -> Box<dyn EditorSyntaxCursor<'_> + '_> {
        Box::new(MiniSyntaxCursor {
            tree: self,
            current: 0,
        })
    }

    fn edit(&mut self, edit: CstEdit) {
        self.stats.tree_edits.fetch_add(1, Ordering::SeqCst);
        *self.stats.last_edit.lock().unwrap() = Some(edit);
    }

    fn clone_tree(&self) -> Box<dyn EditorSyntaxTree> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Minimal hand-written Rust syntax backend that never touches `tree-sitter`.
///
/// Parses `//` line comments, `fn <name>() { ... }` items, simple `callee()`
/// calls, integer literals, and `???` error markers / missing closing `}` tokens.
#[derive(Clone)]
struct MiniRustEditorBackend {
    stats: Arc<BackendStats>,
}

impl MiniRustEditorBackend {
    fn new(stats: Arc<BackendStats>) -> Self {
        Self { stats }
    }
}

impl EditorSyntaxBackend for MiniRustEditorBackend {
    fn name(&self) -> &str {
        "mini-rust-editor"
    }

    fn supports_language(&self, language: SyntaxLanguage) -> bool {
        language == SyntaxLanguage::Rust
    }

    fn parse(
        &mut self,
        language: SyntaxLanguage,
        buf: &TextBuffer,
        old_tree: Option<&dyn EditorSyntaxTree>,
    ) -> Result<Box<dyn EditorSyntaxTree>, EditorError> {
        if language != SyntaxLanguage::Rust {
            return Err(EditorError::HighlightError(format!(
                "mini-rust-editor does not support {}",
                language.as_str()
            )));
        }

        match old_tree {
            Some(prev) => {
                assert!(
                    prev.as_any().downcast_ref::<MiniSyntaxTree>().is_some(),
                    "incremental parse must receive previous MiniSyntaxTree"
                );
                self.stats.incremental_parses.fetch_add(1, Ordering::SeqCst);
            }
            None => {
                self.stats.full_parses.fetch_add(1, Ordering::SeqCst);
            }
        }

        let src = buf.to_text();
        let bytes = src.as_bytes();
        let mut tree = MiniSyntaxTree::new(Arc::clone(&self.stats));
        let root = tree.push_node(None, &src, MiniNodeSpec::named("source_file", 0, src.len()));

        let mut pos = 0;
        while pos < bytes.len() {
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() {
                break;
            }

            if src[pos..].starts_with("//") {
                let end = src[pos..].find('\n').map_or(src.len(), |off| pos + off);
                tree.push_node(
                    Some(root),
                    &src,
                    MiniNodeSpec::named("line_comment", pos, end),
                );
                pos = end;
                continue;
            }

            if src[pos..].starts_with("???") {
                tree.push_node(Some(root), &src, MiniNodeSpec::error(pos, pos + 3));
                pos += 3;
                continue;
            }

            if src[pos..].starts_with("fn ") {
                let fn_start = pos;
                let kw_end = pos + 2;
                pos = kw_end;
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

                let Some(brace_off) = src[pos..].find('{') else {
                    tree.push_node(Some(root), &src, MiniNodeSpec::error(fn_start, src.len()));
                    break;
                };
                let body_open = pos + brace_off;
                let (body_close, missing_close) = match src[body_open..].find('}') {
                    Some(off) => (body_open + off, false),
                    None => (src.len(), true),
                };
                let fn_end = if missing_close {
                    src.len()
                } else {
                    body_close + 1
                };

                let fn_id = tree.push_node(
                    Some(root),
                    &src,
                    MiniNodeSpec::named("function_item", fn_start, fn_end),
                );
                tree.push_node(
                    Some(fn_id),
                    &src,
                    MiniNodeSpec::token("fn", fn_start, kw_end),
                );
                tree.push_node(
                    Some(fn_id),
                    &src,
                    MiniNodeSpec::named("identifier", name_start, name_end).with_field("name"),
                );

                let block_id = tree.push_node(
                    Some(fn_id),
                    &src,
                    MiniNodeSpec::named("block", body_open, fn_end).with_field("body"),
                );

                let mut cur = body_open + 1;
                while cur < body_close {
                    if src[cur..body_close].starts_with("???") {
                        tree.push_node(Some(block_id), &src, MiniNodeSpec::error(cur, cur + 3));
                        cur += 3;
                    } else if bytes[cur].is_ascii_digit() {
                        let num_start = cur;
                        while cur < body_close && bytes[cur].is_ascii_digit() {
                            cur += 1;
                        }
                        tree.push_node(
                            Some(block_id),
                            &src,
                            MiniNodeSpec::named("integer_literal", num_start, cur),
                        );
                    } else if bytes[cur].is_ascii_alphabetic() || bytes[cur] == b'_' {
                        let id_start = cur;
                        while cur < body_close
                            && (bytes[cur].is_ascii_alphanumeric() || bytes[cur] == b'_')
                        {
                            cur += 1;
                        }
                        let id_end = cur;
                        if cur < body_close && bytes[cur] == b'(' {
                            let call_end = src[cur..body_close]
                                .find(')')
                                .map_or(cur + 1, |off| cur + off + 1);
                            let call_id = tree.push_node(
                                Some(block_id),
                                &src,
                                MiniNodeSpec::named("call_expression", id_start, call_end),
                            );
                            tree.push_node(
                                Some(call_id),
                                &src,
                                MiniNodeSpec::named("identifier", id_start, id_end)
                                    .with_field("function"),
                            );
                            cur = call_end;
                        } else {
                            tree.push_node(
                                Some(block_id),
                                &src,
                                MiniNodeSpec::named("identifier", id_start, id_end),
                            );
                        }
                    } else {
                        cur += 1;
                    }
                }

                if missing_close {
                    tree.push_node(Some(block_id), &src, MiniNodeSpec::missing("}", src.len()));
                }

                pos = fn_end;
                continue;
            }

            pos += 1;
        }

        Ok(Box::new(tree))
    }

    fn clone_backend(&self) -> Box<dyn EditorSyntaxBackend> {
        Box::new(self.clone())
    }
}

fn byte_to_point(src: &str, offset: usize) -> EditorSyntaxPoint {
    let prefix = &src.as_bytes()[..offset.min(src.len())];
    let mut row = 0;
    let mut line_start = 0;
    for (idx, &b) in prefix.iter().enumerate() {
        if b == b'\n' {
            row += 1;
            line_start = idx + 1;
        }
    }
    EditorSyntaxPoint::new(row, prefix.len() - line_start)
}

#[test]
fn custom_non_tree_sitter_backend_drives_cst_document_end_to_end() {
    let stats = Arc::new(BackendStats::default());

    // Fail-closed rejection when the custom backend does not support the requested language.
    let rejected = CstDocument::with_backend(
        SyntaxLanguage::Python,
        Box::new(MiniRustEditorBackend::new(Arc::clone(&stats))),
    );
    assert!(
        rejected.is_err(),
        "with_backend must fail closed for unsupported languages"
    );

    let broken_src = "\
// header comment
fn compute() {
    ???
    helper()
    42
}
fn unclosed() {
    tail()
";
    let mut buf = TextBuffer::from_str(broken_src);
    let mut doc = CstDocument::with_backend(
        SyntaxLanguage::Rust,
        Box::new(MiniRustEditorBackend::new(Arc::clone(&stats))),
    )
    .expect("MiniRustEditorBackend supports Rust");

    assert_eq!(doc.language(), SyntaxLanguage::Rust);
    assert_eq!(doc.backend_name(), "mini-rust-editor");
    assert!(doc.syntax_tree().is_none());
    assert!(doc.tree().is_none());

    // 1. Full parse through the custom backend.
    doc.parse_full(&buf).unwrap();
    assert_eq!(stats.full_parses.load(Ordering::SeqCst), 1);
    assert_eq!(stats.incremental_parses.load(Ordering::SeqCst), 0);
    assert!(doc.syntax_tree().is_some());
    assert!(
        doc.tree().is_none(),
        "non-tree-sitter backend must return None from legacy tree() downcast"
    );

    // 2. Error & missing-token collection + limit enforcement.
    assert!(doc.has_errors());
    assert!(doc.collect_errors(0).is_empty());
    assert_eq!(doc.collect_errors(1).len(), 1);
    let errors = doc.collect_errors(8);
    assert_eq!(errors.len(), 2, "expected ERROR marker and missing '}}'");
    assert_eq!(errors[0].kind, "ERROR");
    assert!(!errors[0].is_missing);
    assert_eq!(errors[0].start_line, 2);
    assert_eq!(errors[0].start_col, 4);
    assert_eq!(errors[1].kind, "}");
    assert!(errors[1].is_missing);

    // 3. Multi-line fold extraction.
    let folds = doc.fold_ranges();
    assert!(
        folds
            .iter()
            .any(|f| f.kind == FoldKind::Function && f.start_line == 1 && f.end_line == 5),
        "expected function fold over compute(): {folds:?}"
    );
    assert!(
        folds
            .iter()
            .any(|f| f.kind == FoldKind::Block && f.start_line == 1 && f.end_line == 5),
        "expected block fold over compute() body: {folds:?}"
    );

    // 4. Structural highlighting + viewport range clipping.
    let all_spans = doc.highlight_range(&buf, 0, buf.len_bytes()).unwrap();
    let comment_pos = broken_src.find("// header comment").unwrap();
    let fn_kw_pos = broken_src.find("fn compute").unwrap();
    let compute_pos = broken_src.find("compute").unwrap();
    let helper_pos = broken_src.find("helper").unwrap();
    let num_pos = broken_src.find("42").unwrap();

    assert!(
        all_spans
            .iter()
            .any(|s| s.start == comment_pos && s.kind == CaptureKind::Comment),
        "expected line comment span: {all_spans:?}"
    );
    assert!(
        all_spans
            .iter()
            .any(|s| s.start == fn_kw_pos && s.kind == CaptureKind::Keyword),
        "expected fn keyword span: {all_spans:?}"
    );
    assert!(
        all_spans
            .iter()
            .any(|s| s.start == compute_pos && s.kind == CaptureKind::Function),
        "expected function declaration name highlighted as Function: {all_spans:?}"
    );
    assert!(
        all_spans
            .iter()
            .any(|s| s.start == helper_pos && s.kind == CaptureKind::Function),
        "expected call_expression target highlighted as Function: {all_spans:?}"
    );
    assert!(
        all_spans
            .iter()
            .any(|s| s.start == num_pos && s.kind == CaptureKind::Number),
        "expected integer_literal highlighted as Number: {all_spans:?}"
    );

    let sub_spans = doc
        .highlight_range(&buf, helper_pos + 2, num_pos + 1)
        .unwrap();
    assert_eq!(sub_spans.len(), 2);
    assert_eq!(sub_spans[0].start, helper_pos + 2);
    assert_eq!(sub_spans[0].kind, CaptureKind::Function);
    assert_eq!(sub_spans[1].end, num_pos + 1);
    assert_eq!(sub_spans[1].kind, CaptureKind::Number);

    // 5. Incremental edit (remove `???` and close the trailing `}`):
    let err_pos = buf.to_text().find("???").unwrap();
    let edit1 = CstEdit::from_replace(&buf, err_pos..err_pos + 3, "99").unwrap();
    buf.replace(err_pos..err_pos + 3, "99").unwrap();
    doc.apply_edit(&buf, edit1).unwrap();
    assert_eq!(stats.tree_edits.load(Ordering::SeqCst), 1);
    assert_eq!(stats.incremental_parses.load(Ordering::SeqCst), 1);
    assert_eq!(*stats.last_edit.lock().unwrap(), Some(edit1));
    assert_eq!(doc.collect_errors(8).len(), 1);

    let end = buf.len_bytes();
    doc.apply_edit_and_replace(&mut buf, end..end, "}\n")
        .unwrap();
    assert_eq!(stats.tree_edits.load(Ordering::SeqCst), 2);
    assert_eq!(stats.incremental_parses.load(Ordering::SeqCst), 2);
    assert!(!doc.has_errors());
    assert!(doc.collect_errors(8).is_empty());

    // 5b. Calling apply_edit on an unparsed CstDocument falls back to full parse.
    let fallback_stats = Arc::new(BackendStats::default());
    let mut unparsed = CstDocument::with_backend(
        SyntaxLanguage::Rust,
        Box::new(MiniRustEditorBackend::new(Arc::clone(&fallback_stats))),
    )
    .unwrap();
    let fallback_edit = CstEdit::from_replace(&buf, 0..0, "").unwrap();
    unparsed.apply_edit(&buf, fallback_edit).unwrap();
    assert_eq!(fallback_stats.full_parses.load(Ordering::SeqCst), 1);
    assert_eq!(fallback_stats.incremental_parses.load(Ordering::SeqCst), 0);
    assert_eq!(fallback_stats.tree_edits.load(Ordering::SeqCst), 0);
    assert_eq!(unparsed.fold_ranges(), doc.fold_ranges());

    // 6. Clone preserves backend + tree state independently.
    let mut cloned = doc.clone();
    assert_eq!(cloned.backend_name(), "mini-rust-editor");
    assert_eq!(cloned.fold_ranges(), doc.fold_ranges());
    assert_eq!(
        cloned.highlight_range(&buf, 0, buf.len_bytes()).unwrap(),
        doc.highlight_range(&buf, 0, buf.len_bytes()).unwrap()
    );

    let mut clone_buf = buf.clone();
    let clone_end = clone_buf.len_bytes();
    cloned
        .apply_edit_and_replace(&mut clone_buf, clone_end..clone_end, "???\n")
        .unwrap();
    assert!(cloned.has_errors());
    assert!(
        !doc.has_errors(),
        "editing cloned CstDocument must not mutate original"
    );
}

#[test]
fn tree_sitter_default_and_explicit_backend_preserve_all_language_behaviors() {
    // Legacy SyntaxLanguage::tree_sitter_language remains operational for all languages.
    for lang in [
        SyntaxLanguage::Rust,
        SyntaxLanguage::Python,
        SyntaxLanguage::Json,
    ] {
        assert!(lang.tree_sitter_language().node_kind_count() > 0);
    }

    // Rust: method calls, scoped calls, macro invocations, lifetimes, attributes, and comments.
    let rust_src = "\
// doc
#[inline]
pub fn demo<'a>(x: &'a str) -> usize {
    let n = x.len();
    let m = core::mem::size_of_val(&n);
    println!(\"{} {}\", n, m);
    n + m
}
";
    let rust_buf = TextBuffer::from_str(rust_src);
    let mut default_doc = CstDocument::new(SyntaxLanguage::Rust).unwrap();
    let mut explicit_doc = CstDocument::with_backend(
        SyntaxLanguage::Rust,
        Box::new(TreeSitterEditorBackend::new()),
    )
    .unwrap();
    assert_eq!(default_doc.backend_name(), "tree-sitter");
    assert_eq!(explicit_doc.backend_name(), "tree-sitter");

    default_doc.parse_full(&rust_buf).unwrap();
    explicit_doc.parse_full(&rust_buf).unwrap();

    assert!(default_doc.tree().is_some());
    assert!(explicit_doc.tree().is_some());
    assert_eq!(
        default_doc.tree().unwrap().root_node().to_sexp(),
        explicit_doc.tree().unwrap().root_node().to_sexp()
    );
    assert_eq!(default_doc.fold_ranges(), explicit_doc.fold_ranges());

    let spans_a = default_doc
        .highlight_range(&rust_buf, 0, rust_buf.len_bytes())
        .unwrap();
    let spans_b = explicit_doc
        .highlight_range(&rust_buf, 0, rust_buf.len_bytes())
        .unwrap();
    assert_eq!(spans_a, spans_b);

    let len_pos = rust_src.find("len").unwrap();
    let size_of_pos = rust_src.find("size_of_val").unwrap();
    let println_pos = rust_src.find("println").unwrap();
    assert!(
        spans_a
            .iter()
            .any(|s| s.start == len_pos && s.kind == CaptureKind::Function)
    );
    assert!(
        spans_a
            .iter()
            .any(|s| s.start == size_of_pos && s.kind == CaptureKind::Function)
    );
    assert!(
        spans_a
            .iter()
            .any(|s| s.start == println_pos && s.kind == CaptureKind::Macro)
    );

    // Python: class name, method call attribute, function definition.
    let py_src = "\
@decorator
class Solver:
    def run(self, obj):
        return obj.solve(1)
";
    let py_buf = TextBuffer::from_str(py_src);
    let mut py_default = CstDocument::new(SyntaxLanguage::Python).unwrap();
    let mut py_explicit = CstDocument::with_backend(
        SyntaxLanguage::Python,
        Box::new(TreeSitterEditorBackend::default()),
    )
    .unwrap();
    py_default.parse_full(&py_buf).unwrap();
    py_explicit.parse_full(&py_buf).unwrap();
    let py_spans = py_default
        .highlight_range(&py_buf, 0, py_buf.len_bytes())
        .unwrap();
    assert_eq!(
        py_spans,
        py_explicit
            .highlight_range(&py_buf, 0, py_buf.len_bytes())
            .unwrap()
    );
    assert!(
        py_spans
            .iter()
            .any(|s| s.start == py_src.find("Solver").unwrap() && s.kind == CaptureKind::Type)
    );
    assert!(
        py_spans
            .iter()
            .any(|s| s.start == py_src.find("solve").unwrap() && s.kind == CaptureKind::Function)
    );

    // JSON: pair key vs value string distinction.
    let json_src = "{\n  \"mode\": \"fast\",\n  \"count\": 7\n}\n";
    let json_buf = TextBuffer::from_str(json_src);
    let mut json_doc = CstDocument::new(SyntaxLanguage::Json).unwrap();
    json_doc.parse_full(&json_buf).unwrap();
    let json_spans = json_doc
        .highlight_range(&json_buf, 0, json_buf.len_bytes())
        .unwrap();
    let key_pos = json_src.find("\"mode\"").unwrap();
    let val_pos = json_src.find("\"fast\"").unwrap();
    assert!(
        json_spans
            .iter()
            .any(|s| s.start == key_pos && s.kind == CaptureKind::Attribute)
    );
    assert!(
        json_spans
            .iter()
            .any(|s| s.start == val_pos && s.kind == CaptureKind::String)
    );

    // Large real-world file parity: default vs explicit TreeSitterEditorBackend vs Clone.
    let studio_src =
        include_str!("../../../../host/desktop-studio/src/lib.rs").replace("\r\n", "\n");
    let studio_buf = TextBuffer::from_str(&studio_src);
    let mut studio_default = CstDocument::new(SyntaxLanguage::Rust).unwrap();
    let mut studio_explicit = CstDocument::with_backend(
        SyntaxLanguage::Rust,
        Box::new(TreeSitterEditorBackend::new()),
    )
    .unwrap();
    studio_default.parse_full(&studio_buf).unwrap();
    studio_explicit.parse_full(&studio_buf).unwrap();
    let studio_cloned = studio_default.clone();

    assert_eq!(studio_default.fold_ranges(), studio_explicit.fold_ranges());
    assert_eq!(studio_default.fold_ranges(), studio_cloned.fold_ranges());
    let vp_start = studio_src.len() / 3;
    let vp_end = (vp_start + 4096).min(studio_buf.len_bytes());
    let vp_default = studio_default
        .highlight_range(&studio_buf, vp_start, vp_end)
        .unwrap();
    assert!(!vp_default.is_empty());
    assert_eq!(
        vp_default,
        studio_explicit
            .highlight_range(&studio_buf, vp_start, vp_end)
            .unwrap()
    );
    assert_eq!(
        vp_default,
        studio_cloned
            .highlight_range(&studio_buf, vp_start, vp_end)
            .unwrap()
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

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Checks whether `bytes[i..]` begins a Rust raw string (`r"..."`, `r#"..."#`,
/// `br#"..."#`, `cr#"..."#`) and returns `(consumed_prefix_len, hash_count)`.
fn match_raw_string_start(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    if i > 0 && is_ident_byte(bytes[i - 1]) {
        return None;
    }
    let r_pos = match bytes[i] {
        b'r' => i,
        b'b' | b'c' if i + 1 < bytes.len() && bytes[i + 1] == b'r' => i + 1,
        _ => return None,
    };
    let mut j = r_pos + 1;
    while j < bytes.len() && bytes[j] == b'#' {
        j += 1;
    }
    if j < bytes.len() && bytes[j] == b'"' {
        Some((j + 1 - i, j - (r_pos + 1)))
    } else {
        None
    }
}

/// Checks whether `source[i..]` begins a Rust byte or char literal (`b'"'`,
/// `b'\''`, `'"'`, `'\''`, `'\u{22}'`) without mistaking lifetimes (`'a`) for
/// literals, and returns its byte length if so.
fn match_char_or_byte_literal(source: &str, i: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let quote_pos = if bytes[i] == b'b'
        && (i == 0 || !is_ident_byte(bytes[i - 1]))
        && i + 1 < bytes.len()
        && bytes[i + 1] == b'\''
    {
        i + 1
    } else if bytes[i] == b'\'' {
        i
    } else {
        return None;
    };

    let mut j = quote_pos + 1;
    if j >= bytes.len() || bytes[j] == b'\n' {
        return None;
    }
    if bytes[j] == b'\\' {
        j += 2;
        while j < bytes.len() && bytes[j] != b'\n' {
            if bytes[j] == b'\'' {
                return Some(j + 1 - i);
            }
            j += 1;
        }
        return None;
    }

    let ch = source[j..].chars().next()?;
    if ch == '\'' || ch == '\n' {
        return None;
    }
    let close = j + ch.len_utf8();
    if close < bytes.len() && bytes[close] == b'\'' {
        Some(close + 1 - i)
    } else {
        None
    }
}

/// Strips `//` line comments, nested `/* ... */` block comments, char/byte
/// literals, normal strings, and raw strings (`r#"..."#`, `br#"..."#`,
/// `cr#"..."#`) while preserving line numbers so doc comments or literals
/// mentioning `tree_sitter` do not cause false positives, while any real
/// `tree_sitter` import or path outside `src/syntax.rs` is caught immediately.
fn strip_comments_and_strings(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    let mut block_depth = 0usize;
    let mut in_string = false;
    let mut raw_string_hashes: Option<usize> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            lines.push(std::mem::take(&mut cur));
            i += 1;
            continue;
        }
        if block_depth > 0 {
            if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if i + 1 < bytes.len() && b == b'*' && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(hashes) = raw_string_hashes {
            if b == b'"'
                && i + 1 + hashes <= bytes.len()
                && bytes[i + 1..i + 1 + hashes].iter().all(|&c| c == b'#')
            {
                raw_string_hashes = None;
                i += 1 + hashes;
            } else {
                i += 1;
            }
            continue;
        }
        if in_string {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }
        if let Some((prefix_len, hashes)) = match_raw_string_start(bytes, i) {
            raw_string_hashes = Some(hashes);
            cur.push(' ');
            i += prefix_len;
            continue;
        }
        if let Some(lit_len) = match_char_or_byte_literal(source, i) {
            cur.push(' ');
            i += lit_len;
            continue;
        }
        if b == b'"' {
            in_string = true;
            cur.push(' ');
            i += 1;
            continue;
        }
        cur.push(b as char);
        i += 1;
    }
    lines.push(cur);
    lines
}

#[test]
fn strip_comments_and_strings_handles_char_byte_and_raw_string_literals() {
    let sample = concat!(
        "fn demo<'a>(x: &'a str) {\n",
        "    let _q = '\"';\n",
        "    let _bq = b'\"';\n",
        "    let _esc = '\\'';\n",
        "    let _raw = r#\"contains \" and tree_sitter::Parser\"#;\n",
        "    let _braw = br##\"contains \"# and tree_sitter::Tree\"##;\n",
        "    let _c = \"tree_sitter::Node\"; // tree_sitter::Language\n",
        "    /* nested /* tree_sitter::Point */ tree_sitter::InputEdit */\n",
        "    let _leak = tree_sitter::Parser::new();\n",
        "}\n",
    );
    let stripped = strip_comments_and_strings(sample);
    assert_eq!(stripped.len(), sample.lines().count() + 1);
    for (idx, line) in stripped.iter().enumerate() {
        if idx == 8 {
            assert!(
                line.contains("tree_sitter::"),
                "code after char/byte/raw-string literals must not be hidden: {line:?}"
            );
        } else {
            assert!(
                !line.contains("tree_sitter::"),
                "comment or string on line {} should be stripped: {line:?}",
                idx + 1
            );
        }
    }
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
        files.len() >= 15,
        "expected code-editor source/test/example files, found {}",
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
        let stripped_lines = strip_comments_and_strings(&text);
        for (idx, (raw_line, code)) in text.lines().zip(stripped_lines.iter()).enumerate() {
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
