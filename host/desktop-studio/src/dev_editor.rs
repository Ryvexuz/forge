//! `code-editor` backing for the Dev workspace and `semantic-index` navigation.
//!
//! [`DevCodeBuffer`] mirrors the Dev edit lines into a `code_editor::Document`
//! and keeps a chunked `Highlighter` current with incremental edits, so the
//! source view renders lexer-accurate colours (block comments and strings that
//! span lines included). Go to Definition and Safe Rename resolve through a
//! workspace-aware `semantic_index::RustWorkspaceIndex` built from saved files.
use crate::studio_shell::DevWorkspaceState;
use code_editor::{CaptureKind, Document, EditOp, EditorConfig, Highlighter};
use semantic_index::RustWorkspaceIndex;
use std::path::Path;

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

    /// Renames the struct, method or function under the cursor across the
    /// workspace. Comments and string literals are never edited. Requires
    /// clean buffers because it writes saved files, then reloads the view.
    pub fn safe_rename(&mut self, forge_root: &Path, new_name: &str) -> Result<String, String> {
        self.require_clean_buffers()?;
        if self.dirty {
            return Err("Save the source before renaming".into());
        }
        let file = self.workspace_path()?;
        let offset = self.cursor_offset()?;
        let index = RustWorkspaceIndex::load(forge_root)?;
        let plan = index.plan_rename(&file, offset, new_name)?;
        let changed = plan.apply(forge_root)?;
        let (row, col) = (self.cursor_line, self.cursor_col);
        let (ci, fi) = (self.selected_crate_idx, self.selected_file_idx);
        self.select_crate(ci, forge_root);
        self.select_file(fi, forge_root);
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
        Ok(format!(
            "renamed {} -> {} in {} file(s)",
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
