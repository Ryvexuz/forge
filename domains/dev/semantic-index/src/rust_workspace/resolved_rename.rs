//! Workspace rename resolved by rust-analyzer.
//!
//! rust-analyzer proposes the edits. The syntax index then holds it to account:
//! every identifier in the workspace spelled like the old name must either be
//! one of those edits and resolve only to the renamed item, or resolve to
//! something else. Anything that cannot be resolved refuses the whole rename.
//! So does a use in code `cfg` disables: rust-analyzer still resolves names
//! there, but with the enabled code's imports, which can be wrong.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use code_editor::{
    Document, EditorConfig, JsonValue as J, LspRange, PositionEncoding, buffer_pos_to_lsp,
    decode_file_uri, lsp_pos_to_buffer,
};

use super::{
    ItemDef, Role, RustWorkspaceIndex, WorkspaceItemKind, WorkspaceRename, for_each_node,
    is_ident_kind,
    manifest::{MAX_FILE_BYTES, to_path},
    prev_token,
    rename::{PlanError, PlanObserver, RenameVerification, bare, validate_identifier},
    text,
};
use crate::{
    analyzer_session::{Analyzer, object, string, tool_command, uri},
    syntax::SyntaxNode,
};

/// Each use of the old name costs analyzer queries inside one time limit.
const MAX_OCCURRENCES: usize = 4096;
const MIB: u64 = 1 << 20;
/// `serde` keys whose string value is a path to code.
const SERDE_PATH_KEYS: [&str; 9] = [
    "default",
    "with",
    "serialize_with",
    "deserialize_with",
    "skip_serializing_if",
    "getter",
    "from",
    "into",
    "try_from",
];
/// Planning stops when less than this is left, so that the rename fails rather
/// than the system killing the program that asked for it.
const MEMORY_FLOOR: u64 = 1024 * MIB;
const ANALYZER_BASE: u64 = 512 * MIB;
const ANALYZER_PER_SOURCE_BYTE: u64 = 60;

type Result<T> = std::result::Result<T, PlanError>;
/// A definition or occurrence: relative file and identifier start byte.
type Key = (String, usize);
/// Replaced identifier spans by relative file.
type Edits = BTreeMap<String, Vec<(usize, usize)>>;

fn refused(why: impl Into<String>) -> PlanError {
    PlanError::Refused(why.into())
}

fn unverified(why: impl Into<String>) -> PlanError {
    PlanError::Unverified(why.into())
}

/// What rust-analyzer is expected to need for this much workspace source.
fn analyzer_memory(source_bytes: u64) -> u64 {
    ANALYZER_BASE + source_bytes.saturating_mul(ANALYZER_PER_SOURCE_BYTE)
}

/// Why planning must stop because less than `needed` bytes are free.
fn low_memory(observer: &dyn PlanObserver, needed: u64) -> Option<String> {
    let free = observer.available_memory()?;
    let gib = |bytes: u64| bytes as f64 / (1024 * MIB) as f64;
    (free < needed).then(|| {
        format!(
            "not enough free memory ({:.1} GiB free, {:.1} GiB needed); \
             close other programs and try again",
            gib(free),
            gib(needed)
        )
    })
}

/// Cancellation or low memory while the workspace is read.
fn stopped_reading(observer: &dyn PlanObserver) -> Option<PlanError> {
    if observer.cancelled() {
        return Some(PlanError::Cancelled);
    }
    low_memory(observer, MEMORY_FLOOR).map(refused)
}

/// One identifier spelled like the old name (raw or not).
struct Occurrence {
    start: usize,
    end: usize,
    line: usize,
    in_macro_body: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Resolved {
    Indexed(Key),
    /// A dependency, the standard library or an unindexed file.
    Elsewhere,
}

impl RustWorkspaceIndex {
    /// [`Self::load`] ahead of a rename: it stops with
    /// [`PlanError::Cancelled`] when `observer` asks, and refuses when memory
    /// runs low.
    pub fn load_observed(root: &Path, observer: &dyn PlanObserver) -> Result<Self> {
        Self::load_until(root, &mut || stopped_reading(observer))
    }

    /// Plans renaming the struct, function or method named at `file`/`offset`
    /// (its definition or any use) to `new_name`, as resolved by
    /// rust-analyzer. A trait method renames with its trait declaration,
    /// every implementation and their callers.
    ///
    /// The plan is all or nothing. [`PlanError::Refused`] means the rename is
    /// unsafe or unsupported: a use that cannot be resolved (disabled by
    /// `cfg`, inside a `macro_rules!` body, outside the module tree), a
    /// destination already used as an identifier anywhere, an edit outside the
    /// indexed sources, a field shorthand, or an item from outside the
    /// workspace. [`PlanError::Unverified`] means rust-analyzer is missing or
    /// failed, so nothing was checked. It never falls back to matching names;
    /// [`Self::plan_rename_syntax_only`] is the explicit, unverified option.
    ///
    /// Build scripts and proc macros stay disabled, but rust-analyzer runs
    /// Cargo and rustc, which honour the workspace's `.cargo` configuration.
    /// Only call this on trusted workspaces.
    pub fn plan_rename(
        &self,
        file: &str,
        offset: usize,
        new_name: &str,
    ) -> Result<WorkspaceRename> {
        self.plan_rename_observed(file, offset, new_name, &())
    }

    /// [`Self::plan_rename`], reporting progress and stopping with
    /// [`PlanError::Cancelled`] when `observer` asks. It blocks: run it off any
    /// UI thread.
    pub fn plan_rename_observed(
        &self,
        file: &str,
        offset: usize,
        new_name: &str,
        observer: &dyn PlanObserver,
    ) -> Result<WorkspaceRename> {
        let planned = self.plan_resolved(file, offset, new_name, observer);
        if observer.cancelled() {
            return Err(PlanError::Cancelled);
        }
        planned
    }

    fn plan_resolved(
        &self,
        file: &str,
        offset: usize,
        new_name: &str,
        observer: &dyn PlanObserver,
    ) -> Result<WorkspaceRename> {
        if new_name.len() as u64 > MAX_FILE_BYTES {
            return Err(refused(format!("rename exceeds {MAX_FILE_BYTES} bytes")));
        }
        validate_identifier(new_name).map_err(PlanError::Refused)?;
        let (spelling, role, span) = self
            .occurrence_at(file, offset)
            .map_err(PlanError::Refused)?;
        let name = bare(&spelling).to_string();
        match role {
            Role::Lifetime => {
                return Err(refused(format!("`{name}` is a lifetime or label")));
            }
            Role::Definition(d) => supported(&self.defs[d])?,
            _ => {}
        }
        if name == new_name {
            return Err(refused("destination equals the current name"));
        }
        self.check_destination(new_name)
            .map_err(PlanError::Refused)?;
        let occurrences = self.occurrences(&name);
        let total: usize = occurrences.values().map(Vec::len).sum();
        if total > MAX_OCCURRENCES {
            return Err(refused(format!(
                "`{name}` appears {total} times; at most {MAX_OCCURRENCES} can be verified"
            )));
        }

        if let Some(at) = self.named_by_serde(&name) {
            return Err(refused(format!(
                "{at}: a serde attribute names `{name}` in a string, which a rename does not rewrite"
            )));
        }

        let root = self
            .root
            .canonicalize()
            .map_err(|e| unverified(format!("{}: {e}", self.root.display())))?;
        let source_bytes = self.files.values().map(|f| f.text.len() as u64).sum();
        if let Some(why) = low_memory(observer, MEMORY_FLOOR + analyzer_memory(source_bytes)) {
            return Err(unverified(format!("rust-analyzer was not started: {why}")));
        }
        observer.progress(0.1, "rust-analyzer is loading the workspace");
        let stop = || {
            if observer.cancelled() {
                return Some("cancelled".to_string());
            }
            low_memory(observer, MEMORY_FLOOR)
        };
        let mut session = Session::start(self, &root, file, &occurrences, &stop, observer)?;
        let checked = session.checked_edits(file, span.0, &name, new_name, &occurrences);
        // A project that only partly loaded explains many refusals.
        let (target, edits) =
            checked.map_err(|error| match (error, &session.analyzer.warning) {
                (PlanError::Refused(why), Some(warning)) => {
                    refused(format!("{why} (rust-analyzer warned: {warning})"))
                }
                (error, _) => error,
            })?;
        session.analyzer.shutdown().map_err(unverified)?;
        observer.progress(0.98, "checking that no file changed");
        self.check_sources_on_disk().map_err(PlanError::Refused)?;

        self.finish_plan(name, new_name, target, edits, RenameVerification::Analyzer)
            .map_err(PlanError::Refused)
    }

    /// Where a `serde` attribute names `name` as a path inside a string.
    fn named_by_serde(&self, name: &str) -> Option<String> {
        for (rel, sf) in &self.files {
            if !sf.text.contains("serde") || !sf.text.contains(name) {
                continue;
            }
            let mut found = None;
            for_each_node(&sf.tree, |node| {
                if found.is_some() || node.kind() != "string_literal" {
                    return;
                }
                let key = prev_token(node)
                    .filter(|n| n.kind() == "=")
                    .and_then(prev_token);
                let path = text(node, &sf.text).trim_matches('"');
                if key.is_some_and(|k| SERDE_PATH_KEYS.contains(&text(k, &sf.text)))
                    && path.rsplit("::").next().map(bare) == Some(name)
                    && has_ancestor(node, "attribute_item")
                {
                    found = Some(format!("{rel}:{}", node.start_row() + 1));
                }
            });
            if found.is_some() {
                return found;
            }
        }
        None
    }

    /// Names of `macro_rules!` macros whose expansion mentions `cfg`.
    fn cfg_macros(&self) -> BTreeSet<&str> {
        let mut names = BTreeSet::new();
        for sf in self.files.values() {
            for_each_node(&sf.tree, |node| {
                if node.kind() == "macro_definition"
                    && text(node, &sf.text).contains("cfg")
                    && let Some(name) = node.child_by_field_name("name")
                {
                    names.insert(text(name, &sf.text));
                }
            });
        }
        names
    }

    /// Byte ranges of `rel` that a `cfg` could leave out. Too wide is fine:
    /// rust-analyzer decides what is actually disabled.
    fn gated_regions(&self, rel: &str, macros: &BTreeSet<&str>) -> Vec<(usize, usize)> {
        let sf = &self.files[rel];
        let mut regions = Vec::new();
        for_each_node(&sf.tree, |node| {
            let span = |n: SyntaxNode<'_>| (n.start_byte(), n.end_byte());
            match node.kind() {
                "attribute_item" | "inner_attribute_item" => {
                    let written = text(node, &sf.text);
                    // The analyzer always enables `test`.
                    if !written.contains("cfg") || written == "#[cfg(test)]" {
                        return;
                    }
                    let Some(parent) = node.parent() else { return };
                    let listed = node.kind() == "attribute_item"
                        && matches!(
                            parent.kind(),
                            "source_file"
                                | "declaration_list"
                                | "block"
                                | "field_declaration_list"
                                | "enum_variant_list"
                        );
                    let item = std::iter::successors(node.next_sibling(), |n| n.next_sibling())
                        .find(|n| {
                            !matches!(
                                n.kind(),
                                "attribute_item" | "line_comment" | "block_comment"
                            )
                        });
                    regions.push(match item.filter(|_| listed) {
                        Some(item) => (node.start_byte(), item.end_byte()),
                        None => span(parent),
                    });
                }
                "macro_invocation" => {
                    let called = node.child_by_field_name("macro").map(|m| {
                        let path = text(m, &sf.text);
                        path.rsplit("::").next().unwrap_or(path)
                    });
                    if called.is_some_and(|name| macros.contains(name))
                        || text(node, &sf.text).contains("cfg(")
                    {
                        regions.push(span(node));
                    }
                }
                _ => {}
            }
        });
        regions
    }

    fn occurrences(&self, name: &str) -> BTreeMap<String, Vec<Occurrence>> {
        let mut out = BTreeMap::new();
        for (rel, sf) in &self.files {
            if !sf.text.contains(name) {
                continue;
            }
            let mut found = Vec::new();
            for_each_node(&sf.tree, |node| {
                if !is_ident_kind(node.kind())
                    || bare(text(node, &sf.text)) != name
                    || node
                        .parent()
                        .is_some_and(|p| matches!(p.kind(), "lifetime" | "label"))
                {
                    return;
                }
                found.push(Occurrence {
                    start: node.start_byte(),
                    end: node.end_byte(),
                    line: node.start_row() + 1,
                    in_macro_body: has_ancestor(node, "macro_rule"),
                });
            });
            if !found.is_empty() {
                out.insert(rel.clone(), found);
            }
        }
        out
    }

    // The analyzer also reads files from disk. They must be the indexed bytes.
    fn check_sources_on_disk(&self) -> std::result::Result<(), String> {
        for (rel, sf) in &self.files {
            if fs::read(to_path(&self.root, rel)).is_ok_and(|b| b == sf.text.as_bytes()) {
                continue;
            }
            return Err(format!("{rel} changed since indexing; reload and re-plan"));
        }
        Ok(())
    }
}

fn supported(def: &ItemDef) -> Result<()> {
    use WorkspaceItemKind as K;
    if matches!(def.item, K::Struct | K::Function | K::Method) {
        return Ok(());
    }
    Err(refused(format!(
        "renaming {:?} `{}` is not supported (struct, fn and method only)",
        def.item, def.name
    )))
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

fn path_key(path: String) -> String {
    if cfg!(windows) {
        path.to_ascii_lowercase()
    } else {
        path
    }
}

struct Session<'a> {
    index: &'a RustWorkspaceIndex,
    observer: &'a dyn PlanObserver,
    root: PathBuf,
    analyzer: Analyzer<'a>,
    /// Decoded analyzer path to indexed file.
    paths: BTreeMap<String, String>,
    /// Position converters, built on demand.
    documents: BTreeMap<String, Document>,
}

impl<'a> Session<'a> {
    fn start(
        index: &'a RustWorkspaceIndex,
        root: &Path,
        selected: &str,
        occurrences: &BTreeMap<String, Vec<Occurrence>>,
        stop: &'a dyn Fn() -> Option<String>,
        observer: &'a dyn PlanObserver,
    ) -> Result<Self> {
        let mut paths = BTreeMap::new();
        for rel in index.files.keys() {
            let path = uri(&to_path(root, rel))
                .and_then(|u| decode_file_uri(&u).map_err(|e| e.to_string()))
                .map_err(unverified)?;
            paths.insert(path_key(path), rel.clone());
        }
        let command = tool_command("rust-analyzer", None, root);
        // A warning still loads the project; every use is checked below.
        let analyzer =
            Analyzer::start(command, root, true, stop).map_err(|why| match unavailable(root) {
                Some(missing) => unverified(missing),
                None => unverified(why),
            })?;
        let mut session = Self {
            index,
            observer,
            root: root.to_path_buf(),
            analyzer,
            paths,
            documents: BTreeMap::new(),
        };
        // Analyze exactly the indexed bytes wherever an answer depends on them.
        let open: BTreeSet<&str> = occurrences
            .keys()
            .map(String::as_str)
            .chain([selected])
            .collect();
        for rel in open {
            session
                .analyzer
                .open(&to_path(root, rel), &index.files[rel].text)
                .map_err(unverified)?;
        }
        Ok(session)
    }

    fn document(&mut self, rel: &str) -> &Document {
        let index = self.index;
        self.documents.entry(rel.to_string()).or_insert_with(|| {
            Document::from_str_with_config(&index.files[rel].text, &EditorConfig::default())
        })
    }

    /// `textDocument` and `position` parameters for a byte offset.
    fn at(&mut self, rel: &str, offset: usize) -> Result<(J, J)> {
        let position =
            buffer_pos_to_lsp(self.document(rel).buffer(), offset, PositionEncoding::Utf16)
                .map_err(|e| unverified(e.to_string()))?
                .to_json();
        let path = uri(&to_path(&self.root, rel)).map_err(unverified)?;
        Ok((object([("uri", string(&path))]), position))
    }

    fn indexed_file(&self, value: &J) -> Result<Option<String>> {
        let value = value
            .as_str()
            .ok_or_else(|| unverified("missing location URI"))?;
        let path = decode_file_uri(value).map_err(|e| unverified(e.to_string()))?;
        Ok(self.paths.get(&path_key(path)).cloned())
    }

    fn byte_range(&mut self, rel: &str, range: &J) -> Result<(usize, usize)> {
        let range = LspRange::from_json(range).map_err(|e| unverified(e.to_string()))?;
        let buf = self.document(rel).buffer();
        let convert = |pos| {
            lsp_pos_to_buffer(buf, pos, PositionEncoding::Utf16)
                .map_err(|e| unverified(e.to_string()))
        };
        Ok((convert(range.start)?, convert(range.end)?))
    }

    /// The items `method` (definition or declaration) reports for an offset.
    fn lookup(&mut self, method: &str, rel: &str, offset: usize) -> Result<BTreeSet<Resolved>> {
        let (document, position) = self.at(rel, offset)?;
        let answer = self
            .analyzer
            .request(
                method,
                object([("textDocument", document), ("position", position)]),
            )
            .map_err(unverified)?;
        let items = match answer {
            J::Null => Vec::new(),
            J::Array(items) => items,
            one @ J::Object(_) => vec![one],
            _ => return Err(unverified("unexpected definition response")),
        };
        let mut found = BTreeSet::new();
        for item in &items {
            let (target, range) = match item.get("targetUri") {
                Some(target) => (target, item.get("targetSelectionRange")),
                None => (
                    item.get("uri")
                        .ok_or_else(|| unverified("missing location URI"))?,
                    item.get("range"),
                ),
            };
            let Some(file) = self.indexed_file(target)? else {
                found.insert(Resolved::Elsewhere);
                continue;
            };
            let range = range.ok_or_else(|| unverified("missing location range"))?;
            let (mut start, _) = self.byte_range(&file, range)?;
            // A raw identifier's node starts at `r#`.
            if self.index.files[&file].text[..start].ends_with("r#") {
                start -= 2;
            }
            found.insert(Resolved::Indexed((file, start)));
        }
        Ok(found)
    }

    /// The renamed definition and every edit, after accounting for each use.
    fn checked_edits(
        &mut self,
        file: &str,
        offset: usize,
        name: &str,
        new_name: &str,
        occurrences: &BTreeMap<String, Vec<Occurrence>>,
    ) -> Result<(usize, Edits)> {
        self.observer.progress(0.45, "resolving the selected name");
        let target = self.target(file, offset, name)?;
        let def = &self.index.defs[target];
        self.observer.progress(0.5, "looking for disabled code");
        self.check_active(name, occurrences)?;
        self.observer.progress(0.6, "finding edits");
        let edits = self.rename_edits(def, new_name, occurrences)?;
        self.verify(def, name, file, offset, occurrences, &edits)?;
        Ok((target, edits))
    }

    /// The indexed definition the selected use stands for. A trait method
    /// implementation resolves to the trait's declaration.
    fn target(&mut self, file: &str, offset: usize, name: &str) -> Result<usize> {
        // The project is loaded; allow only a brief wait for a late answer.
        let give_up = Instant::now() + Duration::from_secs(2);
        let found = loop {
            let found = self.lookup("textDocument/declaration", file, offset)?;
            if !found.is_empty() {
                break found;
            }
            if Instant::now() >= give_up {
                return Err(refused(format!(
                    "rust-analyzer cannot resolve `{name}` here; it may be disabled by cfg, \
                     outside the module tree or generated by a macro"
                )));
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let mut found = found.into_iter();
        let (Some(first), None) = (found.next(), found.next()) else {
            return Err(refused(format!("`{name}` here names more than one item")));
        };
        let Resolved::Indexed(key) = first else {
            return Err(refused(format!(
                "`{name}` is defined outside the workspace sources"
            )));
        };
        let def = self
            .index
            .def_at
            .get(&key)
            .copied()
            .filter(|&d| bare(&self.index.defs[d].name) == name);
        let Some(def) = def else {
            return Err(refused(format!(
                "`{name}` here is a local binding, parameter or generated item; \
                 renaming it is not supported (struct, fn and method only)"
            )));
        };
        supported(&self.index.defs[def])?;
        Ok(def)
    }

    /// rust-analyzer's proposed edits, limited to identifier tokens.
    fn rename_edits(
        &mut self,
        def: &ItemDef,
        new_name: &str,
        occurrences: &BTreeMap<String, Vec<Occurrence>>,
    ) -> Result<Edits> {
        let (document, position) = self.at(&def.file, def.start)?;
        let answer = self
            .analyzer
            .try_request(
                "textDocument/rename",
                object([
                    ("textDocument", document),
                    ("position", position),
                    ("newName", string(new_name)),
                ]),
            )
            .map_err(unverified)?
            .map_err(|why| refused(format!("rust-analyzer refused the rename: {why}")))?;

        let mut files: Vec<(J, J)> = Vec::new();
        match (answer.get("changes"), answer.get("documentChanges")) {
            (Some(J::Object(map)), None) => {
                for (path, edits) in map {
                    files.push((string(path), edits.clone()));
                }
            }
            (None, Some(J::Array(items))) => {
                for item in items {
                    if item.get("kind").is_some() {
                        return Err(refused("the rename would create, move or delete files"));
                    }
                    let path = item
                        .get("textDocument")
                        .and_then(|d| d.get("uri"))
                        .ok_or_else(|| unverified("missing edit URI"))?;
                    let edits = item
                        .get("edits")
                        .ok_or_else(|| unverified("missing edits"))?;
                    files.push((path.clone(), edits.clone()));
                }
            }
            _ => return Err(unverified("missing or ambiguous workspace edits")),
        }

        let mut out: BTreeMap<String, BTreeSet<(usize, usize)>> = BTreeMap::new();
        for (path, edits) in &files {
            let Some(rel) = self.indexed_file(path)? else {
                return Err(refused(format!(
                    "the rename would change {}, outside the indexed sources",
                    path.as_str().unwrap_or("a file")
                )));
            };
            let edits = edits
                .as_array()
                .ok_or_else(|| unverified("missing text edits"))?;
            for edit in edits {
                let range = edit
                    .get("range")
                    .ok_or_else(|| unverified("missing edit range"))?;
                let (start, end) = self.byte_range(&rel, range)?;
                let sf = &self.index.files[&rel];
                let line = sf.text[..start].matches('\n').count() + 1;
                if let Some(kind) = trivia_at(sf.tree.root_node(), start) {
                    // Comments are never edited.
                    if kind.ends_with("comment") {
                        continue;
                    }
                    return Err(refused(format!(
                        "{rel}:{line}: the rename would edit inside a string literal"
                    )));
                }
                let inserted = edit.get("newText").and_then(J::as_str);
                let occurrence = occurrences.get(&rel).and_then(|found| {
                    found.iter().find(|o| {
                        o.end == end
                            && (o.start == start
                                || (o.start + 2 == start && sf.text[o.start..].starts_with("r#")))
                    })
                });
                let (Some(o), Some(true)) = (occurrence, inserted.map(|t| t == new_name)) else {
                    return Err(refused(format!(
                        "{rel}:{line}: the rename needs more than replacing the name here \
                         (for example a struct field shorthand); change that line first"
                    )));
                };
                out.entry(rel.clone()).or_default().insert((o.start, o.end));
            }
        }
        Ok(out
            .into_iter()
            .map(|(rel, spans)| (rel, spans.into_iter().collect()))
            .collect())
    }

    /// Refuses uses inside code that the analyzed `cfg` leaves out.
    fn check_active(
        &mut self,
        name: &str,
        occurrences: &BTreeMap<String, Vec<Occurrence>>,
    ) -> Result<()> {
        let macros = self.index.cfg_macros();
        for (rel, found) in occurrences {
            // Diagnostics cost a full analysis of the file, so ask only where a
            // use sits under something that could disable it. A module disabled
            // from its parent is unlinked and resolves nothing.
            let gated = self.index.gated_regions(rel, &macros);
            if !found
                .iter()
                .any(|o| gated.iter().any(|&(a, b)| a <= o.start && o.start < b))
            {
                continue;
            }
            for (start, end) in self.inactive(rel)? {
                if let Some(o) = found.iter().find(|o| start <= o.start && o.start < end) {
                    return Err(refused(format!(
                        "{rel}:{}: `{name}` appears in code disabled by cfg, which cannot be checked",
                        o.line
                    )));
                }
            }
        }
        Ok(())
    }

    /// Byte ranges rust-analyzer reports as disabled by `cfg`.
    fn inactive(&mut self, rel: &str) -> Result<Vec<(usize, usize)>> {
        let path = uri(&to_path(&self.root, rel)).map_err(unverified)?;
        let answer = self
            .analyzer
            .request(
                "textDocument/diagnostic",
                object([("textDocument", object([("uri", string(&path))]))]),
            )
            .map_err(unverified)?;
        let items = answer
            .get("items")
            .and_then(J::as_array)
            .ok_or_else(|| unverified("missing diagnostics"))?;
        let mut ranges = Vec::new();
        for item in items {
            if item.get("code").and_then(J::as_str) != Some("inactive_code") {
                continue;
            }
            let range = item
                .get("range")
                .ok_or_else(|| unverified("missing diagnostic range"))?;
            ranges.push(self.byte_range(rel, range)?);
        }
        Ok(ranges)
    }

    /// Accounts for every use of the old name, edited or not.
    fn verify(
        &mut self,
        target: &ItemDef,
        name: &str,
        selected_file: &str,
        selected_start: usize,
        occurrences: &BTreeMap<String, Vec<Occurrence>>,
        edits: &Edits,
    ) -> Result<()> {
        let edited = |rel: &str, start: usize| {
            edits
                .get(rel)
                .is_some_and(|spans| spans.iter().any(|s| s.0 == start))
        };
        if !edited(&target.file, target.start) {
            return Err(refused(format!(
                "rust-analyzer's rename omits the definition of `{name}`"
            )));
        }
        if !edited(selected_file, selected_start) {
            return Err(refused(format!(
                "the selected use is not one that renaming `{name}` changes"
            )));
        }
        // The definitions being renamed: the target and, for a trait method,
        // each implementation the analyzer edits.
        let renamed: BTreeSet<Resolved> = edits
            .iter()
            .flat_map(|(rel, spans)| spans.iter().map(move |s| (rel.clone(), s.0)))
            .filter(|key| self.index.def_at.contains_key(key))
            .map(Resolved::Indexed)
            .collect();

        let total: usize = occurrences.values().map(Vec::len).sum();
        let mut done = 0;
        for (rel, found) in occurrences {
            for o in found {
                done += 1;
                self.observer.progress(
                    0.7 + 0.25 * done as f32 / total.max(1) as f32,
                    &format!("checking use {done} of {total}"),
                );
                let at = format!("{rel}:{}", o.line);
                let is_edited = edited(rel, o.start);
                if !is_edited && o.in_macro_body {
                    return Err(refused(format!(
                        "{at}: `{name}` appears in a macro_rules body, which cannot be resolved"
                    )));
                }
                let definitions = self.lookup("textDocument/definition", rel, o.start)?;
                if definitions.is_empty() {
                    return Err(refused(format!(
                        "{at}: cannot resolve `{name}`; it may be disabled by cfg, outside \
                         the module tree or generated by a macro"
                    )));
                }
                if is_edited {
                    if !definitions.is_subset(&renamed) {
                        return Err(refused(format!(
                            "{at}: `{name}` here also names something that is not being renamed"
                        )));
                    }
                    continue;
                }
                let declarations = self.lookup("textDocument/declaration", rel, o.start)?;
                if !definitions.is_disjoint(&renamed) || !declarations.is_disjoint(&renamed) {
                    return Err(refused(format!(
                        "{at}: rust-analyzer's rename omits this use of `{name}`"
                    )));
                }
            }
        }
        Ok(())
    }
}

/// The comment or string literal containing `offset`, if any.
fn trivia_at(root: SyntaxNode<'_>, offset: usize) -> Option<&str> {
    let mut cur = root.descendant_for_byte_range(offset, offset);
    while let Some(node) = cur {
        if matches!(
            node.kind(),
            "line_comment" | "block_comment" | "string_literal" | "raw_string_literal"
        ) {
            return Some(node.kind());
        }
        cur = node.parent();
    }
    None
}

/// Why rust-analyzer cannot run at all, if that is the problem.
fn unavailable(root: &Path) -> Option<String> {
    let mut command = tool_command("rust-analyzer", None, root);
    match command.arg("--version").output() {
        Ok(out) if out.status.success() => None,
        Ok(out) => Some(format!(
            "rust-analyzer is not available: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(e) => Some(format!("rust-analyzer is not available: {e}")),
    }
}
