//! `code-editor` backing for the Dev workspace and `semantic-index` navigation.
//!
//! [`DevCodeBuffer`] mirrors the Dev edit lines into a `code_editor::Document`
//! and keeps a chunked `Highlighter` current with incremental edits, so the
//! source view renders lexer-accurate colours (block comments and strings that
//! span lines included). Go to Definition and Safe Rename resolve through a
//! workspace-aware `semantic_index::RustWorkspaceIndex` built from saved files.
use crate::background_jobs::BackgroundComputePool;
use crate::dev_jobs::{DevRenameJob, Planned, RenameRequest};
use crate::studio_shell::DevWorkspaceState;
use code_editor::{CaptureKind, Document, EditOp, EditorConfig, Highlighter};
use semantic_index::{PlanError, RenameVerification, RustWorkspaceIndex, WorkspaceRename};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Rebuild from scratch after this many incremental edits so the mirror's
/// undo history stays bounded. The Dev state owns user-visible undo.
const REBUILD_AFTER_EDITS: u64 = 256;

#[derive(Debug, Clone, Default)]
pub struct DevCodeBuffer {
    doc: Option<Document>,
    text: String,
    highlighter: Highlighter,
    edits_since_rebuild: u64,
    /// Number of incremental (non-rebuild) syncs. Observable for tests.
    pub incremental_syncs: u64,
    /// Number of full rebuilds. Observable for tests.
    pub full_rebuilds: u64,
    // A command can outlive an edit and undo, save, or switch away and back.
    // Keep this transient identity separate from cursor and rendering changes.
    pub(crate) source_revision: std::sync::Arc<()>,
    // Like the mirror, a review lives only for this editor. A reopened
    // project must never retain an earlier confirmation or planned write.
    pub(crate) rename: Option<Box<RenameReview>>,
}

#[derive(Debug, Clone)]
pub(crate) struct RenameReview {
    root: PathBuf,
    pub file: String,
    cursor: (usize, usize),
    original: [u8; 32],
    pub old: String,
    pub new: String,
    pub overflow: bool,
    pub step: RenameStep,
}

#[derive(Debug, Clone)]
pub(crate) enum RenameStep {
    Current,
    Replacement,
    /// A background job is building the preview.
    Planning(Arc<DevRenameJob>),
    /// rust-analyzer could not check the rename. Holds why; continuing builds
    /// a preview labelled syntax-only, never silently.
    Unverified(String),
    Preview(Box<RenamePreview>),
}

#[derive(Debug, Clone)]
struct ReviewFile {
    path: String,
    first: usize,
    text: String,
    lines: Vec<usize>,
}

#[derive(Debug, Clone)]
pub(crate) struct RenamePreview {
    plan: WorkspaceRename,
    /// The index the plan was checked against. Publication rechecks disk.
    index: Arc<RustWorkspaceIndex>,
    files: Vec<ReviewFile>,
    checked: Vec<bool>,
    selected: usize,
    pub cursor: usize,
    pub confirming: bool,
}

pub(crate) struct RenameRow<'a> {
    pub path: &'a str,
    pub line: usize,
    pub column: usize,
    pub prefix: &'a str,
    pub suffix: &'a str,
    pub definition: bool,
    pub checked: bool,
}

impl RenamePreview {
    /// Retain one copy per touched source, not one line string per match.
    fn new(Planned { plan, index }: Planned) -> Result<Self, String> {
        let mut first = 0;
        let mut files = Vec::new();
        for (path, spans) in &plan.edits {
            let text = index.source(path).ok_or("Missing indexed source")?;
            let lines = std::iter::once(0)
                .chain(text.match_indices('\n').map(|(i, _)| i + 1))
                .collect();
            files.push(ReviewFile {
                path: path.clone(),
                first,
                text: text.to_owned(),
                lines,
            });
            first += spans.len();
        }
        if first == 0 {
            return Err("No matching identifiers in this workspace".into());
        }
        Ok(Self {
            plan,
            index,
            files,
            checked: vec![true; first],
            selected: first,
            cursor: 0,
            confirming: false,
        })
    }

    pub fn verification(&self) -> RenameVerification {
        self.plan.verification()
    }

    pub fn len(&self) -> usize {
        self.checked.len()
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn row(&self, row: usize) -> RenameRow<'_> {
        let file = &self.files[self.files.partition_point(|f| f.first <= row) - 1];
        let (start, end) = self.plan.edits[&file.path][row - file.first];
        let line = file.lines.partition_point(|&offset| offset <= start) - 1;
        let stop = file.lines.get(line + 1).copied().unwrap_or(file.text.len());
        let def = &self.plan.definition;
        RenameRow {
            path: &file.path,
            line: line + 1,
            column: start - file.lines[line] + 1,
            prefix: &file.text[file.lines[line]..start],
            suffix: file.text[end..stop].trim_end_matches(['\r', '\n']),
            definition: file.path == def.file && start == def.start,
            checked: self.checked[row],
        }
    }

    pub fn toggle(&mut self) -> Result<(), String> {
        self.confirming = false;
        if self.row(self.cursor).definition {
            return Err("The definition must remain selected".into());
        }
        self.checked[self.cursor] = !self.checked[self.cursor];
        if self.checked[self.cursor] {
            self.selected += 1;
        } else {
            self.selected -= 1;
        }
        Ok(())
    }
}

impl RenameReview {
    pub fn status(&self) -> String {
        match &self.step {
            RenameStep::Current => "Enter the current name at the cursor".into(),
            RenameStep::Replacement => "Enter the new name".into(),
            RenameStep::Planning(job) => {
                let (fraction, stage) = job.stage();
                format!(
                    "Planning rename: {stage} ({:.0}%). ESC cancels",
                    fraction * 100.0
                )
            }
            RenameStep::Unverified(why) => {
                let why = why.trim_end_matches('.');
                format!("rename unverified: {why}. Press ENTER for a syntax-only preview, or ESC")
            }
            RenameStep::Preview(view) => format!(
                "{} {} of {} edits for {} -> {} ({})",
                if view.confirming { "Confirm" } else { "Review" },
                view.selected(),
                view.len(),
                self.old,
                self.new,
                verification_label(view.verification()),
            ),
        }
    }

    /// The review still describes the editor it was started from.
    fn check_context(&self, dev: &DevWorkspaceState, root: &Path) -> Result<(), String> {
        // A source edit often moves the caret too. Report the unsaved work
        // first so a user can keep it and retry after saving.
        dev.require_clean_buffers()?;
        if root != self.root
            || dev.workspace_path()? != self.file
            || (dev.cursor_line, dev.cursor_col) != self.cursor
        {
            return Err("Workspace, source or cursor changed. Cancel and review again".into());
        }
        let (_, original) = dev.loaded().ok_or("Select a complete saved file")?;
        if foundation::sha256::sha256(original.as_bytes()) != self.original {
            return Err("Source changed. Cancel and review again".into());
        }
        Ok(())
    }

    pub fn advance(
        &mut self,
        dev: &mut DevWorkspaceState,
        root: &Path,
        pool: &mut BackgroundComputePool,
    ) -> Result<Option<String>, String> {
        self.check_context(dev, root)?;
        match &mut self.step {
            RenameStep::Current => {
                if self.old.is_empty() {
                    return Err("Enter the current name at the cursor".into());
                }
                self.step = RenameStep::Replacement;
            }
            RenameStep::Replacement => self.start_planning(dev, root, pool, false)?,
            RenameStep::Unverified(_) => self.start_planning(dev, root, pool, true)?,
            RenameStep::Planning(_) => {}
            RenameStep::Preview(view) if !view.confirming => view.confirming = true,
            RenameStep::Preview(view) => {
                // Reload and compare the complete plan before interpreting the
                // ordered choices. apply() rechecks disk again at publication.
                view.confirming = false;
                let mut choices = view.checked.iter();
                let selected = view
                    .plan
                    .select_edits(&view.index, |_, _| choices.next().copied().unwrap_or(false))?;
                if choices.next().is_some()
                    || selected.edits.values().map(Vec::len).sum::<usize>() != view.selected
                {
                    return Err("Rename selection changed. Cancel and review again".into());
                }
                return dev.apply_rename(root, &selected).map(Some);
            }
        }
        Ok(None)
    }

    fn start_planning(
        &mut self,
        dev: &mut DevWorkspaceState,
        root: &Path,
        pool: &mut BackgroundComputePool,
        syntax_only: bool,
    ) -> Result<(), String> {
        let job = DevRenameJob::spawn(
            pool,
            RenameRequest {
                root: root.to_owned(),
                file: self.file.clone(),
                original: self.original,
                offset: dev.cursor_offset()?,
                old: self.old.clone(),
                new: self.new.clone(),
                syntax_only,
            },
        )?;
        self.step = RenameStep::Planning(Arc::new(job));
        Ok(())
    }

    /// Takes a finished planning job. Returns the status to show, or `None`
    /// while it is still running.
    pub fn poll(&mut self, dev: &DevWorkspaceState, root: &Path) -> Option<String> {
        let RenameStep::Planning(job) = &self.step else {
            return None;
        };
        let result = job.poll()?;
        self.step = RenameStep::Replacement;
        let outcome = self.check_context(dev, root).and_then(|()| match result {
            Ok(planned) => {
                self.step = RenameStep::Preview(Box::new(RenamePreview::new(planned)?));
                Ok(())
            }
            Err(PlanError::Unverified(why)) => {
                self.step = RenameStep::Unverified(why);
                Ok(())
            }
            Err(refused) => Err(refused.to_string()),
        });
        Some(match outcome {
            Ok(()) => self.status(),
            Err(message) => message,
        })
    }
}

fn verification_label(verification: RenameVerification) -> &'static str {
    match verification {
        RenameVerification::Analyzer => "rust-analyzer checked",
        RenameVerification::SyntaxOnly => "syntax only, unverified",
    }
}

fn common_prefix(a: &str, b: &str) -> usize {
    let mut n = a
        .as_bytes()
        .iter()
        .zip(b.as_bytes())
        .take_while(|(x, y)| x == y)
        .count();
    while !(a.is_char_boundary(n) && b.is_char_boundary(n)) {
        n -= 1;
    }
    n
}

fn common_suffix(a: &str, b: &str) -> usize {
    let mut n = a
        .as_bytes()
        .iter()
        .rev()
        .zip(b.as_bytes().iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    while !(a.is_char_boundary(a.len() - n) && b.is_char_boundary(b.len() - n)) {
        n -= 1;
    }
    n
}

impl DevCodeBuffer {
    /// Mirrors `text`. Returns `true` when the document changed.
    pub fn sync(&mut self, text: &str) -> Result<bool, String> {
        if self.doc.is_some() && self.text == text {
            return Ok(false);
        }
        if let Some(doc) = self.doc.as_mut()
            && self.edits_since_rebuild < REBUILD_AFTER_EDITS
        {
            let prefix = common_prefix(&self.text, text);
            let suffix = common_suffix(&self.text[prefix..], &text[prefix..]);
            let old_end = self.text.len() - suffix;
            let new_end = text.len() - suffix;
            let op = EditOp::new(prefix..old_end, &text[prefix..new_end]);
            if doc.apply_edits(&[op], None).is_ok()
                && self
                    .highlighter
                    .apply_edit(doc.buffer(), prefix, old_end - prefix, new_end - prefix)
                    .is_ok()
            {
                self.text = text.to_owned();
                self.edits_since_rebuild += 1;
                self.incremental_syncs += 1;
                return Ok(true);
            }
        }
        let doc = Document::from_str_with_config(text, &EditorConfig::default());
        self.highlighter
            .rebuild_full(doc.buffer())
            .map_err(|e| e.to_string())?;
        self.doc = Some(doc);
        self.text = text.to_owned();
        self.edits_since_rebuild = 0;
        self.full_rebuilds += 1;
        Ok(true)
    }

    #[must_use]
    pub fn document(&self) -> Option<&Document> {
        self.doc.as_ref()
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Byte offset of a zero-based `(line, byte column)` position.
    pub fn offset(&self, line: usize, col: usize) -> Result<usize, String> {
        let buf = self.doc.as_ref().ok_or("No source loaded")?.buffer();
        let range = buf.line_byte_range(line).map_err(|e| e.to_string())?;
        let offset = range.start + col;
        if offset > range.end || !buf.is_char_boundary(offset) {
            return Err("Cursor outside the line".into());
        }
        Ok(offset)
    }

    /// Highlight spans for one zero-based line as `(start_col, end_col, kind)` byte columns.
    pub fn line_spans(&self, line: usize) -> Vec<(usize, usize, CaptureKind)> {
        let Some(doc) = self.doc.as_ref() else {
            return Vec::new();
        };
        let buf = doc.buffer();
        let Ok(range) = buf.line_byte_range(line) else {
            return Vec::new();
        };
        self.highlighter
            .query_range(buf, range.start, range.end)
            .unwrap_or_default()
            .into_iter()
            .map(|s| (s.start - range.start, s.end - range.start, s.kind))
            .collect()
    }
}

/// Colour for a highlight capture in the Dev source view.
#[must_use]
pub fn capture_color(kind: CaptureKind) -> u32 {
    use crate::viewport::rgb;
    match kind {
        CaptureKind::Keyword | CaptureKind::Boolean => rgb(198, 146, 250),
        CaptureKind::Type => rgb(129, 218, 186),
        CaptureKind::Function => rgb(130, 190, 255),
        CaptureKind::String => rgb(236, 196, 120),
        CaptureKind::Comment => rgb(120, 136, 156),
        CaptureKind::Number => rgb(246, 160, 110),
        CaptureKind::Macro | CaptureKind::Attribute => rgb(240, 130, 170),
        CaptureKind::Lifetime => rgb(250, 210, 120),
        CaptureKind::Operator | CaptureKind::Punctuation | CaptureKind::Identifier => {
            rgb(211, 223, 238)
        }
    }
}

impl DevWorkspaceState {
    /// Mirrors the current edit buffer into the `code-editor` document.
    pub fn sync_code_buffer(&mut self) -> Result<bool, String> {
        let text = self.edit_text().unwrap_or_default();
        self.code.sync(&text)
    }

    fn workspace_path(&self) -> Result<String, String> {
        let krate = self
            .crates
            .get(self.selected_crate_idx)
            .ok_or("Select a crate first")?;
        let file = self
            .files
            .get(self.selected_file_idx)
            .ok_or("Select a source first")?;
        if !file.ends_with(".rs") {
            return Err("Select a Rust source".into());
        }
        Ok(format!("{krate}/{file}"))
    }

    fn cursor_offset(&mut self) -> Result<usize, String> {
        self.sync_code_buffer()?;
        self.code.offset(self.cursor_line, self.cursor_col)
    }

    /// Opens `file` (relative to the Forge root) at a zero-based line and byte column.
    pub fn open_workspace_location(
        &mut self,
        forge_root: &Path,
        file: &str,
        line: usize,
        col: usize,
    ) -> Result<(), String> {
        if self.crates.is_empty() {
            self.scan_workspace(forge_root)?;
        }
        let (ci, rel) = self
            .crates
            .iter()
            .enumerate()
            .filter_map(|(i, c)| file.strip_prefix(&format!("{c}/")).map(|r| (i, r)))
            .max_by_key(|(i, _)| self.crates[*i].len())
            .ok_or_else(|| format!("{file} is outside the scanned crates"))?;
        let rel = rel.to_owned();
        if ci != self.selected_crate_idx {
            self.select_crate(ci, forge_root);
        }
        let fi = self
            .files
            .iter()
            .position(|f| *f == rel)
            .ok_or_else(|| format!("{rel} is not listed in its crate"))?;
        if fi != self.selected_file_idx || self.edit_lines.is_empty() {
            self.select_file(fi, forge_root);
        }
        if !self
            .edit_lines
            .get(line)
            .is_some_and(|s| s.is_char_boundary(col))
        {
            return Err("Definition outside the loaded source".into());
        }
        self.move_cursor(line as isize - self.cursor_line as isize);
        self.cursor_col = col;
        self.show_output = false;
        Ok(())
    }

    /// Resolves the identifier under the cursor and jumps to its definition.
    /// Works on saved sources so offsets agree with the workspace index.
    pub fn go_to_definition(&mut self, forge_root: &Path) -> Result<String, String> {
        if self.dirty {
            return Err("Save the source before Go to Definition".into());
        }
        let file = self.workspace_path()?;
        let offset = self.cursor_offset()?;
        let index = RustWorkspaceIndex::load(forge_root)?;
        let target = index.definition_at(&file, offset)?;
        self.open_workspace_location(forge_root, &target.file, target.line, target.column)?;
        Ok(format!(
            "def {} {}:{}:{}",
            target.name,
            target.file,
            target.line + 1,
            target.column + 1
        ))
    }

    pub(crate) fn begin_rename(&mut self, root: &Path) -> Result<String, String> {
        let file = self.workspace_path()?;
        let (_, original) = self.saved_source(root)?;
        let review = RenameReview {
            root: root.to_owned(),
            file,
            cursor: (self.cursor_line, self.cursor_col),
            original: foundation::sha256::sha256(original.as_bytes()),
            old: String::new(),
            new: String::new(),
            overflow: false,
            step: RenameStep::Current,
        };
        let status = review.status();
        self.code.rename = Some(Box::new(review));
        Ok(status)
    }

    fn rename_index(&self, root: &Path, file: &str) -> Result<RustWorkspaceIndex, String> {
        let (_, original) = self.saved_source(root)?;
        let index = RustWorkspaceIndex::load(root)?;
        if index.source(file) != Some(original) {
            return Err("Selected source changed or is outside the indexed workspace".into());
        }
        Ok(index)
    }

    /// Renames the struct, method or function under the cursor across the
    /// workspace. Comments and string literals are never edited. Requires
    /// clean buffers because it writes saved files, then reloads the view.
    pub fn safe_rename(&mut self, forge_root: &Path, new_name: &str) -> Result<String, String> {
        self.require_clean_buffers()?;
        let file = self.workspace_path()?;
        let index = self.rename_index(forge_root, &file)?;
        let offset = self.cursor_offset()?;
        let plan = index.plan_rename(&file, offset, new_name)?;
        self.apply_rename(forge_root, &plan)
    }

    fn apply_rename(
        &mut self,
        forge_root: &Path,
        plan: &WorkspaceRename,
    ) -> Result<String, String> {
        let changed = plan.apply(forge_root)?;
        self.code.rename = None;
        let (row, col) = (self.cursor_line, self.cursor_col);
        // Reopen this exact source. A fresh listing may have a different order.
        self.select_file(self.selected_file_idx, forge_root);
        self.show_output = false;
        self.move_cursor(row as isize - self.cursor_line as isize);
        self.cursor_col = self
            .edit_lines
            .get(self.cursor_line)
            .map_or(0, |s| col.min(s.len()));
        while !self
            .edit_lines
            .get(self.cursor_line)
            .is_none_or(|s| s.is_char_boundary(self.cursor_col))
        {
            self.cursor_col -= 1;
        }
        let note = match plan.verification() {
            RenameVerification::Analyzer => "",
            RenameVerification::SyntaxOnly => " (syntax only, unverified)",
        };
        Ok(format!(
            "renamed {} -> {} in {} file(s){note}",
            plan.old_name,
            plan.new_name,
            changed.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_applies_incremental_edits_and_matches_full_highlight() {
        let mut code = DevCodeBuffer::default();
        let start = "fn a() {}\n/* open\nstill */ let s = \"é\";\n";
        assert!(code.sync(start).unwrap());
        assert!(!code.sync(start).unwrap());
        assert_eq!(code.full_rebuilds, 1);
        let edited = "fn a() {}\n/* open\nstill */ let s = \"éx\"; // tail\n";
        assert!(code.sync(edited).unwrap());
        assert_eq!(code.incremental_syncs, 1);
        assert_eq!(code.document().unwrap().buffer().to_text(), edited);
        let full = code_editor::full_highlight(code.document().unwrap().buffer()).unwrap();
        let line2: Vec<_> = full
            .iter()
            .filter(|s| s.start >= 18 && s.end <= edited.len())
            .map(|s| s.kind)
            .collect();
        assert!(line2.contains(&CaptureKind::Comment));
        let spans = code.line_spans(2);
        assert_eq!(spans.first().map(|s| s.2), Some(CaptureKind::Comment));
        assert!(spans.iter().any(|s| s.2 == CaptureKind::String));
        assert_eq!(spans.last().map(|s| s.2), Some(CaptureKind::Comment));
        assert_eq!(code.offset(2, 0).unwrap(), "fn a() {}\n/* open\n".len());
        assert!(code.offset(0, 99).is_err());
    }
}
