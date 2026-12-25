//! Sim's bounded Matrix Lang editor. Only source and cursor positions enter
//! history. Results belong to one successful, whole-document evaluation.
use foundation::path::Canonical as _;
use crate::{
    DesktopStudioApp, audio_mix::local, modes_ui::ModeUiAction, studio_shell::StudioMode,
    win32_host::HostEvent as Event,
};
use asset_db::{AssetDb, AssetKind};
use matrix_lang::{Dialect, NotebookDocument, is_command, split_statements};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

mod panel;
pub(super) use panel::{REOPEN, hit};

const LINES: usize = 9;
const COLS: usize = 80;
const MAX_BYTES: u64 = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Reopen,
    Fem,
    Run,
    SaveCopy,
    Undo,
    Redo,
    Previous,
    Next,
    Focus { slot: usize, row: usize, col: usize },
    Inspect { slot: usize, x: usize },
}
use Action as A;

struct Cell {
    name: String,
    plot: Option<String>,
}

#[derive(Clone, Default)]
struct Revision {
    lines: Vec<Vec<String>>,
    cell: usize,
    row: usize,
    col: usize,
    ran: bool,
}

pub(super) struct Editor {
    path: PathBuf,
    original: String,
    saved: String,
    cells: Vec<Cell>,
    history: Vec<Revision>,
    cursor: usize,
    output: Option<NotebookDocument>,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn read(path: &Path) -> Result<String, String> {
    local(path)?;
    if path.extension().is_none_or(|x| x != "book")
        || path.components().any(
            |c| matches!(c, std::path::Component::Normal(n) if n.to_string_lossy().contains(':')),
        )
    {
        return Err("Choose a local .book file".into());
    }
    let info = fs::symlink_metadata(path).map_err(err)?;
    if !info.is_file() || info.len() > MAX_BYTES {
        return Err("Expected a regular .book file up to 16 KiB".into());
    }
    local(&path.canonical().map_err(err)?)?;
    let mut text = String::new();
    File::open(path)
        .map_err(err)?
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(err)?;
    if text.len() as u64 > MAX_BYTES {
        return Err("Notebook exceeds 16 KiB".into());
    }
    Ok(text)
}

impl Editor {
    fn load(path: PathBuf) -> Result<Self, String> {
        let original = read(&path)?;
        let saved = NotebookDocument::parse(&original)?.write();
        // F06 validates and canonicalizes all headers. Keep them read-only
        // so typing a line can never silently insert or replace a cell.
        let mut cells = Vec::new();
        let mut rev = Revision::default();
        for line in saved.lines().skip(1) {
            if let Some(header) = line.strip_prefix("%% ") {
                let (name, plot) = header
                    .split_once(" plot=")
                    .map_or((header, None), |(n, p)| (n, Some(p.to_owned())));
                if cells.len() == 8 || header.len() > COLS {
                    return Err("Sim supports 8 cells and 80-column headers".into());
                }
                cells.push(Cell {
                    name: name.to_owned(),
                    plot,
                });
                rev.lines.push(Vec::new());
            } else {
                let rows = rev.lines.last_mut().ok_or("Missing cell header")?;
                if rows.len() == LINES
                    || line.len() > COLS
                    || !line.bytes().all(|b| (32..=126).contains(&b))
                {
                    return Err(
                        "Use up to 9 lines of 80 printable ASCII characters per cell".into(),
                    );
                }
                rows.push(line.to_owned());
            }
        }
        let mut editor = Self {
            path,
            original,
            saved,
            cells,
            history: vec![rev],
            cursor: 0,
            output: None,
        };
        editor.run()?;
        Ok(editor)
    }

    fn current(&self) -> &Revision {
        &self.history[self.cursor]
    }

    pub(super) fn dirty(&self) -> bool {
        self.output
            .as_ref()
            .is_none_or(|doc| doc.write() != self.saved)
    }

    fn evaluate(&self, rev: &Revision) -> Result<NotebookDocument, String> {
        let mut doc = NotebookDocument::parse(&self.saved)?;
        let mut names = BTreeSet::new();
        for (cell, lines) in self.cells.iter().zip(&rev.lines) {
            doc.edit(&cell.name, &(lines.join("\n") + "\n"))?;
            // F06 exposes final bindings. Require single assignments so
            // the value displayed for an earlier cell cannot be shadowed.
            let statements =
                statements(doc.dialect(), lines).map_err(|e| format!("{}: {e}", cell.name))?;
            for statement in statements {
                if doc.dialect() == Dialect::V2 && is_command(&statement) {
                    continue;
                }
                let name = statement
                    .split_once('=')
                    .ok_or("Use named assignments in Sim")?
                    .0
                    .trim()
                    .to_owned();
                if names.contains(&name) {
                    return Err(format!("{}: assign {name} only once in Sim", cell.name));
                }
                names.insert(name);
            }
        }
        doc.run()?;
        Ok(doc)
    }

    fn run(&mut self) -> Result<(), String> {
        self.output = None;
        self.history[self.cursor].ran = false;
        self.output = Some(self.evaluate(self.current())?);
        self.history[self.cursor].ran = true;
        Ok(())
    }

    fn step(&mut self, delta: isize) -> Result<(), String> {
        let index = self
            .cursor
            .checked_add_signed(delta)
            .filter(|i| *i < self.history.len())
            .ok_or("No further edits")?;
        let rev = &self.history[index];
        let output = rev.ran.then(|| self.evaluate(rev)).transpose()?;
        self.output = output;
        self.cursor = index;
        Ok(())
    }

    fn edit(&mut self, ev: Event) -> Result<(), String> {
        let mut next = self.current().clone();
        let lines = &mut next.lines[next.cell];
        let (r, c) = (next.row, next.col);
        match ev {
            Event::TextChar(ch) if ch.is_ascii_graphic() || ch == ' ' => {
                lines[r].insert(c, ch);
                next.col += 1;
            }
            Event::TextChar(ch) if !ch.is_control() => return Err("Use printable ASCII".into()),
            Event::TextEnter => {
                let tail = lines[r].split_off(c);
                next.row += 1;
                next.col = 0;
                lines.insert(next.row, tail);
            }
            Event::TextBackspace if c > 0 => {
                next.col -= 1;
                lines[r].remove(next.col);
            }
            Event::TextBackspace if r > 0 => {
                next.row -= 1;
                next.col = lines[next.row].len();
                let tail = lines.remove(r);
                lines[next.row].push_str(&tail);
            }
            Event::TextHome | Event::TextEnd | Event::TextCursorMove(_) | Event::TextColMove(_) => {
                let rev = &mut self.history[self.cursor];
                match ev {
                    Event::TextHome => rev.col = 0,
                    Event::TextEnd => rev.col = lines[r].len(),
                    Event::TextCursorMove(d) => {
                        rev.row = r.saturating_add_signed(d).min(lines.len() - 1)
                    }
                    Event::TextColMove(d) => rev.col = c.saturating_add_signed(d),
                    _ => unreachable!(),
                }
                rev.col = rev.col.min(lines[rev.row].len());
                return Ok(());
            }
            _ => return Ok(()),
        }
        if lines.len() > LINES || lines.iter().any(|line| line.len() > COLS) {
            return Err("Cell limit is 9 lines of 80 characters".into());
        }
        next.ran = false;
        self.output = None;
        self.history.truncate(self.cursor + 1);
        if self.history.len() == 128 {
            self.history.remove(0);
        }
        self.history.push(next);
        self.cursor = self.history.len() - 1;
        Ok(())
    }

    fn save(&mut self) -> Result<PathBuf, String> {
        let text = self.output.as_ref().ok_or("Run All before saving")?.write();
        if read(&self.path)? != self.original {
            return Err("Notebook changed on disk".into());
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(err)?
            .as_nanos();
        let path = self.path.with_file_name(format!("sim-{stamp}.book"));
        let mut file = File::create_new(&path).map_err(err)?;
        file.write_all(text.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(err)?;
        self.path = path.clone();
        self.saved = text.clone();
        self.original = text;
        Ok(path)
    }
}

// Matrix Lang's own splitter, so `[1 2; 3 4]` rows are not statements and a v2
// `...` joins its lines.
fn statements(dialect: Dialect, lines: &[String]) -> Result<Vec<String>, String> {
    split_statements(dialect, &lines.join("\n")).map_err(err)
}

/// AssetDb URIs written by [`publish_notebook`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotebookPublication {
    /// `notebook://<name>/values.csv`, see [`NotebookDocument::outputs_csv`].
    pub csv_uri: String,
    /// `notebook://<name>/<cell>.svg` for every plotted cell, in cell-name order.
    pub svg_uris: Vec<String>,
}

/// Publish the outputs of a successfully run notebook into `db`: one long-format
/// CSV of every variable and one SVG per plot, all as `AssetKind::Generic` with a
/// declared `format`. `name` is reduced to `[A-Za-z0-9_-]`. Republishing the same
/// outputs leaves record versions unchanged.
pub fn publish_notebook(
    doc: &NotebookDocument,
    name: &str,
    db: &mut AssetDb,
) -> Result<NotebookPublication, String> {
    let csv = doc.outputs_csv().ok_or("Run All first")?;
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() {
        return Err("Notebook name is empty".into());
    }
    let meta = |format: &str| {
        BTreeMap::from([
            ("engine".to_owned(), "matrix-lang".to_owned()),
            ("format".to_owned(), format.to_owned()),
            ("notebook".to_owned(), name.clone()),
        ])
    };
    let mut csv_meta = meta("csv");
    let variables = doc.values().count() + doc.complex_values().count();
    csv_meta.insert("variables".into(), variables.to_string());
    let csv_uri = format!("notebook://{name}/values.csv");
    db.upsert(&csv_uri, AssetKind::Generic, csv.into_bytes(), csv_meta);
    let mut svg_uris = Vec::new();
    for (cell, plot) in doc.plots() {
        let mut svg_meta = meta("svg");
        svg_meta.insert("cell".into(), cell.to_owned());
        svg_meta.insert("width".into(), plot.width.to_string());
        svg_meta.insert("height".into(), plot.height.to_string());
        let uri = format!("notebook://{name}/{cell}.svg");
        db.upsert(
            &uri,
            AssetKind::Generic,
            plot.svg.as_bytes().to_vec(),
            svg_meta,
        );
        svg_uris.push(uri);
    }
    Ok(NotebookPublication { csv_uri, svg_uris })
}

impl DesktopStudioApp {
    fn require_sim(&self) -> Result<(), String> {
        if !self.showing_fem()
            || self.workspace.active_mode != StudioMode::Sim
            || self.showing_motor()
        {
            return Err("Return to Sim FEM first".into());
        }
        Ok(())
    }

    pub(super) fn showing_notebook(&self) -> bool {
        self.notebook.is_some() && self.require_sim().is_ok()
    }

    /// Open and run an explicitly selected, trusted local Matrix Lang document.
    pub fn open_notebook(&mut self, path: &Path) -> Result<(), String> {
        self.require_sim()?;
        if self.notebook.as_ref().is_some_and(Editor::dirty) {
            return Err("Save unsaved notebook edits first".into());
        }
        local(path)?;
        let path = std::path::absolute(path).map_err(err)?;
        let editor = Editor::load(path.clone())?;
        self.last_notebook = Some(path);
        self.notebook = Some(editor);
        self.mode_status = "All cells ran".into();
        Ok(())
    }

    /// Only available for the current, fully evaluated notebook.
    pub fn notebook_output(&self) -> Option<&NotebookDocument> {
        self.require_sim().ok()?;
        self.notebook.as_ref()?.output.as_ref()
    }

    /// Optional: publish the current notebook's outputs (CSV values and SVG
    /// plots) into `db`, named after the notebook file stem. Nothing is
    /// published unless the current revision ran successfully.
    pub fn publish_notebook_output(&self, db: &mut AssetDb) -> Result<NotebookPublication, String> {
        let doc = self.notebook_output().ok_or("Run All first")?;
        let ed = self.notebook.as_ref().ok_or("No notebook open")?;
        let stem = ed
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        publish_notebook(doc, &stem, db)
    }

    pub(super) fn notebook_action(&mut self, action: A) -> Result<(), String> {
        self.require_sim()?;
        if action == A::Reopen {
            let path = self
                .last_notebook
                .clone()
                .ok_or("Start with --notebook FILE.book")?;
            return self.open_notebook(&path);
        }
        let ed = self.notebook.as_mut().ok_or("No notebook open")?;
        self.mode_status = match action {
            A::Fem => {
                if ed.dirty() {
                    return Err("Save unsaved changes before closing".into());
                }
                self.notebook = None;
                "Returned to FEM".into()
            }
            A::Run => {
                ed.run()?;
                "All cells ran".into()
            }
            A::Undo | A::Redo => {
                ed.step(if action == A::Undo { -1 } else { 1 })?;
                String::new()
            }
            A::SaveCopy => {
                let path = ed.save()?;
                self.last_notebook = Some(path.clone());
                format!("Saved {}", path.display())
            }
            A::Inspect { slot, x } => {
                if slot >= 2 || x > 380 {
                    return Err("Outside plot".into());
                }
                let index = ed.current().cell / 2 * 2 + slot;
                let cell = ed.cells.get(index).ok_or("No plot here")?;
                let figure = ed.output.as_ref().and_then(|doc| doc.figure(&cell.name));
                if let Some(figure) = figure {
                    // The hit area starts 10 px into the 400 px image.
                    let bin = figure.nearest_sample(x + 10);
                    format!(
                        "sample {bin}: x = {}, y = {:.10e}    (nearest sample, zero-based index)",
                        figure.x[bin], figure.y[bin]
                    )
                } else {
                    let name = cell.plot.as_ref().ok_or(if ed.output.is_some() {
                        "No plot here"
                    } else {
                        "Run All first"
                    })?;
                    let value = ed
                        .output
                        .as_ref()
                        .and_then(|doc| doc.value(name))
                        .ok_or("Run All first")?;
                    let bin = (x * (value.data.len() - 1) + 190) / 380;
                    format!(
                        "{name}[{bin}] = {:.10e}    (nearest sample, zero-based index)",
                        value.data[bin]
                    )
                }
            }
            A::Previous | A::Next | A::Focus { .. } => {
                let rev = &mut ed.history[ed.cursor];
                let page = rev.cell / 2 * 2;
                let (index, row, col) = match action {
                    A::Focus { slot, row, col } if slot < 2 => (page + slot, row, col),
                    A::Previous if page >= 2 => (page - 2, 0, 0),
                    A::Next => (page + 2, 0, 0),
                    _ => return Err("No such cell".into()),
                };
                let lines = rev.lines.get(index).ok_or("No such cell")?;
                rev.cell = index;
                rev.row = row.min(lines.len() - 1);
                rev.col = col.min(lines[rev.row].len());
                String::new()
            }
            A::Reopen => unreachable!(),
        };
        Ok(())
    }

    pub(super) fn notebook_event(&mut self, ev: Event) -> Result<bool, String> {
        let action = match ev {
            Event::FunctionKey(_) | Event::Click { .. } | Event::SelectStudio(_) | Event::Close => {
                return Ok(false);
            }
            Event::ViewportPointerDown {
                x,
                y,
                right_button: false,
                ..
            } => {
                self.click_mode_ui(x, y)?;
                return Ok(true);
            }
            Event::SaveLevel | Event::DevSaveFile => A::SaveCopy,
            Event::Undo => A::Undo,
            Event::Redo => A::Redo,
            Event::RunPreset => A::Run,
            Event::TextEscape => A::Fem,
            Event::TextChar(ch) if ch.is_control() => return Ok(true),
            Event::TextChar(_)
            | Event::TextEnter
            | Event::TextBackspace
            | Event::TextHome
            | Event::TextEnd
            | Event::TextColMove(_)
            | Event::TextCursorMove(_) => {
                if let Some(ed) = &mut self.notebook {
                    match ed.edit(ev) {
                        Ok(()) if ed.output.is_none() => self.mode_status.clear(),
                        Err(e) => self.mode_status = format!("Notebook error: {e}"),
                        _ => {}
                    }
                }
                return Ok(true);
            }
            _ => return Ok(true),
        };
        self.dispatch_ui_action(ModeUiAction::Notebook(action))?;
        Ok(true)
    }
}
