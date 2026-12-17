//! CST-backed symbol, call-site, and reference extractor for Rust, Python, and
//! JSON source files, driven through [`crate::syntax::SyntaxBackend`].

use std::collections::BTreeSet;

use crate::index::{RefSite, SemanticIndex, SymbolDef, SymbolKind, module_name_from_path};
use crate::lexer::{Lang, is_rust_keyword};
use crate::syntax::{SyntaxBackend, SyntaxNode, SyntaxTree, TreeSitterBackend};

/// CST-backed indexer parameterized over a replaceable [`SyntaxBackend`].
#[derive(Debug, Clone, Default)]
pub struct CstIndex<B: SyntaxBackend = TreeSitterBackend> {
    backend: B,
}

impl<B: SyntaxBackend> CstIndex<B> {
    /// Creates a CST indexer driven by `backend`.
    #[must_use]
    pub const fn new(backend: B) -> Self {
        Self { backend }
    }

    /// Returns a reference to the underlying [`SyntaxBackend`].
    #[must_use]
    pub const fn backend(&self) -> &B {
        &self.backend
    }

    /// Indexes all supplied files into a [`SemanticIndex`] using this
    /// indexer's [`SyntaxBackend`].
    #[must_use]
    pub fn build(&self, files: &[(&str, &str, Lang)]) -> SemanticIndex {
        SemanticIndex::build_with_backend(files, &self.backend)
    }

    /// Indexes a single source file into `idx` using this indexer's [`SyntaxBackend`].
    pub fn index_file(&self, idx: &mut SemanticIndex, path: &str, src: &str, lang: Lang) {
        let module_scope = module_name_from_path(path);
        index_cst_file_with_backend(idx, path, src, lang, &module_scope, &self.backend);
    }
}

pub(crate) fn index_cst_file_with_backend(
    idx: &mut SemanticIndex,
    path: &str,
    src: &str,
    lang: Lang,
    module_scope: &str,
    backend: &dyn SyntaxBackend,
) {
    if !backend.supports_lang(lang) {
        return;
    }
    let Ok(tree) = backend.parse(lang, src) else {
        return;
    };
    index_syntax_tree(idx, path, src, lang, module_scope, &tree);
}

pub(crate) fn index_syntax_tree(
    idx: &mut SemanticIndex,
    path: &str,
    src: &str,
    lang: Lang,
    module_scope: &str,
    tree: &SyntaxTree,
) {
    let root = tree.root_node();
    let mut def_spans = BTreeSet::new();

    match lang {
        Lang::Rust => {
            let mut ctx = WalkCtx {
                idx,
                path,
                src,
                lang,
                module_scope,
                type_scope: None,
                enclosing_fn: None,
                def_spans: &mut def_spans,
            };
            visit_rust_node(root, &mut ctx);
        }
        Lang::Python => {
            let mut ctx = WalkCtx {
                idx,
                path,
                src,
                lang,
                module_scope,
                type_scope: None,
                enclosing_fn: None,
                def_spans: &mut def_spans,
            };
            visit_python_node(root, &mut ctx, false);
        }
        Lang::Json => {
            let mut json_ctx = JsonCtx {
                idx,
                path,
                src,
                scope_stack: vec![module_scope.to_string()],
            };
            visit_json_node(root, &mut json_ctx);
        }
        Lang::Ll => {}
    }
}

struct WalkCtx<'a> {
    idx: &'a mut SemanticIndex,
    path: &'a str,
    src: &'a str,
    lang: Lang,
    module_scope: &'a str,
    type_scope: Option<String>,
    enclosing_fn: Option<String>,
    def_spans: &'a mut BTreeSet<usize>,
}

impl<'a> WalkCtx<'a> {
    fn current_scope(&self) -> String {
        match (&self.enclosing_fn, &self.type_scope) {
            (Some(f), _) => format!("{}::{f}", self.module_scope),
            (None, Some(t)) => format!("{}::{t}", self.module_scope),
            (None, None) => self.module_scope.to_string(),
        }
    }

    fn record_def(
        &mut self,
        node: SyntaxNode<'_>,
        kind: SymbolKind,
        is_entry: bool,
        scope: String,
    ) -> String {
        let name = node.text(self.src).to_string();
        let start = node.start_byte();
        let end = node.end_byte();
        let line = node.start_row() + 1;
        let id = self.idx.definitions.len();
        self.idx.definitions.push(SymbolDef {
            id,
            file: self.path.to_string(),
            lang: self.lang,
            name: name.clone(),
            kind,
            is_entry,
            scope,
            span: (start, end),
            line,
        });
        self.def_spans.insert(start);
        name
    }

    fn record_ref(&mut self, node: SyntaxNode<'_>, scope_override: Option<String>) {
        let name = node.text(self.src);
        if name.is_empty() || (self.lang == Lang::Rust && is_rust_keyword(name)) {
            return;
        }
        let start = node.start_byte();
        let end = node.end_byte();
        let line = node.start_row() + 1;
        let is_definition = self.def_spans.contains(&start);
        let scope = scope_override.unwrap_or_else(|| self.current_scope());
        self.idx.references.push(RefSite {
            file: self.path.to_string(),
            name: name.to_string(),
            span: (start, end),
            line,
            scope,
            enclosing_fn: self.enclosing_fn.clone(),
            is_definition,
        });
    }
}

fn has_rust_visibility(node: SyntaxNode<'_>) -> bool {
    node.children()
        .any(|child| child.kind() == "visibility_modifier")
}

fn has_preceding_test_attr(node: SyntaxNode<'_>, src: &str) -> bool {
    let mut prev = node.prev_sibling();
    while let Some(p) = prev {
        if p.kind() == "attribute_item" {
            if p.text(src).contains("test") {
                return true;
            }
            prev = p.prev_sibling();
        } else {
            break;
        }
    }
    false
}

fn extract_rust_impl_type(node: SyntaxNode<'_>, src: &str) -> Option<String> {
    let ty = node.child_by_field_name("type")?;
    match ty.kind() {
        "type_identifier" => Some(ty.text(src).to_string()),
        "generic_type" => ty
            .child_by_field_name("type")
            .map(|inner| inner.text(src).to_string()),
        "scoped_type_identifier" => ty
            .child_by_field_name("name")
            .map(|inner| inner.text(src).to_string()),
        _ => None,
    }
}

fn extract_rust_callee(node: SyntaxNode<'_>, src: &str) -> Option<String> {
    match node.kind() {
        "identifier" => Some(node.text(src).to_string()),
        "scoped_identifier" => node
            .child_by_field_name("name")
            .map(|n| n.text(src).to_string()),
        "field_expression" => node
            .child_by_field_name("field")
            .map(|n| n.text(src).to_string()),
        "generic_function" => node
            .child_by_field_name("function")
            .and_then(|f| extract_rust_callee(f, src)),
        _ => None,
    }
}

fn collect_rust_pattern_idents<'a>(pat: SyntaxNode<'a>, out: &mut Vec<SyntaxNode<'a>>) {
    match pat.kind() {
        "identifier" => out.push(pat),
        _ => {
            for child in pat.children() {
                if !matches!(child.kind(), "scoped_identifier" | "type_identifier") {
                    collect_rust_pattern_idents(child, out);
                }
            }
        }
    }
}

fn visit_rust_node(node: SyntaxNode<'_>, ctx: &mut WalkCtx<'_>) {
    match node.kind() {
        "line_comment"
        | "block_comment"
        | "string_literal"
        | "raw_string_literal"
        | "char_literal"
        | "byte_string_literal"
        | "raw_byte_string_literal"
        | "c_string_literal"
        | "raw_c_string_literal"
        | "lifetime" => return,

        "function_item" | "function_signature_item" => {
            let prev_fn = ctx.enclosing_fn.clone();
            let mut def_scope = match &ctx.type_scope {
                Some(t) => format!("{}::{t}", ctx.module_scope),
                None => ctx.module_scope.to_string(),
            };
            if let Some(prev) = &prev_fn {
                def_scope = format!("{}::{prev}", ctx.module_scope);
            }
            let name_node = node.child_by_field_name("name");
            let fn_name = if let Some(name_node) = name_node {
                let raw_name = name_node.text(ctx.src);
                let is_entry = has_rust_visibility(node)
                    || has_preceding_test_attr(node, ctx.src)
                    || raw_name == "main";
                let recorded =
                    ctx.record_def(name_node, SymbolKind::Function, is_entry, def_scope.clone());
                ctx.idx.call_edges.entry(recorded.clone()).or_default();
                Some(recorded)
            } else {
                None
            };
            if let Some(name) = fn_name {
                ctx.enclosing_fn = Some(name);
            }
            for child in node.children() {
                if name_node.is_some_and(|n| n.id() == child.id()) {
                    ctx.record_ref(child, Some(def_scope.clone()));
                } else {
                    visit_rust_node(child, ctx);
                }
            }
            ctx.enclosing_fn = prev_fn;
            return;
        }

        "impl_item" => {
            let prev_type = ctx.type_scope.clone();
            if let Some(ty_name) = extract_rust_impl_type(node, ctx.src) {
                ctx.type_scope = Some(ty_name);
            }
            for child in node.children() {
                visit_rust_node(child, ctx);
            }
            ctx.type_scope = prev_type;
            return;
        }

        "struct_item" | "enum_item" | "trait_item" | "type_item" | "mod_item" | "const_item"
        | "static_item" => {
            let kind = match node.kind() {
                "struct_item" => SymbolKind::Struct,
                "enum_item" => SymbolKind::Enum,
                "trait_item" => SymbolKind::Trait,
                "type_item" => SymbolKind::TypeAlias,
                "mod_item" => SymbolKind::Module,
                _ => SymbolKind::Constant,
            };
            let scope = ctx.current_scope();
            let is_entry = has_rust_visibility(node);
            if let Some(name_node) = node.child_by_field_name("name") {
                ctx.record_def(name_node, kind, is_entry, scope);
            }
        }

        "let_declaration" => {
            let scope = ctx.current_scope();
            if let Some(pat) = node.child_by_field_name("pattern") {
                let mut idents = Vec::new();
                collect_rust_pattern_idents(pat, &mut idents);
                for id_node in idents {
                    if id_node.text(ctx.src) != "_" {
                        ctx.record_def(id_node, SymbolKind::Local, false, scope.clone());
                    }
                }
            }
        }

        "call_expression" => {
            if let Some(caller) = &ctx.enclosing_fn
                && let Some(func_node) = node.child_by_field_name("function")
                && let Some(callee) = extract_rust_callee(func_node, ctx.src)
            {
                ctx.idx
                    .call_edges
                    .entry(caller.clone())
                    .or_default()
                    .insert(callee);
            }
        }

        "identifier" | "type_identifier" | "field_identifier" => {
            ctx.record_ref(node, None);
            return;
        }

        _ => {}
    }

    for child in node.children() {
        visit_rust_node(child, ctx);
    }
}

fn extract_python_callee(node: SyntaxNode<'_>, src: &str) -> Option<String> {
    match node.kind() {
        "identifier" => Some(node.text(src).to_string()),
        "attribute" => node
            .child_by_field_name("attribute")
            .map(|n| n.text(src).to_string()),
        _ => None,
    }
}

fn visit_python_node(node: SyntaxNode<'_>, ctx: &mut WalkCtx<'_>, decorated: bool) {
    match node.kind() {
        "comment" | "string" => return,

        "decorated_definition" => {
            for child in node.children() {
                let is_def = matches!(child.kind(), "function_definition" | "class_definition");
                visit_python_node(child, ctx, is_def);
            }
            return;
        }

        "function_definition" => {
            let prev_fn = ctx.enclosing_fn.clone();
            let def_scope = match &ctx.type_scope {
                Some(t) => format!("{}::{t}", ctx.module_scope),
                None => ctx.module_scope.to_string(),
            };
            let name_node = node.child_by_field_name("name");
            let fn_name = if let Some(name_node) = name_node {
                let raw = name_node.text(ctx.src);
                let is_entry = decorated || raw == "main" || raw.starts_with("test_");
                let recorded =
                    ctx.record_def(name_node, SymbolKind::Function, is_entry, def_scope.clone());
                ctx.idx.call_edges.entry(recorded.clone()).or_default();
                Some(recorded)
            } else {
                None
            };
            if let Some(name) = fn_name {
                ctx.enclosing_fn = Some(name);
            }
            for child in node.children() {
                if name_node.is_some_and(|n| n.id() == child.id()) {
                    ctx.record_ref(child, Some(def_scope.clone()));
                } else {
                    visit_python_node(child, ctx, false);
                }
            }
            ctx.enclosing_fn = prev_fn;
            return;
        }

        "class_definition" => {
            let prev_type = ctx.type_scope.clone();
            let scope = ctx.current_scope();
            let cls_name = node
                .child_by_field_name("name")
                .map(|name_node| ctx.record_def(name_node, SymbolKind::Class, true, scope));
            if let Some(c) = cls_name {
                ctx.type_scope = Some(c);
            }
            for child in node.children() {
                visit_python_node(child, ctx, false);
            }
            ctx.type_scope = prev_type;
            return;
        }

        "assignment" => {
            if let Some(left) = node.child_by_field_name("left")
                && left.kind() == "identifier"
            {
                let kind = if ctx.enclosing_fn.is_some() {
                    SymbolKind::Local
                } else {
                    SymbolKind::Constant
                };
                let scope = ctx.current_scope();
                ctx.record_def(left, kind, false, scope);
            }
        }

        "call" => {
            if let Some(caller) = &ctx.enclosing_fn
                && let Some(func_node) = node.child_by_field_name("function")
                && let Some(callee) = extract_python_callee(func_node, ctx.src)
            {
                ctx.idx
                    .call_edges
                    .entry(caller.clone())
                    .or_default()
                    .insert(callee);
            }
        }

        "identifier" => {
            ctx.record_ref(node, None);
            return;
        }

        _ => {}
    }

    for child in node.children() {
        visit_python_node(child, ctx, false);
    }
}

struct JsonCtx<'a> {
    idx: &'a mut SemanticIndex,
    path: &'a str,
    src: &'a str,
    scope_stack: Vec<String>,
}

fn visit_json_node(node: SyntaxNode<'_>, ctx: &mut JsonCtx<'_>) {
    if node.kind() == "pair"
        && let Some(key_node) = node.child_by_field_name("key")
    {
        let inner = find_json_string_content(key_node).unwrap_or(key_node);
        let name = inner.text(ctx.src).to_string();
        let start = inner.start_byte();
        let end = inner.end_byte();
        let line = inner.start_row() + 1;
        let scope = ctx.scope_stack.join(".");
        let id = ctx.idx.definitions.len();
        ctx.idx.definitions.push(SymbolDef {
            id,
            file: ctx.path.to_string(),
            lang: Lang::Json,
            name: name.clone(),
            kind: SymbolKind::Key,
            is_entry: true,
            scope: scope.clone(),
            span: (start, end),
            line,
        });
        ctx.idx.references.push(RefSite {
            file: ctx.path.to_string(),
            name: name.clone(),
            span: (start, end),
            line,
            scope,
            enclosing_fn: None,
            is_definition: true,
        });
        if let Some(val_node) = node.child_by_field_name("value") {
            ctx.scope_stack.push(name);
            visit_json_node(val_node, ctx);
            ctx.scope_stack.pop();
        }
        return;
    }

    for child in node.children() {
        visit_json_node(child, ctx);
    }
}

fn find_json_string_content(string_node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    string_node
        .children()
        .find(|child| child.kind() == "string_content")
}
