//! `tree-sitter` CST-backed symbol, call-site, and reference extractor for
//! Rust, Python, and JSON source files.

use std::collections::BTreeSet;

use tree_sitter::{Node, Parser};

use crate::index::{RefSite, SemanticIndex, SymbolDef, SymbolKind};
use crate::lexer::{Lang, is_rust_keyword};

pub(crate) fn index_cst_file(
    idx: &mut SemanticIndex,
    path: &str,
    src: &str,
    lang: Lang,
    module_scope: &str,
) {
    let ts_lang = match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::Json => tree_sitter_json::LANGUAGE.into(),
        Lang::Ll => return,
    };

    let mut parser = Parser::new();
    if parser.set_language(&ts_lang).is_err() {
        return;
    }
    let Some(tree) = parser.parse(src, None) else {
        return;
    };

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

    fn record_def(&mut self, node: Node<'_>, kind: SymbolKind, is_entry: bool, scope: String) -> String {
        let name = node_text(node, self.src).to_string();
        let start = node.start_byte();
        let end = node.end_byte();
        let line = node.start_position().row + 1;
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

    fn record_ref(&mut self, node: Node<'_>, scope_override: Option<String>) {
        let name = node_text(node, self.src);
        if name.is_empty() || (self.lang == Lang::Rust && is_rust_keyword(name)) {
            return;
        }
        let start = node.start_byte();
        let end = node.end_byte();
        let line = node.start_position().row + 1;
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

fn node_text<'a>(node: Node<'_>, src: &'a str) -> &'a str {
    &src[node.start_byte()..node.end_byte()]
}

fn has_rust_visibility(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "visibility_modifier" {
            return true;
        }
    }
    false
}

fn has_preceding_test_attr(node: Node<'_>, src: &str) -> bool {
    let mut prev = node.prev_sibling();
    while let Some(p) = prev {
        if p.kind() == "attribute_item" {
            let text = node_text(p, src);
            if text.contains("test") {
                return true;
            }
            prev = p.prev_sibling();
        } else {
            break;
        }
    }
    false
}

fn extract_rust_impl_type(node: Node<'_>, src: &str) -> Option<String> {
    let ty = node.child_by_field_name("type")?;
    match ty.kind() {
        "type_identifier" => Some(node_text(ty, src).to_string()),
        "generic_type" => ty
            .child_by_field_name("type")
            .map(|inner| node_text(inner, src).to_string()),
        "scoped_type_identifier" => ty
            .child_by_field_name("name")
            .map(|inner| node_text(inner, src).to_string()),
        _ => None,
    }
}

fn extract_rust_callee(node: Node<'_>, src: &str) -> Option<String> {
    match node.kind() {
        "identifier" => Some(node_text(node, src).to_string()),
        "scoped_identifier" => node
            .child_by_field_name("name")
            .map(|n| node_text(n, src).to_string()),
        "field_expression" => node
            .child_by_field_name("field")
            .map(|n| node_text(n, src).to_string()),
        "generic_function" => node
            .child_by_field_name("function")
            .and_then(|f| extract_rust_callee(f, src)),
        _ => None,
    }
}

fn collect_rust_pattern_idents<'a>(pat: Node<'a>, out: &mut Vec<Node<'a>>) {
    match pat.kind() {
        "identifier" => out.push(pat),
        _ => {
            let mut cursor = pat.walk();
            for child in pat.children(&mut cursor) {
                if !matches!(child.kind(), "scoped_identifier" | "type_identifier") {
                    collect_rust_pattern_idents(child, out);
                }
            }
        }
    }
}

fn visit_rust_node(node: Node<'_>, ctx: &mut WalkCtx<'_>) {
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
            let fn_name = if let Some(name_node) = node.child_by_field_name("name") {
                let raw_name = node_text(name_node, ctx.src);
                let is_entry = has_rust_visibility(node)
                    || has_preceding_test_attr(node, ctx.src)
                    || raw_name == "main";
                let recorded = ctx.record_def(name_node, SymbolKind::Function, is_entry, def_scope.clone());
                ctx.idx.call_edges.entry(recorded.clone()).or_default();
                Some(recorded)
            } else {
                None
            };
            if let Some(name) = fn_name {
                ctx.enclosing_fn = Some(name);
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if node.child_by_field_name("name").is_some_and(|n| n.id() == child.id()) {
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
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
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
                    if node_text(id_node, ctx.src) != "_" {
                        ctx.record_def(id_node, SymbolKind::Local, false, scope.clone());
                    }
                }
            }
        }

        "call_expression" => {
            if let Some(caller) = &ctx.enclosing_fn {
                if let Some(func_node) = node.child_by_field_name("function") {
                    if let Some(callee) = extract_rust_callee(func_node, ctx.src) {
                        ctx.idx
                            .call_edges
                            .entry(caller.clone())
                            .or_default()
                            .insert(callee);
                    }
                }
            }
        }

        "identifier" | "type_identifier" | "field_identifier" => {
            ctx.record_ref(node, None);
            return;
        }

        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        visit_rust_node(child, ctx);
    }
}

fn extract_python_callee(node: Node<'_>, src: &str) -> Option<String> {
    match node.kind() {
        "identifier" => Some(node_text(node, src).to_string()),
        "attribute" => node
            .child_by_field_name("attribute")
            .map(|n| node_text(n, src).to_string()),
        _ => None,
    }
}

fn visit_python_node(node: Node<'_>, ctx: &mut WalkCtx<'_>, decorated: bool) {
    match node.kind() {
        "comment" | "string" => return,

        "decorated_definition" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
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
            let fn_name = if let Some(name_node) = node.child_by_field_name("name") {
                let raw = node_text(name_node, ctx.src);
                let is_entry = decorated || raw == "main" || raw.starts_with("test_");
                let recorded = ctx.record_def(name_node, SymbolKind::Function, is_entry, def_scope.clone());
                ctx.idx.call_edges.entry(recorded.clone()).or_default();
                Some(recorded)
            } else {
                None
            };
            if let Some(name) = fn_name {
                ctx.enclosing_fn = Some(name);
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if node.child_by_field_name("name").is_some_and(|n| n.id() == child.id()) {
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
            let cls_name = node.child_by_field_name("name").map(|name_node| {
                ctx.record_def(name_node, SymbolKind::Class, true, scope)
            });
            if let Some(c) = cls_name {
                ctx.type_scope = Some(c);
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                visit_python_node(child, ctx, false);
            }
            ctx.type_scope = prev_type;
            return;
        }

        "assignment" => {
            if let Some(left) = node.child_by_field_name("left") {
                if left.kind() == "identifier" {
                    let kind = if ctx.enclosing_fn.is_some() {
                        SymbolKind::Local
                    } else {
                        SymbolKind::Constant
                    };
                    let scope = ctx.current_scope();
                    ctx.record_def(left, kind, false, scope);
                }
            }
        }

        "call" => {
            if let Some(caller) = &ctx.enclosing_fn {
                if let Some(func_node) = node.child_by_field_name("function") {
                    if let Some(callee) = extract_python_callee(func_node, ctx.src) {
                        ctx.idx
                            .call_edges
                            .entry(caller.clone())
                            .or_default()
                            .insert(callee);
                    }
                }
            }
        }

        "identifier" => {
            ctx.record_ref(node, None);
            return;
        }

        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        visit_python_node(child, ctx, false);
    }
}

struct JsonCtx<'a> {
    idx: &'a mut SemanticIndex,
    path: &'a str,
    src: &'a str,
    scope_stack: Vec<String>,
}

fn visit_json_node(node: Node<'_>, ctx: &mut JsonCtx<'_>) {
    if node.kind() == "pair" {
        if let Some(key_node) = node.child_by_field_name("key") {
            let inner = find_json_string_content(key_node).unwrap_or(key_node);
            let name = node_text(inner, ctx.src).to_string();
            let start = inner.start_byte();
            let end = inner.end_byte();
            let line = inner.start_position().row + 1;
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
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        visit_json_node(child, ctx);
    }
}

fn find_json_string_content(string_node: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = string_node.walk();
    for child in string_node.children(&mut cursor) {
        if child.kind() == "string_content" {
            return Some(child);
        }
    }
    None
}
