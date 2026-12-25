use foundation::path::Canonical as _;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use super::{DevDraft, DevDraftSnapshot, DevEdit, DevEditSnapshot, DevWorkspaceState};

#[path = "dev/text.rs"]
mod text;

impl DevWorkspaceState {
    /// Physical lines. A final newline also leaves an empty row for the cursor.
    pub(crate) const MAX_SOURCE_LINES: usize = 32_768;

    pub(crate) fn endings(&self) -> &[&'static str] {
        &self.endings
    }

    pub(crate) fn loaded(&self) -> Option<(&Path, &str)> {
        self.loaded
            .as_ref()
            .map(|(path, original)| (path.as_path(), original.as_str()))
    }

    pub(crate) fn drafts_empty(&self) -> bool {
        self.drafts.is_empty()
    }

    pub(crate) fn draft_snapshots(&self) -> Vec<DevDraftSnapshot> {
        self.drafts
            .iter()
            .map(|(path, draft)| DevDraftSnapshot {
                path: path.clone(),
                original: draft.original.clone(),
                edit: DevEditSnapshot {
                    lines: draft.edit.lines.clone(),
                    endings: draft.edit.endings.clone(),
                    line: draft.edit.line,
                    col: draft.edit.col,
                },
            })
            .collect()
    }

    pub(crate) fn restore_private_state(
        &mut self,
        endings: Vec<&'static str>,
        loaded: Option<(PathBuf, String)>,
        drafts: Vec<DevDraftSnapshot>,
    ) {
        self.code.source_revision = Default::default();
        self.endings = endings;
        self.loaded = loaded;
        self.drafts = drafts
            .into_iter()
            .map(|draft| {
                (
                    draft.path,
                    DevDraft {
                        original: draft.original,
                        edit: DevEdit {
                            lines: draft.edit.lines,
                            endings: draft.edit.endings,
                            line: draft.edit.line,
                            col: draft.edit.col,
                        },
                        undo: Vec::new(),
                        redo: Vec::new(),
                    },
                )
            })
            .collect();
        self.edit_undo_stack.clear();
        self.edit_redo_stack.clear();
    }

    pub(crate) fn require_clean_buffers(&self) -> Result<(), String> {
        if self.dirty
            || !self.drafts.is_empty()
            || self
                .loaded
                .as_ref()
                .is_some_and(|(_, original)| self.edit_text().as_ref() != Some(original))
        {
            return Err("Save all source drafts first".into());
        }
        Ok(())
    }

    pub(crate) fn saved_source(&self, root: &Path) -> Result<(&Path, &str), String> {
        self.require_clean_buffers()?;
        let (file, original) = self.loaded.as_ref().ok_or("Select a complete saved file")?;
        let package = self
            .crates
            .get(self.selected_crate_idx)
            .ok_or("Select a crate")?;
        let name = self
            .files
            .get(self.selected_file_idx)
            .ok_or("Select a file")?;
        let base = root.canonical().map_err(|e| e.to_string())?;
        if !Path::new(package)
            .components()
            .chain(Path::new(name).components())
            .all(|p| matches!(p, std::path::Component::Normal(_)))
            || *file != root.join(package).join(name)
            || !file
                .canonical()
                .is_ok_and(|p| p == base.join(package).join(name))
            || !fs::read(file).is_ok_and(|bytes| bytes == original.as_bytes())
        {
            return Err("Source changed on disk or outside workspace. Reload first".into());
        }
        Ok((file, original))
    }

    pub(crate) fn has_debug_draft(&self, path: &Path) -> bool {
        let same = |p: &PathBuf| p.canonical().is_ok_and(|current| current == path);
        self.drafts.keys().any(same)
            || self.loaded.as_ref().is_some_and(|(p, original)| {
                same(p) && (self.dirty || self.edit_text().as_ref() != Some(original))
            })
    }

    // A standalone view has no save target, Cargo package or writable buffer.
    pub(crate) fn debug_preview(path: &Path, body: &str) -> Self {
        let mut view = Self {
            files: vec![path.display().to_string()],
            edit_lines: body.lines().map(str::to_owned).collect(),
            ..Self::default()
        };
        view.refresh_preview();
        view
    }

    pub fn can_edit(&self) -> bool {
        self.loaded.is_some()
    }

    fn replace_edit(&mut self, edit: DevEdit) -> DevEdit {
        use std::mem::replace;
        DevEdit {
            lines: replace(&mut self.edit_lines, edit.lines),
            endings: replace(&mut self.endings, edit.endings),
            line: replace(&mut self.cursor_line, edit.line),
            col: replace(&mut self.cursor_col, edit.col),
        }
    }

    fn leave_file(&mut self) {
        use std::mem::take;
        self.code.source_revision = Default::default();
        self.save_error = None;
        if let Some((path, original)) = self.loaded.take()
            && self.dirty
        {
            self.drafts.insert(
                path,
                DevDraft {
                    original,
                    edit: DevEdit {
                        lines: take(&mut self.edit_lines),
                        endings: take(&mut self.endings),
                        line: self.cursor_line,
                        col: self.cursor_col,
                    },
                    undo: take(&mut self.edit_undo_stack),
                    redo: take(&mut self.edit_redo_stack),
                },
            );
        }
        self.edit_lines.clear();
        self.endings.clear();
        self.preview_lines.clear();
        self.edit_undo_stack.clear();
        self.edit_redo_stack.clear();
        self.editing = false;
        self.dirty = false;
        self.cursor_line = 0;
        self.cursor_col = 0;
        self.last_match_line = None;
    }

    pub fn scan_workspace(&mut self, forge_root: &Path) -> Result<usize, String> {
        if !forge_root.is_dir() {
            return Err(format!(
                "forge_root '{}' does not exist or is not a directory",
                forge_root.display()
            ));
        }

        let mut found = Vec::new();
        for layer in ["core", "platform", "host"] {
            let layer_dir = forge_root.join(layer);
            if layer_dir.is_dir()
                && let Ok(entries) = fs::read_dir(&layer_dir)
            {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir()
                        && p.join("Cargo.toml").is_file()
                        && let Some(name) = p.file_name().and_then(|s| s.to_str())
                    {
                        found.push(format!("{layer}/{name}"));
                    }
                }
            }
        }

        let domains_dir = forge_root.join("domains");
        if domains_dir.is_dir()
            && let Ok(domains) = fs::read_dir(&domains_dir)
        {
            for dom in domains.flatten() {
                let dp = dom.path();
                if !dp.is_dir() {
                    continue;
                }
                let Some(dname) = dp.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Ok(crates) = fs::read_dir(&dp) {
                    for entry in crates.flatten() {
                        let p = entry.path();
                        if p.is_dir()
                            && p.join("Cargo.toml").is_file()
                            && let Some(cname) = p.file_name().and_then(|s| s.to_str())
                        {
                            found.push(format!("domains/{dname}/{cname}"));
                        }
                    }
                }
            }
        }

        found.sort();
        if found.is_empty() {
            return Err(format!(
                "no Cargo crates discovered under '{}'",
                forge_root.display()
            ));
        }

        self.crates = found;
        self.selected_crate_idx = 0;
        self.select_crate(0, forge_root);
        Ok(self.crates.len())
    }

    pub fn select_crate(&mut self, idx: usize, forge_root: &Path) {
        let Some(rel_crate) = self.crates.get(idx).cloned() else {
            return;
        };
        self.selected_crate_idx = idx;
        let crate_dir = forge_root.join(&rel_crate);
        let mut files = Vec::new();
        collect_crate_files(&crate_dir, &crate_dir, &mut files);
        files.sort();
        self.files = files;
        self.selected_file_idx = 0;
        if self.files.is_empty() {
            self.leave_file();
        } else {
            self.select_file(0, forge_root);
        }
    }

    pub fn select_file(&mut self, idx: usize, forge_root: &Path) {
        let Some(rel_crate) = self.crates.get(self.selected_crate_idx) else {
            return;
        };
        let Some(rel_file) = self.files.get(idx) else {
            return;
        };
        let full_path = source_path(forge_root, rel_crate, rel_file);
        self.leave_file();
        self.selected_file_idx = idx;
        if let Some(draft) = self.drafts.remove(&full_path) {
            self.loaded = Some((full_path, draft.original));
            self.replace_edit(draft.edit);
            self.edit_undo_stack = draft.undo;
            self.edit_redo_stack = draft.redo;
            self.dirty = true;
            self.refresh_preview();
            return;
        }

        match fs::read_to_string(&full_path) {
            Ok(content) => {
                for (i, raw) in content.split_inclusive('\n').enumerate() {
                    if i == Self::MAX_SOURCE_LINES {
                        self.refresh_preview();
                        return; // A partial preview never receives a writable source.
                    }
                    if let Some(line) = raw.strip_suffix("\r\n") {
                        self.endings.push("\r\n");
                        self.edit_lines.push(line.to_string());
                    } else if let Some(line) = raw.strip_suffix('\n') {
                        self.endings.push("\n");
                        self.edit_lines.push(line.to_string());
                    } else {
                        self.edit_lines.push(raw.to_string());
                    }
                }
                if content.is_empty() || content.ends_with('\n') {
                    self.edit_lines.push(String::new());
                }
                self.loaded = Some((full_path, content));
                self.refresh_preview();
            }
            Err(e) => {
                self.preview_lines = vec![format!("Read only: {e} ({})", full_path.display())];
            }
        }
    }

    fn refresh_preview(&mut self) {
        if self.edit_lines.is_empty() {
            self.preview_lines.clear();
            self.cursor_line = 0;
            return;
        }
        self.cursor_line = self.cursor_line.min(self.edit_lines.len() - 1);
        let start = self.cursor_line.saturating_sub(6);
        let end = (start + 24).min(self.edit_lines.len());
        self.preview_lines = self.edit_lines[start..end].to_vec();
    }

    pub fn toggle_editing(&mut self) {
        if !self.can_edit() {
            return;
        }
        self.editing = !self.editing;
        self.refresh_preview();
    }

    pub fn toggle_output_view(&mut self) {
        self.show_output = !self.show_output;
        if self.show_output {
            self.output_scroll = self
                .output_scroll
                .min(self.last_output_lines.len().saturating_sub(1));
        }
    }

    pub fn scroll_output(&mut self, delta: isize) {
        if self.last_output_lines.is_empty() {
            self.output_scroll = 0;
            return;
        }
        let max_scroll = self.last_output_lines.len().saturating_sub(1) as isize;
        self.output_scroll = (self.output_scroll as isize + delta).clamp(0, max_scroll) as usize;
    }

    /// Parses the first `--> <path>:<line>:<col>` location emitted by `cargo`/`rustc`.
    pub fn parse_rustc_error_location(lines: &[String]) -> Option<(String, usize, usize)> {
        for raw in lines {
            let trimmed = raw.trim();
            let Some(rest) = trimmed.strip_prefix("-->") else {
                continue;
            };
            let rest = rest.trim();
            let mut parts = rest.rsplitn(3, ':');
            let (Some(col_s), Some(line_s), Some(path_s)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Ok(line) = line_s.trim().parse::<usize>() else {
                continue;
            };
            let Ok(col) = col_s.trim().parse::<usize>() else {
                continue;
            };
            if line == 0 || col == 0 {
                continue;
            }
            let norm = path_s.trim().replace('\\', "/");
            if norm.is_empty() {
                continue;
            }
            return Some((norm, line, col));
        }
        None
    }

    /// Opens the source file & 1-based `(line, col)` referenced by the first rustc diagnostic.
    pub fn jump_to_first_error(
        &mut self,
        forge_root: &Path,
    ) -> Result<(String, usize, usize), String> {
        let (raw_path, line, col) = Self::parse_rustc_error_location(&self.last_output_lines)
            .ok_or_else(|| "no rustc '--> file:line:col' location in Dev output".to_string())?;
        if self.crates.is_empty() {
            let _ = self.scan_workspace(forge_root)?;
        }
        let norm = raw_path
            .split_once("projects/forge/")
            .map_or(raw_path.as_str(), |(_, tail)| tail)
            .trim_start_matches("./");

        let mut matched: Option<(usize, String)> = None;
        for (ci, cpath) in self.crates.iter().enumerate() {
            let prefix = format!("{cpath}/");
            if let Some(rel) = norm.strip_prefix(&prefix) {
                matched = Some((ci, rel.to_string()));
                break;
            }
        }
        let (ci, target_rel) = matched
            .ok_or_else(|| format!("diagnostic path '{norm}' did not match any forge crate"))?;
        self.select_crate(ci, forge_root);
        let fi = self
            .files
            .iter()
            .position(|f| f == &target_rel)
            .ok_or_else(|| format!("diagnostic file '{target_rel}' not listed in crate"))?;
        self.select_file(fi, forge_root);
        self.cursor_line = line.saturating_sub(1);
        self.cursor_col = col.saturating_sub(1);
        self.clamp_cursor();
        self.show_output = false;
        self.refresh_preview();
        Ok((format!("{}/{target_rel}", self.crates[ci]), line, col))
    }

    pub fn save_current_file(&mut self, forge_root: &Path) -> Result<PathBuf, String> {
        let rel_crate = self
            .crates
            .get(self.selected_crate_idx)
            .ok_or_else(|| "no crate selected to save".to_string())?
            .clone();
        let rel_file = self
            .files
            .get(self.selected_file_idx)
            .ok_or_else(|| "no file selected to save".to_string())?
            .clone();

        for rel in [&rel_crate, &rel_file] {
            let p = Path::new(rel);
            if p.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            }) {
                return Err(format!("unsafe path traversal rejected: '{rel}'"));
            }
        }

        let canon_root = foundation::path::canonicalize(forge_root)
            .map_err(|e| format!("invalid forge_root '{}': {e}", forge_root.display()))?;
        let target = source_path(forge_root, &rel_crate, &rel_file);
        let parent = target
            .parent()
            .ok_or_else(|| format!("invalid target path '{}'", target.display()))?;
        let canon_parent = foundation::path::canonicalize(parent)
            .map_err(|e| format!("target parent missing '{}': {e}", parent.display()))?;
        if !canon_parent.starts_with(&canon_root) {
            return Err(format!(
                "refusing write outside forge workspace: '{}'",
                canon_parent.display()
            ));
        }

        let body = self.edit_text().ok_or("incomplete source buffer")?;
        let (opened_path, original) = self
            .loaded
            .as_mut()
            .ok_or("read-only preview or incomplete read")?;
        if *opened_path != target {
            return Err("source selection changed".into());
        }

        replace_dev_file(&target, original, &body)?;
        self.code.source_revision = Default::default();
        self.last_output_lines = vec![format!("saved {} bytes", body.len())];
        self.output_scroll = 0;
        *original = body;
        self.dirty = false;
        self.save_error = None;
        self.last_command = format!("save {rel_crate}/{rel_file}");
        Ok(target)
    }

    pub fn run_check_selected(&mut self, repo_root: &Path) -> Result<i32, String> {
        crate::dev_jobs::run_selected(self, repo_root, crate::dev_jobs::DevCargoKind::Check)
    }

    pub fn run_test_selected(&mut self, repo_root: &Path) -> Result<i32, String> {
        crate::dev_jobs::run_selected(self, repo_root, crate::dev_jobs::DevCargoKind::Test)
    }

    pub fn run_clippy_selected(&mut self, repo_root: &Path) -> Result<i32, String> {
        crate::dev_jobs::run_selected(self, repo_root, crate::dev_jobs::DevCargoKind::Clippy)
    }

    pub fn broadsword_harness_path(repo_root: &Path) -> PathBuf {
        repo_root
            .join("build")
            .join("bin")
            .join(format!("broadsword{}", std::env::consts::EXE_SUFFIX))
    }

    /// The Cargo workspace Dev commands run in.
    pub(crate) fn forge_workspace_dir(repo_root: &Path) -> Result<PathBuf, String> {
        let nested = repo_root.join("projects").join("forge");
        if nested.join("Cargo.toml").is_file() {
            Ok(nested)
        } else if repo_root.join("Cargo.toml").is_file() {
            Ok(repo_root.to_path_buf())
        } else {
            Err(format!(
                "invalid repo_root '{}': could not locate forge workspace",
                repo_root.display()
            ))
        }
    }

    pub(crate) fn cargo_command(
        &self,
        repo_root: &Path,
        subcommand: &str,
    ) -> Result<(Command, String), String> {
        let rel_crate = self
            .crates
            .get(self.selected_crate_idx)
            .ok_or_else(|| "no crate selected in DevWorkspaceState".to_string())?
            .clone();
        if !repo_root.is_dir() {
            return Err(format!(
                "invalid repo_root '{}': directory does not exist",
                repo_root.display()
            ));
        }

        let forge_dir = Self::forge_workspace_dir(repo_root)?;

        let crate_dir = forge_dir.join(&rel_crate);
        let pkg_name = read_cargo_package_name(&crate_dir).ok_or_else(|| {
            format!(
                "selected crate '{rel_crate}' missing readable Cargo.toml under '{}'",
                forge_dir.display()
            )
        })?;

        let broadsword_exe = Self::broadsword_harness_path(repo_root);
        if broadsword_exe.is_file() {
            let cmd = format!(
                "{} run forge -- cargo {subcommand} --offline -p {pkg_name}",
                broadsword_exe.display()
            );
            let mut command = Command::new(&broadsword_exe);
            command
                .args([
                    "run",
                    "forge",
                    "--",
                    "cargo",
                    subcommand,
                    "--offline",
                    "-p",
                    &pkg_name,
                ])
                .current_dir(repo_root);
            Ok((command, cmd))
        } else {
            let cmd = format!("cargo {subcommand} --offline -p {pkg_name}");
            let mut command = Command::new("cargo");
            command
                .args([subcommand, "--offline", "-p", &pkg_name])
                .current_dir(&forge_dir);
            Ok((command, cmd))
        }
    }
}

// Stage beside the original so the final rename stays on the same filesystem.
// Recheck the source after writing to catch outside edits made while staging.
pub(crate) fn replace_dev_file(target: &Path, original: &str, body: &str) -> Result<(), String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    let meta = fs::symlink_metadata(target).map_err(|e| format!("source unavailable: {e}"))?;
    if !meta.is_file() || meta.permissions().readonly() {
        return Err("source is not a writable regular file".into());
    }
    let temp = target.with_file_name(format!(
        ".broadsword-save-{}-{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::File::create_new(&temp).map_err(|e| format!("cannot stage save: {e}"))?;
    let result = (|| {
        file.set_permissions(meta.permissions())
            .and_then(|_| file.write_all(body.as_bytes()))
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("cannot write draft: {e}"))?;
        drop(file);
        let current = fs::read(target).map_err(|e| format!("cannot recheck source: {e}"))?;
        if current != original.as_bytes() {
            return Err("file changed on disk, draft kept".into());
        }
        fs::rename(&temp, target).map_err(|e| format!("cannot replace source: {e}"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

/// The crate and file lists name paths with `/`. Join them as the system writes
/// paths, so that one file is stored and shown one way.
fn source_path(forge_root: &Path, rel_crate: &str, rel_file: &str) -> PathBuf {
    let joined = forge_root.join(rel_crate).join(rel_file);
    joined.components().collect()
}

fn collect_crate_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p: PathBuf = entry.path();
        if p.is_dir() {
            // Below the crate root, descend into every folder so `src/bin/*.rs`
            // and nested modules are listed (GAP-11 fix: they were skipped).
            if let Some(name) = p.file_name().and_then(|s| s.to_str())
                && if dir == root {
                    matches!(name, "src" | "tests" | "examples")
                } else {
                    !name.starts_with('.') && !entry.file_type().is_ok_and(|t| t.is_symlink())
                }
            {
                collect_crate_files(root, &p, out);
            }
        } else if p.is_file() {
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
            let is_cargo = p.file_name().and_then(|s| s.to_str()) == Some("Cargo.toml");
            if (is_cargo || ext == "rs")
                && let Ok(rel) = p.strip_prefix(root)
            {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

pub(crate) fn read_cargo_package_name(crate_dir: &Path) -> Option<String> {
    let text = fs::read_to_string(crate_dir.join("Cargo.toml")).ok()?;
    let mut in_pkg = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_pkg = line == "[package]";
            continue;
        }
        if in_pkg && let Some(rest) = line.strip_prefix("name") {
            let rest = rest.trim();
            if let Some(val) = rest.strip_prefix('=') {
                let name = val.trim().trim_matches('"').trim_matches('\'');
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}
