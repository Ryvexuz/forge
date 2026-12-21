//! Deterministic studio/bridge capability catalog and workflow recipe validator.
//!
//! Defines `forge.workflow-catalog.v1`, a pure-Rust catalog of Forge studio bridge
//! capabilities ([`BridgeCapability`]) organized by [`StudioDomain`], together with
//! composable multi-studio [`WorkflowRecipe`] graphs ([`RecipeStep`]), deterministic
//! dependency/cycle/input-output validation ([`CatalogValidationReport`]), canonical
//! RFC 8259 JSON export/import, and optional compilation into
//! [`agent_api::workflow_manifest::WorkflowManifest`].
//!
//! Like [`crate::workflow_mcp`] and [`crate::workflow_export`], this module stays
//! strictly separate from [`crate::mcp::tools_list`] so the core MCP tool catalog
//! remains unchanged and within its 900-token budget.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use agent_api::json::JsonValue;
use agent_api::mcp::json_obj;
use agent_api::workflow_manifest::{
    MAX_WORKFLOW_STEPS, StudioKind, WORKFLOW_SCHEMA, WorkflowError, WorkflowManifest, WorkflowStep,
};
use foundation::json::{JsonOptions, MAX_JSON_DEPTH, parse_json_with_options, to_json_canonical};
use foundation::sha256::sha256_hex;

use crate::workflow_mcp::{WORKFLOW_RUN_VERB, is_valid_studio_verb};

/// Schema identifier carried by every `forge.workflow-catalog.v1` JSON document.
pub const WORKFLOW_CATALOG_SCHEMA: &str = "forge.workflow-catalog.v1";

/// Maximum accepted serialized catalog JSON size in bytes (512 KiB).
pub const MAX_CATALOG_BYTES: usize = 512 * 1024;

/// Maximum number of capabilities allowed in one catalog.
pub const MAX_CATALOG_CAPABILITIES: usize = 256;

/// Maximum number of recipes allowed in one catalog.
pub const MAX_CATALOG_RECIPES: usize = 128;

/// Maximum number of steps allowed in one recipe (matches `agent_api::workflow_manifest`).
pub const MAX_RECIPE_STEPS: usize = MAX_WORKFLOW_STEPS;

/// Maximum number of input or output slots per capability or bindings per step.
pub const MAX_IO_SLOTS: usize = 32;

/// Maximum number of parameters per capability or arguments per step.
pub const MAX_PARAMS: usize = 32;

/// Maximum number of tags per capability or recipe.
pub const MAX_TAGS: usize = 16;

/// Maximum length of identifiers (capability IDs, recipe IDs, step IDs, slot names) in bytes.
pub const MAX_ID_BYTES: usize = 128;

/// Maximum length of human-readable text fields and URIs in bytes.
pub const MAX_TEXT_BYTES: usize = 1024;

const CATALOG_FIELDS: &[&str] = &["schema", "name", "version", "capabilities", "recipes"];
const CAPABILITY_FIELDS: &[&str] = &[
    "id",
    "domain",
    "verb",
    "summary",
    "wave",
    "inputs",
    "outputs",
    "params",
    "tags",
    "deterministic",
    "produces_artifacts",
];
const RECIPE_FIELDS: &[&str] = &[
    "id",
    "name",
    "description",
    "external_inputs",
    "steps",
    "tags",
];
const STEP_FIELDS: &[&str] = &[
    "id",
    "capability_id",
    "args",
    "depends_on",
    "input_bindings",
    "output_bindings",
];

/// Forge studio domain owning a [`BridgeCapability`].
///
/// Mirrors [`StudioKind`] one-to-one with identical canonical wire names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StudioDomain {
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

impl StudioDomain {
    /// Every studio domain in canonical declaration order.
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

    /// Stable snake_case wire name matching [`StudioKind::as_str`].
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

    /// Parses an exact snake_case wire name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|domain| domain.as_str() == name)
    }

    /// Converts to the matching [`StudioKind`] used by `forge.workflow.v1` manifests.
    pub const fn to_studio_kind(self) -> StudioKind {
        match self {
            Self::Dcc => StudioKind::Dcc,
            Self::ImageTexture => StudioKind::ImageTexture,
            Self::Cad => StudioKind::Cad,
            Self::Media => StudioKind::Media,
            Self::Audio => StudioKind::Audio,
            Self::SimAnalysis => StudioKind::SimAnalysis,
            Self::DevSelfHost => StudioKind::DevSelfHost,
            Self::Eda => StudioKind::Eda,
            Self::Geo => StudioKind::Geo,
        }
    }

    /// Converts from a [`StudioKind`].
    pub const fn from_studio_kind(kind: StudioKind) -> Self {
        match kind {
            StudioKind::Dcc => Self::Dcc,
            StudioKind::ImageTexture => Self::ImageTexture,
            StudioKind::Cad => Self::Cad,
            StudioKind::Media => Self::Media,
            StudioKind::Audio => Self::Audio,
            StudioKind::SimAnalysis => Self::SimAnalysis,
            StudioKind::DevSelfHost => Self::DevSelfHost,
            StudioKind::Eda => Self::Eda,
            StudioKind::Geo => Self::Geo,
        }
    }
}

impl From<StudioKind> for StudioDomain {
    fn from(kind: StudioKind) -> Self {
        Self::from_studio_kind(kind)
    }
}

impl From<StudioDomain> for StudioKind {
    fn from(domain: StudioDomain) -> Self {
        domain.to_studio_kind()
    }
}

impl fmt::Display for StudioDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Fail-closed error returned by catalog construction, JSON import/export, lookup, and
/// manifest compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    /// Serialized catalog JSON exceeded [`MAX_CATALOG_BYTES`].
    PayloadTooLarge { bytes: usize, limit: usize },
    /// JSON syntax, nesting depth, or duplicate-key violation.
    Parse(String),
    /// Document `schema` did not match [`WORKFLOW_CATALOG_SCHEMA`].
    WrongSchema {
        expected: &'static str,
        found: String,
    },
    /// Unexpected field encountered during strict JSON import.
    UnknownField { context: String, field: String },
    /// Required field missing during JSON import.
    MissingField {
        context: String,
        field: &'static str,
    },
    /// Field had an unexpected JSON value type.
    InvalidType {
        context: String,
        field: &'static str,
        expected: &'static str,
    },
    /// Collection exceeded a hard structural limit.
    LimitExceeded {
        kind: &'static str,
        count: usize,
        limit: usize,
    },
    /// Identifier, slot name, wave tag, or URI violated syntax constraints.
    InvalidIdentifier {
        context: String,
        value: String,
        reason: &'static str,
    },
    /// Unknown [`StudioDomain`] wire name.
    UnknownDomain { context: String, domain: String },
    /// Capability verb failed Forge's strict per-studio verb policy.
    InvalidVerb {
        capability_id: String,
        domain: StudioDomain,
        verb: String,
        reason: &'static str,
    },
    /// Blank, overlong, or control-character-containing metadata text.
    InvalidMetadata {
        context: String,
        reason: &'static str,
    },
    /// Two capabilities share the same `id`.
    DuplicateCapability(String),
    /// Two capabilities share the same `verb`.
    DuplicateVerb {
        verb: String,
        first_id: String,
        second_id: String,
    },
    /// Two recipes share the same `id`.
    DuplicateRecipe(String),
    /// Requested recipe ID was not found in the catalog.
    UnknownRecipe(String),
    /// Recipe failed semantic validation before manifest compilation.
    InvalidRecipe {
        recipe_id: String,
        issues: Vec<String>,
    },
    /// Generated [`WorkflowManifest`] failed `agent_api::workflow_manifest` validation.
    Manifest(WorkflowError),
}

impl CatalogError {
    /// Stable machine-readable error code.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::PayloadTooLarge { .. } => "payload_too_large",
            Self::Parse(_) => "invalid_json",
            Self::WrongSchema { .. } => "wrong_schema",
            Self::UnknownField { .. } => "unknown_field",
            Self::MissingField { .. } => "missing_field",
            Self::InvalidType { .. } => "invalid_type",
            Self::LimitExceeded { .. } => "limit_exceeded",
            Self::InvalidIdentifier { .. } => "invalid_identifier",
            Self::UnknownDomain { .. } => "unknown_domain",
            Self::InvalidVerb { .. } => "invalid_verb",
            Self::InvalidMetadata { .. } => "invalid_metadata",
            Self::DuplicateCapability(_) => "duplicate_capability",
            Self::DuplicateVerb { .. } => "duplicate_verb",
            Self::DuplicateRecipe(_) => "duplicate_recipe",
            Self::UnknownRecipe(_) => "unknown_recipe",
            Self::InvalidRecipe { .. } => "invalid_recipe",
            Self::Manifest(_) => "invalid_manifest",
        }
    }

    /// Compact JSON representation of this error.
    pub fn to_json_value(&self) -> JsonValue {
        json_obj(vec![
            ("ok", JsonValue::Bool(false)),
            ("code", JsonValue::String(self.code().to_owned())),
            ("message", JsonValue::String(self.to_string())),
        ])
    }
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge { bytes, limit } => {
                write!(f, "catalog JSON is {bytes} bytes; limit is {limit} bytes")
            }
            Self::Parse(msg) => write!(f, "invalid catalog JSON: {msg}"),
            Self::WrongSchema { expected, found } => {
                write!(
                    f,
                    "wrong catalog schema: expected '{expected}', found '{found}'"
                )
            }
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
            Self::LimitExceeded { kind, count, limit } => {
                write!(f, "catalog {kind} count {count} exceeds limit {limit}")
            }
            Self::InvalidIdentifier {
                context,
                value,
                reason,
            } => {
                write!(f, "invalid identifier '{value}' in {context}: {reason}")
            }
            Self::UnknownDomain { context, domain } => {
                write!(f, "unknown studio domain '{domain}' in {context}")
            }
            Self::InvalidVerb {
                capability_id,
                domain,
                verb,
                reason,
            } => {
                write!(
                    f,
                    "capability '{capability_id}' verb '{verb}' invalid for domain '{domain}': {reason}"
                )
            }
            Self::InvalidMetadata { context, reason } => {
                write!(f, "invalid metadata in {context}: {reason}")
            }
            Self::DuplicateCapability(id) => write!(f, "duplicate capability id '{id}'"),
            Self::DuplicateVerb {
                verb,
                first_id,
                second_id,
            } => write!(
                f,
                "duplicate verb '{verb}' registered by '{first_id}' and '{second_id}'"
            ),
            Self::DuplicateRecipe(id) => write!(f, "duplicate recipe id '{id}'"),
            Self::UnknownRecipe(id) => write!(f, "unknown recipe id '{id}'"),
            Self::InvalidRecipe { recipe_id, issues } => write!(
                f,
                "recipe '{recipe_id}' failed validation: {}",
                issues.join("; ")
            ),
            Self::Manifest(err) => write!(f, "invalid compiled workflow manifest: {err}"),
        }
    }
}

impl std::error::Error for CatalogError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Manifest(err) => Some(err),
            _ => None,
        }
    }
}

/// Metadata describing one Forge studio/bridge capability registered in a [`WorkflowCatalog`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeCapability {
    /// Stable catalog identifier (e.g. `"cad.fem_study"`).
    pub id: String,
    /// Studio domain that owns this bridge capability.
    pub domain: StudioDomain,
    /// `broadsword-studio --script` verb name.
    pub verb: String,
    /// Concise human-readable description.
    pub summary: String,
    /// Origin wave label (e.g. `"iw5"`, `"iw6"`, `"iw7"`, `"core"`).
    pub wave: String,
    /// Declared input slot names consumed by this capability.
    pub inputs: Vec<String>,
    /// Declared output slot names produced by this capability.
    pub outputs: Vec<String>,
    /// Declared parameter names accepted by this capability.
    pub params: Vec<String>,
    /// Lowercase searchable tags.
    pub tags: Vec<String>,
    /// Whether execution is expected to be deterministic for identical inputs.
    pub deterministic: bool,
    /// Whether execution writes persistent artifacts or asset DB entries.
    pub produces_artifacts: bool,
}

impl BridgeCapability {
    /// Returns a copy with all list fields sorted and deduplicated for canonical export.
    pub fn canonicalized(&self) -> Self {
        Self {
            id: self.id.clone(),
            domain: self.domain,
            verb: self.verb.clone(),
            summary: self.summary.clone(),
            wave: self.wave.clone(),
            inputs: sorted_unique(&self.inputs),
            outputs: sorted_unique(&self.outputs),
            params: sorted_unique(&self.params),
            tags: sorted_unique_lower(&self.tags),
            deterministic: self.deterministic,
            produces_artifacts: self.produces_artifacts,
        }
    }

    /// Serializes this capability as a [`JsonValue`] object.
    pub fn to_json_value(&self) -> JsonValue {
        let c = self.canonicalized();
        json_obj(vec![
            ("id", JsonValue::String(c.id)),
            ("domain", JsonValue::String(c.domain.as_str().to_owned())),
            ("verb", JsonValue::String(c.verb)),
            ("summary", JsonValue::String(c.summary)),
            ("wave", JsonValue::String(c.wave)),
            ("inputs", str_array(&c.inputs)),
            ("outputs", str_array(&c.outputs)),
            ("params", str_array(&c.params)),
            ("tags", str_array(&c.tags)),
            ("deterministic", JsonValue::Bool(c.deterministic)),
            ("produces_artifacts", JsonValue::Bool(c.produces_artifacts)),
        ])
    }

    /// Parses and validates a capability from a JSON object.
    pub fn from_json_value(value: &JsonValue, context: &str) -> Result<Self, CatalogError> {
        let obj = value.as_object().ok_or_else(|| CatalogError::InvalidType {
            context: context.to_owned(),
            field: "$",
            expected: "an object",
        })?;
        reject_unknown_fields(obj, CAPABILITY_FIELDS, context)?;

        let id = req_str(obj, "id", context)?.to_owned();
        let domain_str = req_str(obj, "domain", context)?;
        let domain = StudioDomain::from_name(domain_str).ok_or_else(|| {
            CatalogError::UnknownDomain {
                context: context.to_owned(),
                domain: domain_str.to_owned(),
            }
        })?;
        let verb = req_str(obj, "verb", context)?.to_owned();
        let summary = req_str(obj, "summary", context)?.to_owned();
        let wave = req_str(obj, "wave", context)?.to_owned();
        let inputs = opt_str_vec(obj, "inputs", context)?;
        let outputs = opt_str_vec(obj, "outputs", context)?;
        let params = opt_str_vec(obj, "params", context)?;
        let tags = opt_str_vec(obj, "tags", context)?;
        let deterministic = req_bool(obj, "deterministic", context)?;
        let produces_artifacts = req_bool(obj, "produces_artifacts", context)?;

        let cap = Self {
            id,
            domain,
            verb,
            summary,
            wave,
            inputs,
            outputs,
            params,
            tags,
            deterministic,
            produces_artifacts,
        };
        validate_capability_fields(&cap, context)?;
        Ok(cap.canonicalized())
    }
}

/// One step inside a [`WorkflowRecipe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipeStep {
    /// Unique step identifier within its recipe.
    pub id: String,
    /// ID of the [`BridgeCapability`] invoked by this step.
    pub capability_id: String,
    /// Explicit CLI/script arguments passed to the capability verb.
    pub args: Vec<String>,
    /// Upstream step IDs that must complete before this step runs.
    pub depends_on: Vec<String>,
    /// Input slot name -> artifact/data URI consumed by this step.
    pub input_bindings: BTreeMap<String, String>,
    /// Output slot name -> concrete artifact/data URI produced by this step.
    pub output_bindings: BTreeMap<String, String>,
}

impl RecipeStep {
    /// Returns a copy with `depends_on` sorted and deduplicated (preserving `args` order).
    pub fn canonicalized(&self) -> Self {
        Self {
            id: self.id.clone(),
            capability_id: self.capability_id.clone(),
            args: self.args.clone(),
            depends_on: sorted_unique(&self.depends_on),
            input_bindings: self.input_bindings.clone(),
            output_bindings: self.output_bindings.clone(),
        }
    }

    /// Serializes this step as a [`JsonValue`] object.
    pub fn to_json_value(&self) -> JsonValue {
        let c = self.canonicalized();
        json_obj(vec![
            ("id", JsonValue::String(c.id)),
            ("capability_id", JsonValue::String(c.capability_id)),
            ("args", str_array(&c.args)),
            ("depends_on", str_array(&c.depends_on)),
            ("input_bindings", str_map(&c.input_bindings)),
            ("output_bindings", str_map(&c.output_bindings)),
        ])
    }

    /// Parses a recipe step from a JSON object (semantic validation runs via [`WorkflowCatalog::validate_recipe`]).
    pub fn from_json_value(value: &JsonValue, context: &str) -> Result<Self, CatalogError> {
        let obj = value.as_object().ok_or_else(|| CatalogError::InvalidType {
            context: context.to_owned(),
            field: "$",
            expected: "an object",
        })?;
        reject_unknown_fields(obj, STEP_FIELDS, context)?;

        let id = req_str(obj, "id", context)?.to_owned();
        let capability_id = req_str(obj, "capability_id", context)?.to_owned();
        let args = opt_str_vec(obj, "args", context)?;
        let depends_on = opt_str_vec(obj, "depends_on", context)?;
        let input_bindings = opt_str_map(obj, "input_bindings", context)?;
        let output_bindings = opt_str_map(obj, "output_bindings", context)?;

        if args.len() > MAX_PARAMS {
            return Err(CatalogError::LimitExceeded {
                kind: "step args",
                count: args.len(),
                limit: MAX_PARAMS,
            });
        }
        if input_bindings.len() > MAX_IO_SLOTS {
            return Err(CatalogError::LimitExceeded {
                kind: "step input_bindings",
                count: input_bindings.len(),
                limit: MAX_IO_SLOTS,
            });
        }
        if output_bindings.len() > MAX_IO_SLOTS {
            return Err(CatalogError::LimitExceeded {
                kind: "step output_bindings",
                count: output_bindings.len(),
                limit: MAX_IO_SLOTS,
            });
        }

        Ok(Self {
            id,
            capability_id,
            args,
            depends_on,
            input_bindings,
            output_bindings,
        })
    }
}

/// A reusable, multi-studio workflow recipe referencing capabilities by ID and wiring
/// typed input/output slots to concrete artifact URIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRecipe {
    /// Stable recipe identifier (e.g. `"cad_to_fem_and_bom"`).
    pub id: String,
    /// Human-readable recipe title.
    pub name: String,
    /// Optional longer description.
    pub description: Option<String>,
    /// Pre-seeded artifact URIs supplied externally before the recipe runs.
    pub external_inputs: Vec<String>,
    /// Ordered or unordered DAG steps (validated and topologically sorted deterministically).
    pub steps: Vec<RecipeStep>,
    /// Lowercase searchable tags.
    pub tags: Vec<String>,
}

impl WorkflowRecipe {
    /// Returns a copy with `external_inputs`, `tags`, and step lists canonicalized.
    ///
    /// Note: step `args` keep their original positional order, while `steps` are sorted by `id`
    /// so JSON export is invariant to insertion order.
    pub fn canonicalized(&self) -> Self {
        let mut steps: Vec<RecipeStep> = self.steps.iter().map(RecipeStep::canonicalized).collect();
        steps.sort_by(|a, b| a.id.cmp(&b.id));
        Self {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            external_inputs: sorted_unique(&self.external_inputs),
            steps,
            tags: sorted_unique_lower(&self.tags),
        }
    }

    /// Serializes this recipe as a [`JsonValue`] object.
    pub fn to_json_value(&self) -> JsonValue {
        let c = self.canonicalized();
        let mut fields = vec![
            ("id", JsonValue::String(c.id)),
            ("name", JsonValue::String(c.name)),
        ];
        if let Some(desc) = c.description {
            fields.push(("description", JsonValue::String(desc)));
        }
        fields.push(("external_inputs", str_array(&c.external_inputs)));
        fields.push((
            "steps",
            JsonValue::Array(c.steps.iter().map(RecipeStep::to_json_value).collect()),
        ));
        fields.push(("tags", str_array(&c.tags)));
        json_obj(fields)
    }

    /// Parses a recipe from a JSON object.
    pub fn from_json_value(value: &JsonValue, context: &str) -> Result<Self, CatalogError> {
        let obj = value.as_object().ok_or_else(|| CatalogError::InvalidType {
            context: context.to_owned(),
            field: "$",
            expected: "an object",
        })?;
        reject_unknown_fields(obj, RECIPE_FIELDS, context)?;

        let id = req_str(obj, "id", context)?.to_owned();
        let name = req_str(obj, "name", context)?.to_owned();
        let description = opt_str(obj, "description", context)?.map(str::to_owned);
        let external_inputs = opt_str_vec(obj, "external_inputs", context)?;
        let tags = opt_str_vec(obj, "tags", context)?;

        let steps_arr = obj
            .get("steps")
            .ok_or_else(|| CatalogError::MissingField {
                context: context.to_owned(),
                field: "steps",
            })?
            .as_array()
            .ok_or_else(|| CatalogError::InvalidType {
                context: context.to_owned(),
                field: "steps",
                expected: "an array",
            })?;

        if steps_arr.len() > MAX_RECIPE_STEPS {
            return Err(CatalogError::LimitExceeded {
                kind: "recipe steps",
                count: steps_arr.len(),
                limit: MAX_RECIPE_STEPS,
            });
        }
        if external_inputs.len() > MAX_IO_SLOTS {
            return Err(CatalogError::LimitExceeded {
                kind: "recipe external_inputs",
                count: external_inputs.len(),
                limit: MAX_IO_SLOTS,
            });
        }
        if tags.len() > MAX_TAGS {
            return Err(CatalogError::LimitExceeded {
                kind: "recipe tags",
                count: tags.len(),
                limit: MAX_TAGS,
            });
        }

        let mut steps = Vec::with_capacity(steps_arr.len());
        for (idx, item) in steps_arr.iter().enumerate() {
            steps.push(RecipeStep::from_json_value(
                item,
                &format!("{context}.steps[{idx}]"),
            )?);
        }

        let recipe = Self {
            id,
            name,
            description,
            external_inputs,
            steps,
            tags,
        };
        validate_recipe_metadata(&recipe, context)?;
        Ok(recipe)
    }
}

/// Severity of a diagnostic inside a [`CatalogValidationReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ValidationSeverity {
    Error,
    Warning,
}

impl ValidationSeverity {
    /// Stable lowercase wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

/// Machine-readable diagnostic category for catalog and recipe validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ValidationIssueKind {
    InvalidCapability,
    DuplicateCapability,
    DuplicateVerb,
    InvalidRecipeMetadata,
    DuplicateRecipe,
    EmptyRecipe,
    TooManySteps,
    InvalidStepId,
    DuplicateStepId,
    UnknownCapability,
    InvalidArgument,
    SelfDependency,
    MissingDependency,
    DuplicateDependency,
    DependencyCycle,
    UnknownInputSlot,
    MissingInputBinding,
    UnknownOutputSlot,
    InvalidBindingUri,
    UnsatisfiedInput,
    ExternalOutputConflict,
    SelfInputDependency,
    MissingInputDependency,
    DuplicateOutputUri,
    UnusedExternalInput,
    NonDeterministicCapability,
}

impl ValidationIssueKind {
    /// Stable snake_case wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidCapability => "invalid_capability",
            Self::DuplicateCapability => "duplicate_capability",
            Self::DuplicateVerb => "duplicate_verb",
            Self::InvalidRecipeMetadata => "invalid_recipe_metadata",
            Self::DuplicateRecipe => "duplicate_recipe",
            Self::EmptyRecipe => "empty_recipe",
            Self::TooManySteps => "too_many_steps",
            Self::InvalidStepId => "invalid_step_id",
            Self::DuplicateStepId => "duplicate_step_id",
            Self::UnknownCapability => "unknown_capability",
            Self::InvalidArgument => "invalid_argument",
            Self::SelfDependency => "self_dependency",
            Self::MissingDependency => "missing_dependency",
            Self::DuplicateDependency => "duplicate_dependency",
            Self::DependencyCycle => "dependency_cycle",
            Self::UnknownInputSlot => "unknown_input_slot",
            Self::MissingInputBinding => "missing_input_binding",
            Self::UnknownOutputSlot => "unknown_output_slot",
            Self::InvalidBindingUri => "invalid_binding_uri",
            Self::UnsatisfiedInput => "unsatisfied_input",
            Self::ExternalOutputConflict => "external_output_conflict",
            Self::SelfInputDependency => "self_input_dependency",
            Self::MissingInputDependency => "missing_input_dependency",
            Self::DuplicateOutputUri => "duplicate_output_uri",
            Self::UnusedExternalInput => "unused_external_input",
            Self::NonDeterministicCapability => "non_deterministic_capability",
        }
    }
}

/// One structured validation finding reported by [`CatalogValidationReport`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ValidationIssue {
    pub severity: ValidationSeverity,
    pub kind: ValidationIssueKind,
    pub recipe_id: Option<String>,
    pub step_id: Option<String>,
    pub subject: Option<String>,
    pub message: String,
}

impl ValidationIssue {
    fn error(
        kind: ValidationIssueKind,
        recipe_id: Option<&str>,
        step_id: Option<&str>,
        subject: Option<&str>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity: ValidationSeverity::Error,
            kind,
            recipe_id: recipe_id.map(str::to_owned),
            step_id: step_id.map(str::to_owned),
            subject: subject.map(str::to_owned),
            message: message.into(),
        }
    }

    fn warning(
        kind: ValidationIssueKind,
        recipe_id: Option<&str>,
        step_id: Option<&str>,
        subject: Option<&str>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity: ValidationSeverity::Warning,
            kind,
            recipe_id: recipe_id.map(str::to_owned),
            step_id: step_id.map(str::to_owned),
            subject: subject.map(str::to_owned),
            message: message.into(),
        }
    }

    /// Serializes this diagnostic as a [`JsonValue`] object.
    pub fn to_json_value(&self) -> JsonValue {
        json_obj(vec![
            (
                "severity",
                JsonValue::String(self.severity.as_str().to_owned()),
            ),
            ("kind", JsonValue::String(self.kind.as_str().to_owned())),
            (
                "recipe_id",
                self.recipe_id
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::String(v.clone())),
            ),
            (
                "step_id",
                self.step_id
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::String(v.clone())),
            ),
            (
                "subject",
                self.subject
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::String(v.clone())),
            ),
            ("message", JsonValue::String(self.message.clone())),
        ])
    }
}

/// Deterministic report produced by validating a [`WorkflowCatalog`] or single [`WorkflowRecipe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogValidationReport {
    /// `true` iff no [`ValidationSeverity::Error`] issues were recorded.
    pub valid: bool,
    pub capability_count: usize,
    pub recipe_count: usize,
    /// Deterministically sorted findings (errors first, then warnings).
    pub issues: Vec<ValidationIssue>,
    /// Deterministic topological step execution orders for each acyclic recipe.
    pub execution_orders: BTreeMap<String, Vec<String>>,
    /// Parallelizable topological execution waves for each acyclic recipe.
    pub execution_waves: BTreeMap<String, Vec<Vec<String>>>,
}

impl CatalogValidationReport {
    /// Number of error-severity issues.
    pub fn error_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == ValidationSeverity::Error)
            .count()
    }

    /// Number of warning-severity issues.
    pub fn warning_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == ValidationSeverity::Warning)
            .count()
    }

    /// Returns all error-severity issues.
    pub fn errors(&self) -> Vec<&ValidationIssue> {
        self.issues
            .iter()
            .filter(|i| i.severity == ValidationSeverity::Error)
            .collect()
    }

    /// Returns all warning-severity issues.
    pub fn warnings(&self) -> Vec<&ValidationIssue> {
        self.issues
            .iter()
            .filter(|i| i.severity == ValidationSeverity::Warning)
            .collect()
    }

    /// Returns `true` if at least one issue has the given [`ValidationIssueKind`].
    pub fn has_issue(&self, kind: ValidationIssueKind) -> bool {
        self.issues.iter().any(|i| i.kind == kind)
    }

    /// Serializes this report as a structured [`JsonValue`].
    pub fn to_json_value(&self) -> JsonValue {
        let orders_obj: BTreeMap<String, JsonValue> = self
            .execution_orders
            .iter()
            .map(|(k, v)| (k.clone(), str_array(v)))
            .collect();
        let waves_obj: BTreeMap<String, JsonValue> = self
            .execution_waves
            .iter()
            .map(|(k, waves)| {
                (
                    k.clone(),
                    JsonValue::Array(waves.iter().map(|w| str_array(w)).collect()),
                )
            })
            .collect();
        json_obj(vec![
            ("valid", JsonValue::Bool(self.valid)),
            ("capability_count", usize_to_json(self.capability_count)),
            ("recipe_count", usize_to_json(self.recipe_count)),
            ("error_count", usize_to_json(self.error_count())),
            ("warning_count", usize_to_json(self.warning_count())),
            (
                "issues",
                JsonValue::Array(
                    self.issues
                        .iter()
                        .map(ValidationIssue::to_json_value)
                        .collect(),
                ),
            ),
            ("execution_orders", JsonValue::Object(orders_obj)),
            ("execution_waves", JsonValue::Object(waves_obj)),
        ])
    }

    /// Renders this validation report as canonical deterministic JSON.
    pub fn render_json(&self) -> String {
        to_json_canonical(&self.to_json_value())
            .expect("catalog validation report JSON always serializes")
    }
}

/// Deterministic catalog of Forge studio bridge capabilities and reusable workflow recipes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowCatalog {
    pub schema: String,
    pub name: String,
    pub version: String,
    pub capabilities: Vec<BridgeCapability>,
    pub recipes: Vec<WorkflowRecipe>,
}

impl WorkflowCatalog {
    /// Creates an empty `forge.workflow-catalog.v1` catalog.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            schema: WORKFLOW_CATALOG_SCHEMA.to_owned(),
            name: name.into(),
            version: version.into(),
            capabilities: Vec::new(),
            recipes: Vec::new(),
        }
    }

    /// Validates and registers a capability, rejecting duplicate IDs, duplicate verbs,
    /// policy-violating verbs, and limit overflows.
    pub fn add_capability(&mut self, cap: BridgeCapability) -> Result<(), CatalogError> {
        if self.capabilities.len() >= MAX_CATALOG_CAPABILITIES {
            return Err(CatalogError::LimitExceeded {
                kind: "capabilities",
                count: self.capabilities.len() + 1,
                limit: MAX_CATALOG_CAPABILITIES,
            });
        }
        validate_capability_fields(&cap, &format!("capability '{}'", cap.id))?;
        if self.capabilities.iter().any(|existing| existing.id == cap.id) {
            return Err(CatalogError::DuplicateCapability(cap.id));
        }
        if let Some(existing) = self.capabilities.iter().find(|e| e.verb == cap.verb) {
            return Err(CatalogError::DuplicateVerb {
                verb: cap.verb,
                first_id: existing.id.clone(),
                second_id: cap.id,
            });
        }
        self.capabilities.push(cap.canonicalized());
        self.capabilities.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(())
    }

    /// Registers a recipe after checking metadata, step count limits, and duplicate IDs.
    ///
    /// Semantic dependency/cycle/IO checks run in [`Self::validate_recipe`] and [`Self::validate`]
    /// so callers can inspect all diagnostics together.
    pub fn add_recipe(&mut self, recipe: WorkflowRecipe) -> Result<(), CatalogError> {
        if self.recipes.len() >= MAX_CATALOG_RECIPES {
            return Err(CatalogError::LimitExceeded {
                kind: "recipes",
                count: self.recipes.len() + 1,
                limit: MAX_CATALOG_RECIPES,
            });
        }
        validate_recipe_metadata(&recipe, &format!("recipe '{}'", recipe.id))?;
        if self.recipes.iter().any(|existing| existing.id == recipe.id) {
            return Err(CatalogError::DuplicateRecipe(recipe.id));
        }
        self.recipes.push(recipe.canonicalized());
        self.recipes.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(())
    }

    /// Looks up a capability by its exact `id`.
    pub fn capability(&self, id: &str) -> Option<&BridgeCapability> {
        self.capabilities.iter().find(|cap| cap.id == id)
    }

    /// Looks up a capability by its exact script `verb`.
    pub fn capability_by_verb(&self, verb: &str) -> Option<&BridgeCapability> {
        self.capabilities.iter().find(|cap| cap.verb == verb)
    }

    /// Returns all capabilities belonging to `domain`, sorted by `id`.
    pub fn capabilities_in_domain(&self, domain: StudioDomain) -> Vec<&BridgeCapability> {
        let mut matches: Vec<&BridgeCapability> = self
            .capabilities
            .iter()
            .filter(|cap| cap.domain == domain)
            .collect();
        matches.sort_by(|a, b| a.id.cmp(&b.id));
        matches
    }

    /// Returns all capabilities carrying `tag` (ASCII case-insensitive), sorted by `id`.
    pub fn capabilities_with_tag(&self, tag: &str) -> Vec<&BridgeCapability> {
        let needle = tag.to_ascii_lowercase();
        let mut matches: Vec<&BridgeCapability> = self
            .capabilities
            .iter()
            .filter(|cap| cap.tags.iter().any(|t| t.eq_ignore_ascii_case(&needle)))
            .collect();
        matches.sort_by(|a, b| a.id.cmp(&b.id));
        matches
    }

    /// Looks up a recipe by its exact `id`.
    pub fn recipe(&self, id: &str) -> Option<&WorkflowRecipe> {
        self.recipes.iter().find(|recipe| recipe.id == id)
    }

    /// Returns capability counts grouped by [`StudioDomain::as_str`].
    pub fn domain_counts(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for cap in &self.capabilities {
            *counts.entry(cap.domain.as_str().to_owned()).or_insert(0) += 1;
        }
        counts
    }

    /// Returns a canonically sorted copy of this catalog.
    pub fn canonicalized(&self) -> Self {
        let mut capabilities: Vec<BridgeCapability> = self
            .capabilities
            .iter()
            .map(BridgeCapability::canonicalized)
            .collect();
        capabilities.sort_by(|a, b| a.id.cmp(&b.id));

        let mut recipes: Vec<WorkflowRecipe> = self
            .recipes
            .iter()
            .map(WorkflowRecipe::canonicalized)
            .collect();
        recipes.sort_by(|a, b| a.id.cmp(&b.id));

        Self {
            schema: self.schema.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            capabilities,
            recipes,
        }
    }

    /// Validates a single recipe against this catalog's capabilities without requiring it
    /// to already be registered in `self.recipes`.
    pub fn validate_recipe(&self, recipe: &WorkflowRecipe) -> CatalogValidationReport {
        let cap_map: BTreeMap<&str, &BridgeCapability> = self
            .capabilities
            .iter()
            .map(|c| (c.id.as_str(), c))
            .collect();
        let mut issues = Vec::new();
        let mut execution_orders = BTreeMap::new();
        let mut execution_waves = BTreeMap::new();

        validate_single_recipe(
            recipe,
            &cap_map,
            &mut issues,
            &mut execution_orders,
            &mut execution_waves,
        );

        issues.sort();
        let valid = !issues
            .iter()
            .any(|i| i.severity == ValidationSeverity::Error);

        CatalogValidationReport {
            valid,
            capability_count: self.capabilities.len(),
            recipe_count: 1,
            issues,
            execution_orders,
            execution_waves,
        }
    }

    /// Validates a registered recipe by ID.
    pub fn validate_recipe_by_id(
        &self,
        recipe_id: &str,
    ) -> Result<CatalogValidationReport, CatalogError> {
        let recipe = self
            .recipe(recipe_id)
            .ok_or_else(|| CatalogError::UnknownRecipe(recipe_id.to_owned()))?;
        Ok(self.validate_recipe(recipe))
    }

    /// Validates every capability and every recipe in this catalog, returning a complete,
    /// deterministic [`CatalogValidationReport`].
    pub fn validate(&self) -> CatalogValidationReport {
        let mut issues = Vec::new();
        let mut seen_cap_ids: BTreeSet<&str> = BTreeSet::new();
        let mut seen_verbs: BTreeMap<&str, &str> = BTreeMap::new();
        let mut cap_map: BTreeMap<&str, &BridgeCapability> = BTreeMap::new();

        for cap in &self.capabilities {
            if let Err(err) = validate_capability_fields(cap, &format!("capability '{}'", cap.id)) {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::InvalidCapability,
                    None,
                    None,
                    Some(&cap.id),
                    err.to_string(),
                ));
            }
            if !seen_cap_ids.insert(cap.id.as_str()) {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::DuplicateCapability,
                    None,
                    None,
                    Some(&cap.id),
                    format!("duplicate capability id '{}'", cap.id),
                ));
            } else {
                cap_map.insert(cap.id.as_str(), cap);
            }
            if let Some(first_id) = seen_verbs.insert(cap.verb.as_str(), cap.id.as_str()) {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::DuplicateVerb,
                    None,
                    None,
                    Some(&cap.verb),
                    format!(
                        "verb '{}' is registered by both '{}' and '{}'",
                        cap.verb, first_id, cap.id
                    ),
                ));
            }
        }

        let mut seen_recipe_ids: BTreeSet<&str> = BTreeSet::new();
        let mut execution_orders = BTreeMap::new();
        let mut execution_waves = BTreeMap::new();

        for recipe in &self.recipes {
            if !seen_recipe_ids.insert(recipe.id.as_str()) {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::DuplicateRecipe,
                    Some(&recipe.id),
                    None,
                    Some(&recipe.id),
                    format!("duplicate recipe id '{}'", recipe.id),
                ));
                continue;
            }
            validate_single_recipe(
                recipe,
                &cap_map,
                &mut issues,
                &mut execution_orders,
                &mut execution_waves,
            );
        }

        issues.sort();
        let valid = !issues
            .iter()
            .any(|i| i.severity == ValidationSeverity::Error);

        CatalogValidationReport {
            valid,
            capability_count: self.capabilities.len(),
            recipe_count: self.recipes.len(),
            issues,
            execution_orders,
            execution_waves,
        }
    }

    /// Compiles a validated recipe into an executable `forge.workflow.v1` [`WorkflowManifest`].
    pub fn compile_recipe_manifest(
        &self,
        recipe_id: &str,
    ) -> Result<WorkflowManifest, CatalogError> {
        let recipe = self
            .recipe(recipe_id)
            .ok_or_else(|| CatalogError::UnknownRecipe(recipe_id.to_owned()))?;
        let report = self.validate_recipe(recipe);
        if !report.valid {
            return Err(CatalogError::InvalidRecipe {
                recipe_id: recipe_id.to_owned(),
                issues: report.errors().into_iter().map(|i| i.message.clone()).collect(),
            });
        }

        let cap_map: BTreeMap<&str, &BridgeCapability> = self
            .capabilities
            .iter()
            .map(|c| (c.id.as_str(), c))
            .collect();
        let order = report
            .execution_orders
            .get(recipe_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let step_map: BTreeMap<&str, &RecipeStep> =
            recipe.steps.iter().map(|s| (s.id.as_str(), s)).collect();

        let mut steps = Vec::with_capacity(order.len());
        for step_id in order {
            let step = step_map[step_id.as_str()];
            let cap = cap_map[step.capability_id.as_str()];
            let mut produces: Vec<String> = step.output_bindings.values().cloned().collect();
            produces.sort();
            let mut depends_on = step.depends_on.clone();
            depends_on.sort();
            steps.push(WorkflowStep {
                id: step.id.clone(),
                studio: cap.domain.to_studio_kind(),
                verb: cap.verb.clone(),
                args: step.args.clone(),
                depends_on,
                produces,
            });
        }

        let manifest = WorkflowManifest {
            schema: WORKFLOW_SCHEMA.to_owned(),
            name: recipe.name.clone(),
            description: recipe.description.clone(),
            steps,
        };
        manifest.validate().map_err(CatalogError::Manifest)?;
        Ok(manifest)
    }

    /// Serializes this catalog to a canonical [`JsonValue`].
    pub fn to_json_value(&self) -> JsonValue {
        let c = self.canonicalized();
        json_obj(vec![
            ("schema", JsonValue::String(c.schema)),
            ("name", JsonValue::String(c.name)),
            ("version", JsonValue::String(c.version)),
            (
                "capabilities",
                JsonValue::Array(
                    c.capabilities
                        .iter()
                        .map(BridgeCapability::to_json_value)
                        .collect(),
                ),
            ),
            (
                "recipes",
                JsonValue::Array(
                    c.recipes
                        .iter()
                        .map(WorkflowRecipe::to_json_value)
                        .collect(),
                ),
            ),
        ])
    }

    /// Exports this catalog as canonical deterministic RFC 8259 JSON (sorted keys, compact).
    pub fn export_json(&self) -> Result<String, CatalogError> {
        let json = to_json_canonical(&self.to_json_value())
            .map_err(|e| CatalogError::Parse(e.to_string()))?;
        if json.len() > MAX_CATALOG_BYTES {
            return Err(CatalogError::PayloadTooLarge {
                bytes: json.len(),
                limit: MAX_CATALOG_BYTES,
            });
        }
        Ok(json)
    }

    /// Returns the lowercase hex SHA-256 digest of the canonical JSON export.
    pub fn sha256_hex(&self) -> Result<String, CatalogError> {
        Ok(sha256_hex(self.export_json()?.as_bytes()))
    }

    /// Strictly parses and imports a `forge.workflow-catalog.v1` JSON string.
    ///
    /// Rejects oversized payloads, duplicate JSON keys, unknown fields, wrong schema tags,
    /// invalid studio domains, policy-violating verbs, duplicate capability IDs/verbs,
    /// and duplicate recipe IDs.
    pub fn import_json(raw: &str) -> Result<Self, CatalogError> {
        if raw.len() > MAX_CATALOG_BYTES {
            return Err(CatalogError::PayloadTooLarge {
                bytes: raw.len(),
                limit: MAX_CATALOG_BYTES,
            });
        }
        let opts = JsonOptions::strict(MAX_CATALOG_BYTES, MAX_JSON_DEPTH);
        let value =
            parse_json_with_options(raw, opts).map_err(|e| CatalogError::Parse(e.to_string()))?;
        let obj = value.as_object().ok_or_else(|| CatalogError::InvalidType {
            context: "catalog".to_owned(),
            field: "$",
            expected: "an object",
        })?;
        reject_unknown_fields(obj, CATALOG_FIELDS, "catalog")?;

        let schema = req_str(obj, "schema", "catalog")?.to_owned();
        if schema != WORKFLOW_CATALOG_SCHEMA {
            return Err(CatalogError::WrongSchema {
                expected: WORKFLOW_CATALOG_SCHEMA,
                found: schema,
            });
        }
        let name = req_str(obj, "name", "catalog")?.to_owned();
        let version = req_str(obj, "version", "catalog")?.to_owned();
        validate_text(&name, "catalog.name")?;
        validate_text(&version, "catalog.version")?;

        let caps_arr = obj
            .get("capabilities")
            .ok_or_else(|| CatalogError::MissingField {
                context: "catalog".to_owned(),
                field: "capabilities",
            })?
            .as_array()
            .ok_or_else(|| CatalogError::InvalidType {
                context: "catalog".to_owned(),
                field: "capabilities",
                expected: "an array",
            })?;
        if caps_arr.len() > MAX_CATALOG_CAPABILITIES {
            return Err(CatalogError::LimitExceeded {
                kind: "capabilities",
                count: caps_arr.len(),
                limit: MAX_CATALOG_CAPABILITIES,
            });
        }

        let recipes_arr = obj
            .get("recipes")
            .ok_or_else(|| CatalogError::MissingField {
                context: "catalog".to_owned(),
                field: "recipes",
            })?
            .as_array()
            .ok_or_else(|| CatalogError::InvalidType {
                context: "catalog".to_owned(),
                field: "recipes",
                expected: "an array",
            })?;
        if recipes_arr.len() > MAX_CATALOG_RECIPES {
            return Err(CatalogError::LimitExceeded {
                kind: "recipes",
                count: recipes_arr.len(),
                limit: MAX_CATALOG_RECIPES,
            });
        }

        let mut catalog = Self::new(name, version);
        for (idx, item) in caps_arr.iter().enumerate() {
            let cap = BridgeCapability::from_json_value(item, &format!("capabilities[{idx}]"))?;
            catalog.add_capability(cap)?;
        }
        for (idx, item) in recipes_arr.iter().enumerate() {
            let recipe = WorkflowRecipe::from_json_value(item, &format!("recipes[{idx}]"))?;
            catalog.add_recipe(recipe)?;
        }

        Ok(catalog.canonicalized())
    }
}

/// Returns Forge's built-in deterministic studio/bridge capability catalog spanning all nine
/// [`StudioDomain`]s, populated with the real IW5/IW6/IW7 bridge script verbs and curated
/// cross-studio [`WorkflowRecipe`] pipelines.
pub fn builtin_studio_catalog() -> WorkflowCatalog {
    let mut catalog = WorkflowCatalog::new("forge-studio-builtin", "1.0.0");

    let caps = [
        // CAD
        BridgeCapability {
            id: "cad.sketch_cam".to_owned(),
            domain: StudioDomain::Cad,
            verb: "cad_sketch_cam".to_owned(),
            summary: "Run sketch-to-CAM plate milling pipeline with pocket and toolpath outputs."
                .to_owned(),
            wave: "iw5".to_owned(),
            inputs: vec!["sketch_spec".to_owned()],
            outputs: vec!["cam_toolpath".to_owned(), "part_mesh".to_owned()],
            params: vec![
                "name".to_owned(),
                "width_mm".to_owned(),
                "height_mm".to_owned(),
                "thickness_mm".to_owned(),
            ],
            tags: vec!["cad".to_owned(), "cam".to_owned(), "sketch".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "cad.assembly_bom".to_owned(),
            domain: StudioDomain::Cad,
            verb: "cad_assembly_bom".to_owned(),
            summary: "Generate CAD assembly geometry, interference check, and bill of materials."
                .to_owned(),
            wave: "iw6".to_owned(),
            inputs: vec!["part_mesh".to_owned()],
            outputs: vec!["assembly_bom".to_owned(), "assembly_model".to_owned()],
            params: vec!["name".to_owned(), "shaft_length_mm".to_owned()],
            tags: vec!["assembly".to_owned(), "bom".to_owned(), "cad".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "cad.fem_study".to_owned(),
            domain: StudioDomain::Cad,
            verb: "cad_fem_study".to_owned(),
            summary: "Run static structural FEM stress/deflection study on a CAD part.".to_owned(),
            wave: "iw7".to_owned(),
            inputs: vec!["assembly_model".to_owned()],
            outputs: vec!["fem_report".to_owned()],
            params: vec!["name".to_owned(), "tip_force_n".to_owned()],
            tags: vec!["cad".to_owned(), "fem".to_owned(), "structural".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        // DCC
        BridgeCapability {
            id: "dcc.character_bundle".to_owned(),
            domain: StudioDomain::Dcc,
            verb: "dcc_character_bundle".to_owned(),
            summary: "Build animated character rig, skinning weights, and clip bundle.".to_owned(),
            wave: "iw5".to_owned(),
            inputs: vec!["character_source".to_owned()],
            outputs: vec!["character_bundle".to_owned()],
            params: vec!["name".to_owned(), "frames".to_owned()],
            tags: vec!["character".to_owned(), "dcc".to_owned(), "rig".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "dcc.physics_sandbox".to_owned(),
            domain: StudioDomain::Dcc,
            verb: "physics_sandbox".to_owned(),
            summary: "Execute deterministic rigid-body physics sandbox rollout.".to_owned(),
            wave: "iw5".to_owned(),
            inputs: vec!["scene_bundle".to_owned()],
            outputs: vec!["physics_cache".to_owned()],
            params: vec!["name".to_owned(), "steps".to_owned()],
            tags: vec!["dcc".to_owned(), "physics".to_owned(), "sim".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "dcc.lookdev_turntable".to_owned(),
            domain: StudioDomain::Dcc,
            verb: "lookdev_turntable".to_owned(),
            summary: "Render multi-angle lookdev turntable contact sheet for review.".to_owned(),
            wave: "iw5".to_owned(),
            inputs: vec!["material_set".to_owned(), "mesh_lods".to_owned()],
            outputs: vec!["turntable_sheet".to_owned()],
            params: vec!["name".to_owned(), "angles".to_owned()],
            tags: vec!["dcc".to_owned(), "lookdev".to_owned(), "render".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "dcc.game_bundle".to_owned(),
            domain: StudioDomain::Dcc,
            verb: "dcc_game_bundle".to_owned(),
            summary: "Package DCC scene assets into a validated runtime game bundle.".to_owned(),
            wave: "iw6".to_owned(),
            inputs: vec!["character_bundle".to_owned(), "material_set".to_owned()],
            outputs: vec!["game_bundle".to_owned()],
            params: vec!["name".to_owned(), "ticks".to_owned()],
            tags: vec!["bundle".to_owned(), "dcc".to_owned(), "game".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "dcc.lod_chain".to_owned(),
            domain: StudioDomain::Dcc,
            verb: "dcc_lod_chain".to_owned(),
            summary: "Generate progressive subdivision/decimation LOD mesh chain.".to_owned(),
            wave: "iw7".to_owned(),
            inputs: vec!["source_mesh".to_owned()],
            outputs: vec!["mesh_lods".to_owned()],
            params: vec!["name".to_owned(), "subdivision_level".to_owned()],
            tags: vec!["dcc".to_owned(), "lod".to_owned(), "mesh".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        // Image & Texture
        BridgeCapability {
            id: "image.pbr_bake".to_owned(),
            domain: StudioDomain::ImageTexture,
            verb: "texture_pbr_bake".to_owned(),
            summary: "Bake deterministic PBR albedo, normal, roughness, and metalness maps."
                .to_owned(),
            wave: "iw6".to_owned(),
            inputs: vec!["mesh_lods".to_owned()],
            outputs: vec!["material_set".to_owned()],
            params: vec!["name".to_owned(), "size".to_owned()],
            tags: vec!["bake".to_owned(), "pbr".to_owned(), "texture".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "image.color_sheet".to_owned(),
            domain: StudioDomain::ImageTexture,
            verb: "image_color_sheet".to_owned(),
            summary: "Generate exposure-graded color contact sheet and histogram diagnostics."
                .to_owned(),
            wave: "iw7".to_owned(),
            inputs: vec!["turntable_sheet".to_owned()],
            outputs: vec!["color_sheet".to_owned()],
            params: vec!["name".to_owned(), "exposure_stops".to_owned()],
            tags: vec!["color".to_owned(), "grading".to_owned(), "image".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        // Media
        BridgeCapability {
            id: "media.mograph".to_owned(),
            domain: StudioDomain::Media,
            verb: "media_mograph".to_owned(),
            summary: "Render deterministic motion-graphics title sequence frames.".to_owned(),
            wave: "iw5".to_owned(),
            inputs: vec!["color_sheet".to_owned()],
            outputs: vec!["video_sequence".to_owned()],
            params: vec!["name".to_owned(), "title".to_owned()],
            tags: vec!["media".to_owned(), "mograph".to_owned(), "video".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "media.nle_delivery".to_owned(),
            domain: StudioDomain::Media,
            verb: "media_nle_delivery".to_owned(),
            summary: "Assemble loudness-normalized NLE delivery package.".to_owned(),
            wave: "iw7".to_owned(),
            inputs: vec!["video_sequence".to_owned(), "audio_master".to_owned()],
            outputs: vec!["delivery_package".to_owned()],
            params: vec!["name".to_owned(), "target_lufs".to_owned()],
            tags: vec!["delivery".to_owned(), "media".to_owned(), "nle".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        // Audio
        BridgeCapability {
            id: "audio.game_cues".to_owned(),
            domain: StudioDomain::Audio,
            verb: "audio_game_cues".to_owned(),
            summary: "Build loudness-normalized runtime game audio cue bank.".to_owned(),
            wave: "iw6".to_owned(),
            inputs: vec!["audio_source".to_owned()],
            outputs: vec!["audio_bank".to_owned()],
            params: vec!["name".to_owned(), "target_lufs".to_owned()],
            tags: vec!["audio".to_owned(), "cues".to_owned(), "game".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "audio.spectral".to_owned(),
            domain: StudioDomain::Audio,
            verb: "audio_spectral".to_owned(),
            summary: "Analyze spectral envelope and master loudness metrics for delivery."
                .to_owned(),
            wave: "iw7".to_owned(),
            inputs: vec!["audio_bank".to_owned()],
            outputs: vec!["audio_master".to_owned()],
            params: vec!["name".to_owned(), "pre_gain_db".to_owned()],
            tags: vec![
                "audio".to_owned(),
                "mastering".to_owned(),
                "spectral".to_owned(),
            ],
            deterministic: true,
            produces_artifacts: true,
        },
        // Simulation & Analysis
        BridgeCapability {
            id: "sim.field_study".to_owned(),
            domain: StudioDomain::SimAnalysis,
            verb: "sim_field_study".to_owned(),
            summary: "Run CFD or thermal field study with colormapped field probes.".to_owned(),
            wave: "iw5".to_owned(),
            inputs: vec!["thermal_layout".to_owned()],
            outputs: vec!["field_report".to_owned()],
            params: vec!["name".to_owned(), "kind".to_owned()],
            tags: vec!["cfd".to_owned(), "sim".to_owned(), "thermal".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "sim.control_study".to_owned(),
            domain: StudioDomain::SimAnalysis,
            verb: "sim_control_study".to_owned(),
            summary: "Evaluate PID control loop stability and frequency response.".to_owned(),
            wave: "iw6".to_owned(),
            inputs: vec!["plant_model".to_owned()],
            outputs: vec!["control_report".to_owned()],
            params: vec![
                "name".to_owned(),
                "kp".to_owned(),
                "ki".to_owned(),
                "kd".to_owned(),
            ],
            tags: vec!["control".to_owned(), "pid".to_owned(), "sim".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "sim.matrix_sweep".to_owned(),
            domain: StudioDomain::SimAnalysis,
            verb: "sim_matrix_sweep".to_owned(),
            summary: "Run deterministic parameter convergence sweep across solver steps.".to_owned(),
            wave: "iw7".to_owned(),
            inputs: vec!["fem_report".to_owned()],
            outputs: vec!["sweep_report".to_owned()],
            params: vec!["name".to_owned(), "steps".to_owned()],
            tags: vec!["sim".to_owned(), "sweep".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "sim.crash_telemetry".to_owned(),
            domain: StudioDomain::SimAnalysis,
            verb: "sim_crash_telemetry".to_owned(),
            summary: "Simulate impact telemetry trace and energy-absorption metrics.".to_owned(),
            wave: "iw7".to_owned(),
            inputs: vec!["assembly_model".to_owned()],
            outputs: vec!["crash_telemetry".to_owned()],
            params: vec!["name".to_owned(), "speed_mps".to_owned()],
            tags: vec!["crash".to_owned(), "sim".to_owned(), "telemetry".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        // Dev Self-Host
        BridgeCapability {
            id: "dev.intel_snapshot".to_owned(),
            domain: StudioDomain::DevSelfHost,
            verb: "dev_intel_snapshot".to_owned(),
            summary: "Capture code-intelligence symbol index and frame-budget snapshot.".to_owned(),
            wave: "iw5".to_owned(),
            inputs: vec!["project_sources".to_owned()],
            outputs: vec!["intel_snapshot".to_owned()],
            params: vec!["name".to_owned()],
            tags: vec!["dev".to_owned(), "intel".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "dev.asset_lineage".to_owned(),
            domain: StudioDomain::DevSelfHost,
            verb: "dev_asset_lineage".to_owned(),
            summary: "Compute cryptographic provenance and asset lineage report.".to_owned(),
            wave: "iw6".to_owned(),
            inputs: vec!["game_bundle".to_owned()],
            outputs: vec!["lineage_report".to_owned()],
            params: vec!["name".to_owned()],
            tags: vec![
                "dev".to_owned(),
                "lineage".to_owned(),
                "provenance".to_owned(),
            ],
            deterministic: true,
            produces_artifacts: true,
        },
        BridgeCapability {
            id: "dev.diagnostics".to_owned(),
            domain: StudioDomain::DevSelfHost,
            verb: "dev_diagnostics".to_owned(),
            summary: "Run workspace source diagnostics and structural health checks.".to_owned(),
            wave: "iw7".to_owned(),
            inputs: vec!["project_sources".to_owned()],
            outputs: vec!["diagnostics_report".to_owned()],
            params: vec!["name".to_owned()],
            tags: vec!["dev".to_owned(), "diagnostics".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        // EDA
        BridgeCapability {
            id: "eda.thermal".to_owned(),
            domain: StudioDomain::Eda,
            verb: "eda_thermal".to_owned(),
            summary: "Coupled PCB layout and CAD enclosure thermal analysis bridge.".to_owned(),
            wave: "iw6".to_owned(),
            inputs: vec!["pcb_spec".to_owned(), "assembly_model".to_owned()],
            outputs: vec!["thermal_layout".to_owned()],
            params: vec!["name".to_owned(), "u1_power_w".to_owned()],
            tags: vec!["eda".to_owned(), "pcb".to_owned(), "thermal".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
        // Geo
        BridgeCapability {
            id: "geo.terrain".to_owned(),
            domain: StudioDomain::Geo,
            verb: "geo_terrain".to_owned(),
            summary: "Synthesize georeferenced terrain mesh and elevation metadata.".to_owned(),
            wave: "iw6".to_owned(),
            inputs: vec!["dem_input".to_owned()],
            outputs: vec!["source_mesh".to_owned()],
            params: vec!["name".to_owned(), "cells".to_owned()],
            tags: vec!["geo".to_owned(), "mesh".to_owned(), "terrain".to_owned()],
            deterministic: true,
            produces_artifacts: true,
        },
    ];

    for cap in caps {
        catalog
            .add_capability(cap)
            .expect("built-in studio capability must be valid and unique");
    }

    let recipes = [
        WorkflowRecipe {
            id: "cad_to_fem_and_bom".to_owned(),
            name: "CAD Sketch to BOM, FEM Study, and Sweep".to_owned(),
            description: Some(
                "Chains sketch CAM plate generation into assembly BOM, structural FEM analysis, and convergence sweep.".to_owned(),
            ),
            external_inputs: vec!["forge://inputs/plate_sketch.json".to_owned()],
            tags: vec!["cad".to_owned(), "fem".to_owned(), "engineering".to_owned()],
            steps: vec![
                RecipeStep {
                    id: "plate_cam".to_owned(),
                    capability_id: "cad.sketch_cam".to_owned(),
                    args: vec!["bracket".to_owned(), "120".to_owned(), "80".to_owned(), "10".to_owned()],
                    depends_on: Vec::new(),
                    input_bindings: BTreeMap::from([(
                        "sketch_spec".to_owned(),
                        "forge://inputs/plate_sketch.json".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([
                        (
                            "cam_toolpath".to_owned(),
                            "cad://sketch_cam/bracket/gcode".to_owned(),
                        ),
                        (
                            "part_mesh".to_owned(),
                            "cad://sketch_cam/bracket/step".to_owned(),
                        ),
                    ]),
                },
                RecipeStep {
                    id: "assembly_bom".to_owned(),
                    capability_id: "cad.assembly_bom".to_owned(),
                    args: vec!["bracket_assy".to_owned(), "45".to_owned()],
                    depends_on: vec!["plate_cam".to_owned()],
                    input_bindings: BTreeMap::from([(
                        "part_mesh".to_owned(),
                        "cad://sketch_cam/bracket/step".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([
                        (
                            "assembly_bom".to_owned(),
                            "cad://assembly_bom/bracket_assy/bom.csv".to_owned(),
                        ),
                        (
                            "assembly_model".to_owned(),
                            "cad://assembly_bom/bracket_assy/drawing.dxf".to_owned(),
                        ),
                    ]),
                },
                RecipeStep {
                    id: "fem_study".to_owned(),
                    capability_id: "cad.fem_study".to_owned(),
                    args: vec!["bracket_fem".to_owned(), "250".to_owned()],
                    depends_on: vec!["assembly_bom".to_owned()],
                    input_bindings: BTreeMap::from([(
                        "assembly_model".to_owned(),
                        "cad://assembly_bom/bracket_assy/drawing.dxf".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "fem_report".to_owned(),
                        "cad://fem_bridge/bracket_fem/bracket_fem.structural_report.json"
                            .to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "fem_sweep".to_owned(),
                    capability_id: "sim.matrix_sweep".to_owned(),
                    args: vec!["bracket_sweep".to_owned(), "4".to_owned()],
                    depends_on: vec!["fem_study".to_owned()],
                    input_bindings: BTreeMap::from([(
                        "fem_report".to_owned(),
                        "cad://fem_bridge/bracket_fem/bracket_fem.structural_report.json"
                            .to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "sweep_report".to_owned(),
                        "sim://matrix_sweep/bracket_sweep/report.json".to_owned(),
                    )]),
                },
            ],
        },
        WorkflowRecipe {
            id: "pcb_thermal_verification".to_owned(),
            name: "EDA/CAD Coupled Thermal Verification".to_owned(),
            description: Some(
                "Combines CAD enclosure assembly with PCB thermal layout and runs a CFD/thermal field study.".to_owned(),
            ),
            external_inputs: vec![
                "forge://inputs/enclosure_plate.json".to_owned(),
                "forge://inputs/controller_pcb.json".to_owned(),
            ],
            tags: vec!["eda".to_owned(), "cad".to_owned(), "thermal".to_owned()],
            steps: vec![
                RecipeStep {
                    id: "enclosure_plate".to_owned(),
                    capability_id: "cad.sketch_cam".to_owned(),
                    args: vec!["enc_plate".to_owned(), "100".to_owned(), "60".to_owned(), "8".to_owned()],
                    depends_on: Vec::new(),
                    input_bindings: BTreeMap::from([(
                        "sketch_spec".to_owned(),
                        "forge://inputs/enclosure_plate.json".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "part_mesh".to_owned(),
                        "cad://sketch_cam/enc_plate/step".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "enclosure_assy".to_owned(),
                    capability_id: "cad.assembly_bom".to_owned(),
                    args: vec!["enc_assy".to_owned(), "24".to_owned()],
                    depends_on: vec!["enclosure_plate".to_owned()],
                    input_bindings: BTreeMap::from([(
                        "part_mesh".to_owned(),
                        "cad://sketch_cam/enc_plate/step".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "assembly_model".to_owned(),
                        "cad://assembly_bom/enc_assy/drawing.dxf".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "pcb_thermal".to_owned(),
                    capability_id: "eda.thermal".to_owned(),
                    args: vec!["ctrl_board".to_owned(), "3.5".to_owned()],
                    depends_on: vec!["enclosure_assy".to_owned()],
                    input_bindings: BTreeMap::from([
                        ("pcb_spec".to_owned(), "forge://inputs/controller_pcb.json".to_owned()),
                        (
                            "assembly_model".to_owned(),
                            "cad://assembly_bom/enc_assy/drawing.dxf".to_owned(),
                        ),
                    ]),
                    output_bindings: BTreeMap::from([(
                        "thermal_layout".to_owned(),
                        "eda://thermal_bridge/ctrl_board/manifest.json".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "field_study".to_owned(),
                    capability_id: "sim.field_study".to_owned(),
                    args: vec!["ctrl_thermal".to_owned(), "thermal".to_owned()],
                    depends_on: vec!["pcb_thermal".to_owned()],
                    input_bindings: BTreeMap::from([(
                        "thermal_layout".to_owned(),
                        "eda://thermal_bridge/ctrl_board/manifest.json".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "field_report".to_owned(),
                        "sim://field_study/ctrl_thermal/report.json".to_owned(),
                    )]),
                },
            ],
        },
        WorkflowRecipe {
            id: "terrain_to_delivery".to_owned(),
            name: "Terrain, PBR Lookdev, and Media/Audio Delivery".to_owned(),
            description: Some(
                "Synthesizes terrain, builds LODs and PBR maps, renders lookdev/color sheets, masters audio, and packages NLE delivery.".to_owned(),
            ),
            external_inputs: vec![
                "forge://inputs/dem_tile.bin".to_owned(),
                "forge://inputs/audio_stems.wav".to_owned(),
            ],
            tags: vec!["geo".to_owned(), "lookdev".to_owned(), "media".to_owned(), "audio".to_owned()],
            steps: vec![
                RecipeStep {
                    id: "terrain".to_owned(),
                    capability_id: "geo.terrain".to_owned(),
                    args: vec!["valley".to_owned(), "64".to_owned()],
                    depends_on: Vec::new(),
                    input_bindings: BTreeMap::from([(
                        "dem_input".to_owned(),
                        "forge://inputs/dem_tile.bin".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "source_mesh".to_owned(),
                        "geo://terrain/valley/terrain.obj".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "lods".to_owned(),
                    capability_id: "dcc.lod_chain".to_owned(),
                    args: vec!["valley_lod".to_owned(), "3".to_owned()],
                    depends_on: vec!["terrain".to_owned()],
                    input_bindings: BTreeMap::from([(
                        "source_mesh".to_owned(),
                        "geo://terrain/valley/terrain.obj".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "mesh_lods".to_owned(),
                        "dcc://lod_bridge/valley_lod/lod_manifest.json".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "pbr_bake".to_owned(),
                    capability_id: "image.pbr_bake".to_owned(),
                    args: vec!["valley_pbr".to_owned(), "512".to_owned()],
                    depends_on: vec!["lods".to_owned()],
                    input_bindings: BTreeMap::from([(
                        "mesh_lods".to_owned(),
                        "dcc://lod_bridge/valley_lod/lod_manifest.json".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "material_set".to_owned(),
                        "texture://lookdev_pbr/valley_pbr/material_set.json".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "turntable".to_owned(),
                    capability_id: "dcc.lookdev_turntable".to_owned(),
                    args: vec!["valley_tt".to_owned(), "8".to_owned()],
                    depends_on: vec!["lods".to_owned(), "pbr_bake".to_owned()],
                    input_bindings: BTreeMap::from([
                        (
                            "mesh_lods".to_owned(),
                            "dcc://lod_bridge/valley_lod/lod_manifest.json".to_owned(),
                        ),
                        (
                            "material_set".to_owned(),
                            "texture://lookdev_pbr/valley_pbr/material_set.json".to_owned(),
                        ),
                    ]),
                    output_bindings: BTreeMap::from([(
                        "turntable_sheet".to_owned(),
                        "render://lookdev/valley_tt/contact_sheet.png".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "color_sheet".to_owned(),
                    capability_id: "image.color_sheet".to_owned(),
                    args: vec!["valley_color".to_owned(), "0.5".to_owned()],
                    depends_on: vec!["turntable".to_owned()],
                    input_bindings: BTreeMap::from([(
                        "turntable_sheet".to_owned(),
                        "render://lookdev/valley_tt/contact_sheet.png".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "color_sheet".to_owned(),
                        "color_sheet://proof/valley_color/proof_sheet.png".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "mograph".to_owned(),
                    capability_id: "media.mograph".to_owned(),
                    args: vec!["valley_intro".to_owned(), "Forge".to_owned()],
                    depends_on: vec!["color_sheet".to_owned()],
                    input_bindings: BTreeMap::from([(
                        "color_sheet".to_owned(),
                        "color_sheet://proof/valley_color/proof_sheet.png".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "video_sequence".to_owned(),
                        "media://mograph/valley_intro/manifest.json".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "audio_cues".to_owned(),
                    capability_id: "audio.game_cues".to_owned(),
                    args: vec!["valley_cues".to_owned(), "-14".to_owned()],
                    depends_on: Vec::new(),
                    input_bindings: BTreeMap::from([(
                        "audio_source".to_owned(),
                        "forge://inputs/audio_stems.wav".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "audio_bank".to_owned(),
                        "audio://game_bridge/valley_cues/cue_sheet.json".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "audio_master".to_owned(),
                    capability_id: "audio.spectral".to_owned(),
                    args: vec!["valley_master".to_owned(), "0.0".to_owned()],
                    depends_on: vec!["audio_cues".to_owned()],
                    input_bindings: BTreeMap::from([(
                        "audio_bank".to_owned(),
                        "audio://game_bridge/valley_cues/cue_sheet.json".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "audio_master".to_owned(),
                        "audio://spectral_bridge/valley_master/mastered.wav".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "delivery".to_owned(),
                    capability_id: "media.nle_delivery".to_owned(),
                    args: vec!["valley_pkg".to_owned(), "-14".to_owned()],
                    depends_on: vec!["mograph".to_owned(), "audio_master".to_owned()],
                    input_bindings: BTreeMap::from([
                        (
                            "video_sequence".to_owned(),
                            "media://mograph/valley_intro/manifest.json".to_owned(),
                        ),
                        (
                            "audio_master".to_owned(),
                            "audio://spectral_bridge/valley_master/mastered.wav".to_owned(),
                        ),
                    ]),
                    output_bindings: BTreeMap::from([(
                        "delivery_package".to_owned(),
                        "media://nle_delivery/valley_pkg/valley_pkg_delivery.json".to_owned(),
                    )]),
                },
            ],
        },
        WorkflowRecipe {
            id: "game_asset_lineage".to_owned(),
            name: "Character Bundle to Game Package and Lineage".to_owned(),
            description: Some(
                "Builds a character bundle, generates LODs and PBR maps, packages the game bundle, and records asset lineage.".to_owned(),
            ),
            external_inputs: vec![
                "forge://inputs/hero.char".to_owned(),
                "forge://inputs/hero.mesh".to_owned(),
            ],
            tags: vec!["dcc".to_owned(), "game".to_owned(), "lineage".to_owned()],
            steps: vec![
                RecipeStep {
                    id: "char_bundle".to_owned(),
                    capability_id: "dcc.character_bundle".to_owned(),
                    args: vec!["hero".to_owned(), "24".to_owned()],
                    depends_on: Vec::new(),
                    input_bindings: BTreeMap::from([(
                        "character_source".to_owned(),
                        "forge://inputs/hero.char".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "character_bundle".to_owned(),
                        "dcc://character/hero/rig.json".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "hero_lods".to_owned(),
                    capability_id: "dcc.lod_chain".to_owned(),
                    args: vec!["hero_lod".to_owned(), "3".to_owned()],
                    depends_on: Vec::new(),
                    input_bindings: BTreeMap::from([(
                        "source_mesh".to_owned(),
                        "forge://inputs/hero.mesh".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "mesh_lods".to_owned(),
                        "dcc://lod_bridge/hero_lod/lod_manifest.json".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "hero_pbr".to_owned(),
                    capability_id: "image.pbr_bake".to_owned(),
                    args: vec!["hero_pbr".to_owned(), "1024".to_owned()],
                    depends_on: vec!["hero_lods".to_owned()],
                    input_bindings: BTreeMap::from([(
                        "mesh_lods".to_owned(),
                        "dcc://lod_bridge/hero_lod/lod_manifest.json".to_owned(),
                    )]),
                    output_bindings: BTreeMap::from([(
                        "material_set".to_owned(),
                        "texture://lookdev_pbr/hero_pbr/material_set.json".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "game_bundle".to_owned(),
                    capability_id: "dcc.game_bundle".to_owned(),
                    args: vec!["hero_game".to_owned(), "60".to_owned()],
                    depends_on: vec!["char_bundle".to_owned(), "hero_pbr".to_owned()],
                    input_bindings: BTreeMap::from([
                        (
                            "character_bundle".to_owned(),
                            "dcc://character/hero/rig.json".to_owned(),
                        ),
                        (
                            "material_set".to_owned(),
                            "texture://lookdev_pbr/hero_pbr/material_set.json".to_owned(),
                        ),
                    ]),
                    output_bindings: BTreeMap::from([(
                        "game_bundle".to_owned(),
                        "game://bundles/hero_game/bundle_manifest.json".to_owned(),
                    )]),
                },
                RecipeStep {
                    id: "lineage".to_owned(),
                    capability_id: "dev.asset_lineage".to_owned(),
                    args: vec!["hero_lineage".to_owned()],
                    depends_on: vec!["game_bundle".to_owned()],
                    input_bindings: BTreeMap::from([(
                        "game_bundle".to_owned(),
                        "game://bundles/hero_game/bundle_manifest.json".to_owned(),
                    )]),
                    // `dev_asset_lineage` writes `.lineage.json`/`.lineage.dot` to disk and
                    // publishes no AssetDb URI, so compiled `produces` must stay empty.
                    output_bindings: BTreeMap::new(),
                },
            ],
        },
    ];

    for recipe in recipes {
        catalog
            .add_recipe(recipe)
            .expect("built-in studio recipe must be valid and unique");
    }

    catalog.canonicalized()
}

fn validate_single_recipe(
    recipe: &WorkflowRecipe,
    cap_map: &BTreeMap<&str, &BridgeCapability>,
    issues: &mut Vec<ValidationIssue>,
    execution_orders: &mut BTreeMap<String, Vec<String>>,
    execution_waves: &mut BTreeMap<String, Vec<Vec<String>>>,
) {
    let rid = Some(recipe.id.as_str());

    if let Err(err) = validate_recipe_metadata(recipe, &format!("recipe '{}'", recipe.id)) {
        issues.push(ValidationIssue::error(
            ValidationIssueKind::InvalidRecipeMetadata,
            rid,
            None,
            Some(&recipe.id),
            err.to_string(),
        ));
    }

    if recipe.steps.is_empty() {
        issues.push(ValidationIssue::error(
            ValidationIssueKind::EmptyRecipe,
            rid,
            None,
            None,
            format!("recipe '{}' contains no steps", recipe.id),
        ));
        return;
    }

    if recipe.steps.len() > MAX_RECIPE_STEPS {
        issues.push(ValidationIssue::error(
            ValidationIssueKind::TooManySteps,
            rid,
            None,
            None,
            format!(
                "recipe '{}' has {} steps; limit is {MAX_RECIPE_STEPS}",
                recipe.id,
                recipe.steps.len()
            ),
        ));
    }

    let mut external_inputs: BTreeSet<&str> = BTreeSet::new();
    for uri in &recipe.external_inputs {
        if let Err(reason) = check_binding_uri(uri) {
            issues.push(ValidationIssue::error(
                ValidationIssueKind::InvalidBindingUri,
                rid,
                None,
                Some(uri),
                format!("invalid external input URI '{uri}': {reason}"),
            ));
        } else {
            external_inputs.insert(uri.as_str());
        }
    }

    // Pass 1: step ID uniqueness and syntax.
    let mut step_map: BTreeMap<&str, &RecipeStep> = BTreeMap::new();
    for step in &recipe.steps {
        if let Err(reason) = check_identifier(&step.id) {
            issues.push(ValidationIssue::error(
                ValidationIssueKind::InvalidStepId,
                rid,
                Some(&step.id),
                Some(&step.id),
                format!("invalid step id '{}': {reason}", step.id),
            ));
        }
        if step_map.insert(step.id.as_str(), step).is_some() {
            issues.push(ValidationIssue::error(
                ValidationIssueKind::DuplicateStepId,
                rid,
                Some(&step.id),
                Some(&step.id),
                format!("duplicate step id '{}'", step.id),
            ));
        }
    }

    // Pass 2: capability existence, args, explicit dependencies, output URI uniqueness.
    let mut producers: BTreeMap<&str, &str> = BTreeMap::new();
    let mut adjacency: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();

    for step in &recipe.steps {
        let sid = Some(step.id.as_str());
        let cap = cap_map.get(step.capability_id.as_str()).copied();
        if let Some(c) = cap {
            if !c.deterministic {
                issues.push(ValidationIssue::warning(
                    ValidationIssueKind::NonDeterministicCapability,
                    rid,
                    sid,
                    Some(&c.id),
                    format!("step '{}' uses non-deterministic capability '{}'", step.id, c.id),
                ));
            }
        } else {
            issues.push(ValidationIssue::error(
                ValidationIssueKind::UnknownCapability,
                rid,
                sid,
                Some(&step.capability_id),
                format!(
                    "step '{}' references unknown capability '{}'",
                    step.id, step.capability_id
                ),
            ));
        }

        for (idx, arg) in step.args.iter().enumerate() {
            if let Err(reason) = check_arg(arg) {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::InvalidArgument,
                    rid,
                    sid,
                    Some(arg),
                    format!("step '{}' args[{idx}] rejected: {reason}", step.id),
                ));
            }
        }

        let mut seen_deps: BTreeSet<&str> = BTreeSet::new();
        let entry = adjacency.entry(step.id.as_str()).or_default();
        for dep in &step.depends_on {
            if dep == &step.id {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::SelfDependency,
                    rid,
                    sid,
                    Some(dep),
                    format!("step '{}' cannot depend on itself", step.id),
                ));
                continue;
            }
            if !seen_deps.insert(dep.as_str()) {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::DuplicateDependency,
                    rid,
                    sid,
                    Some(dep),
                    format!("step '{}' lists duplicate dependency '{dep}'", step.id),
                ));
                continue;
            }
            if !step_map.contains_key(dep.as_str()) {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::MissingDependency,
                    rid,
                    sid,
                    Some(dep),
                    format!("step '{}' depends on missing step '{dep}'", step.id),
                ));
                continue;
            }
            entry.insert(dep.as_str());
        }

        for (slot, uri) in &step.output_bindings {
            if let Some(c) = cap
                && !c.outputs.iter().any(|declared| declared == slot)
            {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::UnknownOutputSlot,
                    rid,
                    sid,
                    Some(slot),
                    format!(
                        "step '{}' binds unknown output slot '{slot}' on capability '{}'",
                        step.id, c.id
                    ),
                ));
            }
            if let Err(reason) = check_binding_uri(uri) {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::InvalidBindingUri,
                    rid,
                    sid,
                    Some(uri),
                    format!("step '{}' output '{slot}' URI invalid: {reason}", step.id),
                ));
                continue;
            }
            if external_inputs.contains(uri.as_str()) {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::ExternalOutputConflict,
                    rid,
                    sid,
                    Some(uri),
                    format!(
                        "output URI '{uri}' produced by step '{}' is also declared as an external input",
                        step.id
                    ),
                ));
            }
            if let Some(first_step) = producers.insert(uri.as_str(), step.id.as_str()) {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::DuplicateOutputUri,
                    rid,
                    sid,
                    Some(uri),
                    format!(
                        "output URI '{uri}' is produced by both '{first_step}' and '{}'",
                        step.id
                    ),
                ));
            }
        }
    }

    // Pass 3: input slot validity, URI satisfaction, and causal dependency ordering.
    let mut consumed_externals: BTreeSet<&str> = BTreeSet::new();
    for step in &recipe.steps {
        let sid = Some(step.id.as_str());
        let cap = cap_map.get(step.capability_id.as_str()).copied();
        let ancestors = collect_ancestors(step.id.as_str(), &adjacency);

        if let Some(c) = cap {
            for declared in &c.inputs {
                if !step.input_bindings.contains_key(declared) {
                    issues.push(ValidationIssue::error(
                        ValidationIssueKind::MissingInputBinding,
                        rid,
                        sid,
                        Some(declared),
                        format!(
                            "step '{}' is missing binding for declared input slot '{declared}' on capability '{}'",
                            step.id, c.id
                        ),
                    ));
                }
            }
        }

        for (slot, uri) in &step.input_bindings {
            if let Some(c) = cap
                && !c.inputs.iter().any(|declared| declared == slot)
            {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::UnknownInputSlot,
                    rid,
                    sid,
                    Some(slot),
                    format!(
                        "step '{}' binds unknown input slot '{slot}' on capability '{}'",
                        step.id, c.id
                    ),
                ));
            }
            if let Err(reason) = check_binding_uri(uri) {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::InvalidBindingUri,
                    rid,
                    sid,
                    Some(uri),
                    format!("step '{}' input '{slot}' URI invalid: {reason}", step.id),
                ));
                continue;
            }
            if external_inputs.contains(uri.as_str()) {
                consumed_externals.insert(uri.as_str());
                // Only treat as purely external when no step claims to produce the same URI,
                // so producer/dependency checks still catch self-input and missing-dependency bypasses.
                if !producers.contains_key(uri.as_str()) {
                    continue;
                }
            }
            let Some(producer_id) = producers.get(uri.as_str()).copied() else {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::UnsatisfiedInput,
                    rid,
                    sid,
                    Some(uri),
                    format!(
                        "step '{}' input '{slot}' URI '{uri}' is neither an external input nor produced by any step",
                        step.id
                    ),
                ));
                continue;
            };
            if producer_id == step.id {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::SelfInputDependency,
                    rid,
                    sid,
                    Some(uri),
                    format!(
                        "step '{}' input '{slot}' consumes its own output URI '{uri}'",
                        step.id
                    ),
                ));
            } else if !ancestors.contains(producer_id) {
                issues.push(ValidationIssue::error(
                    ValidationIssueKind::MissingInputDependency,
                    rid,
                    sid,
                    Some(uri),
                    format!(
                        "step '{}' input '{slot}' consumes '{uri}' from '{producer_id}', which is not in its dependency ancestry",
                        step.id
                    ),
                ));
            }
        }
    }

    for ext in &external_inputs {
        if !consumed_externals.contains(ext) {
            issues.push(ValidationIssue::warning(
                ValidationIssueKind::UnusedExternalInput,
                rid,
                None,
                Some(ext),
                format!(
                    "external input '{ext}' declared in recipe '{}' is never bound by any step",
                    recipe.id
                ),
            ));
        }
    }

    // Pass 4: deterministic topological sort and wave computation (cycle detection).
    let unique_steps: Vec<&RecipeStep> = step_map.values().copied().collect();
    match compute_order_and_waves(&unique_steps, &adjacency) {
        Ok((order, waves)) => {
            execution_orders.insert(recipe.id.clone(), order);
            execution_waves.insert(recipe.id.clone(), waves);
        }
        Err(cycle_nodes) => {
            issues.push(ValidationIssue::error(
                ValidationIssueKind::DependencyCycle,
                rid,
                None,
                None,
                format!(
                    "recipe '{}' contains a dependency cycle involving: {}",
                    recipe.id,
                    cycle_nodes.join(", ")
                ),
            ));
        }
    }
}

fn collect_ancestors<'a>(
    step_id: &'a str,
    adjacency: &BTreeMap<&'a str, BTreeSet<&'a str>>,
) -> BTreeSet<&'a str> {
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    if let Some(direct) = adjacency.get(step_id) {
        for dep in direct {
            if visited.insert(*dep) {
                queue.push_back(*dep);
            }
        }
    }
    while let Some(cur) = queue.pop_front() {
        if let Some(parents) = adjacency.get(cur) {
            for p in parents {
                if visited.insert(*p) {
                    queue.push_back(*p);
                }
            }
        }
    }
    visited
}

type TopologicalPlan = (Vec<String>, Vec<Vec<String>>);

fn compute_order_and_waves(
    steps: &[&RecipeStep],
    adjacency: &BTreeMap<&str, BTreeSet<&str>>,
) -> Result<TopologicalPlan, Vec<String>> {
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();

    for step in steps {
        let deps = adjacency.get(step.id.as_str());
        let deg = deps.map_or(0, BTreeSet::len);
        indegree.insert(step.id.as_str(), deg);
        if let Some(set) = deps {
            for dep in set {
                dependents.entry(*dep).or_default().insert(step.id.as_str());
            }
        }
    }

    // Kahn's topological order (lexicographic tie-breaking).
    let mut ready_order: BTreeSet<&str> = indegree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut order_indegree = indegree.clone();
    let mut order = Vec::with_capacity(steps.len());

    while let Some(id) = ready_order.pop_first() {
        order.push(id.to_owned());
        if let Some(children) = dependents.get(id) {
            for child in children {
                if let Some(d) = order_indegree.get_mut(child) {
                    *d = d.saturating_sub(1);
                    if *d == 0 {
                        ready_order.insert(*child);
                    }
                }
            }
        }
    }

    if order.len() != steps.len() {
        let stuck: Vec<String> = order_indegree
            .into_iter()
            .filter(|(_, d)| *d > 0)
            .map(|(id, _)| id.to_owned())
            .collect();
        return Err(stuck);
    }

    // Parallel wave peeling.
    let mut current: BTreeSet<&str> = indegree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut wave_indegree = indegree;
    let mut waves = Vec::new();

    while !current.is_empty() {
        let mut next = BTreeSet::new();
        let mut wave = Vec::with_capacity(current.len());
        for id in &current {
            wave.push((*id).to_owned());
            if let Some(children) = dependents.get(id) {
                for child in children {
                    if let Some(d) = wave_indegree.get_mut(child) {
                        *d = d.saturating_sub(1);
                        if *d == 0 {
                            next.insert(*child);
                        }
                    }
                }
            }
        }
        waves.push(wave);
        current = next;
    }

    Ok((order, waves))
}

fn validate_capability_fields(cap: &BridgeCapability, context: &str) -> Result<(), CatalogError> {
    if let Err(reason) = check_identifier(&cap.id) {
        return Err(CatalogError::InvalidIdentifier {
            context: format!("{context}.id"),
            value: cap.id.clone(),
            reason,
        });
    }
    if !is_valid_studio_verb(cap.domain.to_studio_kind(), &cap.verb) {
        return Err(CatalogError::InvalidVerb {
            capability_id: cap.id.clone(),
            domain: cap.domain,
            verb: cap.verb.clone(),
            reason: "verb rejected by strict studio verb policy",
        });
    }
    validate_text(&cap.summary, &format!("{context}.summary"))?;
    if let Err(reason) = check_identifier(&cap.wave) {
        return Err(CatalogError::InvalidIdentifier {
            context: format!("{context}.wave"),
            value: cap.wave.clone(),
            reason,
        });
    }
    if cap.inputs.len() > MAX_IO_SLOTS {
        return Err(CatalogError::LimitExceeded {
            kind: "capability inputs",
            count: cap.inputs.len(),
            limit: MAX_IO_SLOTS,
        });
    }
    if cap.outputs.len() > MAX_IO_SLOTS {
        return Err(CatalogError::LimitExceeded {
            kind: "capability outputs",
            count: cap.outputs.len(),
            limit: MAX_IO_SLOTS,
        });
    }
    if cap.params.len() > MAX_PARAMS {
        return Err(CatalogError::LimitExceeded {
            kind: "capability params",
            count: cap.params.len(),
            limit: MAX_PARAMS,
        });
    }
    if cap.tags.len() > MAX_TAGS {
        return Err(CatalogError::LimitExceeded {
            kind: "capability tags",
            count: cap.tags.len(),
            limit: MAX_TAGS,
        });
    }
    for slot in &cap.inputs {
        if let Err(reason) = check_identifier(slot) {
            return Err(CatalogError::InvalidIdentifier {
                context: format!("{context}.inputs"),
                value: slot.clone(),
                reason,
            });
        }
    }
    for slot in &cap.outputs {
        if let Err(reason) = check_identifier(slot) {
            return Err(CatalogError::InvalidIdentifier {
                context: format!("{context}.outputs"),
                value: slot.clone(),
                reason,
            });
        }
    }
    for param in &cap.params {
        if let Err(reason) = check_identifier(param) {
            return Err(CatalogError::InvalidIdentifier {
                context: format!("{context}.params"),
                value: param.clone(),
                reason,
            });
        }
    }
    for tag in &cap.tags {
        if let Err(reason) = check_identifier(tag) {
            return Err(CatalogError::InvalidIdentifier {
                context: format!("{context}.tags"),
                value: tag.clone(),
                reason,
            });
        }
    }
    Ok(())
}

fn validate_recipe_metadata(recipe: &WorkflowRecipe, context: &str) -> Result<(), CatalogError> {
    if let Err(reason) = check_identifier(&recipe.id) {
        return Err(CatalogError::InvalidIdentifier {
            context: format!("{context}.id"),
            value: recipe.id.clone(),
            reason,
        });
    }
    validate_text(&recipe.name, &format!("{context}.name"))?;
    if let Some(desc) = &recipe.description {
        validate_text(desc, &format!("{context}.description"))?;
    }
    if recipe.steps.len() > MAX_RECIPE_STEPS {
        return Err(CatalogError::LimitExceeded {
            kind: "recipe steps",
            count: recipe.steps.len(),
            limit: MAX_RECIPE_STEPS,
        });
    }
    for tag in &recipe.tags {
        if let Err(reason) = check_identifier(tag) {
            return Err(CatalogError::InvalidIdentifier {
                context: format!("{context}.tags"),
                value: tag.clone(),
                reason,
            });
        }
    }
    Ok(())
}

fn check_identifier(value: &str) -> Result<(), &'static str> {
    if value.is_empty() {
        return Err("must not be empty");
    }
    if value.len() > MAX_ID_BYTES {
        return Err("exceeds maximum identifier length");
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err("must contain only ASCII alphanumeric characters, '_', '.', or '-'");
    }
    Ok(())
}

fn check_binding_uri(uri: &str) -> Result<(), &'static str> {
    if uri.is_empty() {
        return Err("must not be empty");
    }
    if uri.len() > MAX_TEXT_BYTES {
        return Err("exceeds maximum URI length");
    }
    if uri.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("must not contain whitespace or control characters");
    }
    if uri.contains("..") {
        return Err("must not contain '..' traversal segments");
    }
    Ok(())
}

fn check_arg(arg: &str) -> Result<(), &'static str> {
    if arg.is_empty() {
        return Err("must not be empty");
    }
    if arg.chars().any(char::is_control) {
        return Err("must not contain control characters");
    }
    if arg.chars().any(char::is_whitespace) {
        return Err("must not contain whitespace");
    }
    if arg.starts_with('#') {
        return Err("must not start with '#'");
    }
    let lower = arg.to_ascii_lowercase();
    if lower == WORKFLOW_RUN_VERB
        || lower.starts_with("workflow_run=")
        || lower.ends_with("=workflow_run")
    {
        return Err("must not reference recursive workflow_run");
    }
    Ok(())
}

fn validate_text(text: &str, context: &str) -> Result<(), CatalogError> {
    if text.trim().is_empty() {
        return Err(CatalogError::InvalidMetadata {
            context: context.to_owned(),
            reason: "must not be blank",
        });
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(CatalogError::InvalidMetadata {
            context: context.to_owned(),
            reason: "exceeds maximum text length",
        });
    }
    if text.chars().any(char::is_control) {
        return Err(CatalogError::InvalidMetadata {
            context: context.to_owned(),
            reason: "must not contain control characters",
        });
    }
    Ok(())
}

fn reject_unknown_fields(
    obj: &BTreeMap<String, JsonValue>,
    allowed: &[&str],
    context: &str,
) -> Result<(), CatalogError> {
    if let Some(field) = obj.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(CatalogError::UnknownField {
            context: context.to_owned(),
            field: field.clone(),
        });
    }
    Ok(())
}

fn req_str<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    field: &'static str,
    context: &str,
) -> Result<&'a str, CatalogError> {
    let val = obj.get(field).ok_or_else(|| CatalogError::MissingField {
        context: context.to_owned(),
        field,
    })?;
    val.as_str().ok_or_else(|| CatalogError::InvalidType {
        context: context.to_owned(),
        field,
        expected: "a string",
    })
}

fn opt_str<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    field: &'static str,
    context: &str,
) -> Result<Option<&'a str>, CatalogError> {
    match obj.get(field) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(val) => val
            .as_str()
            .map(Some)
            .ok_or_else(|| CatalogError::InvalidType {
                context: context.to_owned(),
                field,
                expected: "a string or null",
            }),
    }
}

fn req_bool(
    obj: &BTreeMap<String, JsonValue>,
    field: &'static str,
    context: &str,
) -> Result<bool, CatalogError> {
    let val = obj.get(field).ok_or_else(|| CatalogError::MissingField {
        context: context.to_owned(),
        field,
    })?;
    val.as_bool().ok_or_else(|| CatalogError::InvalidType {
        context: context.to_owned(),
        field,
        expected: "a boolean",
    })
}

fn opt_str_vec(
    obj: &BTreeMap<String, JsonValue>,
    field: &'static str,
    context: &str,
) -> Result<Vec<String>, CatalogError> {
    let Some(val) = obj.get(field) else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| CatalogError::InvalidType {
        context: context.to_owned(),
        field,
        expected: "an array of strings",
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| CatalogError::InvalidType {
            context: context.to_owned(),
            field,
            expected: "an array of strings",
        })?;
        out.push(s.to_owned());
    }
    Ok(out)
}

fn opt_str_map(
    obj: &BTreeMap<String, JsonValue>,
    field: &'static str,
    context: &str,
) -> Result<BTreeMap<String, String>, CatalogError> {
    let Some(val) = obj.get(field) else {
        return Ok(BTreeMap::new());
    };
    let map = val.as_object().ok_or_else(|| CatalogError::InvalidType {
        context: context.to_owned(),
        field,
        expected: "an object mapping strings to strings",
    })?;
    let mut out = BTreeMap::new();
    for (k, v) in map {
        let s = v.as_str().ok_or_else(|| CatalogError::InvalidType {
            context: context.to_owned(),
            field,
            expected: "an object mapping strings to strings",
        })?;
        out.insert(k.clone(), s.to_owned());
    }
    Ok(out)
}

fn sorted_unique(items: &[String]) -> Vec<String> {
    let set: BTreeSet<&str> = items.iter().map(String::as_str).collect();
    set.into_iter().map(str::to_owned).collect()
}

fn sorted_unique_lower(items: &[String]) -> Vec<String> {
    let set: BTreeSet<String> = items.iter().map(|s| s.to_ascii_lowercase()).collect();
    set.into_iter().collect()
}

fn str_array(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

fn str_map(items: &BTreeMap<String, String>) -> JsonValue {
    let map: BTreeMap<String, JsonValue> = items
        .iter()
        .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
        .collect();
    JsonValue::Object(map)
}

fn usize_to_json(value: usize) -> JsonValue {
    JsonValue::Int(i64::try_from(value).unwrap_or(i64::MAX))
}
