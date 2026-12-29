//! Multi-file symbol definition, reference index, and reachability call-graph analyzer.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::cst_index::index_cst_file_with_backend;
use crate::lexer::{Lang, TokKind, Token, is_rust_keyword, tokenize};
use crate::syntax::{SyntaxBackend, TreeSitterBackend};
use crate::threads::in_order;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
    Function,
    Struct,
    Enum,
    Constant,
    Local,
    Class,
    Trait,
    TypeAlias,
    Module,
    Key,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolDef {
    pub id: usize,
    pub file: String,
    pub lang: Lang,
    pub name: String,
    pub kind: SymbolKind,
    pub is_entry: bool,
    pub scope: String,
    pub span: (usize, usize),
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefSite {
    pub file: String,
    pub name: String,
    pub span: (usize, usize),
    pub line: usize,
    pub scope: String,
    pub enclosing_fn: Option<String>,
    pub is_definition: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SemanticIndex {
    pub definitions: Vec<SymbolDef>,
    pub references: Vec<RefSite>,
    pub call_edges: BTreeMap<String, BTreeSet<String>>,
}

impl SemanticIndex {
    pub fn build(files: &[(&str, &str, Lang)]) -> Self {
        Self::build_with_backend(files, &TreeSitterBackend)
    }

    /// Builds a [`SemanticIndex`] using a caller-supplied [`SyntaxBackend`] for
    /// languages it supports (falling back to the lexical indexer for [`Lang::Ll`]).
    pub fn build_with_backend(files: &[(&str, &str, Lang)], backend: &dyn SyntaxBackend) -> Self {
        let parts = in_order(files.len(), files.iter(), |&(path, src, lang)| {
            let mut part = Self::default();
            part.index_file_with_backend(path, src, lang, backend);
            part
        });
        Self::joined(parts)
    }

    /// One index of all the `parts`, in their order.
    pub(crate) fn joined(parts: Vec<Self>) -> Self {
        let mut index = Self::default();
        let definitions = parts.iter().map(|part| part.definitions.len()).sum();
        index.definitions.reserve_exact(definitions);
        let references = parts.iter().map(|part| part.references.len()).sum();
        index.references.reserve_exact(references);
        for part in parts {
            for mut def in part.definitions {
                def.id = index.definitions.len();
                index.definitions.push(def);
            }
            index.references.extend(part.references);
            for (caller, callees) in part.call_edges {
                index.call_edges.entry(caller).or_default().extend(callees);
            }
        }
        index
    }

    /// Legacy brace-depth lexical indexer retained as a BEFORE baseline for benchmarks.
    pub fn build_legacy_lexical(files: &[(&str, &str, Lang)]) -> Self {
        let mut idx = Self::default();
        for &(path, src, lang) in files {
            idx.index_file_lexical(path, src, lang);
        }
        idx
    }

    fn index_file_with_backend(
        &mut self,
        path: &str,
        src: &str,
        lang: Lang,
        backend: &dyn SyntaxBackend,
    ) {
        let module_scope = module_name_from_path(path);
        match lang {
            Lang::Rust | Lang::Python | Lang::Json => {
                index_cst_file_with_backend(self, path, src, lang, &module_scope, backend);
            }
            Lang::Ll => self.index_file_lexical(path, src, lang),
        }
    }

    fn index_file_lexical(&mut self, path: &str, src: &str, lang: Lang) {
        let tokens = tokenize(src, lang);
        let module_scope = module_name_from_path(path);
        let mut brace_depth = 0_usize;
        let mut current_fn: Option<(String, usize)> = None;
        let mut def_spans: BTreeSet<usize> = BTreeSet::new();

        // First pass: declarations + call-graph edges.
        let mut i = 0;
        let mut pending_pub = false;
        let mut pending_test = false;

        while i < tokens.len() {
            let tok = &tokens[i];
            if tok.kind == TokKind::Punct {
                if tok.text == "{" {
                    brace_depth += 1;
                } else if tok.text == "}" {
                    brace_depth = brace_depth.saturating_sub(1);
                    if let Some((_, fn_depth)) = &current_fn
                        && brace_depth <= *fn_depth
                    {
                        current_fn = None;
                    }
                }
                if tok.text == "#" && i + 3 < tokens.len() && tokens[i + 1].text == "[" {
                    // Detect #[test] or #[allow(...)] attributes loosely for test entry points.
                    for inner in &tokens[i + 2..tokens.len().min(i + 6)] {
                        if inner.text == "test" {
                            pending_test = true;
                        }
                        if inner.text == "]" {
                            break;
                        }
                    }
                }
                i += 1;
                continue;
            }

            if tok.kind == TokKind::Ident {
                if tok.text == "pub" {
                    pending_pub = true;
                    i += 1;
                    continue;
                }

                let decl_kind = match (lang, tok.text.as_str()) {
                    (Lang::Rust, "fn") | (Lang::Ll, "fn" | "def") => Some(SymbolKind::Function),
                    (Lang::Rust, "struct") => Some(SymbolKind::Struct),
                    (Lang::Rust, "enum") => Some(SymbolKind::Enum),
                    (Lang::Rust, "const") => Some(SymbolKind::Constant),
                    (Lang::Rust, "let") => Some(SymbolKind::Local),
                    _ => None,
                };

                if let Some(kind) = decl_kind
                    && let Some(mut name_idx) = next_ident(&tokens, i + 1)
                {
                    if kind == SymbolKind::Local && tokens[name_idx].text == "mut" {
                        name_idx = next_ident(&tokens, name_idx + 1).unwrap_or(name_idx);
                    }
                    let name_tok = &tokens[name_idx];
                    let clean_name = name_tok.text.clone();
                    let is_entry = kind == SymbolKind::Function
                        && (pending_pub
                            || pending_test
                            || clean_name == "main"
                            || clean_name == "@main");
                    let scope = match (&current_fn, kind) {
                        (Some((fn_name, _)), SymbolKind::Local) => {
                            format!("{module_scope}::{fn_name}")
                        }
                        _ => module_scope.clone(),
                    };
                    let id = self.definitions.len();
                    self.definitions.push(SymbolDef {
                        id,
                        file: path.to_string(),
                        lang,
                        name: clean_name.clone(),
                        kind,
                        is_entry,
                        scope: scope.clone(),
                        span: (name_tok.start, name_tok.end),
                        line: name_tok.line,
                    });
                    def_spans.insert(name_tok.start);

                    if kind == SymbolKind::Function {
                        current_fn = Some((clean_name.clone(), brace_depth));
                        self.call_edges.entry(clean_name).or_default();
                    }
                    pending_pub = false;
                    pending_test = false;
                    i = name_idx + 1;
                    continue;
                }

                // Clear pub if unrelated item keyword wasn't matched.
                if is_rust_keyword(&tok.text) && tok.text != "unsafe" && tok.text != "async" {
                    pending_pub = false;
                }
            }

            i += 1;
        }

        // Second pass: record all symbol references & direct call edges (`callee(...)` or `call callee`).
        let mut brace_d = 0_usize;
        let mut cur_fn: Option<(String, usize)> = None;
        for (idx, tok) in tokens.iter().enumerate() {
            if tok.kind == TokKind::Punct {
                if tok.text == "{" {
                    brace_d += 1;
                } else if tok.text == "}" {
                    brace_d = brace_d.saturating_sub(1);
                    if let Some((_, d)) = &cur_fn
                        && brace_d <= *d
                    {
                        cur_fn = None;
                    }
                }
                continue;
            }
            if tok.kind != TokKind::Ident {
                continue;
            }
            if lang == Lang::Rust && is_rust_keyword(&tok.text) {
                continue;
            }
            if idx > 0
                && matches!(tokens[idx - 1].text.as_str(), "fn" | "def")
                && def_spans.contains(&tok.start)
            {
                cur_fn = Some((tok.text.clone(), brace_d));
            }
            let is_def = def_spans.contains(&tok.start);
            let enclosing = cur_fn.as_ref().map(|(f, _)| f.clone());
            let scope = match &enclosing {
                Some(f) if !is_def || tok.text != *f => format!("{module_scope}::{f}"),
                _ => module_scope.clone(),
            };

            if !is_def && let Some(caller) = &enclosing {
                let next_is_call = tokens.get(idx + 1).is_some_and(|t| t.text == "(");
                let prev_is_ll_call = lang == Lang::Ll && idx > 0 && tokens[idx - 1].text == "call";
                if next_is_call || prev_is_ll_call {
                    self.call_edges
                        .entry(caller.clone())
                        .or_default()
                        .insert(tok.text.clone());
                }
            }

            self.references.push(RefSite {
                file: path.to_string(),
                name: tok.text.clone(),
                span: (tok.start, tok.end),
                line: tok.line,
                scope,
                enclosing_fn: enclosing,
                is_definition: is_def,
            });
        }
    }

    pub fn definitions_named(&self, name: &str) -> Vec<&SymbolDef> {
        self.definitions.iter().filter(|d| d.name == name).collect()
    }

    pub fn references_named(&self, name: &str) -> Vec<&RefSite> {
        self.references.iter().filter(|r| r.name == name).collect()
    }

    /// Legacy name-based call-graph estimate. For Rust diagnostics by definition
    /// span use [`crate::RustLibrary::dead_functions`].
    pub fn dead_functions(&self) -> Vec<&SymbolDef> {
        let mut reachable: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();

        for def in &self.definitions {
            if def.kind == SymbolKind::Function
                && def.is_entry
                && reachable.insert(def.name.clone())
            {
                queue.push_back(def.name.clone());
            }
        }

        while let Some(cur) = queue.pop_front() {
            if let Some(callees) = self.call_edges.get(&cur) {
                for callee in callees {
                    if reachable.insert(callee.clone()) {
                        queue.push_back(callee.clone());
                    }
                }
            }
        }

        self.definitions
            .iter()
            .filter(|d| d.kind == SymbolKind::Function && !reachable.contains(&d.name))
            .collect()
    }
}

fn next_ident(tokens: &[Token], mut idx: usize) -> Option<usize> {
    while idx < tokens.len() {
        if tokens[idx].kind == TokKind::Ident {
            return Some(idx);
        }
        if matches!(tokens[idx].text.as_str(), ";" | "{" | "(") {
            return None;
        }
        idx += 1;
    }
    None
}

pub(crate) fn module_name_from_path(path: &str) -> String {
    let base = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .trim_end_matches(".rs")
        .trim_end_matches(".ll")
        .trim_end_matches(".pyi")
        .trim_end_matches(".py")
        .trim_end_matches(".json");
    base.to_string()
}
