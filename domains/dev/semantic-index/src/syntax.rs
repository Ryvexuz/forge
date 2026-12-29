//! Replaceable syntax parsing facade (`semantic_index::syntax`, Node 3.26, GAP3-10).
//!
//! All direct `tree-sitter` and `tree-sitter-{rust,python,json}` imports in
//! `semantic-index` are isolated to this module behind Broadsword-owned types
//! ([`SyntaxBackend`], [`SyntaxTree`], [`SyntaxNode`], [`SyntaxSpan`]).
//!
//! [`TreeSitterBackend`] is the default implementation. Callers and tests can
//! supply any custom [`SyntaxBackend`] (using [`SyntaxTreeBuilder`]) to drive
//! [`crate::CstIndex`], [`crate::SemanticIndex::build_with_backend`], or
//! [`crate::RustWorkspaceIndex::load_with_backend`] without touching
//! `tree-sitter`.

use std::{borrow::Cow, collections::HashMap};

use crate::lexer::Lang;

/// Byte range and zero-based `(row, column)` bounds of a syntax node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyntaxSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_row: usize,
    pub start_column: usize,
    pub end_row: usize,
    pub end_column: usize,
}

impl SyntaxSpan {
    /// Creates a span from byte offsets and zero-based start/end `(row, column)` coordinates.
    #[must_use]
    pub const fn new(
        start_byte: usize,
        end_byte: usize,
        start_row: usize,
        start_column: usize,
        end_row: usize,
        end_column: usize,
    ) -> Self {
        Self {
            start_byte,
            end_byte,
            start_row,
            start_column,
            end_row,
            end_column,
        }
    }

    /// Computes a [`SyntaxSpan`] from UTF-8 byte offsets in `src`.
    ///
    /// Out-of-bounds offsets are clamped to `src.len()`. Useful for custom
    /// [`SyntaxBackend`] implementations that work on byte slices.
    #[must_use]
    pub fn from_bytes(src: &str, start_byte: usize, end_byte: usize) -> Self {
        let len = src.len();
        let start = start_byte.min(len);
        let end = end_byte.min(len).max(start);
        let (start_row, start_column) = byte_to_row_col(src, start);
        let (end_row, end_column) = byte_to_row_col(src, end);
        Self {
            start_byte: start,
            end_byte: end,
            start_row,
            start_column,
            end_row,
            end_column,
        }
    }
}

fn byte_to_row_col(src: &str, offset: usize) -> (usize, usize) {
    let prefix = &src.as_bytes()[..offset.min(src.len())];
    let mut row = 0;
    let mut line_start = 0;
    for (i, &b) in prefix.iter().enumerate() {
        if b == b'\n' {
            row += 1;
            line_start = i + 1;
        }
    }
    (row, prefix.len() - line_start)
}

/// No node, in the `u32` links of [`SyntaxNodeData`].
const NONE: u32 = u32::MAX;
const NAMED: u8 = 1;
const EXTRA: u8 = 2;
const ERROR: u8 = 4;
const MISSING: u8 = 8;

/// One stored node. A large workspace holds tens of millions, so kinds and
/// field names are table indexes and positions and links are `u32`.
#[derive(Debug, Clone, Copy)]
struct SyntaxNodeData {
    kind: u16,
    /// One more than the field name's table index; zero for none.
    field: u16,
    flags: u8,
    start_byte: u32,
    end_byte: u32,
    start_row: u32,
    start_column: u32,
    end_row: u32,
    end_column: u32,
    parent: u32,
    first_child: u32,
    last_child: u32,
    prev_sibling: u32,
    next_sibling: u32,
}

const _: () = assert!(std::mem::size_of::<SyntaxNodeData>() <= 52);

/// The distinct kind and field names of one tree.
#[derive(Debug, Clone, Default)]
struct Names {
    list: Vec<Cow<'static, str>>,
    ids: HashMap<Cow<'static, str>, u16>,
}

impl Names {
    fn id(&mut self, name: &str) -> Option<u16> {
        if let Some(&id) = self.ids.get(name) {
            return Some(id);
        }
        let id = u16::try_from(self.list.len())
            .ok()
            .filter(|&id| id < u16::MAX)?;
        self.list.push(Cow::Owned(name.to_owned()));
        self.ids.insert(Cow::Owned(name.to_owned()), id);
        Some(id)
    }
}

/// Parameters describing one node pushed into a [`SyntaxTreeBuilder`].
#[derive(Debug, Clone)]
pub struct SyntaxNodeSpec {
    pub kind: Cow<'static, str>,
    pub field_name: Option<Cow<'static, str>>,
    pub span: SyntaxSpan,
    pub is_named: bool,
    pub is_extra: bool,
    pub is_error: bool,
    pub is_missing: bool,
}

impl SyntaxNodeSpec {
    /// Creates a named syntax node specification.
    #[must_use]
    pub fn named(kind: impl Into<Cow<'static, str>>, span: SyntaxSpan) -> Self {
        Self {
            kind: kind.into(),
            field_name: None,
            span,
            is_named: true,
            is_extra: false,
            is_error: false,
            is_missing: false,
        }
    }

    /// Creates an anonymous/punctuation token node specification.
    #[must_use]
    pub fn token(kind: impl Into<Cow<'static, str>>, span: SyntaxSpan) -> Self {
        Self {
            kind: kind.into(),
            field_name: None,
            span,
            is_named: false,
            is_extra: false,
            is_error: false,
            is_missing: false,
        }
    }

    /// Attaches a parent-relative grammar field name (e.g. `"name"`, `"body"`).
    #[must_use]
    pub fn with_field(mut self, field: impl Into<Cow<'static, str>>) -> Self {
        self.field_name = Some(field.into());
        self
    }

    #[must_use]
    pub const fn with_extra(mut self, is_extra: bool) -> Self {
        self.is_extra = is_extra;
        self
    }

    #[must_use]
    pub const fn with_error(mut self, is_error: bool) -> Self {
        self.is_error = is_error;
        self
    }

    #[must_use]
    pub const fn with_missing(mut self, is_missing: bool) -> Self {
        self.is_missing = is_missing;
        self
    }
}

/// Builder for assembling a backend-agnostic [`SyntaxTree`] in pre-order.
#[derive(Debug, Clone)]
pub struct SyntaxTreeBuilder {
    backend_name: Cow<'static, str>,
    nodes: Vec<SyntaxNodeData>,
    names: Names,
    stack: Vec<usize>,
    /// A position, node or name count did not fit its stored width.
    too_large: bool,
}

impl SyntaxTreeBuilder {
    /// Starts a new tree attributed to `backend_name`.
    #[must_use]
    pub fn new(backend_name: impl Into<Cow<'static, str>>) -> Self {
        Self {
            backend_name: backend_name.into(),
            nodes: Vec::new(),
            names: Names::default(),
            stack: Vec::new(),
            too_large: false,
        }
    }

    /// Opens a node as the next child of the current top of stack (or as root).
    /// Must be paired with [`finish_node`](Self::finish_node).
    pub fn start_node(&mut self, spec: SyntaxNodeSpec) -> usize {
        let flag = |on: bool, bit: u8| if on { bit } else { 0 };
        let flags = flag(spec.is_named, NAMED)
            | flag(spec.is_extra, EXTRA)
            | flag(spec.is_error, ERROR)
            | flag(spec.is_missing, MISSING);
        self.start(&spec.kind, spec.field_name.as_deref(), spec.span, flags)
    }

    /// The same without names of its own: most trees have few of them, but very many nodes.
    fn start(&mut self, kind: &str, field: Option<&str>, span: SyntaxSpan, flags: u8) -> usize {
        let idx = self.nodes.len();
        let id = self.narrow(idx);
        let parent = self.stack.last().copied();
        let prev_sibling = parent.map_or(NONE, |p| self.nodes[p].last_child);
        if prev_sibling != NONE {
            self.nodes[prev_sibling as usize].next_sibling = id;
        }
        if let Some(p) = parent {
            if self.nodes[p].first_child == NONE {
                self.nodes[p].first_child = id;
            }
            self.nodes[p].last_child = id;
        }
        let kind = self.names.id(kind);
        let field = field.map(|name| self.names.id(name));
        self.too_large |= kind.is_none() || field == Some(None);
        let node = SyntaxNodeData {
            kind: kind.unwrap_or(0),
            field: field.flatten().map_or(0, |id| id + 1),
            flags,
            start_byte: self.narrow(span.start_byte),
            end_byte: self.narrow(span.end_byte),
            start_row: self.narrow(span.start_row),
            start_column: self.narrow(span.start_column),
            end_row: self.narrow(span.end_row),
            end_column: self.narrow(span.end_column),
            parent: parent.map_or(NONE, |p| self.narrow(p)),
            first_child: NONE,
            last_child: NONE,
            prev_sibling,
            next_sibling: NONE,
        };
        self.nodes.push(node);
        self.stack.push(idx);
        idx
    }

    fn narrow(&mut self, value: usize) -> u32 {
        match u32::try_from(value) {
            Ok(value) if value != NONE => value,
            _ => {
                self.too_large = true;
                0
            }
        }
    }

    /// Closes the most recently started node.
    pub fn finish_node(&mut self) {
        self.stack.pop();
    }

    /// Pushes a leaf node with no children.
    pub fn leaf(&mut self, spec: SyntaxNodeSpec) -> usize {
        let id = self.start_node(spec);
        self.finish_node();
        id
    }

    /// Finalizes the tree. Fails if no root node was added or any node was left unclosed.
    pub fn finish(mut self) -> Result<SyntaxTree, String> {
        if self.too_large {
            return Err("source is too large for a SyntaxTree".into());
        }
        if self.nodes.is_empty() {
            return Err("cannot build empty SyntaxTree".into());
        }
        if !self.stack.is_empty() {
            return Err(format!(
                "SyntaxTreeBuilder finished with {} unclosed node(s)",
                self.stack.len()
            ));
        }
        self.nodes.shrink_to_fit();
        Ok(SyntaxTree {
            backend_name: self.backend_name,
            nodes: self.nodes,
            names: self.names.list,
        })
    }
}

/// Backend-agnostic concrete syntax tree owned by Broadsword.
#[derive(Debug, Clone)]
pub struct SyntaxTree {
    backend_name: Cow<'static, str>,
    nodes: Vec<SyntaxNodeData>,
    names: Vec<Cow<'static, str>>,
}

impl SyntaxTree {
    /// Name of the [`SyntaxBackend`] that produced this tree.
    #[must_use]
    pub fn backend_name(&self) -> &str {
        &self.backend_name
    }

    /// Total number of syntax nodes in the tree.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Root node of the syntax tree.
    #[must_use]
    pub fn root_node(&self) -> SyntaxNode<'_> {
        SyntaxNode { tree: self, id: 0 }
    }

    /// Number of error or missing nodes reported by the parser.
    #[must_use]
    pub fn error_count(&self) -> usize {
        self.nodes
            .iter()
            .filter(|n| n.flags & (ERROR | MISSING) != 0)
            .count()
    }

    /// Visits every node in pre-order.
    pub fn for_each_node<'a>(&'a self, mut f: impl FnMut(SyntaxNode<'a>)) {
        for id in 0..self.nodes.len() {
            f(SyntaxNode { tree: self, id });
        }
    }
}

/// Lightweight handle to a node inside a [`SyntaxTree`].
#[derive(Clone, Copy)]
pub struct SyntaxNode<'a> {
    tree: &'a SyntaxTree,
    id: usize,
}

impl std::fmt::Debug for SyntaxNode<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyntaxNode")
            .field("id", &self.id)
            .field("kind", &self.kind())
            .field("field_name", &self.field_name())
            .field("span", &self.span())
            .finish()
    }
}

impl<'a> SyntaxNode<'a> {
    fn data(self) -> &'a SyntaxNodeData {
        &self.tree.nodes[self.id]
    }

    /// Unique identifier of this node within its owning [`SyntaxTree`].
    #[must_use]
    pub const fn id(self) -> usize {
        self.id
    }

    /// Grammar node kind (e.g. `"function_item"`, `"identifier"`).
    #[must_use]
    pub fn kind(self) -> &'a str {
        &self.tree.names[usize::from(self.data().kind)]
    }

    /// Parent-relative grammar field name, if any.
    #[must_use]
    pub fn field_name(self) -> Option<&'a str> {
        let field = usize::from(self.data().field).checked_sub(1)?;
        Some(&self.tree.names[field])
    }

    /// Byte and `(row, column)` span of this node.
    #[must_use]
    pub fn span(self) -> SyntaxSpan {
        let data = self.data();
        SyntaxSpan {
            start_byte: data.start_byte as usize,
            end_byte: data.end_byte as usize,
            start_row: data.start_row as usize,
            start_column: data.start_column as usize,
            end_row: data.end_row as usize,
            end_column: data.end_column as usize,
        }
    }

    #[must_use]
    pub fn start_byte(self) -> usize {
        self.data().start_byte as usize
    }

    #[must_use]
    pub fn end_byte(self) -> usize {
        self.data().end_byte as usize
    }

    #[must_use]
    pub fn start_row(self) -> usize {
        self.data().start_row as usize
    }

    #[must_use]
    pub fn start_column(self) -> usize {
        self.data().start_column as usize
    }

    #[must_use]
    pub fn end_row(self) -> usize {
        self.data().end_row as usize
    }

    #[must_use]
    pub fn end_column(self) -> usize {
        self.data().end_column as usize
    }

    /// Slice of `src` covered by this node's byte range.
    #[must_use]
    pub fn text(self, src: &str) -> &str {
        src.get(self.start_byte()..self.end_byte()).unwrap_or("")
    }

    #[must_use]
    pub fn is_named(self) -> bool {
        self.data().flags & NAMED != 0
    }

    #[must_use]
    pub fn is_extra(self) -> bool {
        self.data().flags & EXTRA != 0
    }

    #[must_use]
    pub fn is_error(self) -> bool {
        self.data().flags & ERROR != 0
    }

    #[must_use]
    pub fn is_missing(self) -> bool {
        self.data().flags & MISSING != 0
    }

    fn linked(self, id: u32) -> Option<Self> {
        (id != NONE).then_some(Self {
            tree: self.tree,
            id: id as usize,
        })
    }

    #[must_use]
    pub fn parent(self) -> Option<Self> {
        self.linked(self.data().parent)
    }

    #[must_use]
    pub fn prev_sibling(self) -> Option<Self> {
        self.linked(self.data().prev_sibling)
    }

    #[must_use]
    pub fn next_sibling(self) -> Option<Self> {
        self.linked(self.data().next_sibling)
    }

    #[must_use]
    pub fn first_child(self) -> Option<Self> {
        self.linked(self.data().first_child)
    }

    /// Returns the `index`-th direct child (including anonymous tokens).
    #[must_use]
    pub fn child(self, index: usize) -> Option<Self> {
        self.children().nth(index)
    }

    /// Iterator over all direct children (named and anonymous).
    #[must_use]
    pub fn children(self) -> SyntaxChildren<'a> {
        SyntaxChildren {
            tree: self.tree,
            next: self.first_child().map(|child| child.id),
        }
    }

    /// Iterator over direct named children.
    pub fn named_children(self) -> impl Iterator<Item = Self> + 'a {
        self.children().filter(|c| c.is_named())
    }

    /// Returns the first direct child attached to `field_name`.
    #[must_use]
    pub fn child_by_field_name(self, field_name: &str) -> Option<Self> {
        self.children().find(|c| c.field_name() == Some(field_name))
    }

    /// Deepest descendant whose byte range covers `[start, end]`.
    #[must_use]
    pub fn descendant_for_byte_range(self, start: usize, end: usize) -> Option<Self> {
        if !span_contains(self.span(), start, end) {
            return None;
        }
        let mut cur = self;
        loop {
            let next = cur
                .children()
                .find(|child| span_contains(child.span(), start, end));
            match next {
                Some(child) => cur = child,
                None => return Some(cur),
            }
        }
    }
}

fn span_contains(span: SyntaxSpan, start: usize, end: usize) -> bool {
    if start > end {
        return false;
    }
    if start == end {
        if span.start_byte < span.end_byte {
            span.start_byte <= start && start < span.end_byte
        } else {
            span.start_byte == start
        }
    } else {
        span.start_byte <= start && end <= span.end_byte
    }
}

/// Iterator over direct children of a [`SyntaxNode`].
#[derive(Clone)]
pub struct SyntaxChildren<'a> {
    tree: &'a SyntaxTree,
    next: Option<usize>,
}

impl<'a> Iterator for SyntaxChildren<'a> {
    type Item = SyntaxNode<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let node = SyntaxNode {
            tree: self.tree,
            id: self.next?,
        };
        self.next = node.next_sibling().map(|next| next.id);
        Some(node)
    }
}

/// Replaceable CST parsing backend behind Broadsword's semantic index.
pub trait SyntaxBackend: Send + Sync {
    /// Human-readable backend identifier (e.g. `"tree-sitter"`).
    fn name(&self) -> &'static str;

    /// Returns `true` when this backend can parse `lang`.
    fn supports_lang(&self, lang: Lang) -> bool;

    /// Parses `src` as `lang` into a backend-agnostic [`SyntaxTree`].
    fn parse(&self, lang: Lang, src: &str) -> Result<SyntaxTree, String>;
}

/// Default [`SyntaxBackend`] backed by `tree-sitter` (MIT) for Rust, Python,
/// and JSON.
#[derive(Debug, Clone, Copy, Default)]
pub struct TreeSitterBackend;

impl TreeSitterBackend {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SyntaxBackend for TreeSitterBackend {
    fn name(&self) -> &'static str {
        "tree-sitter"
    }

    fn supports_lang(&self, lang: Lang) -> bool {
        matches!(lang, Lang::Rust | Lang::Python | Lang::Json)
    }

    fn parse(&self, lang: Lang, src: &str) -> Result<SyntaxTree, String> {
        let ts_lang: tree_sitter::Language = match lang {
            Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
            Lang::Python => tree_sitter_python::LANGUAGE.into(),
            Lang::Json => tree_sitter_json::LANGUAGE.into(),
            Lang::Ll => {
                return Err(format!(
                    "syntax backend `{}` does not support language {lang:?}",
                    self.name()
                ));
            }
        };

        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&ts_lang)
            .map_err(|e| format!("tree-sitter language error: {e}"))?;
        let tree = parser
            .parse(src, None)
            .ok_or_else(|| "tree-sitter parse failed".to_string())?;
        lower_tree_sitter(&tree)
    }
}

fn lower_tree_sitter(tree: &tree_sitter::Tree) -> Result<SyntaxTree, String> {
    let mut builder = SyntaxTreeBuilder::new("tree-sitter");
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        let start = node.start_position();
        let end = node.end_position();
        let flag = |on: bool, bit: u8| if on { bit } else { 0 };
        let flags = flag(node.is_named(), NAMED)
            | flag(node.is_extra(), EXTRA)
            | flag(node.is_error(), ERROR)
            | flag(node.is_missing(), MISSING);
        let span = SyntaxSpan {
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            start_row: start.row,
            start_column: start.column,
            end_row: end.row,
            end_column: end.column,
        };
        builder.start(node.kind(), cursor.field_name(), span, flags);
        if cursor.goto_first_child() {
            continue;
        }
        builder.finish_node();
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return builder.finish();
            }
            builder.finish_node();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_sitter_backend_lowers_rust_python_and_json() {
        let backend = TreeSitterBackend::new();
        assert_eq!(backend.name(), "tree-sitter");
        assert!(backend.supports_lang(Lang::Rust));
        assert!(backend.supports_lang(Lang::Python));
        assert!(backend.supports_lang(Lang::Json));
        assert!(!backend.supports_lang(Lang::Ll));

        let rust_src = "pub fn add(a: i32, b: i32) -> i32 { a + b }";
        let tree = backend.parse(Lang::Rust, rust_src).unwrap();
        assert_eq!(tree.backend_name(), "tree-sitter");
        assert_eq!(tree.error_count(), 0);
        let root = tree.root_node();
        assert_eq!(root.kind(), "source_file");
        let fn_item = root.named_children().next().unwrap();
        assert_eq!(fn_item.kind(), "function_item");
        let name = fn_item.child_by_field_name("name").unwrap();
        assert_eq!(name.text(rust_src), "add");
        assert_eq!(
            root.descendant_for_byte_range(7, 7)
                .map(|n| n.text(rust_src)),
            Some("add")
        );

        let py_tree = backend
            .parse(Lang::Python, "def hi():\n    return 1\n")
            .unwrap();
        assert_eq!(py_tree.root_node().kind(), "module");

        let json_tree = backend.parse(Lang::Json, "{\"k\": 1}").unwrap();
        assert_eq!(json_tree.root_node().kind(), "document");

        assert!(backend.parse(Lang::Ll, "fn @main() {}").is_err());
    }

    #[test]
    fn builder_rejects_empty_and_unclosed_trees() {
        assert!(SyntaxTreeBuilder::new("custom").finish().is_err());
        let mut b = SyntaxTreeBuilder::new("custom");
        b.start_node(SyntaxNodeSpec::named("root", SyntaxSpan::default()));
        assert!(b.finish().is_err());
    }
}
