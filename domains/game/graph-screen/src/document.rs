//! A graph file that is open: the graph, its steps, and the file itself.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use animation_core::AnimError;
use animation_core::graph_def::GraphDef;
use studio_ui::Edit;

/// More steps than this are forgotten, the oldest first.
const STEPS: usize = 500;

struct Step {
    label: String,
    /// Changes with the same number are one step.
    token: u64,
    before: GraphDef,
}

pub struct Document {
    /// From the project folder, with `/`.
    path: String,
    file: PathBuf,
    graph: GraphDef,
    saved: GraphDef,
    /// The file as it was when it was last read or written here.
    text: String,
    undo: Vec<Step>,
    redo: Vec<Step>,
    revision: u64,
    last: u64,
    /// The change under way.
    open: Option<u64>,
    /// Why the last change was refused, until one works.
    pub problem: Option<String>,
}

impl Document {
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        let file = root.join(path);
        let (text, graph) = read(&file)?;
        Ok(Self {
            path: path.to_owned(),
            file,
            saved: graph.clone(),
            graph,
            text,
            undo: Vec::new(),
            redo: Vec::new(),
            revision: 1,
            last: 0,
            open: None,
            problem: None,
        })
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn graph(&self) -> &GraphDef {
        &self.graph
    }

    /// Changes with every change of the graph.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_dirty(&self) -> bool {
        self.graph != self.saved
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|step| step.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|step| step.label.as_str())
    }

    fn put(&mut self, graph: GraphDef) {
        if graph != self.graph {
            self.graph = graph;
            self.revision += 1;
        }
    }

    /// Begin something that becomes one step, such as a drag.
    pub fn token(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// Change the graph in the step `token`. Nothing happens if it is refused.
    pub fn change(
        &mut self,
        label: &str,
        token: u64,
        change: impl FnOnce(&mut GraphDef) -> Result<(), AnimError>,
    ) -> bool {
        let mut next = self.graph.clone();
        if let Err(error) = change(&mut next) {
            self.problem = Some(words(&error));
            return false;
        }
        self.problem = None;
        if next == self.graph {
            return true;
        }
        self.redo.clear();
        if self.undo.last().is_none_or(|step| step.token != token) {
            if self.undo.len() == STEPS {
                self.undo.remove(0);
            }
            self.undo.push(Step {
                label: label.to_owned(),
                token,
                before: self.graph.clone(),
            });
        }
        self.put(next);
        if (self.undo.last()).is_some_and(|step| step.before == self.graph) {
            // Dragged back to where it was.
            self.undo.pop();
        }
        true
    }

    /// Change the graph in a step of its own.
    pub fn edit(
        &mut self,
        label: &str,
        change: impl FnOnce(&mut GraphDef) -> Result<(), AnimError>,
    ) -> bool {
        let token = self.token();
        self.change(label, token, change)
    }

    /// Turn what a control reports into steps.
    pub fn apply(
        &mut self,
        label: &str,
        edit: Edit,
        change: impl FnOnce(&mut GraphDef) -> Result<(), AnimError>,
    ) {
        if !edit.any() {
            return;
        }
        let token = match self.open.filter(|_| !edit.began) {
            Some(token) => token,
            None => self.token(),
        };
        self.open = Some(token);
        if edit.cancelled {
            self.take_back(token);
        } else if edit.live {
            self.change(label, token, change);
        }
        if edit.committed || edit.cancelled {
            self.open = None;
        }
    }

    /// Give up the step `token` as if it had never been.
    pub fn take_back(&mut self, token: u64) {
        self.problem = None;
        if self.undo.last().is_some_and(|step| step.token == token)
            && let Some(step) = self.undo.pop()
        {
            self.put(step.before);
        }
    }

    pub fn undo(&mut self) {
        self.open = None;
        self.problem = None;
        if let Some(mut step) = self.undo.pop() {
            let now = std::mem::replace(&mut step.before, self.graph.clone());
            self.redo.push(step);
            self.put(now);
        }
    }

    pub fn redo(&mut self) {
        self.open = None;
        self.problem = None;
        if let Some(mut step) = self.redo.pop() {
            let now = std::mem::replace(&mut step.before, self.graph.clone());
            self.undo.push(step);
            self.put(now);
        }
    }

    /// Whether another program changed or removed the file.
    pub fn changed_outside(&self) -> bool {
        fs::read_to_string(&self.file).ok().as_ref() != Some(&self.text)
    }

    pub fn save(&mut self) -> Result<(), String> {
        let text = self.graph.to_json().map_err(|e| words(&e))?;
        write(&self.file, &text)?;
        self.text = text;
        self.saved = self.graph.clone();
        Ok(())
    }

    /// Read the file again, as a step that can be undone.
    pub fn reload(&mut self) -> Result<(), String> {
        let (text, graph) = read(&self.file)?;
        self.edit("Read Again", |now| {
            now.clone_from(&graph);
            Ok(())
        });
        (self.text, self.saved) = (text, graph);
        Ok(())
    }
}

fn read(file: &Path) -> Result<(String, GraphDef), String> {
    let shown = |e: &dyn std::fmt::Display| format!("{}: {e}", file.display());
    let text = fs::read_to_string(file).map_err(|e| shown(&e))?;
    let graph = GraphDef::from_json(&text).map_err(|e| shown(&e))?;
    Ok((text, graph))
}

/// Writes all of the file or nothing.
pub fn write(file: &Path, text: &str) -> Result<(), String> {
    let mut staged = file.as_os_str().to_owned();
    staged.push(format!(".{}.tmp", std::process::id()));
    let staged = Path::new(&staged);
    let written = fs::File::create(staged)
        .and_then(|mut out| {
            out.write_all(text.as_bytes())?;
            out.sync_all()
        })
        .and_then(|()| fs::rename(staged, file));
    if written.is_err() {
        // The first error is the one to tell; the staged file may not exist.
        let _ = fs::remove_file(staged);
    }
    written.map_err(|e| format!("{}: {e}", file.display()))
}

/// What is wrong, without what kind of error it is.
pub fn words(error: &AnimError) -> String {
    match error {
        AnimError::InvalidInput(why) | AnimError::MalformedFormat(why) => why.clone(),
        other => other.to_string(),
    }
}
