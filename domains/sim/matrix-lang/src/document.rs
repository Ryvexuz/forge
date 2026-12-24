//! Ordered, source-only notebooks. Executing a document never reads or writes a file.
use crate::plot::{HEIGHT, WIDTH};
use crate::{
    ComplexMatrix, Dialect, Figure, MAX_ELEMENTS, Matrix, MatrixError, Notebook,
    eval::{MAX_BYTES, WORK_LIMIT, identifier, is_builtin_in},
    render_svg_line_plot,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

const HEADERS: [(Dialect, &str); 2] = [
    (Dialect::V1, "schema=matrix-notebook-v1"),
    (Dialect::V2, "schema=matrix-notebook-v2"),
];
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
        Self::rasterize(render_svg_line_plot(&data.data, WIDTH, HEIGHT))
    }

    fn rasterize(svg: String) -> Result<Self, String> {
        let scene = vector2d::svg::parse_svg(&svg).map_err(|e| format!("SVG: {e:?}"))?;
        let image = vector2d::render::render(&scene, WIDTH as u32, HEIGHT as u32)
            .map_err(|e| format!("render: {e:?}"))?;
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

/// What a cell asked to have drawn.
#[derive(Clone, Copy)]
enum Source<'a> {
    Vector(&'a Matrix),
    Figure(&'a Figure),
}

#[derive(Default)]
struct Outputs {
    values: BTreeMap<String, Matrix>,
    complex: BTreeMap<String, ComplexMatrix>,
    plots: BTreeMap<String, Plot>,
    figures: BTreeMap<String, Figure>,
}

pub struct NotebookDocument {
    dialect: Dialect,
    cells: Vec<Cell>,
    outputs: Outputs,
}

impl NotebookDocument {
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > MAX_BYTES || text.contains('\0') {
            return Err("invalid or oversized notebook".into());
        }
        let mut lines = text.lines();
        let first = lines.next();
        let dialect = HEADERS
            .iter()
            .find(|(_, header)| first == Some(header))
            .ok_or("unsupported notebook schema")?
            .0;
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
            dialect,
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

    /// The language the document's schema line selects.
    #[must_use]
    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    /// Serialize only authored inputs and plot requests, never computed arrays or pixels.
    #[must_use]
    pub fn write(&self) -> String {
        let header = HEADERS
            .iter()
            .find(|(dialect, _)| *dialect == self.dialect)
            .map_or("", |(_, header)| header);
        let mut out = format!("{header}\n");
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
            if !identifier(name) || is_builtin_in(self.dialect, name) {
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
        let mut notebook = Notebook::with_dialect(MAX_ELEMENTS, self.dialect);
        notebook.vars = inputs;
        let mut work = WORK_LIMIT;
        let mut plots = BTreeMap::new();
        let mut figures = BTreeMap::new();
        let mut points = 0;
        for cell in &self.cells {
            let failed = |e: String| format!("{}: {e}", cell.name);
            let outcome = notebook
                .evaluate(&cell.source, &mut work)
                .map_err(|e| failed(e.to_string()))?;
            if !outcome.ran {
                return Err(failed("no statements".into()));
            }
            let source = match (&cell.plot, notebook.figure()) {
                (Some(_), Some(_)) => {
                    return Err(failed("use either plot= or plot(x, y) in a cell".into()));
                }
                (Some(var), None) => {
                    if notebook.complex(var).is_some() {
                        return Err(failed(format!("plot variable {var} is complex")));
                    }
                    let value = notebook
                        .vars
                        .get(var)
                        .ok_or_else(|| failed(format!("unknown plot variable {var}")))?;
                    Source::Vector(value)
                }
                (None, Some(figure)) => Source::Figure(figure),
                (None, None) => continue,
            };
            points += match source {
                Source::Vector(value) => value.data.len(),
                Source::Figure(figure) => figure.x.len(),
            };
            if points > 8192 {
                return Err("notebook exceeds plot point limit".into());
            }
            let plot = match source {
                Source::Vector(value) => Plot::draw(value),
                Source::Figure(figure) => {
                    figures.insert(cell.name.clone(), figure.clone());
                    figure.to_svg().and_then(Plot::rasterize)
                }
            };
            plots.insert(cell.name.clone(), plot.map_err(failed)?);
        }
        let (values, complex) = notebook.into_variables();
        self.outputs = Outputs {
            values,
            complex,
            plots,
            figures,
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

    /// A complex result. [`Self::value`] and [`Self::values`] hold only real
    /// matrices, so nothing reads a complex value as if it were real.
    #[must_use]
    pub fn complex_value(&self, name: &str) -> Option<&ComplexMatrix> {
        self.outputs.complex.get(name)
    }

    /// Complex bindings of the last successful run, sorted by name.
    pub fn complex_values(&self) -> impl Iterator<Item = (&str, &ComplexMatrix)> {
        self.outputs.complex.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// The data and labels of a cell that drew with `plot(x, y)`.
    #[must_use]
    pub fn figure(&self, cell: &str) -> Option<&Figure> {
        self.outputs.figures.get(cell)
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
    /// name and elements in row-major order. A complex variable `y` appears as
    /// `y.re` then `y.im`. Values use Rust's shortest round-trip `f64`
    /// formatting. `None` until a run has produced a value or a figure.
    #[must_use]
    pub fn outputs_csv(&self) -> Option<String> {
        let outputs = &self.outputs;
        if outputs.values.is_empty() && outputs.complex.is_empty() && outputs.figures.is_empty() {
            return None;
        }
        let mut columns: Vec<_> = self
            .values()
            .map(|(name, m)| (name, "", m))
            .chain(
                self.complex_values()
                    .flat_map(|(name, z)| [(name, ".re", &z.re), (name, ".im", &z.im)]),
            )
            .collect();
        // Stable, so `.re` stays ahead of `.im`.
        columns.sort_by_key(|column| column.0);
        let mut csv = String::from("variable,row,col,value\n");
        for (name, part, m) in columns {
            for (k, v) in m.data.iter().enumerate() {
                csv.push_str(&format!(
                    "{name}{part},{},{},{v}\n",
                    k / m.cols + 1,
                    k % m.cols + 1
                ));
            }
        }
        Some(csv)
    }
}
