//! Replaceable editor CST parsing facade (`code_editor::syntax`, GAP4-06).
//!
//! All direct `tree-sitter` and `tree-sitter-{rust,python,json}` imports in
//! `code-editor` are isolated to this module behind Broadsword-owned types
//! ([`EditorSyntaxBackend`], [`EditorSyntaxTree`], [`EditorSyntaxCursor`],
//! [`EditorSyntaxNode`], [`EditorSyntaxPoint`]).
//!
//! [`TreeSitterEditorBackend`] is the default implementation used by
//! [`CstDocument::new`]. Callers and tests can supply any custom
//! [`EditorSyntaxBackend`] via [`CstDocument::with_backend`] without touching
//! `tree-sitter`.

use std::any::Any;
use std::borrow::Cow;

use tree_sitter::{InputEdit, Language, Node, Parser, Point, Tree, TreeCursor};

use crate::buffer::TextBuffer;
use crate::cst::{CstDocument, CstEdit, SyntaxLanguage};
use crate::error::EditorError;

/// Zero-based `(row, byte_column)` position in a syntax tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EditorSyntaxPoint {
    pub row: usize,
    pub column: usize,
}

impl EditorSyntaxPoint {
    /// Creates a zero-based `(row, column)` syntax point.
    #[must_use]
    pub const fn new(row: usize, column: usize) -> Self {
        Self { row, column }
    }
}

/// Backend-agnostic snapshot of a concrete syntax node at a cursor position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorSyntaxNode<'a> {
    pub id: usize,
    pub kind: Cow<'a, str>,
    pub field_name: Option<Cow<'a, str>>,
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_position: EditorSyntaxPoint,
    pub end_position: EditorSyntaxPoint,
    pub is_named: bool,
    pub is_error: bool,
    pub is_missing: bool,
    pub has_error: bool,
    pub child_count: usize,
}

impl<'a> EditorSyntaxNode<'a> {
    #[must_use]
    pub const fn id(&self) -> usize {
        self.id
    }

    #[must_use]
    pub fn kind(&self) -> &str {
        &self.kind
    }

    #[must_use]
    pub fn kind_cow(&self) -> Cow<'a, str> {
        self.kind.clone()
    }

    /// Optional grammar field name assigned to this node by its parent.
    ///
    /// Highlight classification relies on `field_name` for non-repeating fields
    /// (`name`, `function`, `field`, `macro`, `attribute`, `key`).
    #[must_use]
    pub fn field_name(&self) -> Option<&str> {
        self.field_name.as_deref()
    }

    #[must_use]
    pub const fn start_byte(&self) -> usize {
        self.start_byte
    }

    #[must_use]
    pub const fn end_byte(&self) -> usize {
        self.end_byte
    }

    #[must_use]
    pub const fn start_position(&self) -> EditorSyntaxPoint {
        self.start_position
    }

    #[must_use]
    pub const fn end_position(&self) -> EditorSyntaxPoint {
        self.end_position
    }

    #[must_use]
    pub const fn is_named(&self) -> bool {
        self.is_named
    }

    #[must_use]
    pub const fn is_error(&self) -> bool {
        self.is_error
    }

    #[must_use]
    pub const fn is_missing(&self) -> bool {
        self.is_missing
    }

    #[must_use]
    pub const fn has_error(&self) -> bool {
        self.has_error
    }

    #[must_use]
    pub const fn child_count(&self) -> usize {
        self.child_count
    }
}

/// Stateful depth-first cursor over an [`EditorSyntaxTree`].
pub trait EditorSyntaxCursor<'a> {
    /// Returns metadata for the node currently focused by the cursor.
    fn node(&self) -> EditorSyntaxNode<'a>;

    /// Moves the cursor to the first child of the current node.
    fn goto_first_child(&mut self) -> bool;

    /// Moves the cursor to the next sibling of the current node.
    fn goto_next_sibling(&mut self) -> bool;

    /// Moves the cursor to the parent of the current node.
    fn goto_parent(&mut self) -> bool;
}

/// Backend-agnostic concrete syntax tree owned by [`CstDocument`].
pub trait EditorSyntaxTree: Send + Sync {
    /// Returns metadata for the root node of this syntax tree.
    fn root_node(&self) -> EditorSyntaxNode<'_>;

    /// Creates a depth-first cursor positioned at the root node.
    fn walk(&self) -> Box<dyn EditorSyntaxCursor<'_> + '_>;

    /// Applies an incremental edit descriptor to this tree before reparsing.
    fn edit(&mut self, edit: CstEdit);

    /// Clones this syntax tree into a new boxed trait object.
    fn clone_tree(&self) -> Box<dyn EditorSyntaxTree>;

    /// Exposes `Any` for backend-specific downcasting (e.g. legacy [`CstDocument::tree`]).
    fn as_any(&self) -> &dyn Any;
}

/// Replaceable incremental CST parsing backend behind [`CstDocument`].
pub trait EditorSyntaxBackend: Send + Sync {
    /// Human-readable backend identifier (e.g. `"tree-sitter"`).
    fn name(&self) -> &str;

    /// Returns `true` when this backend can parse `language`.
    fn supports_language(&self, language: SyntaxLanguage) -> bool;

    /// Parses `buf` for `language`, optionally reusing an already-edited `old_tree`.
    fn parse(
        &mut self,
        language: SyntaxLanguage,
        buf: &TextBuffer,
        old_tree: Option<&dyn EditorSyntaxTree>,
    ) -> Result<Box<dyn EditorSyntaxTree>, EditorError>;

    /// Clones this backend into a new boxed trait object for [`CstDocument::clone`].
    fn clone_backend(&self) -> Box<dyn EditorSyntaxBackend>;
}

/// Default [`EditorSyntaxBackend`] backed by `tree-sitter` (`MIT`) for Rust,
/// Python, and JSON.
pub struct TreeSitterEditorBackend {
    parser: Parser,
    configured_language: Option<SyntaxLanguage>,
}

impl std::fmt::Debug for TreeSitterEditorBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TreeSitterEditorBackend")
            .field("configured_language", &self.configured_language)
            .finish()
    }
}

impl Default for TreeSitterEditorBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for TreeSitterEditorBackend {
    fn clone(&self) -> Self {
        let mut parser = Parser::new();
        let mut configured_language = None;
        if let Some(lang) = self.configured_language
            && parser.set_language(&lang.tree_sitter_language()).is_ok()
        {
            configured_language = Some(lang);
        }
        Self {
            parser,
            configured_language,
        }
    }
}

impl TreeSitterEditorBackend {
    /// Creates a `tree-sitter` syntax backend that configures grammars on demand.
    #[must_use]
    pub fn new() -> Self {
        Self {
            parser: Parser::new(),
            configured_language: None,
        }
    }

    /// Creates a `tree-sitter` syntax backend pre-configured for `language`.
    pub fn for_language(language: SyntaxLanguage) -> Result<Self, EditorError> {
        let mut backend = Self::new();
        backend.ensure_language(language)?;
        Ok(backend)
    }

    fn ensure_language(&mut self, language: SyntaxLanguage) -> Result<(), EditorError> {
        if self.configured_language == Some(language) {
            return Ok(());
        }
        self.parser
            .set_language(&language.tree_sitter_language())
            .map_err(|err| {
                EditorError::HighlightError(format!("tree-sitter language error: {err}"))
            })?;
        self.configured_language = Some(language);
        Ok(())
    }
}

impl EditorSyntaxBackend for TreeSitterEditorBackend {
    fn name(&self) -> &str {
        "tree-sitter"
    }

    fn supports_language(&self, _language: SyntaxLanguage) -> bool {
        true
    }

    fn parse(
        &mut self,
        language: SyntaxLanguage,
        buf: &TextBuffer,
        old_tree: Option<&dyn EditorSyntaxTree>,
    ) -> Result<Box<dyn EditorSyntaxTree>, EditorError> {
        self.ensure_language(language)?;
        let ts_old = old_tree
            .and_then(|tree| tree.as_any().downcast_ref::<TreeSitterSyntaxTree>())
            .map(TreeSitterSyntaxTree::raw_tree);
        let mut callback =
            |byte_offset: usize, _point: Point| -> &[u8] { buf.leaf_bytes_at(byte_offset) };
        let tree = self
            .parser
            .parse_with_options(&mut callback, ts_old, None)
            .ok_or_else(|| {
                EditorError::HighlightError("tree-sitter parser returned no tree".into())
            })?;
        Ok(Box::new(TreeSitterSyntaxTree { tree }))
    }

    fn clone_backend(&self) -> Box<dyn EditorSyntaxBackend> {
        Box::new(self.clone())
    }
}

struct TreeSitterSyntaxTree {
    tree: Tree,
}

impl TreeSitterSyntaxTree {
    fn raw_tree(&self) -> &Tree {
        &self.tree
    }
}

impl EditorSyntaxTree for TreeSitterSyntaxTree {
    fn root_node(&self) -> EditorSyntaxNode<'_> {
        node_from_ts(self.tree.root_node(), None)
    }

    fn walk(&self) -> Box<dyn EditorSyntaxCursor<'_> + '_> {
        Box::new(TreeSitterSyntaxCursor {
            cursor: self.tree.walk(),
        })
    }

    fn edit(&mut self, edit: CstEdit) {
        self.tree.edit(&edit_to_ts(edit));
    }

    fn clone_tree(&self) -> Box<dyn EditorSyntaxTree> {
        Box::new(Self {
            tree: self.tree.clone(),
        })
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct TreeSitterSyntaxCursor<'a> {
    cursor: TreeCursor<'a>,
}

impl<'a> EditorSyntaxCursor<'a> for TreeSitterSyntaxCursor<'a> {
    fn node(&self) -> EditorSyntaxNode<'a> {
        node_from_ts(self.cursor.node(), self.cursor.field_name())
    }

    fn goto_first_child(&mut self) -> bool {
        self.cursor.goto_first_child()
    }

    fn goto_next_sibling(&mut self) -> bool {
        self.cursor.goto_next_sibling()
    }

    fn goto_parent(&mut self) -> bool {
        self.cursor.goto_parent()
    }
}

fn point_to_ts(point: EditorSyntaxPoint) -> Point {
    Point::new(point.row, point.column)
}

fn point_from_ts(point: Point) -> EditorSyntaxPoint {
    EditorSyntaxPoint {
        row: point.row,
        column: point.column,
    }
}

fn edit_to_ts(edit: CstEdit) -> InputEdit {
    InputEdit {
        start_byte: edit.start_byte,
        old_end_byte: edit.old_end_byte,
        new_end_byte: edit.new_end_byte,
        start_position: point_to_ts(edit.start_point),
        old_end_position: point_to_ts(edit.old_end_point),
        new_end_position: point_to_ts(edit.new_end_point),
    }
}

fn node_from_ts<'a>(node: Node<'a>, field_name: Option<&'a str>) -> EditorSyntaxNode<'a> {
    EditorSyntaxNode {
        id: node.id(),
        kind: Cow::Borrowed(node.kind()),
        field_name: field_name.map(Cow::Borrowed),
        start_byte: node.start_byte(),
        end_byte: node.end_byte(),
        start_position: point_from_ts(node.start_position()),
        end_position: point_from_ts(node.end_position()),
        is_named: node.is_named(),
        is_error: node.is_error(),
        is_missing: node.is_missing(),
        has_error: node.has_error(),
        child_count: node.child_count() as usize,
    }
}

impl SyntaxLanguage {
    /// Returns the compiled `tree-sitter` language grammar (`MIT`).
    ///
    /// Preserved for additive backwards compatibility; new code should use
    /// [`EditorSyntaxBackend`] via [`CstDocument`].
    pub fn tree_sitter_language(self) -> Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::Json => tree_sitter_json::LANGUAGE.into(),
        }
    }
}

impl CstDocument {
    /// Returns the underlying `tree-sitter` [`Tree`] when backed by
    /// [`TreeSitterEditorBackend`], or `None` when no tree has been parsed or a
    /// custom [`EditorSyntaxBackend`] is active.
    ///
    /// Preserved for additive backwards compatibility; new code should use
    /// [`CstDocument::syntax_tree`].
    pub fn tree(&self) -> Option<&Tree> {
        self.syntax_tree()?
            .as_any()
            .downcast_ref::<TreeSitterSyntaxTree>()
            .map(TreeSitterSyntaxTree::raw_tree)
    }
}
