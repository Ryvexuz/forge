//! Ordered, source-only notebooks. Executing a document never reads or writes a file.
use crate::{
    MAX_ELEMENTS, Matrix, MatrixError, Notebook,
    eval::{BUILTINS, MAX_BYTES, WORK_LIMIT, identifier},
    render_svg_line_plot,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

const HEADER: &str = "schema=matrix-notebook-v1";
/// Longest input name accepted by [`NotebookDocument::run_with_inputs`]. Each
/// output element repeats its variable name in [`NotebookDocument::outputs_csv`],
/// so this bounds the CSV a run's inputs can produce.
pub const MAX_INPUT_NAME_BYTES: usize = 64;
pub const TUTORIAL: &str = include_str!("../examples/tutorial.book");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plot {
    pub svg: String,
    /// Premultiplied sRGBA8 from vector2d's CPU renderer.
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}
impl Plot {
    fn draw(data: &Matrix) -> Result<Self, String> {
        if (data.rows != 1 && data.cols != 1) || !(2..=4096).contains(&data.data.len()) {
            return Err("plot requires a vector with 2 to 4096 samples".into());
        }
        let svg = render_svg_line_plot(&data.data, 400, 180);
        let scene = vector2d::svg::parse_svg(&svg).map_err(|e| format!("SVG: {e:?}"))?;
        let image =
            vector2d::render::render(&scene, 400, 180).map_err(|e| format!("render: {e:?}"))?;
        Ok(Self {
            svg,
            rgba: image.data,
            width: image.width,
            height: image.height,
        })
    }
}

struct Cell {
    name: String,
    plot: Option<String>,
    source: String,
}

#[derive(Default)]
struct Outputs {
    values: BTreeMap<String, Matrix>,
    plots: BTreeMap<String, Plot>,
}

pub struct NotebookDocument {
    cells: Vec<Cell>,
    outputs: Outputs,
}

impl NotebookDocument {
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > MAX_BYTES || text.contains('\0') {
            return Err("invalid or oversized notebook".into());
        }
        let mut lines = text.lines();
        if lines.next() != Some(HEADER) {
            return Err("unsupported notebook schema".into());
        }
        let mut cells: Vec<Cell> = Vec::new();
        for line in lines {
            if line.contains('\r') {
                return Err("bare CR in notebook".into());
            }
            if line.starts_with("%%") {
                let tokens: Vec<_> = line.split_ascii_whitespace().collect();
                let (name, plot) = match tokens.as_slice() {
                    ["%%", name] => (*name, None),
                    ["%%", name, option] => (
                        *name,
                        Some(
                            option
                                .strip_prefix("plot=")
                                .ok_or("expected plot=variable")?,
                        ),
                    ),
                    _ => return Err("expected %% cell [plot=variable]".into()),
                };
                if cells.len() >= 64
                    || !identifier(name)
                    || plot.is_some_and(|v| !identifier(v))
                    || cells.iter().any(|cell| cell.name == name)
                {
                    return Err(format!("invalid, duplicate, or excess cell {name}"));
                }
                cells.push(Cell {
                    name: name.into(),
                    plot: plot.map(String::from),
                    source: String::new(),
                });
            } else {
                let cell = cells.last_mut().ok_or("missing cell header")?;
                cell.source.push_str(line);
                cell.source.push('\n');
            }
        }
        let doc = Self {
            cells,
            outputs: Outputs::default(),
        };
        if doc.cells.is_empty()
            || doc.cells.iter().any(|cell| cell.source.trim().is_empty())
            || doc.write().len() > MAX_BYTES
        {
            return Err("empty cell or invalid notebook size".into());
        }
        Ok(doc)
    }

    /// Serialize only authored inputs and plot requests, never computed arrays or pixels.
    #[must_use]
    pub fn write(&self) -> String {
        let mut out = format!("{HEADER}\n");
        for cell in &self.cells {
            out.push_str("%% ");
            out.push_str(&cell.name);
            if let Some(var) = &cell.plot {
                out.push_str(" plot=");
                out.push_str(var);
            }
            out.push('\n');
            out.push_str(&cell.source);
        }
        out
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let mut text = String::new();
        File::open(path)
            .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_string(&mut text))
            .map_err(|e| e.to_string())?;
        Self::parse(&text)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut part = path.as_os_str().to_owned();
        part.push(".partial");
        let mut out = File::create_new(&part).map_err(|e| e.to_string())?;
        let result = out
            .write_all(self.write().as_bytes())
            .and_then(|()| out.sync_all());
        drop(out);
        result.and_then(|()| fs::rename(&part, path)).map_err(|e| {
            let _ = fs::remove_file(&part);
            e.to_string()
        })
    }

    /// Stage a replacement script. Structural errors leave the old document unchanged.
    /// Expression errors are reported on run. A successful edit invalidates all outputs.
    pub fn edit(&mut self, cell: &str, script: &str) -> Result<(), String> {
        if script.len() > MAX_BYTES || script.lines().any(|line| line.starts_with("%%")) {
            return Err("invalid replacement script".into());
        }
        let size = self.write().len();
        let target = self
            .cells
            .iter_mut()
            .find(|c| c.name == cell)
            .ok_or("unknown cell")?;
        let mut source = script.replace("\r\n", "\n");
        if !source.ends_with('\n') {
            source.push('\n');
        }
        if source.contains(['\0', '\r'])
            || source.trim().is_empty()
            || size - target.source.len() + source.len() > MAX_BYTES
        {
            return Err("empty, malformed or oversized script".into());
        }
        target.source = source;
        self.outputs = Outputs::default();
        Ok(())
    }

    /// Execute from a clean state in source order and publish the result as a unit.
    pub fn run(&mut self) -> Result<(), String> {
        self.execute(BTreeMap::new())
    }

    /// Execute like [`Self::run`], starting from caller-named input matrices
    /// instead of an empty state.
    ///
    /// Names must be distinct identifiers of at most [`MAX_INPUT_NAME_BYTES`]
    /// bytes that are not builtins. Every matrix must be non-empty,
    /// consistently shaped and finite. Inputs count against the same
    /// [`MAX_ELEMENTS`] budget as notebook variables. Names and sizes are all
    /// checked before any input is copied. Inputs are ephemeral: they appear in
    /// the outputs of this run but never in [`Self::write`]. Any failure,
    /// including a rejected input, leaves no outputs.
    pub fn run_with_inputs(&mut self, inputs: &[(&str, &Matrix)]) -> Result<(), String> {
        self.outputs = Outputs::default();
        let mut names = BTreeSet::new();
        let mut used = 0usize;
        for &(name, value) in inputs {
            if name.len() > MAX_INPUT_NAME_BYTES {
                return Err(format!(
                    "invalid input name: {} bytes exceeds {MAX_INPUT_NAME_BYTES}",
                    name.len()
                ));
            }
            if !identifier(name) || BUILTINS.contains(&name) {
                return Err(format!("invalid input name {name:?}"));
            }
            if !names.insert(name) {
                return Err(format!("duplicate input {name}"));
            }
            let len = value
                .rows
                .checked_mul(value.cols)
                .ok_or(MatrixError::ElementLimitExceeded)
                .and_then(|len| {
                    if len == 0 || len != value.data.len() {
                        Err(MatrixError::ShapeMismatch)
                    } else if len > MAX_ELEMENTS {
                        Err(MatrixError::ElementLimitExceeded)
                    } else {
                        Ok(len)
                    }
                })
                .map_err(|e| format!("input {name}: {e}"))?;
            used += len;
            if used > MAX_ELEMENTS {
                return Err(format!("input {name}: inputs exceed the element budget"));
            }
        }
        let mut vars = BTreeMap::new();
        for &(name, value) in inputs {
            let checked =
                Matrix::from_vec(value.rows, value.cols, value.data.clone(), MAX_ELEMENTS)
                    .map_err(|e| format!("input {name}: {e}"))?;
            vars.insert(name.to_string(), checked);
        }
        self.execute(vars)
    }

    /// Discard the outputs of the last run.
    pub fn clear_outputs(&mut self) {
        self.outputs = Outputs::default();
    }

    fn execute(&mut self, inputs: BTreeMap<String, Matrix>) -> Result<(), String> {
        self.outputs = Outputs::default();
        let mut notebook = Notebook::new(MAX_ELEMENTS);
        notebook.vars = inputs;
        let mut work = WORK_LIMIT;
        let mut plots = BTreeMap::new();
        let mut points = 0;
        for cell in &self.cells {
            let result = notebook
                .evaluate(&cell.source, &mut work)
                .map_err(|e| format!("{}: {e}", cell.name))?;
            if result.is_none() {
                return Err(format!("{}: no statements", cell.name));
            }
            if let Some(var) = &cell.plot {
                let value = notebook
                    .vars
                    .get(var)
                    .ok_or_else(|| format!("{}: unknown plot variable {var}", cell.name))?;
                points += value.data.len();
                if points > 8192 {
                    return Err("notebook exceeds plot point limit".into());
                }
                plots.insert(
                    cell.name.clone(),
                    Plot::draw(value).map_err(|e| format!("{}: {e}", cell.name))?,
                );
            }
        }
        self.outputs = Outputs {
            values: notebook.vars,
            plots,
        };
        Ok(())
    }

    #[must_use]
    pub fn value(&self, name: &str) -> Option<&Matrix> {
        self.outputs.values.get(name)
    }

    #[must_use]
    pub fn plot(&self, cell: &str) -> Option<&Plot> {
        self.outputs.plots.get(cell)
    }

    /// Final variable bindings of the last successful run, sorted by name.
    pub fn values(&self) -> impl Iterator<Item = (&str, &Matrix)> {
        self.outputs.values.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Plots of the last successful run, keyed by cell name in sorted order.
    pub fn plots(&self) -> impl Iterator<Item = (&str, &Plot)> {
        self.outputs.plots.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Long-format CSV of every output value: header `variable,row,col,value`,
    /// then one line per element with 1-based `row`/`col`, variables sorted by
    /// name and elements in row-major order. Values use Rust's shortest
    /// round-trip `f64` formatting. `None` until a run has succeeded.
    #[must_use]
    pub fn outputs_csv(&self) -> Option<String> {
        if self.outputs.values.is_empty() {
            return None;
        }
        let mut csv = String::from("variable,row,col,value\n");
        for (name, m) in &self.outputs.values {
            for (k, v) in m.data.iter().enumerate() {
                csv.push_str(&format!(
                    "{name},{},{},{v}\n",
                    k / m.cols + 1,
                    k % m.cols + 1
                ));
            }
        }
        Some(csv)
    }
}
