//! Workspace rename plans and their publication, plus the explicit syntax-only
//! planner. The verified planner is in `resolved_rename`. See the module docs
//! of `rust_workspace` for the trust model.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use code_editor::sha256_bytes;

use super::{
    Result, Role, RustWorkspaceIndex, WorkspaceItemKind, WorkspaceLocation, discover_workspace,
    error_count, for_each_node, is_ident_kind,
    manifest::{MAX_FILE_BYTES, to_path},
    text,
};
use crate::{SymbolKind, lexer::is_rust_keyword, syntax::SyntaxNode};

type Digest = [u8; 32];

/// How a plan's occurrences were chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameVerification {
    /// rust-analyzer resolved every use of the old name in the workspace.
    Analyzer,
    /// Names and syntax only. NOT verified: unrelated locals or methods can
    /// be selected and real uses missed. Review every edit.
    SyntaxOnly,
}

/// Why [`RustWorkspaceIndex::plan_rename`] produced no plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    /// The observer asked to stop. Nothing was planned.
    Cancelled,
    /// Checked, and unsafe or unsupported.
    Refused(String),
    /// rust-analyzer is missing or failed, so nothing was verified.
    Unverified(String),
}

/// Follows a plan that can take tens of seconds, and can stop it.
pub trait PlanObserver {
    fn cancelled(&self) -> bool {
        false
    }

    /// `fraction` is between 0 and 1 and never goes down.
    fn progress(&self, _fraction: f32, _stage: &str) {}

    /// Bytes of memory still usable, or `None` when the platform does not say.
    /// Planning stops before the PC runs out of it.
    fn available_memory(&self) -> Option<u64> {
        code_editor::available_memory_bytes()
    }
}

/// Ignores progress and never cancels.
impl PlanObserver for () {}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("rename cancelled"),
            Self::Refused(why) => f.write_str(why),
            Self::Unverified(why) => write!(f, "rename unverified: {why}"),
        }
    }
}

impl std::error::Error for PlanError {}

impl From<PlanError> for String {
    fn from(error: PlanError) -> Self {
        error.to_string()
    }
}

/// The public fields as planned, so later changes to them are detected.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Planned {
    old_name: String,
    new_name: String,
    definition: WorkspaceLocation,
    edits: BTreeMap<String, Vec<(usize, usize)>>,
}

/// A checked rename plan. Nothing is written until [`WorkspaceRename::apply`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRename {
    pub old_name: String,
    pub new_name: String,
    pub kind: SymbolKind,
    pub item: WorkspaceItemKind,
    pub definition: WorkspaceLocation,
    /// Byte spans (end exclusive, ascending) to replace, per relative file.
    pub edits: BTreeMap<String, Vec<(usize, usize)>>,
    /// Every source participated in checking names, even those without edits.
    base: BTreeMap<String, Digest>,
    /// Bind the public edit fields to the exact outputs that passed parsing.
    outputs: BTreeMap<String, Digest>,
    /// Cargo manifests and lock file: they decide what names resolve to.
    manifests: BTreeMap<String, Option<Digest>>,
    planned: Box<Planned>,
    verification: RenameVerification,
    include_custom_targets: bool,
    lib_names: BTreeSet<String>,
}

enum Mode {
    /// Struct or free function: every unqualified or workspace-path-qualified use.
    Item,
    /// Inherent method of the given self type.
    Method(String),
}

/// Strict and reserved keywords that cannot be plain identifiers (2015-2024).
fn is_reserved(name: &str) -> bool {
    is_rust_keyword(name)
        || matches!(
            name,
            "abstract"
                | "become"
                | "box"
                | "do"
                | "final"
                | "gen"
                | "macro"
                | "override"
                | "priv"
                | "try"
                | "typeof"
                | "unsized"
                | "virtual"
                | "yield"
                | "_"
        )
}

/// The name without a raw-identifier prefix.
pub(super) fn bare(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

pub(super) fn validate_identifier(name: &str) -> Result<()> {
    if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        || is_reserved(name)
    {
        return Err(format!(
            "invalid destination identifier `{name}` (keyword or not an identifier)"
        ));
    }
    Ok(())
}

fn splice(src: &str, spans: &[(usize, usize)], old_name: &str, new_name: &str) -> Result<String> {
    let mut len = src.len();
    let mut last = 0;
    for &(start, end) in spans {
        let Some(found) = src
            .get(start..end)
            .filter(|t| start >= last && bare(t) == old_name)
        else {
            return Err("invalid rename spans; re-plan the rename".into());
        };
        len = (len - found.len())
            .checked_add(new_name.len())
            .filter(|&n| n as u64 <= MAX_FILE_BYTES)
            .ok_or_else(|| format!("rename exceeds {MAX_FILE_BYTES} bytes"))?;
        last = end;
    }
    let mut out = String::with_capacity(len);
    last = 0;
    for &(start, end) in spans {
        out.push_str(&src[last..start]);
        out.push_str(new_name);
        last = end;
    }
    out.push_str(&src[last..]);
    Ok(out)
}

impl RustWorkspaceIndex {
    /// Plans a rename from names and syntax alone. The plan is labelled
    /// [`RenameVerification::SyntaxOnly`] and is NOT verified: use
    /// [`Self::plan_rename`], and offer this only as an explicit choice.
    ///
    /// Handles a struct, free function or inherent method. Rejected (never
    /// guessed): invalid or keyword destinations; a destination already used
    /// as an identifier anywhere (capture); more than one workspace definition
    /// of the old name; trait methods; raw identifiers; field uses of a
    /// renamed method; uses qualified by a path that does not go through
    /// `crate`/`self`/`super`/a workspace library/a workspace module (struct,
    /// fn) or through the method's own type or `Self` (method); and edits that
    /// would introduce new parse errors.
    ///
    /// Review every proposed edit. For a free function or struct, the syntax
    /// index cannot distinguish all unqualified uses from local bindings.
    /// For example, renaming `fn draw()` also selects `let draw = 1` in an
    /// unrelated function. For a method, bare locals are excluded but receiver
    /// types are not checked. A successful build alone cannot verify intent.
    pub fn plan_rename_syntax_only(
        &self,
        file: &str,
        offset: usize,
        new_name: &str,
    ) -> Result<WorkspaceRename> {
        if new_name.len() as u64 > MAX_FILE_BYTES {
            return Err(format!("rename exceeds {MAX_FILE_BYTES} bytes"));
        }
        validate_identifier(new_name)?;
        let (old_name, role, _) = self.occurrence_at(file, offset)?;
        let target = self.resolve(file, &old_name, &role)?;
        let def = &self.defs[target];
        let mode = match def.item {
            WorkspaceItemKind::Struct | WorkspaceItemKind::Function if def.container.is_none() => {
                Mode::Item
            }
            WorkspaceItemKind::Method if def.inherent => {
                Mode::Method(def.container.clone().unwrap_or_default())
            }
            WorkspaceItemKind::Method => {
                return Err(format!(
                    "`{old_name}` is a trait or trait-impl method; only inherent methods are supported"
                ));
            }
            other => {
                return Err(format!(
                    "renaming {other:?} `{old_name}` is not supported (struct, fn and inherent method only)"
                ));
            }
        };
        if old_name == new_name {
            return Err("destination equals the current name".into());
        }
        let same_name: Vec<String> = self
            .defs
            .iter()
            .filter(|d| d.name == old_name)
            .map(|d| format!("{:?} at {}:{}", d.item, d.file, d.line + 1))
            .collect();
        if same_name.len() != 1 {
            return Err(format!(
                "ambiguous `{old_name}`: {} definitions ({})",
                same_name.len(),
                same_name.join(", ")
            ));
        }

        self.check_destination(new_name)?;
        let raw_old = format!("r#{old_name}");
        let mut edits: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
        for (rel, sf) in &self.files {
            if !sf.text.contains(&old_name) {
                continue;
            }
            let mut failure: Option<String> = None;
            let mut spans = Vec::new();
            for_each_node(&sf.tree, |node| {
                if failure.is_some() || !is_ident_kind(node.kind()) {
                    return;
                }
                let t = text(node, &sf.text);
                let at = || format!("{rel}:{}", node.start_row() + 1);
                if t == raw_old {
                    failure = Some(format!(
                        "raw identifier `{raw_old}` at {} is not supported",
                        at()
                    ));
                    return;
                }
                if t != old_name {
                    return;
                }
                match self.decide(&mode, target, rel, &sf.text, node) {
                    Ok(true) => spans.push((node.start_byte(), node.end_byte())),
                    Ok(false) => {}
                    Err(why) => failure = Some(format!("{}: {why}", at())),
                }
            });
            if let Some(why) = failure {
                return Err(why);
            }
            if !spans.is_empty() {
                spans.sort_unstable();
                edits.insert(rel.clone(), spans);
            }
        }

        self.finish_plan(
            old_name,
            new_name,
            target,
            edits,
            RenameVerification::SyntaxOnly,
        )
    }

    /// Rejects a destination that any identifier already uses: it could
    /// capture, or be captured by, a renamed use.
    pub(super) fn check_destination(&self, new_name: &str) -> Result<()> {
        for (rel, sf) in &self.files {
            if !sf.text.contains(new_name) {
                continue;
            }
            let mut used = None;
            for_each_node(&sf.tree, |node| {
                if used.is_none()
                    && is_ident_kind(node.kind())
                    && bare(text(node, &sf.text)) == new_name
                    && !node
                        .parent()
                        .is_some_and(|p| matches!(p.kind(), "lifetime" | "label"))
                {
                    used = Some(node.start_row() + 1);
                }
            });
            if let Some(line) = used {
                return Err(format!(
                    "`{new_name}` is already used as an identifier at {rel}:{line}"
                ));
            }
        }
        Ok(())
    }

    pub(super) fn finish_plan(
        &self,
        old_name: String,
        new_name: &str,
        target: usize,
        edits: BTreeMap<String, Vec<(usize, usize)>>,
        verification: RenameVerification,
    ) -> Result<WorkspaceRename> {
        let mut outputs = BTreeMap::new();
        for (rel, spans) in &edits {
            let digest = self.rename_output(rel, spans, &old_name, new_name)?;
            outputs.insert(rel.clone(), digest);
        }
        let item = self.defs[target].item;
        let definition = self.location(target);
        let manifests = ["Cargo.toml".to_string(), "Cargo.lock".to_string()]
            .into_iter()
            .chain(
                self.crates
                    .iter()
                    .filter(|c| !c.dir.is_empty())
                    .map(|c| format!("{}/Cargo.toml", c.dir)),
            )
            .map(|rel| {
                let digest = manifest_digest(&self.root, &rel);
                (rel, digest)
            })
            .collect();
        Ok(WorkspaceRename {
            planned: Box::new(Planned {
                old_name: old_name.clone(),
                new_name: new_name.to_string(),
                definition: definition.clone(),
                edits: edits.clone(),
            }),
            old_name,
            new_name: new_name.to_string(),
            kind: item.symbol_kind(),
            item,
            definition,
            edits,
            base: self
                .files
                .iter()
                .map(|(rel, sf)| (rel.clone(), sha256_bytes(sf.text.as_bytes())))
                .collect(),
            outputs,
            manifests,
            verification,
            include_custom_targets: self.include_custom_targets,
            lib_names: self.lib_names.clone(),
        })
    }

    fn rename_output(
        &self,
        rel: &str,
        spans: &[(usize, usize)],
        old_name: &str,
        new_name: &str,
    ) -> Result<Digest> {
        let file = &self.files[rel];
        let updated =
            splice(&file.text, spans, old_name, new_name).map_err(|e| format!("{rel}: {e}"))?;
        if error_count(&self.parse_rust(&updated)?) > error_count(&file.tree) {
            return Err(format!("rename would introduce parse errors in {rel}"));
        }
        Ok(sha256_bytes(updated.as_bytes()))
    }

    /// Whether one occurrence of the old name is renamed (`Ok(true)`), left
    /// alone because it cannot denote the target (`Ok(false)`), or makes the
    /// rename unsafe (`Err`).
    fn decide(
        &self,
        mode: &Mode,
        target: usize,
        file: &str,
        src: &str,
        node: SyntaxNode<'_>,
    ) -> Result<bool> {
        let role = self.classify(file, src, node);
        match (mode, role) {
            (_, Role::Definition(d)) if d == target => Ok(true),
            (_, Role::Definition(_)) => Err("another definition with the same name".into()),
            (_, Role::Lifetime) => Ok(false),
            (Mode::Item, Role::MethodCall | Role::FieldLike) => {
                Err("the name is also used as a field or method name".into())
            }
            (Mode::Item, Role::MacroName) => Err("the name is also used as a macro name".into()),
            (Mode::Item, Role::Path { qualifier, .. }) => {
                if qualifier.iter().all(|seg| self.is_module_segment(seg)) {
                    Ok(true)
                } else {
                    Err(format!(
                        "qualified by `{}`, which is not a workspace crate or module",
                        qualifier.join("::")
                    ))
                }
            }
            (Mode::Method(_), Role::MethodCall) => Ok(true),
            (Mode::Method(_), Role::FieldLike) => {
                Err("the method name is also used as a field (access, literal or pattern)".into())
            }
            (Mode::Method(_), Role::MacroName) => Ok(false),
            (Mode::Method(owner), Role::Path { qualifier, .. }) => match qualifier.last() {
                // A bare name cannot denote a method: it is a local, parameter or other binding.
                None => Ok(false),
                Some(last) if last == owner => Ok(true),
                Some(_) => Err(format!(
                    "path `{}::…` does not go through `{owner}` or `Self`",
                    qualifier.join("::")
                )),
            },
        }
    }
}

const STALE: &str = "rename plan or workspace changed since review; re-plan the rename";

fn manifest_digest(root: &Path, rel: &str) -> Option<Digest> {
    fs::read(to_path(root, rel))
        .ok()
        .map(|bytes| sha256_bytes(&bytes))
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

impl WorkspaceRename {
    /// Fails if any indexed source, manifest or the source list under `root`
    /// differs from what was planned. [`Self::apply`] checks this again.
    pub fn check_unchanged(&self, root: &Path) -> Result<()> {
        self.check_workspace(root, false)
    }

    /// How the occurrences were chosen. Show this wherever a plan is reviewed.
    #[must_use]
    pub fn verification(&self) -> RenameVerification {
        self.verification
    }

    /// Select occurrences from an unmodified, full rename plan. The predicate
    /// receives each relative file and its half-open byte span in edit order.
    /// The definition must be retained. Omitting a real use leaves a name the
    /// compiler can no longer find; review the result accordingly.
    ///
    /// Checks the plan and the supplied index before selecting any edits. The
    /// selected plan keeps the original workspace checks, including files in
    /// which every edit was declined.
    pub fn select_edits(
        &self,
        index: &RustWorkspaceIndex,
        keep: impl FnMut(&str, (usize, usize)) -> bool,
    ) -> Result<Self> {
        if !self.is_as_planned() || self.preview(index).is_err() {
            return Err(STALE.into());
        }
        self.select(keep, |rel, spans| {
            index.rename_output(rel, spans, &self.old_name, &self.new_name)
        })
    }

    /// [`Self::select_edits`] without keeping an index alive: a large workspace
    /// costs gigabytes to hold. Only the edited sources under `root` are read
    /// here; [`Self::apply`] checks the whole workspace before writing.
    pub fn select_edits_on_disk(
        &self,
        root: &Path,
        keep: impl FnMut(&str, (usize, usize)) -> bool,
    ) -> Result<Self> {
        if !self.is_as_planned() {
            return Err(STALE.into());
        }
        self.check_edit_set()?;
        self.select(keep, |rel, spans| {
            let (src, _) = read_source(root, &to_path(root, rel), true)?;
            // Fails unless the file still holds the planned content.
            self.replacement(rel, &src)?;
            let updated = splice(&src, spans, &self.old_name, &self.new_name)?;
            Ok(sha256_bytes(updated.as_bytes()))
        })
    }

    fn is_as_planned(&self) -> bool {
        self.old_name == self.planned.old_name
            && self.new_name == self.planned.new_name
            && self.definition == self.planned.definition
            && self.edits == self.planned.edits
    }

    fn select(
        &self,
        mut keep: impl FnMut(&str, (usize, usize)) -> bool,
        output: impl Fn(&str, &[(usize, usize)]) -> Result<Digest>,
    ) -> Result<Self> {
        let def = &self.definition;
        let mut selected = self.clone();
        for (rel, spans) in &mut selected.edits {
            spans.retain(|&span| keep(rel, span));
        }
        if !selected
            .edits
            .get(&def.file)
            .is_some_and(|spans| spans.contains(&(def.start, def.end)))
        {
            return Err("the renamed definition must remain selected".into());
        }
        selected.edits.retain(|_, spans| !spans.is_empty());
        selected
            .outputs
            .retain(|rel, _| selected.edits.contains_key(rel));
        for (rel, spans) in &selected.edits {
            if spans != &self.edits[rel] {
                selected.outputs.insert(rel.clone(), output(rel, spans)?);
            }
        }
        Ok(selected)
    }

    fn check_edit_set(&self) -> Result<()> {
        if !self.edits.keys().eq(self.outputs.keys()) {
            return Err("rename edit set changed; re-plan the rename".into());
        }
        Ok(())
    }

    fn replacement(&self, rel: &str, src: &str) -> Result<String> {
        if sha256_bytes(src.as_bytes()) != self.base[rel] {
            return Err(format!(
                "{rel} changed since the workspace was indexed; reload and re-plan"
            ));
        }
        let updated = splice(src, &self.edits[rel], &self.old_name, &self.new_name)
            .map_err(|e| format!("{rel}: {e}"))?;
        if sha256_bytes(updated.as_bytes()) != self.outputs[rel] {
            return Err(format!("{rel}: planned edits changed; re-plan the rename"));
        }
        Ok(updated)
    }

    /// New full text of every edited file, computed from the checked index.
    pub fn preview(&self, idx: &RustWorkspaceIndex) -> Result<BTreeMap<String, String>> {
        self.check_edit_set()?;
        if idx.lib_names != self.lib_names || !idx.files.keys().eq(self.base.keys()) {
            return Err("workspace differs from the planned workspace".into());
        }
        let mut preview = BTreeMap::new();
        for (rel, file) in &idx.files {
            if self.outputs.contains_key(rel) {
                preview.insert(rel.clone(), self.replacement(rel, &file.text)?);
            } else if sha256_bytes(file.text.as_bytes()) != self.base[rel] {
                return Err(format!("{rel} differs from the planned content"));
            }
        }
        Ok(preview)
    }

    // A new caller or a conflicting binding in a previously unedited file
    // also invalidates the plan. Use the same discovery mode as the index.
    fn check_workspace(&self, root: &Path, published: bool) -> Result<()> {
        let workspace = discover_workspace(root, self.include_custom_targets)?;
        if workspace.lib_names != self.lib_names || !workspace.paths.keys().eq(self.base.keys()) {
            return Err("workspace changed since indexing; reload and re-plan".into());
        }
        for (rel, digest) in &self.manifests {
            if manifest_digest(root, rel) != *digest {
                return Err(format!("{rel} changed since planning; reload and re-plan"));
            }
        }
        for (rel, path) in &workspace.paths {
            let output = self.outputs.get(rel);
            let digest = if published { output } else { None }.unwrap_or(&self.base[rel]);
            let (src, _) = read_source(root, path, output.is_some())?;
            if sha256_bytes(src.as_bytes()) != *digest {
                return Err(format!("{rel} changed since indexing; reload and re-plan"));
            }
        }
        Ok(())
    }

    /// Stages checked replacements and independent originals alongside the
    /// edited files. Rechecks the workspace before publication and rolls back
    /// completed replacements in reverse order on error. An error lists any
    /// unrestored files and the locations of their retained originals.
    ///
    /// Each replacement is a single rename. The set is not crash-atomic. If
    /// interrupted during publication, sibling `.rename-<pid>-<id>.original`
    /// files contain the pre-rename bytes for manual recovery. Serialize writes
    /// to this workspace: path checks and the final move are separate OS calls.
    pub fn apply(&self, root: &Path) -> Result<Vec<String>> {
        self.apply_with(root, |from, to| fs::rename(from, to))
    }

    fn apply_with(
        &self,
        root: &Path,
        mut move_file: impl FnMut(&Path, &Path) -> io::Result<()>,
    ) -> Result<Vec<String>> {
        self.check_edit_set()?;
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let mut changes = Vec::with_capacity(self.edits.len());
        let mut published = 0;
        let result = (|| {
            for rel in self.edits.keys() {
                let path = to_path(root, rel);
                let (src, meta) = read_source(root, &path, true)?;
                let updated = self.replacement(rel, &src)?;
                let original = Version {
                    path,
                    meta,
                    digest: self.base[rel],
                };
                changes.push(Change::stage(root, rel, original, &src, &updated, id)?);
            }
            self.check_workspace(root, false)?;
            for change in &changes {
                change.check_staging(root)?;
            }
            for change in &changes {
                // The preceding moves may have taken time. Recheck the
                // particular destination and both siblings at its own turn.
                change.check_staging(root)?;
                change.original.check_at(root, &change.original.path)?;
                move_file(&change.staged.path, &change.original.path)
                    .map_err(|e| format!("publishing {}: {e}", change.rel))?;
                published += 1;
            }
            self.check_workspace(root, true)
        })();

        let mut errors = Vec::new();
        let mut remaining = Vec::new();
        if let Err(reason) = &result {
            errors.push(reason.clone());
        }
        for (i, change) in changes.iter().enumerate().rev() {
            if i >= published {
                change.staged.discard(root, &mut errors);
            } else if result.is_err() {
                // Never overwrite somebody else's new edits during rollback.
                if let Err(e) = change.restore(root, &mut move_file) {
                    let backup = &change.backup;
                    let status = if backup.check_at(root, &backup.path).is_ok() {
                        "original retained"
                    } else {
                        "original missing or unverifiable"
                    };
                    errors.push(format!(
                        "rollback failed for {}: {e}; {status} at {}",
                        change.rel,
                        backup.path.display()
                    ));
                    remaining.push(change.rel);
                }
                continue;
            }
            change.backup.discard(root, &mut errors);
        }
        let paths = self.edits.keys().cloned().collect::<Vec<_>>();
        if errors.is_empty() {
            return Ok(paths);
        }
        if result.is_ok() {
            errors.insert(0, format!("rename committed: {}", paths.join(", ")));
        } else if !remaining.is_empty() {
            remaining.reverse();
            errors.push(format!("already replaced: {}", remaining.join(", ")));
        }
        Err(errors.join("; "))
    }
}

fn io_error(path: &Path, e: io::Error) -> String {
    format!("{}: {e}", path.display())
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true; // FILE_ATTRIBUTE_REPARSE_POINT, including junctions.
        }
    }
    meta.is_symlink()
}

struct Entry {
    id: foundation::file_id::FileId,
    meta: fs::Metadata,
}

impl Entry {
    fn from_path(path: &Path, meta: fs::Metadata) -> Result<Self> {
        let id = foundation::file_id::FileId::from_path(path).map_err(|e| io_error(path, e))?;
        Ok(Self { id, meta })
    }

    fn from_file(path: &Path, file: &fs::File) -> Result<Self> {
        let meta = file.metadata().map_err(|e| io_error(path, e))?;
        let id = foundation::file_id::FileId::from_file(file).map_err(|e| io_error(path, e))?;
        Ok(Self { id, meta })
    }
}

fn same_version(a: &Entry, b: &Entry) -> bool {
    a.id == b.id
        && a.meta.len() == b.meta.len()
        && a.meta.modified().ok() == b.meta.modified().ok()
        && a.meta.permissions() == b.meta.permissions()
}

// Checking just the leaf would follow a redirected parent into another tree.
fn check_parents(root: &Path, path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .and_then(|p| p.strip_prefix(root).ok())
        .ok_or_else(|| format!("{} escapes the workspace", path.display()))?;
    let mut dir = root.to_path_buf();
    let mut parts = parent.components();
    loop {
        let meta = dir.symlink_metadata().map_err(|e| io_error(&dir, e))?;
        if !meta.is_dir() || is_link(&meta) {
            return Err(format!("{} is not a regular directory", dir.display()));
        }
        let Some(component) = parts.next() else {
            return Ok(());
        };
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(format!("{} escapes the workspace", path.display()));
        }
        dir.push(component);
    }
}

fn read_source(root: &Path, path: &Path, editing: bool) -> Result<(String, Entry)> {
    check_parents(root, path)?;
    let meta = path.symlink_metadata().map_err(|e| io_error(path, e))?;
    if !meta.is_file() || is_link(&meta) {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!("{} exceeds {MAX_FILE_BYTES} bytes", path.display()));
    }
    let expected = Entry::from_path(path, meta)?;
    if editing {
        if expected.meta.permissions().readonly() {
            return Err(format!("{} is read-only", path.display()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if expected.meta.nlink() != 1 {
                return Err(format!("{} has multiple hard links", path.display()));
            }
            let parent = path.parent().unwrap();
            if parent
                .symlink_metadata()
                .map_err(|e| io_error(parent, e))?
                .permissions()
                .readonly()
            {
                return Err(format!("{} is read-only", parent.display()));
            }
        }
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(editing)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    let opened = Entry::from_file(path, &file)?;
    if !same_version(&expected, &opened) {
        return Err(format!("{} changed while opening", path.display()));
    }
    let mut src = String::with_capacity(expected.meta.len() as usize);
    file.take(expected.meta.len() + 1)
        .read_to_string(&mut src)
        .map_err(|e| io_error(path, e))?;
    let current_meta = path.symlink_metadata().map_err(|e| io_error(path, e))?;
    let current = Entry::from_path(path, current_meta)?;
    if src.len() as u64 != expected.meta.len() || !same_version(&expected, &current) {
        return Err(format!("{} changed while reading", path.display()));
    }
    Ok((src, expected))
}

/// An expected file revision. Keep enough information to recognize our own
/// files after a move without keeping one file descriptor per workspace file.
struct Version {
    path: PathBuf,
    meta: Entry,
    digest: Digest,
}

impl Version {
    fn sibling(&self, root: &Path, id: u64, suffix: &str, contents: &str) -> Result<Self> {
        let name = self.path.file_name().unwrap().to_string_lossy();
        let path = self.path.with_file_name(format!(
            ".{name}.rename-{}-{id}.{suffix}",
            std::process::id()
        ));
        check_parents(root, &path)?;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&path).map_err(|e| io_error(&path, e))?;
        let created =
            foundation::file_id::FileId::from_file(&file).map_err(|e| io_error(&path, e))?;
        let written = file
            .write_all(contents.as_bytes())
            .and_then(|()| file.set_permissions(self.meta.meta.permissions()))
            .and_then(|()| file.sync_all());
        drop(file);
        let meta = path.symlink_metadata().map_err(|e| io_error(&path, e))?;
        let entry = Entry::from_path(&path, meta)?;
        if created != entry.id || !entry.meta.is_file() || is_link(&entry.meta) {
            return Err(format!("{} changed during staging", path.display()));
        }
        if let Err(e) = written {
            let mut problem = io_error(&path, e);
            if let Err(cleanup) = fs::remove_file(&path) {
                problem.push_str(&format!("; could not remove incomplete file: {cleanup}"));
            }
            return Err(problem);
        }
        Ok(Self {
            path,
            meta: entry,
            digest: sha256_bytes(contents.as_bytes()),
        })
    }

    fn check_at(&self, root: &Path, path: &Path) -> Result<()> {
        let (src, meta) = read_source(root, path, true)?;
        if !same_version(&self.meta, &meta) || sha256_bytes(src.as_bytes()) != self.digest {
            return Err(format!("{} changed during publication", path.display()));
        }
        Ok(())
    }

    fn discard(&self, root: &Path, errors: &mut Vec<String>) {
        if self
            .path
            .symlink_metadata()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return;
        }
        let removed = self
            .check_at(root, &self.path)
            .and_then(|()| fs::remove_file(&self.path).map_err(|e| io_error(&self.path, e)));
        if let Err(e) = removed {
            errors.push(format!("could not clean up {}: {e}", self.path.display()));
        }
    }
}

struct Change<'a> {
    rel: &'a str,
    original: Version,
    backup: Version,
    staged: Version,
}

impl<'a> Change<'a> {
    fn stage(
        root: &Path,
        rel: &'a str,
        original: Version,
        src: &str,
        updated: &str,
        id: u64,
    ) -> Result<Self> {
        let backup = original.sibling(root, id, "original", src)?;
        let staged = match original.sibling(root, id, "tmp", updated) {
            Ok(staged) => staged,
            Err(e) => {
                let mut problems = vec![e];
                backup.discard(root, &mut problems);
                return Err(problems.join("; "));
            }
        };
        Ok(Self {
            rel,
            original,
            backup,
            staged,
        })
    }

    fn check_staging(&self, root: &Path) -> Result<()> {
        let perms = self.original.meta.meta.permissions();
        if self.backup.meta.meta.permissions() != perms
            || self.staged.meta.meta.permissions() != perms
        {
            return Err(format!("{}: could not preserve permissions", self.rel));
        }
        self.backup.check_at(root, &self.backup.path)?;
        self.staged.check_at(root, &self.staged.path)
    }

    fn restore(
        &self,
        root: &Path,
        move_file: &mut impl FnMut(&Path, &Path) -> io::Result<()>,
    ) -> Result<()> {
        self.backup.check_at(root, &self.backup.path)?;
        self.staged.check_at(root, &self.original.path)?;
        move_file(&self.backup.path, &self.original.path)
            .map_err(|e| io_error(&self.original.path, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RENAME_FILES: [(&str, &str); 3] = [
        ("src/a.rs", "pub fn first() { crate::draw(); }\r\n"),
        ("src/lib.rs", "mod a;\nmod z;\r\npub fn draw() {}\n"),
        ("src/z.rs", "pub fn last() { crate::draw(); }"),
    ];

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "forge-workspace-rename-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            let ws = Self(root);
            fs::create_dir(ws.0.join("src")).unwrap();
            fs::write(
                ws.0.join("Cargo.toml"),
                "[workspace]\n[package]\nname = \"drawing\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            )
            .unwrap();
            for (rel, text) in RENAME_FILES {
                fs::write(ws.0.join(rel), text).unwrap();
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(ws.0.join("src/a.rs"), fs::Permissions::from_mode(0o750))
                    .unwrap();
            }
            ws
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn draw_plan(root: &Path) -> WorkspaceRename {
        let idx = RustWorkspaceIndex::load(root).unwrap();
        let (file, contents) = RENAME_FILES[1];
        assert_eq!(idx.source(file), Some(contents));
        // These tests exercise publication, which is the same for both planners.
        idx.plan_rename_syntax_only(file, contents.find("draw").unwrap(), "render")
            .unwrap()
    }

    fn check_prefix(root: &Path, published: usize) {
        for (i, (rel, src)) in RENAME_FILES.iter().enumerate() {
            let expected = if i < published {
                src.replace("draw", "render")
            } else {
                src.to_string()
            };
            assert_eq!(
                fs::read(root.join(rel)).unwrap(),
                expected.as_bytes(),
                "{rel}"
            );
        }
    }

    fn sidecars(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        fs::read_dir(root.join("src"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with('.'))
            .map(|path| {
                let bytes = fs::read(&path).unwrap();
                (path, bytes)
            })
            .collect()
    }

    #[test]
    fn final_move_failure_restores_both_preceding_files_in_reverse_and_retries() {
        let ws = Scratch::new();
        let plan = draw_plan(&ws.0);
        let perms = fs::metadata(ws.0.join("src/a.rs")).unwrap().permissions();
        let mut moves = Vec::new();
        let error = plan
            .apply_with(&ws.0, |from, to| {
                moves.push(to.strip_prefix(&ws.0).unwrap().to_path_buf());
                if to.ends_with("z.rs") {
                    check_prefix(&ws.0, 2);
                    fs::remove_file(from)?;
                }
                fs::rename(from, to)
            })
            .unwrap_err();
        assert!(error.contains("src/z.rs"), "{error}");
        assert_eq!(
            moves,
            [0, 1, 2, 1, 0].map(|i| PathBuf::from(RENAME_FILES[i].0))
        );
        check_prefix(&ws.0, 0);
        assert_eq!(
            fs::metadata(ws.0.join("src/a.rs")).unwrap().permissions(),
            perms
        );
        assert!(sidecars(&ws.0).is_empty());
        plan.apply(&ws.0).unwrap();
        check_prefix(&ws.0, 3);
        assert!(sidecars(&ws.0).is_empty());
    }

    #[test]
    fn rollback_failure_and_intervening_edit_each_keep_their_recovery() {
        let ws = Scratch::new();
        let plan = draw_plan(&ws.0);
        let first = ws.0.join("src/a.rs");
        let second = ws.0.join("src/lib.rs");
        let external = b"// external editor\n";
        let error = plan
            .apply_with(&ws.0, |from, to| {
                if to.ends_with("z.rs") {
                    check_prefix(&ws.0, 2);
                    fs::write(&first, external)?;
                    fs::remove_file(from)?;
                } else if to == second && from.extension().unwrap() == "original" {
                    // Race the restore after validation with a real directory conflict.
                    fs::rename(to, ws.0.join("interrupted"))?;
                    fs::create_dir(to)?;
                }
                fs::rename(from, to)
            })
            .unwrap_err();
        assert!(
            error.contains("src/z.rs") && error.contains("rollback failed"),
            "{error}"
        );
        assert!(
            error.contains("already replaced: src/a.rs, src/lib.rs"),
            "{error}"
        );
        assert_eq!(fs::read(&first).unwrap(), external);
        assert!(second.is_dir());
        fs::rename(&first, ws.0.join("external")).unwrap();
        fs::remove_dir(&second).unwrap();
        let retained = sidecars(&ws.0);
        assert_eq!(retained.len(), 2);
        for (path, bytes) in retained {
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert_eq!(path.extension().unwrap(), "original");
            let (rel, text) = if path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".a.rs.")
            {
                RENAME_FILES[0]
            } else {
                RENAME_FILES[1]
            };
            assert_eq!(bytes, text.as_bytes());
            fs::rename(path, ws.0.join(rel)).unwrap();
        }
        check_prefix(&ws.0, 0);
        plan.apply(&ws.0).unwrap();
        check_prefix(&ws.0, 3);
        assert_eq!(fs::read(ws.0.join("external")).unwrap(), external);
    }

    #[test]
    fn changes_to_later_source_after_first_move_are_preserved() {
        let ws = Scratch::new();
        let last = ws.0.join("src/z.rs");
        let edit = RENAME_FILES[2].1.replace("last", "next");
        let error = draw_plan(&ws.0)
            .apply_with(&ws.0, |from, to| {
                fs::rename(from, to)?;
                if to.ends_with("a.rs") && from.extension().unwrap() == "tmp" {
                    fs::write(&last, &edit)?;
                }
                Ok(())
            })
            .unwrap_err();
        assert!(error.contains("z.rs"), "{error}");
        assert_eq!(fs::read_to_string(&last).unwrap(), edit);
        for (rel, text) in &RENAME_FILES[..2] {
            assert_eq!(fs::read_to_string(ws.0.join(rel)).unwrap(), *text);
        }
        assert!(sidecars(&ws.0).is_empty());
    }

    #[test]
    fn swapped_sibling_is_never_published_or_removed_as_ours() {
        for (when, suffix, committed) in [("a.rs", "tmp", false), ("z.rs", "original", true)] {
            let ws = Scratch::new();
            let external = b"an unrelated file";
            let mut swapped = None;
            let error = draw_plan(&ws.0)
                .apply_with(&ws.0, |from, to| {
                    fs::rename(from, to)?;
                    if to.ends_with(when) && from.extension().unwrap() == "tmp" {
                        let path = sidecars(&ws.0)
                            .into_keys()
                            .find(|path| {
                                path.file_name()
                                    .unwrap()
                                    .to_string_lossy()
                                    .starts_with(".z.rs.")
                                    && path.extension().unwrap() == suffix
                            })
                            .unwrap();
                        fs::remove_file(&path)?;
                        fs::write(&path, external)?;
                        swapped = Some(path);
                    }
                    Ok(())
                })
                .unwrap_err();
            let swapped = swapped.unwrap();
            assert_eq!(error.contains("rename committed"), committed, "{error}");
            assert!(error.contains(&swapped.display().to_string()), "{error}");
            assert_eq!(
                sidecars(&ws.0),
                BTreeMap::from([(swapped, external.to_vec())])
            );
            check_prefix(&ws.0, if committed { 3 } else { 0 });
        }
    }

    #[test]
    fn interrupted_publication_leaves_complete_originals_and_retry_preserves_them() {
        const CHILD: &str = "FORGE_TEST_RENAME_INTERRUPTION";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            check_prefix(&root, 0);
            draw_plan(&root)
                .apply_with(&root, |from, to| {
                    fs::rename(from, to)?;
                    std::process::exit(73);
                })
                .unwrap();
            panic!("child did not reach the first move");
        }

        let ws = Scratch::new();
        let plan = draw_plan(&ws.0);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(concat!(
                "rust_workspace::rename::tests::",
                "interrupted_publication_leaves_complete_originals_and_retry_preserves_them"
            ))
            .env(CHILD, &ws.0)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(73), "{output:?}");
        check_prefix(&ws.0, 1);
        let retained = sidecars(&ws.0);
        assert_eq!(retained.len(), 5);
        for (rel, text) in RENAME_FILES {
            let name = Path::new(rel).file_name().unwrap().to_string_lossy();
            let original = retained
                .iter()
                .find(|(path, _)| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(&format!(".{name}.rename-"))
                        && path.extension().unwrap() == "original"
                })
                .unwrap();
            assert_eq!(original.1, text.as_bytes());
            assert_eq!(
                original.0.metadata().unwrap().permissions(),
                ws.0.join(rel).metadata().unwrap().permissions()
            );
        }
        assert!(plan.apply(&ws.0).is_err());
        check_prefix(&ws.0, 1);
        let (first, text) = RENAME_FILES[0];
        let bytes = retained
            .values()
            .find(|bytes| **bytes == text.as_bytes())
            .unwrap();
        fs::write(ws.0.join(first), bytes).unwrap();
        plan.apply(&ws.0).unwrap();
        check_prefix(&ws.0, 3);
        assert_eq!(sidecars(&ws.0), retained);
    }

    #[test]
    fn exceeding_the_indexed_file_size_is_rejected_before_publication() {
        let ws = Scratch::new();
        let path = ws.0.join("src/z.rs");
        let mut src = format!("{}\n//", RENAME_FILES[2].1);
        src.extend(std::iter::repeat_n(
            'x',
            MAX_FILE_BYTES as usize - src.len(),
        ));
        fs::write(&path, &src).unwrap();
        let index = RustWorkspaceIndex::load(&ws.0).unwrap();
        let (file, contents) = RENAME_FILES[1];
        let error = index
            .plan_rename_syntax_only(file, contents.find("draw").unwrap(), "render")
            .unwrap_err();
        assert!(
            error.contains("src/z.rs") && error.contains("exceeds"),
            "{error}"
        );
        assert_eq!(fs::read(&path).unwrap(), src.as_bytes());
        assert!(sidecars(&ws.0).is_empty());
    }

    #[test]
    fn destination_identifiers_are_validated() {
        for bad in [
            "", "1abc", "a-b", "fn", "Self", "self", "_", "gen", "try", "café",
        ] {
            assert!(validate_identifier(bad).is_err(), "{bad}");
        }
        for ok in ["Gadget", "make_gadget", "_private", "x1"] {
            assert!(validate_identifier(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn splice_replaces_spans_in_order() {
        assert_eq!(
            splice("a Old b Old", &[(2, 5), (8, 11)], "Old", "New").unwrap(),
            "a New b New"
        );
    }
}
