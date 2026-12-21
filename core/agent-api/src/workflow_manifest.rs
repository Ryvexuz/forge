//! Cross-studio workflow manifest (`forge.workflow.v1`) and deterministic DAG compiler.
//!
//! A workflow manifest declares a multi-studio Forge pipeline as a set of steps. Each step
//! names the studio it runs in, a `broadsword-studio --script` verb with arguments, the steps
//! it depends on, and the asset URIs it produces. Parsing is fail-closed: unknown fields,
//! duplicate JSON keys, wrong schema, duplicate step IDs, unsafe verbs/arguments, missing or
//! self dependencies, cycles, duplicate `produces` URIs, and size/step limits are all refused.
//!
//! [`WorkflowManifest::execution_order`] runs Kahn's algorithm and breaks ties by step `id`
//! so the order does not depend on how steps are listed. [`WorkflowManifest::compile_script`]
//! turns that order into a deterministic script for `broadsword-studio --script`, whose
//! interpreter trims each line, skips blank and `#` lines, and splits on whitespace.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use foundation::json::{
    JsonOptions, JsonValue, MAX_JSON_DEPTH, parse_json_with_options, to_json_canonical,
};

/// Schema tag every workflow manifest must carry.
pub const WORKFLOW_SCHEMA: &str = "forge.workflow.v1";

/// Maximum manifest size in bytes (256 KiB), for both strings and files.
pub const MAX_WORKFLOW_BYTES: usize = 256 * 1024;

/// Maximum number of steps in one workflow.
pub const MAX_WORKFLOW_STEPS: usize = 64;

/// Maximum length of a step `id`, in bytes.
const MAX_STEP_ID_BYTES: usize = 128;

const TOP_LEVEL_FIELDS: &[&str] = &["schema", "name", "description", "steps"];
const STEP_FIELDS: &[&str] = &["id", "studio", "verb", "args", "depends_on", "produces"];

/// The Forge studio a workflow step runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StudioKind {
    Dcc,
    ImageTexture,
    Cad,
    Media,
    Audio,
    SimAnalysis,
    DevSelfHost,
    Eda,
    Geo,
}

impl StudioKind {
    /// Every studio, in declaration order.
    pub const ALL: [Self; 9] = [
        Self::Dcc,
        Self::ImageTexture,
        Self::Cad,
        Self::Media,
        Self::Audio,
        Self::SimAnalysis,
        Self::DevSelfHost,
        Self::Eda,
        Self::Geo,
    ];

    /// Stable snake_case wire name used in manifests and compiled scripts.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dcc => "dcc",
            Self::ImageTexture => "image_texture",
            Self::Cad => "cad",
            Self::Media => "media",
            Self::Audio => "audio",
            Self::SimAnalysis => "sim_analysis",
            Self::DevSelfHost => "dev_self_host",
            Self::Eda => "eda",
            Self::Geo => "geo",
        }
    }

    /// Parses a wire name. Matching is exact; returns `None` for unknown names.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == name)
    }
}

impl fmt::Display for StudioKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One step of a workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowStep {
    pub id: String,
    pub studio: StudioKind,
    pub verb: String,
    pub args: Vec<String>,
    pub depends_on: Vec<String>,
    pub produces: Vec<String>,
}

/// A validated `forge.workflow.v1` manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowManifest {
    pub schema: String,
    pub name: String,
    pub description: Option<String>,
    pub steps: Vec<WorkflowStep>,
}

/// Why a workflow manifest was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowError {
    /// Input exceeds [`MAX_WORKFLOW_BYTES`].
    TooLarge { bytes: u64, limit: usize },
    /// Filesystem access failed.
    Io(String),
    /// Path is a symlink.
    Symlink(String),
    /// Path is not a regular file.
    NotRegularFile(String),
    /// Input is not valid UTF-8.
    InvalidUtf8(String),
    /// JSON syntax error, duplicate key, or depth limit.
    Parse(String),
    /// A field was not recognised.
    UnknownField { context: String, field: String },
    /// A required field is absent.
    MissingField { context: String, field: String },
    /// A field has the wrong JSON type.
    InvalidType {
        context: String,
        field: String,
        expected: &'static str,
    },
    /// `schema` is not [`WORKFLOW_SCHEMA`].
    WrongSchema(String),
    /// `name` or `description` is empty or unsafe.
    InvalidMetadata { field: &'static str, reason: String },
    /// The workflow has no steps.
    EmptyWorkflow,
    /// The workflow has more than [`MAX_WORKFLOW_STEPS`] steps.
    TooManySteps { count: usize, limit: usize },
    /// A step `id` is empty, too long, or uses characters outside `[A-Za-z0-9_.-]`.
    InvalidStepId(String),
    /// Two steps share an `id`.
    DuplicateStepId(String),
    /// `studio` is not one of the nine Forge studios.
    UnknownStudio { step: String, studio: String },
    /// The verb is empty or not a single safe script token.
    UnsafeVerb { step: String, verb: String },
    /// An argument is empty, contains whitespace/control characters, or starts with `#`.
    UnsafeArg {
        step: String,
        index: usize,
        reason: String,
    },
    /// A `depends_on` entry names no step.
    MissingDependency { step: String, dependency: String },
    /// A step depends on itself.
    SelfDependency(String),
    /// A step lists the same dependency twice.
    DuplicateDependency { step: String, dependency: String },
    /// The dependency graph has a cycle; lists the steps that could not be ordered.
    Cycle(Vec<String>),
    /// A `produces` URI is empty or unsafe.
    InvalidProduces {
        step: String,
        uri: String,
        reason: String,
    },
    /// Two steps (or one step twice) produce the same URI.
    DuplicateProduces {
        uri: String,
        first: String,
        second: String,
    },
}

impl fmt::Display for WorkflowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { bytes, limit } => {
                write!(
                    f,
                    "workflow manifest is {bytes} bytes; limit is {limit} bytes"
                )
            }
            Self::Io(m) => write!(f, "workflow manifest I/O error: {m}"),
            Self::Symlink(p) => write!(
                f,
                "refusing workflow manifest '{p}': symlinks are not allowed"
            ),
            Self::NotRegularFile(p) => {
                write!(
                    f,
                    "refusing workflow manifest '{p}': path must be a regular file"
                )
            }
            Self::InvalidUtf8(m) => write!(f, "workflow manifest is not valid UTF-8: {m}"),
            Self::Parse(m) => write!(f, "workflow manifest JSON error: {m}"),
            Self::UnknownField { context, field } => {
                write!(f, "unknown field '{field}' in {context}")
            }
            Self::MissingField { context, field } => {
                write!(f, "missing required field '{field}' in {context}")
            }
            Self::InvalidType {
                context,
                field,
                expected,
            } => {
                write!(f, "field '{field}' in {context} must be {expected}")
            }
            Self::WrongSchema(s) => {
                write!(
                    f,
                    "unsupported workflow schema '{s}'; expected '{WORKFLOW_SCHEMA}'"
                )
            }
            Self::InvalidMetadata { field, reason } => {
                write!(f, "invalid workflow {field}: {reason}")
            }
            Self::EmptyWorkflow => write!(f, "workflow must declare at least one step"),
            Self::TooManySteps { count, limit } => {
                write!(f, "workflow has {count} steps; limit is {limit}")
            }
            Self::InvalidStepId(id) => write!(
                f,
                "invalid step id '{id}': use 1-{MAX_STEP_ID_BYTES} characters from [A-Za-z0-9_.-]"
            ),
            Self::DuplicateStepId(id) => write!(f, "duplicate step id '{id}'"),
            Self::UnknownStudio { step, studio } => {
                write!(f, "step '{step}' names unknown studio '{studio}'")
            }
            Self::UnsafeVerb { step, verb } => write!(
                f,
                "step '{step}' has unsafe verb {verb:?}: use a lowercase identifier [a-z][a-z0-9_.-]*"
            ),
            Self::UnsafeArg {
                step,
                index,
                reason,
            } => {
                write!(f, "step '{step}' argument {index} is unsafe: {reason}")
            }
            Self::MissingDependency { step, dependency } => {
                write!(f, "step '{step}' depends on unknown step '{dependency}'")
            }
            Self::SelfDependency(step) => write!(f, "step '{step}' depends on itself"),
            Self::DuplicateDependency { step, dependency } => {
                write!(
                    f,
                    "step '{step}' lists dependency '{dependency}' more than once"
                )
            }
            Self::Cycle(steps) => {
                write!(
                    f,
                    "workflow dependency cycle among steps: {}",
                    steps.join(", ")
                )
            }
            Self::InvalidProduces { step, uri, reason } => {
                write!(f, "step '{step}' produces invalid URI {uri:?}: {reason}")
            }
            Self::DuplicateProduces { uri, first, second } => write!(
                f,
                "URI '{uri}' is produced by both step '{first}' and step '{second}'"
            ),
        }
    }
}

impl std::error::Error for WorkflowError {}

impl WorkflowManifest {
    /// Parses and fully validates a manifest from JSON text.
    pub fn from_json_str(input: &str) -> Result<Self, WorkflowError> {
        if input.len() > MAX_WORKFLOW_BYTES {
            return Err(WorkflowError::TooLarge {
                bytes: input.len() as u64,
                limit: MAX_WORKFLOW_BYTES,
            });
        }
        let value = parse_json_with_options(
            input,
            JsonOptions::strict(MAX_WORKFLOW_BYTES, MAX_JSON_DEPTH),
        )
        .map_err(|e| WorkflowError::Parse(e.0))?;
        Self::from_json_value(&value)
    }

    /// Loads a manifest from a regular file.
    ///
    /// Refuses symlinks (checked with [`fs::symlink_metadata`]), non-regular files and files
    /// larger than [`MAX_WORKFLOW_BYTES`].
    pub fn from_path(path: &Path) -> Result<Self, WorkflowError> {
        let shown = path.display().to_string();
        let meta = fs::symlink_metadata(path)
            .map_err(|e| WorkflowError::Io(format!("failed to stat '{shown}': {e}")))?;
        if meta.file_type().is_symlink() {
            return Err(WorkflowError::Symlink(shown));
        }
        if !meta.file_type().is_file() {
            return Err(WorkflowError::NotRegularFile(shown));
        }
        if meta.len() > MAX_WORKFLOW_BYTES as u64 {
            return Err(WorkflowError::TooLarge {
                bytes: meta.len(),
                limit: MAX_WORKFLOW_BYTES,
            });
        }

        let file = File::open(path)
            .map_err(|e| WorkflowError::Io(format!("failed to open '{shown}': {e}")))?;
        let opened = file
            .metadata()
            .map_err(|e| WorkflowError::Io(format!("failed to inspect '{shown}': {e}")))?;
        if !opened.file_type().is_file() {
            return Err(WorkflowError::NotRegularFile(shown));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.dev() != opened.dev() || meta.ino() != opened.ino() {
                return Err(WorkflowError::Io(format!(
                    "'{shown}' changed while it was being opened"
                )));
            }
        }

        let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
        file.take(MAX_WORKFLOW_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| WorkflowError::Io(format!("failed to read '{shown}': {e}")))?;
        if bytes.len() > MAX_WORKFLOW_BYTES {
            return Err(WorkflowError::TooLarge {
                bytes: bytes.len() as u64,
                limit: MAX_WORKFLOW_BYTES,
            });
        }
        let text =
            String::from_utf8(bytes).map_err(|e| WorkflowError::InvalidUtf8(e.to_string()))?;
        Self::from_json_str(&text)
    }

    fn from_json_value(value: &JsonValue) -> Result<Self, WorkflowError> {
        const CTX: &str = "workflow manifest";
        let obj = value
            .as_object()
            .ok_or_else(|| WorkflowError::InvalidType {
                context: "document".to_owned(),
                field: "$".to_owned(),
                expected: "a JSON object",
            })?;
        reject_unknown_fields(obj, TOP_LEVEL_FIELDS, CTX)?;

        let schema = req_str(obj, "schema", CTX)?.to_owned();
        if schema != WORKFLOW_SCHEMA {
            return Err(WorkflowError::WrongSchema(schema));
        }
        let name = req_str(obj, "name", CTX)?.to_owned();
        let description = match obj.get("description") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(s)) => Some(s.clone()),
            Some(_) => {
                return Err(invalid_type(CTX, "description", "a string or null"));
            }
        };

        let steps_val = obj.get("steps").ok_or_else(|| missing(CTX, "steps"))?;
        let steps_arr = steps_val
            .as_array()
            .ok_or_else(|| invalid_type(CTX, "steps", "an array"))?;
        if steps_arr.len() > MAX_WORKFLOW_STEPS {
            return Err(WorkflowError::TooManySteps {
                count: steps_arr.len(),
                limit: MAX_WORKFLOW_STEPS,
            });
        }
        let mut steps = Vec::with_capacity(steps_arr.len());
        for (idx, item) in steps_arr.iter().enumerate() {
            steps.push(step_from_json(item, idx)?);
        }

        let manifest = Self {
            schema,
            name,
            description,
            steps,
        };
        manifest.validate()?;
        Ok(manifest)
    }

    /// Checks every invariant that [`Self::from_json_str`] enforces, including acyclicity.
    ///
    /// Useful for manifests built in code, since all fields are public.
    pub fn validate(&self) -> Result<(), WorkflowError> {
        if self.schema != WORKFLOW_SCHEMA {
            return Err(WorkflowError::WrongSchema(self.schema.clone()));
        }
        validate_text("name", &self.name)?;
        if let Some(desc) = &self.description {
            validate_text("description", desc)?;
        }
        if self.steps.is_empty() {
            return Err(WorkflowError::EmptyWorkflow);
        }
        if self.steps.len() > MAX_WORKFLOW_STEPS {
            return Err(WorkflowError::TooManySteps {
                count: self.steps.len(),
                limit: MAX_WORKFLOW_STEPS,
            });
        }

        let mut ids = BTreeSet::new();
        for step in &self.steps {
            validate_step_id(&step.id)?;
            if !ids.insert(step.id.as_str()) {
                return Err(WorkflowError::DuplicateStepId(step.id.clone()));
            }
        }

        let mut producers: BTreeMap<&str, &str> = BTreeMap::new();
        for step in &self.steps {
            validate_verb(&step.id, &step.verb)?;
            for (index, arg) in step.args.iter().enumerate() {
                validate_arg(&step.id, index, arg)?;
            }

            let mut seen_deps = BTreeSet::new();
            for dep in &step.depends_on {
                if *dep == step.id {
                    return Err(WorkflowError::SelfDependency(step.id.clone()));
                }
                if !ids.contains(dep.as_str()) {
                    return Err(WorkflowError::MissingDependency {
                        step: step.id.clone(),
                        dependency: dep.clone(),
                    });
                }
                if !seen_deps.insert(dep.as_str()) {
                    return Err(WorkflowError::DuplicateDependency {
                        step: step.id.clone(),
                        dependency: dep.clone(),
                    });
                }
            }

            for uri in &step.produces {
                validate_produces(&step.id, uri)?;
                if let Some(first) = producers.insert(uri.as_str(), step.id.as_str()) {
                    return Err(WorkflowError::DuplicateProduces {
                        uri: uri.clone(),
                        first: first.to_owned(),
                        second: step.id.clone(),
                    });
                }
            }
        }

        topo_order(&self.steps).map(|_| ())
    }

    /// Serializes the manifest to deterministic canonical JSON (sorted keys, compact).
    ///
    /// Steps keep their declared order; `description` is omitted when `None`.
    pub fn to_json(&self) -> String {
        let mut root = BTreeMap::new();
        root.insert("schema".to_owned(), JsonValue::String(self.schema.clone()));
        root.insert("name".to_owned(), JsonValue::String(self.name.clone()));
        if let Some(desc) = &self.description {
            root.insert("description".to_owned(), JsonValue::String(desc.clone()));
        }
        let steps = self
            .steps
            .iter()
            .map(|s| {
                let mut m = BTreeMap::new();
                m.insert("id".to_owned(), JsonValue::String(s.id.clone()));
                m.insert(
                    "studio".to_owned(),
                    JsonValue::String(s.studio.as_str().to_owned()),
                );
                m.insert("verb".to_owned(), JsonValue::String(s.verb.clone()));
                m.insert("args".to_owned(), str_array(&s.args));
                m.insert("depends_on".to_owned(), str_array(&s.depends_on));
                m.insert("produces".to_owned(), str_array(&s.produces));
                JsonValue::Object(m)
            })
            .collect();
        root.insert("steps".to_owned(), JsonValue::Array(steps));
        // The tree holds only strings, arrays and objects, which always serialize.
        to_json_canonical(&JsonValue::Object(root))
            .expect("workflow manifest JSON holds no floats and always serializes")
    }

    /// Returns the steps in deterministic topological order.
    ///
    /// Uses Kahn's algorithm; among steps that are ready at the same time, the smallest `id`
    /// (byte-wise lexicographic) runs first, so the result does not depend on input order.
    pub fn execution_order(&self) -> Result<Vec<&WorkflowStep>, WorkflowError> {
        let mut ids = BTreeSet::new();
        for step in &self.steps {
            if !ids.insert(step.id.as_str()) {
                return Err(WorkflowError::DuplicateStepId(step.id.clone()));
            }
        }
        for step in &self.steps {
            for dep in &step.depends_on {
                if *dep == step.id {
                    return Err(WorkflowError::SelfDependency(step.id.clone()));
                }
                if !ids.contains(dep.as_str()) {
                    return Err(WorkflowError::MissingDependency {
                        step: step.id.clone(),
                        dependency: dep.clone(),
                    });
                }
            }
        }
        topo_order(&self.steps)
    }

    /// Compiles the workflow into a deterministic `broadsword-studio --script` script.
    ///
    /// Validates the whole manifest first, then emits one `# step` comment and one
    /// `<verb> <args...>` command line per step in [`Self::execution_order`]. Every line ends
    /// with `\n`.
    pub fn compile_script(&self) -> Result<String, WorkflowError> {
        self.validate()?;
        let order = self.execution_order()?;
        let total = order.len();
        let mut out = String::new();
        out.push_str(&format!(
            "# {WORKFLOW_SCHEMA} workflow '{}' ({total} steps) for broadsword-studio --script\n",
            self.name
        ));
        for (i, step) in order.into_iter().enumerate() {
            validate_verb(&step.id, &step.verb)?;
            out.push_str(&format!(
                "# step {}/{total} id={} studio={}",
                i + 1,
                step.id,
                step.studio
            ));
            if !step.depends_on.is_empty() {
                let mut deps: Vec<&str> = step.depends_on.iter().map(String::as_str).collect();
                deps.sort_unstable();
                out.push_str(&format!(" after={}", deps.join(",")));
            }
            out.push('\n');
            out.push_str(&step.verb);
            for (index, arg) in step.args.iter().enumerate() {
                validate_arg(&step.id, index, arg)?;
                out.push(' ');
                out.push_str(arg);
            }
            out.push('\n');
        }
        Ok(out)
    }
}

fn topo_order(steps: &[WorkflowStep]) -> Result<Vec<&WorkflowStep>, WorkflowError> {
    let by_id: BTreeMap<&str, &WorkflowStep> = steps.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for step in steps {
        let unique: BTreeSet<&str> = step.depends_on.iter().map(String::as_str).collect();
        indegree.insert(step.id.as_str(), unique.len());
        for dep in unique {
            dependents.entry(dep).or_default().push(step.id.as_str());
        }
    }

    let mut ready: BTreeSet<&str> = indegree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut order = Vec::with_capacity(steps.len());
    while let Some(id) = ready.pop_first() {
        order.push(by_id[id]);
        if let Some(children) = dependents.get(id) {
            for child in children {
                let d = indegree
                    .get_mut(child)
                    .expect("every dependent is a declared step");
                *d -= 1;
                if *d == 0 {
                    ready.insert(child);
                }
            }
        }
    }

    if order.len() != steps.len() {
        let stuck = indegree
            .into_iter()
            .filter(|(_, d)| *d > 0)
            .map(|(id, _)| id.to_owned())
            .collect();
        return Err(WorkflowError::Cycle(stuck));
    }
    Ok(order)
}

fn step_from_json(value: &JsonValue, idx: usize) -> Result<WorkflowStep, WorkflowError> {
    let ctx = format!("steps[{idx}]");
    let obj = value
        .as_object()
        .ok_or_else(|| invalid_type("workflow manifest", &ctx, "an object"))?;
    reject_unknown_fields(obj, STEP_FIELDS, &ctx)?;
    let id = req_str(obj, "id", &ctx)?.to_owned();
    let studio_name = req_str(obj, "studio", &ctx)?;
    let studio =
        StudioKind::from_name(studio_name).ok_or_else(|| WorkflowError::UnknownStudio {
            step: id.clone(),
            studio: studio_name.to_owned(),
        })?;
    let verb = req_str(obj, "verb", &ctx)?.to_owned();
    Ok(WorkflowStep {
        args: opt_str_vec(obj, "args", &ctx)?,
        depends_on: opt_str_vec(obj, "depends_on", &ctx)?,
        produces: opt_str_vec(obj, "produces", &ctx)?,
        id,
        studio,
        verb,
    })
}

fn reject_unknown_fields(
    obj: &BTreeMap<String, JsonValue>,
    allowed: &[&str],
    context: &str,
) -> Result<(), WorkflowError> {
    match obj.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(field) => Err(WorkflowError::UnknownField {
            context: context.to_owned(),
            field: field.clone(),
        }),
        None => Ok(()),
    }
}

fn missing(context: &str, field: &str) -> WorkflowError {
    WorkflowError::MissingField {
        context: context.to_owned(),
        field: field.to_owned(),
    }
}

fn invalid_type(context: &str, field: &str, expected: &'static str) -> WorkflowError {
    WorkflowError::InvalidType {
        context: context.to_owned(),
        field: field.to_owned(),
        expected,
    }
}

fn req_str<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    field: &str,
    context: &str,
) -> Result<&'a str, WorkflowError> {
    obj.get(field)
        .ok_or_else(|| missing(context, field))?
        .as_str()
        .ok_or_else(|| invalid_type(context, field, "a string"))
}

fn opt_str_vec(
    obj: &BTreeMap<String, JsonValue>,
    field: &str,
    context: &str,
) -> Result<Vec<String>, WorkflowError> {
    let Some(value) = obj.get(field) else {
        return Ok(Vec::new());
    };
    let arr = value
        .as_array()
        .ok_or_else(|| invalid_type(context, field, "an array of strings"))?;
    arr.iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| invalid_type(context, field, "an array of strings"))
        })
        .collect()
}

fn str_array(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

fn validate_text(field: &'static str, text: &str) -> Result<(), WorkflowError> {
    if text.trim().is_empty() {
        return Err(WorkflowError::InvalidMetadata {
            field,
            reason: "must not be blank".to_owned(),
        });
    }
    if text.chars().any(char::is_control) {
        return Err(WorkflowError::InvalidMetadata {
            field,
            reason: "must not contain control characters (newline, NUL, ...)".to_owned(),
        });
    }
    Ok(())
}

fn validate_step_id(id: &str) -> Result<(), WorkflowError> {
    let ok = !id.is_empty()
        && id.len() <= MAX_STEP_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(WorkflowError::InvalidStepId(id.to_owned()))
    }
}

fn validate_verb(step: &str, verb: &str) -> Result<(), WorkflowError> {
    let mut bytes = verb.bytes();
    let ok = matches!(bytes.next(), Some(b'a'..=b'z'))
        && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(WorkflowError::UnsafeVerb {
            step: step.to_owned(),
            verb: verb.to_owned(),
        })
    }
}

fn validate_arg(step: &str, index: usize, arg: &str) -> Result<(), WorkflowError> {
    let reason = if arg.is_empty() {
        Some("must not be empty")
    } else if arg.chars().any(char::is_control) {
        Some("must not contain control characters (newline, NUL, ...)")
    } else if arg.chars().any(char::is_whitespace) {
        Some("must not contain whitespace (script lines split on whitespace)")
    } else if arg.starts_with('#') {
        Some("must not start with '#'")
    } else {
        None
    };
    match reason {
        Some(reason) => Err(WorkflowError::UnsafeArg {
            step: step.to_owned(),
            index,
            reason: reason.to_owned(),
        }),
        None => Ok(()),
    }
}

fn validate_produces(step: &str, uri: &str) -> Result<(), WorkflowError> {
    let reason = if uri.is_empty() {
        Some("must not be empty")
    } else if uri.chars().any(|c| c.is_control() || c.is_whitespace()) {
        Some("must not contain whitespace or control characters")
    } else {
        None
    };
    match reason {
        Some(reason) => Err(WorkflowError::InvalidProduces {
            step: step.to_owned(),
            uri: uri.to_owned(),
            reason: reason.to_owned(),
        }),
        None => Ok(()),
    }
}
