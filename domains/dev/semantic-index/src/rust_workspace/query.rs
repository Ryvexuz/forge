//! Symbol queries over a loaded [`RustWorkspaceIndex`]: per-file outlines
//! ([`RustWorkspaceIndex::document_symbols`]), ranked workspace-wide symbol
//! search ([`RustWorkspaceIndex::workspace_symbols`]) and syntactic call-graph
//! neighbours ([`RustWorkspaceIndex::callers_of`],
//! [`RustWorkspaceIndex::callees_of`]).
//!
//! Every answer is derived from the CST index already held by the workspace;
//! no compiler is run and nothing is re-parsed.

use std::{cmp::Ordering, path::Path};

use super::{
    Result, RustWorkspaceIndex, WorkspaceItemKind, WorkspaceLocation, manifest::safe_relative,
};
use crate::syntax::SyntaxNode;

/// One workspace definition as reported by symbol queries.
///
/// `location` uses the same coordinates as [`WorkspaceLocation`] everywhere
/// else in this module: UTF-8 byte offsets, zero-based `line`, zero-based
/// byte `column`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSymbol {
    /// Identifier of the definition.
    pub name: String,
    pub kind: WorkspaceItemKind,
    /// `[package] name` of the owning workspace crate.
    pub crate_name: String,
    /// `::`-separated module path relative to the owning target root (`""`
    /// for items at the root of a lib, bin, test, example or bench target).
    /// Derived from Cargo's default file layout (`src/a/b.rs`,
    /// `src/a/mod.rs`, `src/bin/x/a.rs`, `tests/x/a.rs`, ...) plus enclosing
    /// inline `mod` blocks; `#[path]` attributes are not followed, and files
    /// outside `src/`, `tests/`, `examples/` and `benches/` (custom target
    /// entry points) count as target roots.
    pub module_path: String,
    pub location: WorkspaceLocation,
    /// The `impl`/`trait` self type for associated items, the enum for
    /// variants, the struct/union/variant for fields.
    pub container: Option<String>,
    /// Declared with unrestricted `pub` visibility (`pub(crate)`, `pub(super)`
    /// and `pub(in ..)` are not public). Enum variants, fields of enum
    /// variants and items declared inside a `trait` block take the visibility
    /// of their enum or trait. Items in trait `impl` blocks have no
    /// syntactic visibility and report `false`.
    pub is_pub: bool,
}

impl RustWorkspaceIndex {
    /// All indexed definitions in `file`, sorted by `(line, column, name)`.
    ///
    /// `file` is a workspace-relative path (`/` or `\` separated, `.`
    /// components ignored) or an absolute path below the workspace root.
    /// Paths that escape the root or name a file that is not indexed are
    /// errors.
    pub fn document_symbols(&self, file: &str) -> Result<Vec<WorkspaceSymbol>> {
        let rel = self.normalize_indexed_file(file)?;
        let mut out: Vec<WorkspaceSymbol> = self
            .defs
            .iter()
            .enumerate()
            .filter(|(_, d)| d.file == rel)
            .map(|(i, _)| self.workspace_symbol(i))
            .collect();
        out.sort_by(|a, b| {
            (a.location.line, a.location.column, &a.name).cmp(&(
                b.location.line,
                b.location.column,
                &b.name,
            ))
        });
        Ok(out)
    }

    /// Case-insensitive symbol search across every indexed crate.
    ///
    /// Matches are ranked by tier (0: name equals `query`, 1: name starts
    /// with `query`, 2: name contains `query`), then by `(name, crate_name,
    /// location.file, location.line, location.column)`. An empty `query`
    /// matches every definition. At most `limit` symbols are returned
    /// (`limit == 0` yields none).
    pub fn workspace_symbols(&self, query: &str, limit: usize) -> Vec<WorkspaceSymbol> {
        if limit == 0 {
            return Vec::new();
        }
        let needle = query.to_lowercase();
        let mut ranked: Vec<(u8, WorkspaceSymbol)> = self
            .defs
            .iter()
            .enumerate()
            .filter_map(|(i, d)| match_tier(&d.name, &needle).map(|t| (t, i)))
            .map(|(t, i)| (t, self.workspace_symbol(i)))
            .collect();
        ranked.sort_by(|(ta, a), (tb, b)| ta.cmp(tb).then_with(|| symbol_order(a, b)));
        ranked.truncate(limit);
        ranked.into_iter().map(|(_, s)| s).collect()
    }

    /// Bare names of functions whose bodies syntactically call `symbol`,
    /// sorted and deduplicated.
    ///
    /// Call edges are syntactic and keyed by unqualified identifiers merged
    /// across all workspace files: `a::f()`, `T::f()`, `x.f()` and `f()` all
    /// count as calls of `f`, and two functions sharing a name share one
    /// node. Unknown symbols yield an empty `Vec`.
    pub fn callers_of(&self, symbol: &str) -> Vec<String> {
        self.semantic_index()
            .call_edges
            .iter()
            .filter(|(_, callees)| callees.contains(symbol))
            .map(|(caller, _)| caller.clone())
            .collect()
    }

    /// Bare names syntactically called from the body of any function named
    /// `symbol`, sorted and deduplicated. Same bare-name edge model as
    /// [`Self::callers_of`]. Unknown symbols yield an empty `Vec`.
    pub fn callees_of(&self, symbol: &str) -> Vec<String> {
        self.semantic_index()
            .call_edges
            .get(symbol)
            .map(|callees| callees.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub(super) fn normalize_indexed_file(&self, file: &str) -> Result<String> {
        let relative = match Path::new(file).strip_prefix(&self.root) {
            Ok(stripped) if Path::new(file).has_root() => stripped
                .to_str()
                .ok_or_else(|| format!("file path is not UTF-8: {file}"))?
                .to_string(),
            _ => file.to_string(),
        };
        let rel = safe_relative(&relative)?.join("/");
        if self.files.contains_key(&rel) {
            Ok(rel)
        } else {
            Err(format!("file is not indexed in the workspace: {file}"))
        }
    }

    fn workspace_symbol(&self, d: usize) -> WorkspaceSymbol {
        let def = &self.defs[d];
        let sf = &self.files[&def.file];
        let krate = &self.crates[sf.krate];
        let name_node = sf
            .tree
            .root_node()
            .descendant_for_byte_range(def.start, def.end);
        let mut module = file_module_segments(&def.file, &krate.dir);
        let mut is_pub = false;
        if let Some(name_node) = name_node {
            module.extend(inline_module_segments(name_node, &sf.text));
            is_pub = declared_pub(name_node, &sf.text);
        }
        WorkspaceSymbol {
            name: def.name.clone(),
            kind: def.item,
            crate_name: krate.name.clone(),
            module_path: module.join("::"),
            location: self.location(d),
            container: def.container.clone(),
            is_pub,
        }
    }
}

fn match_tier(name: &str, needle: &str) -> Option<u8> {
    if needle.is_empty() {
        return Some(0);
    }
    let lower = name.to_lowercase();
    if lower == needle {
        Some(0)
    } else if lower.starts_with(needle) {
        Some(1)
    } else if lower.contains(needle) {
        Some(2)
    } else {
        None
    }
}

fn symbol_order(a: &WorkspaceSymbol, b: &WorkspaceSymbol) -> Ordering {
    (
        &a.name,
        &a.crate_name,
        &a.location.file,
        a.location.line,
        a.location.column,
        a.location.start,
    )
        .cmp(&(
            &b.name,
            &b.crate_name,
            &b.location.file,
            b.location.line,
            b.location.column,
            b.location.start,
        ))
}

/// Module segments implied by a file's position in Cargo's default layout.
pub(super) fn file_module_segments(file: &str, crate_dir: &str) -> Vec<String> {
    let in_crate = if crate_dir.is_empty() {
        file
    } else {
        file.strip_prefix(crate_dir)
            .and_then(|rest| rest.strip_prefix('/'))
            .unwrap_or(file)
    };
    let parts: Vec<&str> = in_crate.split('/').collect();
    let modules: &[&str] = match parts.as_slice() {
        // `src/bin/<target>.rs` or `src/bin/<target>/...`.
        ["src", "bin", rest @ ..] => rest.get(1..).unwrap_or(&[]),
        ["src", rest @ ..] => {
            if matches!(rest, ["lib.rs"] | ["main.rs"]) {
                &[]
            } else {
                rest
            }
        }
        // `<dir>/<target>.rs` or `<dir>/<target>/...`.
        ["tests" | "examples" | "benches", rest @ ..] => rest.get(1..).unwrap_or(&[]),
        _ => &[],
    };
    let mut out: Vec<String> = modules
        .iter()
        .map(|p| p.strip_suffix(".rs").unwrap_or(p).to_string())
        .collect();
    // `<target>/main.rs` is the root of a multi-file bin/test/example/bench.
    if out.last().is_some_and(|l| l == "mod")
        || (out.len() == 1 && out[0] == "main" && modules.len() == 1)
    {
        out.pop();
    }
    out
}

/// Names of the inline `mod` blocks enclosing a definition, outermost first.
pub(super) fn inline_module_segments(name_node: SyntaxNode<'_>, src: &str) -> Vec<String> {
    let mut segs = Vec::new();
    let mut cur = name_node.parent().and_then(|item| item.parent());
    while let Some(node) = cur {
        if node.kind() == "mod_item"
            && let Some(n) = node.child_by_field_name("name")
        {
            segs.push(n.text(src).to_string());
        }
        cur = node.parent();
    }
    segs.reverse();
    segs
}

fn has_pub_modifier(node: SyntaxNode<'_>, src: &str) -> bool {
    node.children()
        .any(|c| c.kind() == "visibility_modifier" && c.text(src).trim() == "pub")
}

fn declared_pub(name_node: SyntaxNode<'_>, src: &str) -> bool {
    let Some(item) = name_node.parent() else {
        return false;
    };
    if has_pub_modifier(item, src) {
        return true;
    }
    match item.kind() {
        "enum_variant" => {
            nearest_ancestor(item, "enum_item").is_some_and(|e| has_pub_modifier(e, src))
        }
        "field_declaration" => {
            let owner = item.parent().and_then(|list| list.parent());
            match owner {
                Some(variant) if variant.kind() == "enum_variant" => {
                    nearest_ancestor(variant, "enum_item").is_some_and(|e| has_pub_modifier(e, src))
                }
                _ => false,
            }
        }
        _ => item
            .parent()
            .filter(|list| list.kind() == "declaration_list")
            .and_then(|list| list.parent())
            .filter(|owner| owner.kind() == "trait_item")
            .is_some_and(|t| has_pub_modifier(t, src)),
    }
}

fn nearest_ancestor<'a>(node: SyntaxNode<'a>, kind: &str) -> Option<SyntaxNode<'a>> {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if n.kind() == kind {
            return Some(n);
        }
        cur = n.parent();
    }
    None
}
