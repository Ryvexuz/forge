//! Incremental concrete syntax tree (CST) parsing, error recovery, structural
//! highlighting, and fold-range extraction backed by `tree-sitter` (`MIT`).

use std::ops::Range;

use tree_sitter::{InputEdit, Language, Node, Parser, Point, Tree};

use crate::buffer::TextBuffer;
use crate::error::EditorError;
use crate::highlight::{CaptureKind, HighlightSpan};

/// Languages supported by the incremental `tree-sitter` CST engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxLanguage {
    Rust,
    Python,
    Json,
}

impl SyntaxLanguage {
    /// Detects language from a file path or extension.
    pub fn from_path(path: &str) -> Option<Self> {
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".rs") {
            Some(Self::Rust)
        } else if lower.ends_with(".py") || lower.ends_with(".pyi") {
            Some(Self::Python)
        } else if lower.ends_with(".json") {
            Some(Self::Json)
        } else {
            None
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::Json => "json",
        }
    }

    /// Returns the compiled `tree-sitter` language grammar (`MIT`).
    pub fn tree_sitter_language(self) -> Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::Json => tree_sitter_json::LANGUAGE.into(),
        }
    }
}

/// Zero-based `(row, byte_column)` position matching `tree-sitter::Point`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CstPoint {
    pub row: usize,
    pub column: usize,
}

impl CstPoint {
    fn to_ts(self) -> Point {
        Point::new(self.row, self.column)
    }
}

/// Precomputed byte & point edit descriptor for incremental `Tree::edit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CstEdit {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    pub start_point: CstPoint,
    pub old_end_point: CstPoint,
    pub new_end_point: CstPoint,
}

impl CstEdit {
    /// Computes an exact `CstEdit` from a pre-edit `TextBuffer` and the replacement `range`/`inserted`.
    pub fn from_replace(
        pre_buf: &TextBuffer,
        range: Range<usize>,
        inserted: &str,
    ) -> Result<Self, EditorError> {
        pre_buf.validate_range(&range)?;
        let (start_row, start_col) = pre_buf.byte_to_point(range.start)?;
        let (old_end_row, old_end_col) = pre_buf.byte_to_point(range.end)?;

        let newlines = inserted.as_bytes().iter().filter(|&&b| b == b'\n').count();
        let new_end_point = if let Some(last_nl) = inserted.rfind('\n') {
            CstPoint {
                row: start_row + newlines,
                column: inserted.len() - (last_nl + 1),
            }
        } else {
            CstPoint {
                row: start_row,
                column: start_col + inserted.len(),
            }
        };

        Ok(Self {
            start_byte: range.start,
            old_end_byte: range.end,
            new_end_byte: range.start + inserted.len(),
            start_point: CstPoint {
                row: start_row,
                column: start_col,
            },
            old_end_point: CstPoint {
                row: old_end_row,
                column: old_end_col,
            },
            new_end_point,
        })
    }

    fn to_ts(self) -> InputEdit {
        InputEdit {
            start_byte: self.start_byte,
            old_end_byte: self.old_end_byte,
            new_end_byte: self.new_end_byte,
            start_position: self.start_point.to_ts(),
            old_end_position: self.old_end_point.to_ts(),
            new_end_position: self.new_end_point.to_ts(),
        }
    }
}

/// Recovered syntax error or missing token span reported by the CST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxErrorSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub start_col: usize,
    pub end_line: usize,
    pub end_col: usize,
    pub is_missing: bool,
    pub kind: String,
}

/// Structural category for code folding ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldKind {
    Function,
    TypeDecl,
    Impl,
    Block,
    Collection,
    Comment,
}

/// Multi-line foldable CST region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldRange {
    pub start_line: usize,
    pub end_line: usize,
    pub start_byte: usize,
    pub end_byte: usize,
    pub kind: FoldKind,
}

/// Incremental `tree-sitter` document holding the compiled parser and latest CST.
pub struct CstDocument {
    language: SyntaxLanguage,
    parser: Parser,
    tree: Option<Tree>,
}

impl std::fmt::Debug for CstDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CstDocument")
            .field("language", &self.language)
            .field("has_tree", &self.tree.is_some())
            .finish()
    }
}

impl Clone for CstDocument {
    fn clone(&self) -> Self {
        let mut parser = Parser::new();
        let _ = parser.set_language(&self.language.tree_sitter_language());
        Self {
            language: self.language,
            parser,
            tree: self.tree.clone(),
        }
    }
}

impl CstDocument {
    /// Creates an incremental CST document configured for `language`.
    pub fn new(language: SyntaxLanguage) -> Result<Self, EditorError> {
        let mut parser = Parser::new();
        parser
            .set_language(&language.tree_sitter_language())
            .map_err(|err| EditorError::HighlightError(format!("tree-sitter language error: {err}")))?;
        Ok(Self {
            language,
            parser,
            tree: None,
        })
    }

    pub fn language(&self) -> SyntaxLanguage {
        self.language
    }

    pub fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    /// Performs a full CST parse directly over `TextBuffer` rope leaves.
    pub fn parse_full(&mut self, buf: &TextBuffer) -> Result<(), EditorError> {
        let tree = parse_with_buffer(&mut self.parser, buf, None)?;
        self.tree = Some(tree);
        Ok(())
    }

    /// Incrementally updates the existing CST after `buf` has been mutated by `edit`.
    /// Falls back to a full parse if no prior tree exists.
    pub fn apply_edit(&mut self, post_buf: &TextBuffer, edit: CstEdit) -> Result<(), EditorError> {
        if let Some(prev) = self.tree.as_mut() {
            prev.edit(&edit.to_ts());
            let updated = parse_with_buffer(&mut self.parser, post_buf, Some(prev))?;
            self.tree = Some(updated);
            Ok(())
        } else {
            self.parse_full(post_buf)
        }
    }

    /// Atomically computes `CstEdit`, applies `buf.replace`, and incrementally reparses.
    pub fn apply_edit_and_replace(
        &mut self,
        buf: &mut TextBuffer,
        range: Range<usize>,
        text: &str,
    ) -> Result<(), EditorError> {
        let edit = CstEdit::from_replace(buf, range.clone(), text)?;
        buf.replace(range, text)?;
        self.apply_edit(buf, edit)
    }

    /// Returns `true` if the CST contains any `ERROR` or `MISSING` nodes.
    pub fn has_errors(&self) -> bool {
        self.tree.as_ref().is_some_and(|t| t.root_node().has_error())
    }

    /// Collects up to `limit` syntax error or missing-token spans, pruning error-free subtrees.
    pub fn collect_errors(&self, limit: usize) -> Vec<SyntaxErrorSpan> {
        let Some(tree) = self.tree.as_ref() else {
            return Vec::new();
        };
        let root = tree.root_node();
        if !root.has_error() || limit == 0 {
            return Vec::new();
        }

        let mut out = Vec::new();
        let mut cursor = root.walk();
        let mut descending = true;

        loop {
            let node = cursor.node();
            if descending {
                if node.is_error() || node.is_missing() {
                    let sp = node.start_position();
                    let ep = node.end_position();
                    out.push(SyntaxErrorSpan {
                        start_byte: node.start_byte(),
                        end_byte: node.end_byte(),
                        start_line: sp.row,
                        start_col: sp.column,
                        end_line: ep.row,
                        end_col: ep.column,
                        is_missing: node.is_missing(),
                        kind: node.kind().to_string(),
                    });
                    if out.len() >= limit {
                        break;
                    }
                    // Do not descend into an ERROR node's malformed children unless needed.
                    descending = false;
                } else if node.has_error() && cursor.goto_first_child() {
                    continue;
                } else {
                    descending = false;
                }
            }

            if cursor.goto_next_sibling() {
                descending = true;
            } else if !cursor.goto_parent() {
                break;
            }
        }
        out
    }

    /// Extracts multi-line structural code-folding regions in source order.
    pub fn fold_ranges(&self) -> Vec<FoldRange> {
        let Some(tree) = self.tree.as_ref() else {
            return Vec::new();
        };
        let root = tree.root_node();
        let mut out = Vec::new();
        let mut cursor = root.walk();
        let mut descending = true;

        loop {
            let node = cursor.node();
            if descending {
                let start_line = node.start_position().row;
                let end_line = node.end_position().row;
                if end_line > start_line {
                    if let Some(kind) = classify_fold_kind(self.language, node.kind()) {
                        out.push(FoldRange {
                            start_line,
                            end_line,
                            start_byte: node.start_byte(),
                            end_byte: node.end_byte(),
                            kind,
                        });
                    }
                }
                if end_line > start_line && cursor.goto_first_child() {
                    continue;
                }
            }

            if cursor.goto_next_sibling() {
                descending = true;
            } else if cursor.goto_parent() {
                descending = false;
            } else {
                break;
            }
        }
        out
    }

    /// Produces structural highlight spans intersecting `[start_byte, end_byte)` by pruning
    /// CST subtrees outside the requested range.
    pub fn highlight_range(
        &self,
        buf: &TextBuffer,
        start_byte: usize,
        end_byte: usize,
    ) -> Result<Vec<HighlightSpan>, EditorError> {
        let len = buf.len_bytes();
        if start_byte > end_byte {
            return Err(EditorError::InvalidRange {
                start: start_byte,
                end: end_byte,
            });
        }
        if end_byte > len {
            return Err(EditorError::OutOfBounds {
                offset: end_byte,
                len,
            });
        }
        if start_byte == end_byte {
            return Ok(Vec::new());
        }
        let Some(tree) = self.tree.as_ref() else {
            return Ok(Vec::new());
        };

        let mut spans = Vec::new();
        let mut cursor = tree.root_node().walk();
        let mut descending = true;

        loop {
            let node = cursor.node();
            let n_start = node.start_byte();
            let n_end = node.end_byte();

            if descending {
                if n_end <= start_byte || n_start >= end_byte {
                    // Subtree does not intersect requested viewport byte range.
                } else if let Some(kind) = classify_whole_node_highlight(self.language, &node) {
                    push_clipped_span(&mut spans, n_start, n_end, start_byte, end_byte, kind);
                } else if node.child_count() == 0 {
                    if n_end > n_start {
                        if let Some(kind) = classify_leaf_highlight(self.language, &node) {
                            push_clipped_span(&mut spans, n_start, n_end, start_byte, end_byte, kind);
                        }
                    }
                } else if cursor.goto_first_child() {
                    continue;
                }
            }

            if cursor.goto_next_sibling() {
                descending = true;
            } else if cursor.goto_parent() {
                descending = false;
            } else {
                break;
            }
        }

        Ok(spans)
    }
}

fn parse_with_buffer(
    parser: &mut Parser,
    buf: &TextBuffer,
    old_tree: Option<&Tree>,
) -> Result<Tree, EditorError> {
    let mut callback = |byte_offset: usize, _point: Point| -> &[u8] { buf.leaf_bytes_at(byte_offset) };
    parser
        .parse_with_options(&mut callback, old_tree, None)
        .ok_or_else(|| EditorError::HighlightError("tree-sitter parser returned no tree".into()))
}

fn push_clipped_span(
    out: &mut Vec<HighlightSpan>,
    raw_start: usize,
    raw_end: usize,
    clip_start: usize,
    clip_end: usize,
    kind: CaptureKind,
) {
    let s = raw_start.max(clip_start);
    let e = raw_end.min(clip_end);
    if s < e {
        out.push(HighlightSpan {
            start: s,
            end: e,
            kind,
        });
    }
}

fn classify_fold_kind(lang: SyntaxLanguage, kind: &str) -> Option<FoldKind> {
    match lang {
        SyntaxLanguage::Rust => match kind {
            "function_item" | "closure_expression" => Some(FoldKind::Function),
            "struct_item" | "enum_item" | "trait_item" | "mod_item" => Some(FoldKind::TypeDecl),
            "impl_item" => Some(FoldKind::Impl),
            "block" | "match_block" | "declaration_list" | "field_declaration_list" => {
                Some(FoldKind::Block)
            }
            "block_comment" => Some(FoldKind::Comment),
            _ => None,
        },
        SyntaxLanguage::Python => match kind {
            "function_definition" => Some(FoldKind::Function),
            "class_definition" => Some(FoldKind::TypeDecl),
            "block" => Some(FoldKind::Block),
            "dictionary" | "list" | "set" => Some(FoldKind::Collection),
            _ => None,
        },
        SyntaxLanguage::Json => match kind {
            "object" | "array" => Some(FoldKind::Collection),
            _ => None,
        },
    }
}

fn classify_whole_node_highlight(lang: SyntaxLanguage, node: &Node<'_>) -> Option<CaptureKind> {
    let kind = node.kind();
    match lang {
        SyntaxLanguage::Rust => match kind {
            "line_comment" | "block_comment" => Some(CaptureKind::Comment),
            "string_literal"
            | "raw_string_literal"
            | "char_literal"
            | "byte_string_literal"
            | "raw_byte_string_literal"
            | "c_string_literal"
            | "raw_c_string_literal" => Some(CaptureKind::String),
            "integer_literal" | "float_literal" => Some(CaptureKind::Number),
            "boolean_literal" => Some(CaptureKind::Boolean),
            "lifetime" => Some(CaptureKind::Lifetime),
            "attribute_item" | "inner_attribute_item" => Some(CaptureKind::Attribute),
            _ => None,
        },
        SyntaxLanguage::Python => match kind {
            "comment" => Some(CaptureKind::Comment),
            "string" => Some(CaptureKind::String),
            "integer" | "float" => Some(CaptureKind::Number),
            "true" | "false" | "none" => Some(CaptureKind::Boolean),
            "decorator" => Some(CaptureKind::Attribute),
            _ => None,
        },
        SyntaxLanguage::Json => match kind {
            "comment" => Some(CaptureKind::Comment),
            "string" => {
                if let Some(parent) = node.parent() {
                    if parent.kind() == "pair"
                        && parent
                            .child_by_field_name("key")
                            .is_some_and(|k| k.id() == node.id())
                    {
                        return Some(CaptureKind::Attribute);
                    }
                }
                Some(CaptureKind::String)
            }
            "number" => Some(CaptureKind::Number),
            "true" | "false" | "null" => Some(CaptureKind::Boolean),
            _ => None,
        },
    }
}

fn classify_leaf_highlight(lang: SyntaxLanguage, node: &Node<'_>) -> Option<CaptureKind> {
    let kind = node.kind();
    if kind == "ERROR" {
        return None;
    }
    match lang {
        SyntaxLanguage::Rust => match kind {
            "primitive_type" | "type_identifier" => Some(CaptureKind::Type),
            "self" => Some(CaptureKind::Keyword),
            "metavariable" => Some(CaptureKind::Macro),
            "identifier" | "field_identifier" => {
                if let Some(parent) = node.parent() {
                    match parent.kind() {
                        "function_item" | "function_signature_item"
                            if parent
                                .child_by_field_name("name")
                                .is_some_and(|n| n.id() == node.id()) =>
                        {
                            return Some(CaptureKind::Function);
                        }
                        "call_expression"
                            if parent
                                .child_by_field_name("function")
                                .is_some_and(|n| n.id() == node.id()) =>
                        {
                            return Some(CaptureKind::Function);
                        }
                        "field_expression" => {
                            if let Some(grand) = parent.parent() {
                                if grand.kind() == "call_expression"
                                    && parent
                                        .child_by_field_name("field")
                                        .is_some_and(|n| n.id() == node.id())
                                {
                                    return Some(CaptureKind::Function);
                                }
                            }
                        }
                        "macro_invocation"
                            if parent
                                .child_by_field_name("macro")
                                .is_some_and(|n| n.id() == node.id()) =>
                        {
                            return Some(CaptureKind::Macro);
                        }
                        "scoped_identifier" => {
                            if let Some(grand) = parent.parent() {
                                if grand.kind() == "call_expression"
                                    && parent
                                        .child_by_field_name("name")
                                        .is_some_and(|n| n.id() == node.id())
                                {
                                    return Some(CaptureKind::Function);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Some(CaptureKind::Identifier)
            }
            _ if !node.is_named() => classify_rust_unnamed_leaf(kind),
            _ => None,
        },
        SyntaxLanguage::Python => match kind {
            "identifier" => {
                if let Some(parent) = node.parent() {
                    match parent.kind() {
                        "function_definition"
                            if parent
                                .child_by_field_name("name")
                                .is_some_and(|n| n.id() == node.id()) =>
                        {
                            return Some(CaptureKind::Function);
                        }
                        "class_definition"
                            if parent
                                .child_by_field_name("name")
                                .is_some_and(|n| n.id() == node.id()) =>
                        {
                            return Some(CaptureKind::Type);
                        }
                        "call"
                            if parent
                                .child_by_field_name("function")
                                .is_some_and(|n| n.id() == node.id()) =>
                        {
                            return Some(CaptureKind::Function);
                        }
                        "attribute" => {
                            if let Some(grand) = parent.parent() {
                                if grand.kind() == "call"
                                    && parent
                                        .child_by_field_name("attribute")
                                        .is_some_and(|n| n.id() == node.id())
                                {
                                    return Some(CaptureKind::Function);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Some(CaptureKind::Identifier)
            }
            _ if !node.is_named() => classify_python_unnamed_leaf(kind),
            _ => None,
        },
        SyntaxLanguage::Json => match kind {
            "{" | "}" | "[" | "]" | ":" | "," => Some(CaptureKind::Punctuation),
            _ => None,
        },
    }
}

fn classify_rust_unnamed_leaf(kind: &str) -> Option<CaptureKind> {
    if matches!(
        kind,
        "as" | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "macro_rules!"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "try"
            | "type"
            | "union"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "yield"
    ) {
        Some(CaptureKind::Keyword)
    } else if matches!(
        kind,
        "+" | "-"
            | "*"
            | "/"
            | "%"
            | "!"
            | "="
            | "<"
            | ">"
            | "&"
            | "|"
            | "^"
            | "~"
            | "?"
            | "@"
            | "->"
            | "=>"
            | "::"
            | ".."
            | "..="
            | "<<"
            | ">>"
            | "=="
            | "!="
            | "<="
            | ">="
            | "&&"
            | "||"
            | "+="
            | "-="
            | "*="
            | "/="
            | "%="
            | "&="
            | "|="
            | "^="
            | "<<="
            | ">>="
    ) {
        Some(CaptureKind::Operator)
    } else {
        Some(CaptureKind::Punctuation)
    }
}

fn classify_python_unnamed_leaf(kind: &str) -> Option<CaptureKind> {
    if matches!(
        kind,
        "and" | "as"
            | "assert"
            | "async"
            | "await"
            | "break"
            | "class"
            | "continue"
            | "def"
            | "del"
            | "elif"
            | "else"
            | "except"
            | "finally"
            | "for"
            | "from"
            | "global"
            | "if"
            | "import"
            | "in"
            | "is"
            | "lambda"
            | "nonlocal"
            | "not"
            | "or"
            | "pass"
            | "raise"
            | "return"
            | "try"
            | "while"
            | "with"
            | "yield"
            | "match"
            | "case"
    ) {
        Some(CaptureKind::Keyword)
    } else if matches!(
        kind,
        "+" | "-"
            | "*"
            | "**"
            | "/"
            | "//"
            | "%"
            | "@"
            | "="
            | "=="
            | "!="
            | "<"
            | ">"
            | "<="
            | ">="
            | "&"
            | "|"
            | "^"
            | "~"
            | "<<"
            | ">>"
            | "+="
            | "-="
            | "*="
            | "/="
            | "//="
            | "%="
            | "**="
            | "&="
            | "|="
            | "^="
            | ">>="
            | "<<="
            | ":="
            | "->"
    ) {
        Some(CaptureKind::Operator)
    } else {
        Some(CaptureKind::Punctuation)
    }
}
