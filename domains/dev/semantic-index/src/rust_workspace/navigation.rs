//! Find references ([`RustWorkspaceIndex::references_at`]), trait
//! implementation sites ([`RustWorkspaceIndex::implementations_of`]) and the
//! workspace crate dependency graph ([`RustWorkspaceIndex::crate_graph`]).
//!
//! Like the rest of `rust_workspace`, everything here is derived from the
//! CST index and the workspace manifests; no compiler runs. Reference search
//! resolves every identifier that carries the queried name and keeps the
//! ones that denote exactly the target definition:
//!
//! * Paths through `crate`, `self`, `super`, a workspace library or a module
//!   are resolved to a `(package, target, module path)` scope and matched
//!   against the scope of each same-named definition; a path that resolves
//!   nowhere in the workspace (`std::…`, other crates) is not a reference.
//! * `Type::name` and `Self::name` match associated items of that type name.
//! * Bare names resolve through the `use` declarations of the innermost
//!   enclosing block that has one (a `use` inside a function body is only
//!   visible in that block), then those of the enclosing module, then
//!   definitions of the same module, then the closest unique definition
//!   (same file, same package, workspace).
//! * A path into another module also follows that module's re-exports:
//!   `pub use` from any crate, `pub(…) use` from the same crate, and a
//!   private `use` only from that module and its descendants. Block-local
//!   `use` declarations are never re-exports. Re-export chains are followed
//!   for at most four hops counted from each occurrence, so
//!   the result does not depend on the order files are visited in.
//! * `recv.name()` matches every workspace method of that name, because the
//!   receiver type is unknown.
//!
//! An occurrence that could denote the target but also another definition
//! makes the query fail instead of being guessed. Macro-generated items, glob
//! imports and `use … as alias` renames of the target are not followed.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use super::{
    ItemDef, Result, Role, RustWorkspaceIndex, WorkspaceCrate, WorkspaceItemKind,
    WorkspaceLocation, for_each_node, impl_type_name, is_ident_kind,
    manifest::DepSpec,
    manifest::join_rel,
    manifest::safe_relative,
    next_token,
    query::{file_module_segments, inline_module_segments},
    same, text,
};
use crate::syntax::SyntaxNode;

/// How a [`WorkspaceReference`] uses its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReferenceKind {
    /// The name of the target definition itself.
    Definition,
    /// A call: `f()`, `a::f()`, `T::m()`, `x.m()` (also inside macro token trees).
    Call,
    /// Any other use of a type (struct, union, enum, trait or type alias).
    TypeUse,
    /// A path inside a `use` declaration.
    Import,
    /// Any other use (a function passed by value, a constant read, ...).
    Other,
}

/// One occurrence of a workspace definition.
///
/// `location` spans the occurrence's identifier; its `name`, `kind`, `item`
/// and `container` describe the referenced definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceReference {
    pub location: WorkspaceLocation,
    pub kind: ReferenceKind,
}

/// One `impl <Trait> for <Type>` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImplementationSite {
    /// Last path segment of the implemented trait, without generic arguments.
    pub trait_name: String,
    /// Source text of the self type with whitespace runs collapsed (`Vec<T>`).
    pub self_type: String,
    /// Span of the trait name in the `impl` header; `container` holds `self_type`.
    pub location: WorkspaceLocation,
    /// `[package] name` of the crate containing the `impl`.
    pub crate_name: String,
}

/// Dependency graph between workspace packages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrateGraph {
    /// Package names, sorted.
    pub nodes: Vec<String>,
    /// `(dependent, dependency)` pairs.
    pub edges: BTreeSet<(String, String)>,
}

impl CrateGraph {
    /// Packages ordered so that every dependency precedes its dependents
    /// (ties broken by name). When the graph has a cycle, the error holds one
    /// cycle as `[a, b, …]` meaning `a → b → … → a`, starting at its
    /// smallest name; a self-dependency is `[a]`.
    pub fn topo_order(&self) -> std::result::Result<Vec<String>, Vec<String>> {
        let mut pending: BTreeMap<&str, BTreeSet<&str>> = self
            .nodes
            .iter()
            .map(|n| (n.as_str(), BTreeSet::new()))
            .collect();
        for (from, to) in &self.edges {
            pending
                .entry(from.as_str())
                .or_default()
                .insert(to.as_str());
            pending.entry(to.as_str()).or_default();
        }
        let mut order = Vec::with_capacity(pending.len());
        loop {
            let ready = pending
                .iter()
                .find(|(_, deps)| deps.is_empty())
                .map(|(&n, _)| n);
            let Some(node) = ready else { break };
            pending.remove(node);
            for deps in pending.values_mut() {
                deps.remove(node);
            }
            order.push(node.to_string());
        }
        let Some((&start, _)) = pending.iter().next() else {
            return Ok(order);
        };
        // Every remaining node has a remaining dependency: walk until a repeat.
        let mut path: Vec<&str> = vec![start];
        loop {
            let last = path[path.len() - 1];
            let next = pending[last]
                .iter()
                .next()
                .copied()
                .expect("remaining nodes keep a dependency");
            if let Some(at) = path.iter().position(|&n| n == next) {
                let mut cycle: Vec<String> = path[at..].iter().map(|n| n.to_string()).collect();
                let min = (0..cycle.len()).min_by_key(|&i| &cycle[i]).unwrap_or(0);
                cycle.rotate_left(min);
                return Err(cycle);
            }
            path.push(next);
        }
    }
}

/// Manifest facts of one package needed to link the workspace.
pub(super) struct PackageManifest {
    pub lib_name: Option<String>,
    pub lib_path: Option<String>,
    pub deps: BTreeMap<String, DepSpec>,
}

/// Library and path-dependency facts of one package.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct CrateLinks {
    /// Library crate name usable as a path root.
    pub lib_name: Option<String>,
    /// Target key (see [`target_key`]) of the library root file.
    pub lib_target: String,
    /// Names of the workspace packages this one depends on (normal and build).
    pub deps: BTreeSet<String>,
}

/// Resolves each package's path dependencies (direct or inherited through
/// `[workspace.dependencies]`) to workspace packages, parallel to `crates`.
pub(super) fn link_crates(
    root: &Path,
    workspace_deps: &BTreeMap<String, DepSpec>,
    crates: &[WorkspaceCrate],
    manifests: Vec<PackageManifest>,
) -> Vec<CrateLinks> {
    let by_dir: BTreeMap<&str, &str> = crates
        .iter()
        .map(|c| (c.dir.as_str(), c.name.as_str()))
        .collect();
    crates
        .iter()
        .zip(manifests)
        .map(|(krate, manifest)| {
            let mut deps = BTreeSet::new();
            for (key, spec) in &manifest.deps {
                let dir = match (&spec.path, spec.workspace) {
                    (Some(path), _) => lexical_join(root, &krate.dir, path),
                    (None, true) => workspace_deps
                        .get(key)
                        .and_then(|w| w.path.as_deref())
                        .and_then(|path| lexical_join(root, "", path)),
                    (None, false) => None,
                };
                if let Some(name) = dir.and_then(|d| by_dir.get(d.as_str()).copied()) {
                    deps.insert(name.to_string());
                }
            }
            let lib_rel = manifest.lib_path.as_deref().unwrap_or("src/lib.rs");
            let lib_file = safe_relative(lib_rel)
                .map(|parts| join_rel(&krate.dir, &parts.join("/")))
                .unwrap_or_default();
            CrateLinks {
                lib_name: manifest.lib_name,
                lib_target: target_key(&lib_file, &krate.dir),
                deps,
            }
        })
        .collect()
}

/// `base/path` normalized lexically to a `/`-separated path relative to the
/// workspace root; `None` when it leaves the root.
///
/// A rooted `path` (`/ws/x`, `\ws\x` or `C:\ws\x`) is taken relative to
/// `root` instead of `base`. `has_root` rather than `is_absolute` keeps
/// prefix-less rooted paths such as `/ws/x` rooted on Windows, where they are
/// not absolute; on Unix the two are identical.
fn lexical_join(root: &Path, base: &str, path: &str) -> Option<String> {
    let absolute;
    let (base, path) = if Path::new(path).has_root() {
        absolute = Path::new(path)
            .strip_prefix(root)
            .ok()?
            .to_str()?
            .to_string();
        ("", absolute.as_str())
    } else {
        (base, path)
    };
    let mut out: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    for seg in path.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop()?;
            }
            s => out.push(s),
        }
    }
    Some(out.join("/"))
}

/// Identifies the Cargo target root a file belongs to: `src` (library and
/// `src/main.rs` share one module tree), `bin:<name>` for `src/bin`,
/// `tests:<name>`/`examples:<name>`/`benches:<name>`, or `file:<path>` for
/// custom target roots.
fn target_key(file: &str, crate_dir: &str) -> String {
    let in_crate = if crate_dir.is_empty() {
        file
    } else {
        file.strip_prefix(crate_dir)
            .and_then(|rest| rest.strip_prefix('/'))
            .unwrap_or(file)
    };
    let parts: Vec<&str> = in_crate.split('/').collect();
    match parts.as_slice() {
        ["src", "bin", t, ..] => format!("bin:{}", t.strip_suffix(".rs").unwrap_or(t)),
        ["src", _, ..] => "src".to_string(),
        [dir @ ("tests" | "examples" | "benches"), t, ..] => {
            format!("{dir}:{}", t.strip_suffix(".rs").unwrap_or(t))
        }
        _ => format!("file:{in_crate}"),
    }
}

/// Module a name lives in: package index, target root and module path.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Scope {
    krate: usize,
    target: String,
    module: Vec<String>,
}

fn has_ancestor(node: SyntaxNode<'_>, kind: &str) -> bool {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if n.kind() == kind {
            return true;
        }
        cur = n.parent();
    }
    false
}

/// Whether a `use` path identifier is the name the declaration binds
/// (`c` in `use a::b::c;` or `use a::{b, c};`, not `a` or `b`).
fn is_use_binding(node: SyntaxNode<'_>) -> bool {
    let mut cur = node;
    while let Some(p) = cur.parent()
        && p.kind() == "scoped_identifier"
        && same(p.child_by_field_name("name"), cur)
    {
        cur = p;
    }
    match cur.parent() {
        Some(p) if p.kind() == "use_declaration" => same(p.child_by_field_name("argument"), cur),
        Some(p) => p.kind() == "use_list",
        None => false,
    }
}

fn is_use_alias(node: SyntaxNode<'_>) -> bool {
    node.parent()
        .is_some_and(|p| p.kind() == "use_as_clause" && same(p.child_by_field_name("alias"), node))
}

/// `f(..)`, `a::f(..)`, `f::<T>(..)`, or `f(..)` inside a macro token tree.
fn is_path_call(node: SyntaxNode<'_>) -> bool {
    if node.parent().is_some_and(|p| p.kind() == "token_tree") {
        return next_token(node).is_some_and(|n| {
            n.kind() == "token_tree" && n.child(0).is_some_and(|c| c.kind() == "(")
        });
    }
    let mut cur = node;
    if let Some(p) = cur.parent()
        && p.kind() == "scoped_identifier"
        && same(p.child_by_field_name("name"), cur)
    {
        cur = p;
    }
    if let Some(p) = cur.parent()
        && p.kind() == "generic_function"
        && same(p.child_by_field_name("function"), cur)
    {
        cur = p;
    }
    cur.parent().is_some_and(|p| {
        p.kind() == "call_expression" && same(p.child_by_field_name("function"), cur)
    })
}

fn free_value(d: &ItemDef) -> bool {
    use WorkspaceItemKind as K;
    d.container.is_none() && !matches!(d.item, K::Field | K::Method | K::Macro | K::Variant)
}

fn free_type(d: &ItemDef) -> bool {
    d.item.is_type() && d.container.is_none()
}

/// Visibility of a `use` declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UseVis {
    /// No visibility modifier.
    Private,
    /// `pub(crate)`, `pub(super)`, `pub(self)`, `pub(in …)`.
    Restricted,
    /// Plain `pub`.
    Public,
}

/// One `use` binding of the resolver's name.
#[derive(Debug, Clone)]
struct UseBinding {
    /// Module the declaration sits in.
    scope: Scope,
    /// Byte range of the innermost enclosing block for a block-local `use`
    /// (visible only inside it), `None` for a module-level one.
    block: Option<(usize, usize)>,
    vis: UseVis,
    /// Definitions the binding may denote.
    defs: Vec<usize>,
}

impl UseBinding {
    /// Whether this binding re-exports its name to a path written in `from`.
    fn reexported_to(&self, from: &Scope) -> bool {
        if self.block.is_some() {
            return false;
        }
        let same_crate = from.krate == self.scope.krate && from.target == self.scope.target;
        match self.vis {
            UseVis::Public => true,
            UseVis::Restricted => same_crate,
            UseVis::Private => same_crate && from.module.starts_with(&self.scope.module),
        }
    }
}

/// Visibility of the `use_declaration` enclosing `node`, and the byte range
/// of its innermost enclosing block when it is block-local.
fn use_context(node: SyntaxNode<'_>, src: &str) -> (UseVis, Option<(usize, usize)>) {
    let mut cur = node.parent();
    let mut decl = None;
    while let Some(n) = cur {
        if n.kind() == "use_declaration" {
            decl = Some(n);
            break;
        }
        cur = n.parent();
    }
    let Some(decl) = decl else {
        return (UseVis::Private, None);
    };
    let vis = decl
        .children()
        .find(|c| c.kind() == "visibility_modifier")
        .map_or(UseVis::Private, |v| {
            if text(v, src).trim() == "pub" {
                UseVis::Public
            } else {
                UseVis::Restricted
            }
        });
    let mut cur = decl.parent();
    while let Some(n) = cur {
        match n.kind() {
            "mod_item" | "source_file" => return (vis, None),
            "block" => return (vis, Some((n.start_byte(), n.end_byte()))),
            _ => cur = n.parent(),
        }
    }
    (vis, None)
}

/// Bound on `use`-chain hops followed while resolving one occurrence.
const MAX_IMPORT_DEPTH: u8 = 4;

/// Resolves occurrences of one name to the definitions they may denote.
struct Resolver<'w> {
    ws: &'w RustWorkspaceIndex,
    name: String,
    /// Definitions carrying the name, with their scope.
    named: Vec<(usize, Scope)>,
    /// Per `(file, depth)`: each `use` binding of the name, resolved with
    /// the hop budget left at `depth`. Keying on the depth keeps a
    /// depth-truncated resolution from being reused at a shallower depth.
    imports: BTreeMap<(String, u8), Vec<UseBinding>>,
}

impl<'w> Resolver<'w> {
    fn new(ws: &'w RustWorkspaceIndex, name: &str) -> Self {
        let named = ws
            .defs
            .iter()
            .enumerate()
            .filter(|(_, d)| d.name == name)
            .map(|(i, _)| (i, Self::def_scope(ws, i)))
            .collect();
        Self {
            ws,
            name: name.to_string(),
            named,
            imports: BTreeMap::new(),
        }
    }

    fn def_scope(ws: &RustWorkspaceIndex, d: usize) -> Scope {
        let def = &ws.defs[d];
        let sf = &ws.files[&def.file];
        let dir = &ws.crates[sf.krate].dir;
        let mut module = file_module_segments(&def.file, dir);
        if let Some(n) = sf
            .tree
            .root_node()
            .descendant_for_byte_range(def.start, def.end)
        {
            module.extend(inline_module_segments(n, &sf.text));
        }
        Scope {
            krate: sf.krate,
            target: target_key(&def.file, dir),
            module,
        }
    }

    fn scope_of(&self, file: &str, node: SyntaxNode<'_>) -> Scope {
        let sf = &self.ws.files[file];
        let dir = &self.ws.crates[sf.krate].dir;
        let mut module = file_module_segments(file, dir);
        module.extend(inline_module_segments(node, &sf.text));
        Scope {
            krate: sf.krate,
            target: target_key(file, dir),
            module,
        }
    }

    fn lib_scope(&self, seg: &str) -> Option<Scope> {
        let k = self
            .ws
            .links
            .iter()
            .position(|l| l.lib_name.as_deref() == Some(seg))?;
        Some(Scope {
            krate: k,
            target: self.ws.links[k].lib_target.clone(),
            module: Vec::new(),
        })
    }

    fn select(&self, pred: impl Fn(&ItemDef, &Scope) -> bool) -> Vec<usize> {
        self.named
            .iter()
            .filter(|(d, s)| pred(&self.ws.defs[*d], s))
            .map(|(d, _)| *d)
            .collect()
    }

    /// The candidates of the closest proximity level: same file, then same
    /// package, then the workspace.
    fn nearest(&self, file: &str, candidates: Vec<usize>) -> Vec<usize> {
        let krate = self.ws.files.get(file).map(|f| f.krate);
        for level in 0..3 {
            let hits: Vec<usize> = candidates
                .iter()
                .copied()
                .filter(|&d| {
                    let def = &self.ws.defs[d];
                    match level {
                        0 => def.file == file,
                        1 => self.ws.files.get(&def.file).map(|f| f.krate) == krate,
                        _ => true,
                    }
                })
                .collect();
            if !hits.is_empty() {
                return hits;
            }
        }
        Vec::new()
    }

    /// Definitions the occurrence `node` (with `role`) may denote, sorted.
    fn candidates(
        &mut self,
        file: &str,
        node: SyntaxNode<'_>,
        role: &Role,
        depth: u8,
    ) -> Vec<usize> {
        use WorkspaceItemKind as K;
        let mut out = match role {
            Role::Definition(d) => vec![*d],
            Role::Lifetime => Vec::new(),
            Role::MacroName => self.nearest(file, self.select(|d, _| d.item == K::Macro)),
            Role::MethodCall => self.select(|d, _| d.item == K::Method),
            Role::FieldLike => self.select(|d, _| d.item == K::Field),
            Role::Path {
                qualifier,
                type_position,
            } => {
                let kind: fn(&ItemDef) -> bool = if *type_position {
                    free_type
                } else {
                    free_value
                };
                match qualifier.last().map(String::as_str) {
                    None => self.bare(file, node, kind, depth),
                    Some("<>") => Vec::new(),
                    Some(last) if last.is_empty() || self.ws.is_module_segment(last) => {
                        self.qualified(file, node, qualifier, kind, depth)
                    }
                    Some(owner) => self.nearest(
                        file,
                        self.select(|d, _| d.container.as_deref() == Some(owner)),
                    ),
                }
            }
        };
        out.sort_unstable();
        out.dedup();
        out
    }

    fn bare(
        &mut self,
        file: &str,
        node: SyntaxNode<'_>,
        kind: fn(&ItemDef) -> bool,
        depth: u8,
    ) -> Vec<usize> {
        let here = self.scope_of(file, node);
        if depth < MAX_IMPORT_DEPTH
            && let Some(imported) = self.imported(file, &here, node.start_byte(), depth)
        {
            return imported
                .into_iter()
                .filter(|&d| kind(&self.ws.defs[d]))
                .collect();
        }
        let local = self.select(|d, s| kind(d) && *s == here);
        if !local.is_empty() {
            return local;
        }
        self.nearest(file, self.select(|d, _| kind(d)))
    }

    fn qualified(
        &mut self,
        file: &str,
        node: SyntaxNode<'_>,
        qualifier: &[String],
        kind: fn(&ItemDef) -> bool,
        depth: u8,
    ) -> Vec<usize> {
        let here = self.scope_of(file, node);
        let from = here.clone();
        let (mut scope, rest, relative) = match qualifier[0].as_str() {
            "crate" => (
                Scope {
                    module: Vec::new(),
                    ..here
                },
                1,
                false,
            ),
            "self" => (here, 1, false),
            "super" => {
                let mut s = here;
                if s.module.pop().is_none() {
                    return Vec::new();
                }
                (s, 1, false)
            }
            "" => match qualifier.get(1).and_then(|seg| self.lib_scope(seg)) {
                Some(s) => (s, 2, false),
                None => return Vec::new(),
            },
            seg => match self.lib_scope(seg) {
                Some(s) => (s, 1, false),
                None => (here, 0, true),
            },
        };
        for seg in &qualifier[rest..] {
            match seg.as_str() {
                "super" => {
                    if scope.module.pop().is_none() {
                        return Vec::new();
                    }
                }
                "self" => {}
                s => scope.module.push(s.to_string()),
            }
        }
        let exact = self.select(|d, s| kind(d) && *s == scope);
        if !exact.is_empty() {
            return exact;
        }
        if depth < MAX_IMPORT_DEPTH {
            let reexported = self.reexported(&scope, &from, depth);
            if !reexported.is_empty() {
                return reexported
                    .into_iter()
                    .filter(|&d| kind(&self.ws.defs[d]))
                    .collect();
            }
        }
        if relative {
            // A module brought into scope by `use` or a parent module: match
            // definitions whose module path ends with the qualifier.
            return self.nearest(
                file,
                self.select(|d, s| kind(d) && s.module.ends_with(qualifier)),
            );
        }
        Vec::new()
    }

    /// Union of the `use` bindings of the name visible at byte `pos` in
    /// `here`, or `None` when the file binds no such name there. Bindings of
    /// the innermost enclosing block that has any shadow outer ones.
    fn imported(&mut self, file: &str, here: &Scope, pos: usize, depth: u8) -> Option<Vec<usize>> {
        let key = self.ensure_bindings(file, depth);
        let visible: Vec<&UseBinding> = self.imports[&key]
            .iter()
            .filter(|b| &b.scope == here && b.block.is_none_or(|(s, e)| s <= pos && pos < e))
            .collect();
        // Nested blocks containing `pos` start later the deeper they are.
        let innermost = visible.iter().map(|b| b.block.map(|(s, _)| s)).max()?;
        let mut out: Vec<usize> = visible
            .into_iter()
            .filter(|b| b.block.map(|(s, _)| s) == innermost)
            .flat_map(|b| b.defs.iter().copied())
            .collect();
        out.sort_unstable();
        out.dedup();
        Some(out)
    }

    /// Definitions re-exported into `scope` by `use` bindings of the name
    /// that a path written in `from` can see.
    fn reexported(&mut self, scope: &Scope, from: &Scope, depth: u8) -> Vec<usize> {
        let ws = self.ws;
        let files: Vec<&String> = ws
            .files
            .iter()
            .filter(|(rel, sf)| {
                sf.krate == scope.krate && target_key(rel, &ws.crates[sf.krate].dir) == scope.target
            })
            .map(|(rel, _)| rel)
            .collect();
        let mut out = Vec::new();
        for rel in files {
            let key = self.ensure_bindings(rel, depth);
            for b in &self.imports[&key] {
                if &b.scope == scope && b.reexported_to(from) {
                    out.extend(b.defs.iter().copied());
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Resolves the `use` bindings of the name in `file` with the hop budget
    /// left at `depth` and returns their cache key.
    fn ensure_bindings(&mut self, file: &str, depth: u8) -> (String, u8) {
        let key = (file.to_string(), depth);
        if self.imports.contains_key(&key) {
            return key;
        }
        let ws = self.ws;
        let sf = &ws.files[file];
        let mut found = Vec::new();
        for_each_node(&sf.tree, |n| {
            if is_ident_kind(n.kind())
                && text(n, &sf.text) == self.name
                && has_ancestor(n, "use_declaration")
            {
                found.push(n);
            }
        });
        let mut bindings = Vec::new();
        for n in found {
            let scope = self.scope_of(file, n);
            let (vis, block) = use_context(n, &sf.text);
            let defs = if is_use_alias(n) {
                // `use x::other as name;` binds the name to something else.
                Vec::new()
            } else if is_use_binding(n) {
                let role = ws.classify(file, &sf.text, n);
                self.candidates(file, n, &role, depth + 1)
            } else {
                continue;
            };
            bindings.push(UseBinding {
                scope,
                block,
                vis,
                defs,
            });
        }
        self.imports.insert(key.clone(), bindings);
        key
    }
}

impl RustWorkspaceIndex {
    /// Find all references to the definition whose name (definition or any
    /// use) is at `file`/`offset`, sorted by `(file, start)`.
    ///
    /// `file` is workspace-relative or absolute below the root (see
    /// [`Self::document_symbols`]); `offset` is a byte offset inside or
    /// directly after the identifier. The definition's own name is reported
    /// (as [`ReferenceKind::Definition`]) only when `include_declaration`.
    ///
    /// Errors: a file outside the workspace or not indexed, an offset not on
    /// an identifier, a lifetime or label, a name with no workspace
    /// definition, a name at `offset` that could denote several definitions,
    /// and any occurrence elsewhere that could denote the target as well as
    /// another definition (for example `x.len()` when two workspace types
    /// define `len`). See the module docs for the resolution rules.
    pub fn references_at(
        &self,
        file: &str,
        offset: usize,
        include_declaration: bool,
    ) -> Result<Vec<WorkspaceReference>> {
        let rel = self.normalize_indexed_file(file)?;
        let (name, role, (start, end)) = self.occurrence_at(&rel, offset)?;
        if role == Role::Lifetime {
            return Err(format!("`{name}` is a lifetime or label, not an item"));
        }
        let sf = &self.files[&rel];
        let node = sf
            .tree
            .root_node()
            .descendant_for_byte_range(start, end)
            .filter(|n| is_ident_kind(n.kind()))
            .ok_or_else(|| format!("no identifier at {rel}:{offset}"))?;
        let mut resolver = Resolver::new(self, &name);
        let target = match resolver.candidates(&rel, node, &role, 0).as_slice() {
            [] => return Err(format!("no workspace definition found for `{name}`")),
            [one] => *one,
            many => {
                let sites: Vec<String> = many
                    .iter()
                    .map(|&d| format!("{}:{}", self.defs[d].file, self.defs[d].line + 1))
                    .collect();
                return Err(format!(
                    "ambiguous `{name}`: defined at {}",
                    sites.join(", ")
                ));
            }
        };
        let def = &self.defs[target];

        let mut out = Vec::new();
        for (file, sf) in &self.files {
            // To look at the text is much faster than to visit all nodes.
            if !sf.text.contains(&name) {
                continue;
            }
            let mut occurrences = Vec::new();
            for_each_node(&sf.tree, |n| {
                if is_ident_kind(n.kind()) && text(n, &sf.text) == name {
                    occurrences.push(n);
                }
            });
            for n in occurrences {
                let role = self.classify(file, &sf.text, n);
                let candidates = resolver.candidates(file, n, &role, 0);
                if !candidates.contains(&target) {
                    continue;
                }
                if candidates.len() > 1 {
                    let others: Vec<String> = candidates
                        .iter()
                        .filter(|&&d| d != target)
                        .map(|&d| format!("{}:{}", self.defs[d].file, self.defs[d].line + 1))
                        .collect();
                    return Err(format!(
                        "ambiguous use of `{name}` at {file}:{}: may also denote {}",
                        n.start_row() + 1,
                        others.join(", ")
                    ));
                }
                let kind = if matches!(role, Role::Definition(_)) {
                    if !include_declaration {
                        continue;
                    }
                    ReferenceKind::Definition
                } else if has_ancestor(n, "use_declaration") {
                    ReferenceKind::Import
                } else if role == Role::MethodCall || is_path_call(n) {
                    ReferenceKind::Call
                } else if def.item.is_type() {
                    ReferenceKind::TypeUse
                } else {
                    ReferenceKind::Other
                };
                out.push(WorkspaceReference {
                    location: WorkspaceLocation {
                        file: file.clone(),
                        start: n.start_byte(),
                        end: n.end_byte(),
                        line: n.start_row(),
                        column: n.start_column(),
                        name: def.name.clone(),
                        kind: def.item.symbol_kind(),
                        item: def.item,
                        container: def.container.clone(),
                    },
                    kind,
                });
            }
        }
        out.sort_by(|a, b| {
            (&a.location.file, a.location.start).cmp(&(&b.location.file, b.location.start))
        });
        Ok(out)
    }

    /// Every `impl <trait_name> for <Type>` block in the workspace, sorted by
    /// `(crate_name, file, start)`.
    ///
    /// Traits are matched by their last path segment (`a::Draw` and `Draw`
    /// both match `impl b::Draw for T`); generic arguments are ignored, and
    /// negative impls (`impl !Send for T`) are skipped. A `trait_name` given
    /// as a path is reduced to its last segment as well.
    pub fn implementations_of(&self, trait_name: &str) -> Vec<ImplementationSite> {
        let wanted = trait_name.rsplit("::").next().unwrap_or(trait_name).trim();
        let mut out = Vec::new();
        for (file, sf) in &self.files {
            if !sf.text.contains(wanted) {
                continue;
            }
            for_each_node(&sf.tree, |node| {
                if node.kind() != "impl_item" || node.children().any(|c| c.kind() == "!") {
                    return;
                }
                let Some(leaf) = node.child_by_field_name("trait").and_then(trait_leaf) else {
                    return;
                };
                if text(leaf, &sf.text) != wanted {
                    return;
                }
                let self_type = node
                    .child_by_field_name("type")
                    .map(|t| {
                        text(t, &sf.text)
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                out.push(ImplementationSite {
                    trait_name: wanted.to_string(),
                    location: WorkspaceLocation {
                        file: file.clone(),
                        start: leaf.start_byte(),
                        end: leaf.end_byte(),
                        line: leaf.start_row(),
                        column: leaf.start_column(),
                        name: wanted.to_string(),
                        kind: WorkspaceItemKind::Trait.symbol_kind(),
                        item: WorkspaceItemKind::Trait,
                        container: Some(
                            impl_type_name(node, &sf.text).unwrap_or_else(|| self_type.clone()),
                        ),
                    },
                    self_type,
                    crate_name: self.crates[sf.krate].name.clone(),
                });
            });
        }
        out.sort_by(|a, b| {
            (&a.crate_name, &a.location.file, a.location.start).cmp(&(
                &b.crate_name,
                &b.location.file,
                b.location.start,
            ))
        });
        out
    }

    /// Dependency graph of the workspace packages. Edges come from
    /// `[dependencies]`, `[build-dependencies]` and their `target.<cfg>`
    /// forms whose `path` (directly or through `workspace = true` and
    /// `[workspace.dependencies]`) points at a workspace package; registry and
    /// git dependencies and `[dev-dependencies]` (which may legally form
    /// cycles) are not edges. Reflects the manifests as of the last
    /// [`Self::load`] or [`Self::refresh_changed`].
    pub fn crate_graph(&self) -> CrateGraph {
        let nodes: BTreeSet<String> = self.crates.iter().map(|c| c.name.clone()).collect();
        let edges = self
            .crates
            .iter()
            .zip(&self.links)
            .flat_map(|(c, l)| l.deps.iter().map(|d| (c.name.clone(), d.clone())))
            .collect();
        CrateGraph {
            nodes: nodes.into_iter().collect(),
            edges,
        }
    }
}

/// The trait name identifier of an `impl` header's `trait` field.
fn trait_leaf(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    match node.kind() {
        "type_identifier" => Some(node),
        "scoped_type_identifier" => node.child_by_field_name("name"),
        "generic_type" => node.child_by_field_name("type").and_then(trait_leaf),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(nodes: &[&str], edges: &[(&str, &str)]) -> CrateGraph {
        CrateGraph {
            nodes: nodes.iter().map(|n| n.to_string()).collect(),
            edges: edges
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        }
    }

    #[test]
    fn topo_order_puts_dependencies_first() {
        let g = graph(
            &["app", "core", "io", "util"],
            &[
                ("app", "io"),
                ("io", "core"),
                ("app", "util"),
                ("util", "core"),
            ],
        );
        assert_eq!(g.topo_order().unwrap(), ["core", "io", "util", "app"]);
    }

    #[test]
    fn topo_order_reports_cycles_and_self_loops() {
        let g = graph(
            &["a", "b", "c", "d"],
            &[("b", "c"), ("c", "d"), ("d", "b"), ("a", "b")],
        );
        assert_eq!(g.topo_order().unwrap_err(), ["b", "c", "d"]);
        let g = graph(&["solo", "x"], &[("solo", "solo"), ("x", "solo")]);
        assert_eq!(g.topo_order().unwrap_err(), ["solo"]);
    }

    #[test]
    fn target_keys_and_lexical_paths() {
        assert_eq!(target_key("c/src/lib.rs", "c"), "src");
        assert_eq!(target_key("c/src/a/b.rs", "c"), "src");
        assert_eq!(target_key("c/src/bin/tool.rs", "c"), "bin:tool");
        assert_eq!(target_key("c/src/bin/tool/x.rs", "c"), "bin:tool");
        assert_eq!(target_key("c/tests/flow/main.rs", "c"), "tests:flow");
        assert_eq!(target_key("lib.rs", ""), "file:lib.rs");
        let root = Path::new("/ws");
        assert_eq!(
            lexical_join(root, "crates/app", "../core").as_deref(),
            Some("crates/core")
        );
        assert_eq!(
            lexical_join(root, "", "./crates/x/").as_deref(),
            Some("crates/x")
        );
        assert_eq!(lexical_join(root, "a", "../../x"), None);
        assert_eq!(
            lexical_join(root, "a", "/ws/crates/y").as_deref(),
            Some("crates/y")
        );
        assert_eq!(lexical_join(root, "a", "/elsewhere/y"), None);
    }

    #[test]
    fn lexical_join_rooted_paths_ignore_base() {
        let root = Path::new("/ws");
        assert_eq!(lexical_join(root, "a/b", "/ws").as_deref(), Some(""));
        assert_eq!(
            lexical_join(root, "a/b", "/ws/crates/./y/../z").as_deref(),
            Some("crates/z")
        );
        assert_eq!(lexical_join(root, "a/b", "/ws/../x"), None);
        assert_eq!(lexical_join(root, "a/b", "/wsx/y"), None);
        assert_eq!(lexical_join(root, "", "/"), None);
    }
}
