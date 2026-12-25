//! Agent-facing Studio tools (Wave 11): open and save a project, run one script verb
//! from the verb registry, and run a workflow manifest.
//!
//! [`crate::agent_stdio`] serves these tools and owns the policy gate. This module says
//! what a call needs and runs it once the gate has passed:
//!
//! 1. [`StudioCall::parse`] checks the arguments and looks the verb up with
//!    [`verb_registry::find`]. A verb the registry lacks is denied.
//! 2. The gate authorizes the verb with [`required_scope`], which maps the scope in the
//!    registry to a grant. There is no other scope table.
//! 3. [`StudioTools::plan`] resolves every path argument under `--out` and reads the
//!    workflow manifest. It writes nothing. The gate then authorizes each planned step.
//! 4. [`StudioTools::run`] runs the steps on one `DesktopStudioApp` kept for the session.
//!    The `help` verb is answered here, from the verbs the gate would let this session run.
//!
//! Path arguments are found from the placeholders in the registry's usage text, so a new
//! verb needs no entry here. Verbs that name no output file write beside the open project,
//! or into a scratch folder shared by all sessions when there is none; without a project
//! under `--out` they are refused.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use agent_api::mcp::json_obj;
use agent_api::workflow_manifest::WorkflowManifest;
use agent_api::{JsonValue, PermissionScope};

use crate::DesktopStudioApp;
use crate::studio_shell::ScriptOutput;
use crate::verb_registry::{self, ArgumentRole, PermissionScope as VerbScope, VerbArea, VerbSpec};

pub(crate) mod access;
mod workflow;

pub const TOOL_OPEN_PROJECT: &str = "studio.open_project";
pub const TOOL_SAVE_PROJECT: &str = "studio.save_project";
pub const TOOL_RUN_VERB: &str = "studio.run_verb";
pub const TOOL_RUN_WORKFLOW: &str = "studio.run_workflow";

/// Whether `name` is one of the tools in this module.
pub fn is_studio_tool(name: &str) -> bool {
    matches!(
        name,
        TOOL_OPEN_PROJECT | TOOL_SAVE_PROJECT | TOOL_RUN_VERB | TOOL_RUN_WORKFLOW
    )
}

/// `(name, description, inputSchema)` for `tools/list`.
pub fn tool_specs() -> Vec<(&'static str, &'static str, JsonValue)> {
    let text = |s: &str| JsonValue::String(s.into());
    let string = || json_obj(vec![("type", text("string"))]);
    let schema = |props: Vec<(&str, JsonValue)>, required: &[&str]| {
        json_obj(vec![
            ("type", text("object")),
            ("properties", json_obj(props)),
            (
                "required",
                JsonValue::Array(required.iter().map(|r| text(r)).collect()),
            ),
            ("additionalProperties", JsonValue::Bool(false)),
        ])
    };
    vec![
        (
            TOOL_OPEN_PROJECT,
            "Open a project file under --out. Scope: scene_mutate.",
            schema(vec![("path", string())], &["path"]),
        ),
        (
            TOOL_SAVE_PROJECT,
            "Save the project, or save it as a new path under --out. Scope: scene_mutate.",
            schema(vec![("path", string())], &[]),
        ),
        (
            TOOL_RUN_VERB,
            "Run one studio script verb; `help [area|verb]` lists them. Paths are relative to --out. Scope: the verb's.",
            schema(
                vec![
                    ("verb", string()),
                    (
                        "args",
                        json_obj(vec![("type", text("array")), ("items", string())]),
                    ),
                ],
                &["verb"],
            ),
        ),
        (
            TOOL_RUN_WORKFLOW,
            "Run a forge.workflow.v1 manifest under --out. Scope: scene_mutate plus every step's scope.",
            schema(vec![("manifest", string())], &["manifest"]),
        ),
    ]
}

/// The grant a registered verb needs.
///
/// `ViewState` changes the session, so a `read_only` grant does not cover it. `External`
/// reaches networks, devices and plugins, so it needs the strongest grant. `RunWorkflow`
/// is only the entry fee: the gate also authorizes each step by its own verb.
pub(crate) const fn required_scope(spec: &VerbSpec) -> PermissionScope {
    match spec.permission_scope {
        VerbScope::ReadOnly => PermissionScope::ReadOnly,
        VerbScope::ViewState
        | VerbScope::MutateDocument
        | VerbScope::WriteOutput
        | VerbScope::RunWorkflow => PermissionScope::SceneMutate,
        VerbScope::External => PermissionScope::Destructive,
    }
}

/// Every name `--deny` can use to block `spec`: the canonical verb, its aliases, and the
/// tool that does the same thing.
pub(crate) fn policy_names(spec: &VerbSpec) -> Vec<&'static str> {
    let mut names = vec![spec.name];
    names.extend(spec.aliases);
    match (spec.area, spec.permission_scope) {
        (_, VerbScope::RunWorkflow) => names.push(TOOL_RUN_WORKFLOW),
        (VerbArea::Project | VerbArea::Session, VerbScope::WriteOutput) => {
            names.push(TOOL_SAVE_PROJECT);
        }
        (VerbArea::Project | VerbArea::Session, _) if has_path_argument(spec) => {
            names.push(TOOL_OPEN_PROJECT);
        }
        _ => {}
    }
    names
}

/// The `help [area|verb]` reply, limited to the verbs `usable` accepts. It reads like
/// [`verb_registry::help`]; a hidden verb or area reads like one that does not exist.
fn help(
    topic: Option<&str>,
    usable: &dyn Fn(&VerbSpec) -> bool,
    studio: &StudioTools,
) -> Result<String, String> {
    let visible = |area| verb_registry::in_area(area).filter(|spec| usable(spec));
    let Some(topic) = topic else {
        let areas: Vec<_> = VerbArea::ALL
            .iter()
            .map(|&area| (area.name(), visible(area).count()))
            .filter(|&(_, count)| count > 0)
            .map(|(name, count)| format!("{name} ({count})"))
            .collect();
        return Ok(format!(
            "areas: {}; help <area> lists its verbs and help <verb> describes one",
            areas.join(", ")
        ));
    };
    if let Some(&area) = VerbArea::ALL.iter().find(|area| area.name() == topic) {
        let verbs: Vec<_> = visible(area).map(|spec| spec.name).collect();
        if !verbs.is_empty() {
            return Ok(format!("{topic} verbs: {}", verbs.join(", ")));
        }
    } else if let Some(spec) = verb_registry::find(topic).filter(|spec| usable(spec)) {
        let mut text = verb_registry::help(Some(topic))?;
        if spec.permission_scope == VerbScope::RunWorkflow {
            text.push_str(&format!("; run it with {TOOL_RUN_WORKFLOW}"));
        }
        studio.describe_verb(spec, &mut text);
        return Ok(text);
    }
    Err(format!(
        "this session has no area or verb named '{}'; help lists the areas",
        topic.escape_debug()
    ))
}

/// Why a call was refused or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StudioError {
    /// Bad arguments. Nothing ran.
    Invalid(String),
    /// Refused by policy. Nothing ran.
    Denied(String),
    /// The studio reported an error while running.
    Failed(String),
}

fn message(error: StudioError) -> String {
    match error {
        StudioError::Invalid(m) | StudioError::Denied(m) | StudioError::Failed(m) => m,
    }
}

fn invalid(message: impl Into<String>) -> StudioError {
    StudioError::Invalid(message.into())
}

fn denied(message: impl Into<String>) -> StudioError {
    StudioError::Denied(message.into())
}

/// The registered verb called `name`. Unknown verbs are denied.
fn registered(name: &str) -> Result<&'static VerbSpec, StudioError> {
    verb_registry::find(name)
        .ok_or_else(|| denied(format!("unknown verb '{}'", name.escape_debug())))
}

/// A checked request. Making one has no side effects.
#[derive(Debug)]
pub(crate) struct StudioCall {
    spec: &'static VerbSpec,
    args: Vec<String>,
}

impl StudioCall {
    pub(crate) fn parse(tool: &str, args: &JsonValue) -> Result<Self, StudioError> {
        let map = args
            .as_object()
            .ok_or_else(|| invalid("arguments must be an object"))?;
        let allowed: &[&str] = match tool {
            TOOL_RUN_VERB => &["verb", "args"],
            TOOL_RUN_WORKFLOW => &["manifest"],
            _ => &["path"],
        };
        if let Some(key) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
            return Err(invalid(format!("unknown argument '{key}'")));
        }
        let string = |key: &str| {
            map.get(key)
                .and_then(JsonValue::as_str)
                .ok_or_else(|| invalid(format!("missing string argument '{key}'")))
        };
        let (verb, args) = match tool {
            TOOL_OPEN_PROJECT => ("project_open", vec![string("path")?.to_owned()]),
            TOOL_SAVE_PROJECT if map.contains_key("path") => {
                ("project_save_as", vec![string("path")?.to_owned()])
            }
            TOOL_SAVE_PROJECT => ("project_save", Vec::new()),
            TOOL_RUN_WORKFLOW => ("workflow_run", vec![string("manifest")?.to_owned()]),
            TOOL_RUN_VERB => {
                let list = match map.get("args") {
                    None => Vec::new(),
                    Some(value) => value
                        .as_array()
                        .and_then(|list| {
                            list.iter()
                                .map(|arg| arg.as_str().map(str::to_owned))
                                .collect::<Option<Vec<_>>>()
                        })
                        .ok_or_else(|| invalid("args must be an array of strings"))?,
                };
                (string("verb")?, list)
            }
            other => return Err(invalid(format!("unknown tool '{other}'"))),
        };
        let spec = registered(verb)?;
        // These verbs run steps read from a file, where the gate would not see them.
        if tool == TOOL_RUN_VERB && spec.permission_scope == VerbScope::RunWorkflow {
            return Err(denied(format!(
                "'{}' runs other verbs; use {TOOL_RUN_WORKFLOW}",
                spec.name
            )));
        }
        Ok(Self { spec, args })
    }

    pub(crate) fn spec(&self) -> &'static VerbSpec {
        self.spec
    }
}

/// One verb with its arguments checked and its paths made absolute.
#[derive(Debug, Clone)]
struct Step {
    spec: &'static VerbSpec,
    args: Vec<String>,
    /// Files or folders the arguments name, already checked against `--out`.
    paths: Vec<PathBuf>,
}

/// What an authorized call will do.
#[derive(Debug)]
pub(crate) struct StudioPlan(Work);

#[derive(Debug)]
enum Work {
    Verb(Step),
    Workflow {
        manifest: WorkflowManifest,
        /// By step id.
        steps: BTreeMap<String, Step>,
    },
}

impl StudioPlan {
    /// The verbs this plan runs.
    pub(crate) fn specs(&self) -> Vec<&'static VerbSpec> {
        match &self.0 {
            Work::Verb(step) => vec![step.spec],
            Work::Workflow { steps, .. } => steps.values().map(|step| step.spec).collect(),
        }
    }

    /// Commands charged against the budget. Read-only verbs are free.
    pub(crate) fn cost(&self) -> usize {
        self.specs().into_iter().map(cost).sum()
    }
}

/// Commands one run of `spec` costs.
pub(crate) fn cost(spec: &VerbSpec) -> usize {
    usize::from(spec.permission_scope != VerbScope::ReadOnly)
}

/// Shared with the final access checks so a policy grant is not mistaken for
/// an assigned project folder or an authorized material library.
fn writes_beside_project(spec: &VerbSpec) -> bool {
    spec.permission_scope == VerbScope::WriteOutput
        && !spec.roles.contains(&ArgumentRole::Destination)
        && spec.area != VerbArea::MaterialGraph
}

fn uses_material_library(spec: &VerbSpec) -> bool {
    matches!(
        spec.name,
        "graph_list" | "graph_group_list" | "graph_linked_stale"
    )
}

/// One argument in a registry usage line, such as `<path>`, `[steps]` or `<title...>`.
#[derive(Debug, PartialEq, Eq)]
struct Placeholder {
    text: &'static str,
    role: ArgumentRole,
    /// Arguments it takes: `[x y]` takes two.
    width: usize,
    required: bool,
    repeats: bool,
}

/// Splits the arguments of a usage line. Alternatives such as `<a|b>` stay in one piece.
fn placeholders(spec: &VerbSpec) -> Result<Vec<Placeholder>, StudioError> {
    let unknown = || denied(format!("unclassified argument in {}", spec.name));
    let mut roles = spec.roles.iter().copied();
    let mut found = Vec::new();
    let mut rest = spec.usage;
    while let Some(start) = rest.find(['<', '[']) {
        let required = rest.as_bytes()[start] == b'<';
        let close = if required { '>' } else { ']' };
        let body = &rest[start + 1..];
        let end = body.find(close).ok_or_else(unknown)?;
        let inner = &body[..end];
        rest = &body[end + 1..];
        let text = inner.trim_end_matches("...");
        found.push(Placeholder {
            text,
            role: roles.next().ok_or_else(unknown)?,
            width: text.split_whitespace().count().max(1),
            required,
            repeats: text.len() != inner.len() || rest.starts_with("..."),
        });
    }
    if roles.next().is_some() {
        return Err(unknown());
    }
    Ok(found)
}

pub(crate) fn has_path_argument(spec: &VerbSpec) -> bool {
    spec.roles.iter().any(|role| role.is_path())
}

/// Pairs each argument with its placeholder. Optional placeholders are filled from the
/// left while there are arguments to spare.
fn bind<'a>(
    spec: &VerbSpec,
    slots: &'a [Placeholder],
    count: usize,
) -> Result<Vec<&'a Placeholder>, StudioError> {
    let usage = || invalid(format!("usage: {}", spec.usage));
    let needed: usize = slots.iter().filter(|s| s.required).map(|s| s.width).sum();
    let mut spare = count.checked_sub(needed).ok_or_else(usage)?;
    let mut bound = Vec::with_capacity(count);
    for slot in slots {
        let mut take = 0;
        if slot.required {
            take = slot.width;
        } else if spare >= slot.width {
            take = slot.width;
            spare -= slot.width;
        }
        if slot.repeats {
            take += std::mem::take(&mut spare);
        }
        bound.extend(std::iter::repeat_n(slot, take));
    }
    if bound.len() == count {
        Ok(bound)
    } else {
        Err(usage())
    }
}

/// The studio session behind the tools. The app starts on the first call that runs.
#[derive(Default)]
pub(crate) struct StudioTools {
    out: Option<PathBuf>,
    /// `--out` as typed, so paths spelled that way are still found below it.
    named_out: PathBuf,
    app: Option<Box<DesktopStudioApp>>,
    // A dirty check can resolve linked groups on disk. Discovery reuses the
    // last actual call's report instead of capturing the project again.
    last_unsaved: bool,
}

impl StudioTools {
    pub(crate) fn new(out: Option<&Path>) -> Self {
        Self {
            // Links above the granted folder are followed once, here.
            out: out.map(crate::session::storage::real_path),
            named_out: out.map(Path::to_path_buf).unwrap_or_default(),
            app: None,
            last_unsaved: false,
        }
    }

    /// Read cached session identity only. Discovery never starts a CPU preview,
    /// replays a deferred CAD document or probes a native bridge.
    fn document(&self) -> &'static str {
        match self.app.as_deref() {
            None => "not_initialized",
            Some(app) if app.project_path().is_some() => "open",
            Some(_) => "untitled",
        }
    }

    pub(crate) fn readiness(&self) -> JsonValue {
        json_obj(vec![
            ("session", JsonValue::String("studio".into())),
            ("backend", JsonValue::String("cpu_preview".into())),
            ("document", JsonValue::String(self.document().into())),
            ("unsaved_at_last_call", JsonValue::Bool(self.last_unsaved)),
        ])
    }

    fn describe_verb(&self, spec: &VerbSpec, text: &mut String) {
        text.push_str(&format!(
            ". Studio tool session (CPU preview), grant {}.",
            required_scope(spec).as_str()
        ));
        if spec.permission_scope == VerbScope::External {
            text.push_str(" Device, network and plugin availability is unchecked.");
        }
        if spec.name == "workflow_inspect" || writes_beside_project(spec) {
            if self.document() != "open" {
                text.push_str(" This needs a saved project.");
            } else {
                text.push_str(" Uses the open project's folder.");
            }
        }
        if self.out.is_none() && uses_material_library(spec) {
            text.push_str(" Library access requires --out.");
        }
        let app = self.app.as_deref();
        if matches!(spec.name, "cad_new" | "cad_part_export_step")
            && app.is_some_and(DesktopStudioApp::showing_study)
        {
            text.push_str(" Return from Study to the CAD preset first.");
        }
        match spec.name {
            "cad_new" => {
                if app.and_then(DesktopStudioApp::active_cad_part).is_some() {
                    text.push_str(" A CAD part is already open.");
                } else {
                    text.push_str(" OCCT availability unknown until used.");
                }
            }
            "cad_dimensions"
            | "cad_edit"
            | "cad_undo"
            | "cad_redo"
            | "cad_close"
            | "cad_part_export_step"
            | "cad_live_fem" => {
                let part = app.and_then(DesktopStudioApp::active_cad_part);
                text.push_str(match part {
                    None => " There is no open CAD part.",
                    Some(p) if p.is_live() => " Uses the open live CAD part.",
                    Some(_) => " The open CAD part is deferred.",
                });
                if !matches!(spec.name, "cad_dimensions" | "cad_close")
                    && !part.is_some_and(|p| p.is_live())
                {
                    text.push_str(" OCCT availability unknown until used.");
                }
            }
            "run_studio" | "eda_doc_new_reference" => {
                text.push_str(" Uses an example or preset in this session.");
            }
            "dev_diagnostics" => text.push_str(" Reads sources in the project folder."),
            "dev_intel_snapshot" => text.push_str(" Uses this session's profiling samples."),
            "dev_asset_lineage" | "dev_asset_bundle_export" | "dev_asset_bundle_import" => {
                text.push_str(" Uses the Studio project's asset database.");
            }
            _ if matches!(
                spec.area,
                VerbArea::Iw5Bridge
                    | VerbArea::Iw6Bridge
                    | VerbArea::Iw7Bridge
                    | VerbArea::Iw8Bridge
            ) =>
            {
                text.push_str(
                    " Generates an example from parameters and writes project artifacts.",
                );
            }
            _ if spec.area == VerbArea::Live => {
                text.push_str(" Uses this session's document inputs.")
            }
            _ if spec.area == VerbArea::Model => {
                text.push_str(" Uses the Studio modeling document.")
            }
            _ => {}
        }
    }

    /// Checks everything that can be checked before running. Writes nothing.
    pub(crate) fn plan(&self, call: StudioCall) -> Result<StudioPlan, StudioError> {
        let step = self.step(call.spec, call.args)?;
        if step.spec.permission_scope != VerbScope::RunWorkflow {
            return Ok(StudioPlan(Work::Verb(step)));
        }
        self.plan_workflow(&step)
    }

    /// Checks the arguments of one verb against its usage and confines its paths.
    fn step(&self, spec: &'static VerbSpec, mut args: Vec<String>) -> Result<Step, StudioError> {
        // A line break would start a second, unchecked script line.
        if args.iter().any(|arg| arg.contains(char::is_control)) {
            return Err(invalid("arguments may not contain control characters"));
        }
        let slots = placeholders(spec)?;
        let bound = bind(spec, &slots, args.len())?;
        // Without the argument these verbs use a file in the shared scratch folder.
        if let Some(slot) = slots.iter().find(|s| {
            matches!(
                s.role,
                ArgumentRole::Source | ArgumentRole::Destination | ArgumentRole::ReadWrite
            ) && !bound.contains(s)
        }) {
            return Err(invalid(format!(
                "{} needs an explicit {}",
                spec.name, slot.text
            )));
        }
        if spec.permission_scope != VerbScope::ReadOnly {
            self.sandbox()?;
        }
        let free_text = spec.usage.ends_with("...>");
        let mut paths = Vec::new();
        for (i, (arg, slot)) in args.iter_mut().zip(&bound).enumerate() {
            if slot.role.is_path() {
                let path = self
                    .sandbox()?
                    .resolve(arg, spec.name == "project_save_as")?;
                *arg = path
                    .to_str()
                    .ok_or_else(|| invalid("--out is not valid UTF-8"))?
                    .to_owned();
                paths.push(path);
            } else if spec.permission_scope == VerbScope::WriteOutput && escapes(arg) {
                return Err(denied(format!(
                    "argument '{}' may not leave the output folder",
                    arg.escape_debug()
                )));
            }
            // The handlers of free text verbs split the line on whitespace and keep quotes.
            let last = i + 1 >= slots.len();
            if free_text && (arg.trim().is_empty() || (!last && arg.contains(char::is_whitespace)))
            {
                return Err(invalid(format!("usage: {}", spec.usage)));
            }
        }
        Ok(Step { spec, args, paths })
    }

    /// Runs an authorized plan. Returns the commands to charge, also when it fails: a verb
    /// that failed may have done part of its work. `usable` filters help using
    /// the cost incurred so far within this call.
    pub(crate) fn run(
        &mut self,
        plan: &StudioPlan,
        usable: &dyn Fn(&VerbSpec, usize) -> bool,
    ) -> (usize, Result<JsonValue, StudioError>) {
        match &plan.0 {
            Work::Verb(step) => match self.prepare(step) {
                Ok(()) => {
                    let result = self.run_line(step, &|spec| usable(spec, 0));
                    if step.spec.name != "help" {
                        self.record_unsaved();
                    }
                    let result = result.map(|out| self.verb_report(step.spec, &out));
                    (cost(step.spec), result)
                }
                Err(e) => (0, Err(e)),
            },
            Work::Workflow { manifest, steps } => self.run_workflow(manifest, steps, usable),
        }
    }

    fn app(&mut self) -> &mut DesktopStudioApp {
        self.app
            .get_or_insert_with(|| Box::new(DesktopStudioApp::new_cpu_preview()))
    }

    fn run_line(
        &mut self,
        step: &Step,
        usable: &dyn Fn(&VerbSpec) -> bool,
    ) -> Result<ScriptOutput, StudioError> {
        // The script handler lists the whole registry, so it is not used here.
        if step.spec.name == "help" {
            let text = help(step.args.first().map(String::as_str), usable, self)
                .map_err(StudioError::Failed)?;
            return Ok(ScriptOutput {
                queries: vec![("help".into(), text)],
                executed_commands: 1,
            });
        }
        let mut args = step.args.clone();
        // This verb only takes a path relative to the project's folder.
        if step.spec.name == "workflow_inspect" {
            let folder = self
                .app()
                .project_path()
                .and_then(|p| p.parent().map(Path::to_path_buf));
            let relative = step.paths.first().and_then(|path| {
                let inside = path.strip_prefix(folder?).ok()?;
                Some(inside.to_str()?.replace('\\', "/"))
            });
            args = vec![relative.ok_or_else(|| {
                StudioError::Failed(
                    "workflow_inspect reads manifests in the open project's folder".into(),
                )
            })?];
        }
        let line = script_line(step.spec, &args);
        self.app().run_script_text(&line).map_err(|e| {
            // Every call is one line, so its number says nothing.
            StudioError::Failed(e.trim_start_matches("script line 1: ").to_owned())
        })
    }

    fn verb_report(&self, spec: &VerbSpec, out: &ScriptOutput) -> JsonValue {
        let replies = out
            .queries
            .iter()
            .map(|(_, reply)| JsonValue::String(reply.clone()))
            .collect();
        let mut report = vec![
            ("verb", JsonValue::String(spec.name.into())),
            ("replies", JsonValue::Array(replies)),
        ];
        report.extend(self.project_report());
        json_obj(report)
    }

    fn record_unsaved(&mut self) {
        self.last_unsaved = self
            .app
            .as_deref()
            .is_some_and(DesktopStudioApp::project_is_dirty);
    }

    fn project_report(&self) -> Vec<(&'static str, JsonValue)> {
        let project = self.app.as_deref().and_then(DesktopStudioApp::project_path);
        vec![
            (
                "project",
                project.map_or(JsonValue::Null, |path| {
                    JsonValue::String(path.display().to_string())
                }),
            ),
            ("unsaved", JsonValue::Bool(self.last_unsaved)),
        ]
    }
}

/// A name that could point outside the folder a verb joins it to.
fn escapes(arg: &str) -> bool {
    arg.starts_with(['/', '\\'])
        || arg.split(['/', '\\']).any(|part| part == "..")
        || Path::new(arg)
            .components()
            .any(|part| matches!(part, Component::Prefix(_) | Component::RootDir))
}

/// The script line for `spec`. Free text goes in as written, because its handlers keep
/// quotes; other arguments are quoted when the lexer would split or drop them.
fn script_line(spec: &VerbSpec, args: &[String]) -> String {
    let free_text = spec.usage.ends_with("...>");
    let mut line = spec.name.to_owned();
    for arg in args {
        line.push(' ');
        let plain = !arg.is_empty()
            && !arg.contains(char::is_whitespace)
            && !arg.starts_with(['"', '\'', '#']);
        if free_text || plain {
            line.push_str(arg);
        } else {
            quote_into(&mut line, arg);
        }
    }
    line
}

/// Appends `arg` in the quoting that [`crate::script_lexer`] reads back unchanged.
fn quote_into(line: &mut String, arg: &str) {
    if !arg.contains('\'') {
        line.push('\'');
        line.push_str(arg);
        line.push('\'');
        return;
    }
    line.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        if c == '"' {
            // Double the run before a quote, then escape the quote itself.
            line.extend(std::iter::repeat_n('\\', backslashes + 1));
        }
        backslashes = if c == '\\' { backslashes + 1 } else { 0 };
        line.push(c);
    }
    line.extend(std::iter::repeat_n('\\', backslashes));
    line.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script_lexer;

    fn spec(name: &str) -> &'static VerbSpec {
        verb_registry::find(name).unwrap()
    }

    #[test]
    fn every_registry_usage_parses_and_every_file_argument_is_seen_as_a_path() {
        let mut with_paths = Vec::new();
        for spec in verb_registry::VERBS {
            let slots = placeholders(spec).unwrap();
            assert_eq!(
                slots.is_empty(),
                spec.usage == spec.name,
                "{}: {slots:?}",
                spec.usage
            );
            let needed = slots.iter().filter(|s| s.required).map(|s| s.width).sum();
            assert!(bind(spec, &slots, needed).is_ok(), "{}", spec.usage);
            if has_path_argument(spec) {
                with_paths.push(spec.name);
            }
        }
        // Reviewed by hand against the registry. A new verb that takes a file must show up
        // here, or its argument would reach the handler unchecked.
        assert_eq!(
            with_paths,
            [
                "project_open",
                "project_save_as",
                "load_session",
                "save_session",
                "checkpoint_session",
                "package_game",
                "study_open",
                "study_save",
                "study_cam_export",
                "study_cam_verify",
                "study_link",
                "cad_part_export_step",
                "eda_save",
                "eda_open",
                "eda_export",
                "eda_verify",
                "eda_doc_save",
                "eda_doc_open",
                "eda_doc_export",
                "eda_doc_verify",
                "model_open",
                "model_save",
                "daw_import",
                "daw_export",
                "daw_save",
                "daw_load",
                "asset_gen_config",
                "asset_gen_profiles_load",
                "asset_gen_profiles_save",
                "asset_gen_import_saved",
                "graph_library_dir",
                "image_import",
                "media_bind",
                "media_deliver",
                "workflow_run",
                "workflow_run_cached",
                "workflow_diff",
                "workflow_inspect",
                "workflow_schedule",
                "workflow_report",
                "geo_live_terrain",
                "sim_live_msh",
                "viewport_mesh",
                "viewport_env",
            ]
        );
    }

    #[test]
    fn every_path_role_matches_the_handlers_and_malformed_specs_are_denied() {
        use ArgumentRole::{Destination, OptionalSource, ReadWrite, Source, Value};
        let outputs = [
            "project_save_as",
            "save_session",
            "checkpoint_session",
            "package_game",
            "study_save",
            "study_cam_export",
            "cad_part_export_step",
            "eda_save",
            "eda_export",
            "eda_doc_save",
            "eda_doc_export",
            "model_save",
            "daw_export",
            "daw_save",
            "asset_gen_profiles_save",
            "media_deliver",
        ];
        for entry in verb_registry::VERBS {
            let roles = entry.roles;
            assert_eq!(
                roles.contains(&Destination),
                outputs.contains(&entry.name),
                "{}",
                entry.name
            );
            match entry.name {
                "asset_gen_import_saved" => assert_eq!(roles, [Source, Source, Value, Value]),
                "graph_library_dir" => assert_eq!(roles, [ReadWrite]),
                "media_deliver" => assert_eq!(roles, [Destination, Value]),
                "media_bind" => assert_eq!(roles, [Value, Source]),
                "workflow_run_cached" => assert_eq!(roles, [Source, ReadWrite]),
                "workflow_diff" => assert_eq!(roles, [Value, Source, Source]),
                "workflow_report" => assert_eq!(roles, [Value, Source, OptionalSource]),
                "geo_live_terrain" => assert_eq!(roles, [Value, OptionalSource]),
                "sim_live_msh" => assert_eq!(roles, [Value, Source, Value, Value]),
                name if outputs.contains(&name) => assert_eq!(roles, [Destination], "{name}"),
                name if has_path_argument(entry) => assert_eq!(roles, [Source], "{name}"),
                name => assert!(roles.iter().all(|&r| r == Value), "{name}"),
            }
        }
        let mut bad = *spec("project_open");
        for roles in [&[][..], &[Source, Value]] {
            bad.roles = roles;
            assert!(matches!(placeholders(&bad), Err(StudioError::Denied(_))));
        }
        // File syntax comes only from the declared role, never the help spelling.
        let renamed = VerbSpec {
            usage: "project_open <document>",
            ..*spec("project_open")
        };
        assert_eq!(placeholders(&renamed).unwrap()[0].role, Source);
        let dotted = VerbSpec {
            usage: "help <v1.2>",
            ..*spec("help")
        };
        assert_eq!(placeholders(&dotted).unwrap()[0].role, Value);
    }

    #[test]
    fn query_aliases_and_both_sim_routes_keep_their_scope_and_file_bindings() {
        let tools = StudioTools::new(None);
        for subject in ["project", "project_docs", "artifacts", "daw", "viewport"] {
            let query = tools.step(spec("query"), vec![subject.into()]).unwrap();
            assert_eq!(required_scope(query.spec), PermissionScope::ReadOnly);
            assert!(query.paths.is_empty());
        }
        for &(name, alias) in crate::iw8_script::IW8_BRIDGE_VERBS {
            assert_eq!(spec(alias), spec(name));
            assert_eq!(policy_names(spec(alias)), [name, alias]);
            assert_eq!(required_scope(spec(alias)), PermissionScope::SceneMutate);
            assert!(!has_path_argument(spec(alias)));
        }
        let out = std::env::temp_dir().join(format!("studio-sim-roles-{}", std::process::id()));
        let tools = StudioTools::new(Some(&out));
        let case = tools
            .step(
                spec("sim_live_case"),
                vec!["study".into(), "check_mesh".into()],
            )
            .unwrap();
        assert!(case.paths.is_empty());
        let msh = |path: &str| {
            tools.step(
                spec("sim_live_msh"),
                ["study", path, "steel", "unit=mm", "fix=xmin", "xmax=1:2:3"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
            )
        };
        assert!(matches!(
            msh("../ungranted.msh"),
            Err(StudioError::Denied(_))
        ));
        let mesh = msh("my mesh.msh").unwrap();
        assert_eq!(mesh.paths, [out.join("my mesh.msh")]);
        assert_eq!(mesh.args[1], mesh.paths[0].to_str().unwrap());
        for step in [case, mesh] {
            assert_eq!(step.spec.area, VerbArea::Live);
            assert_eq!(step.spec.permission_scope, VerbScope::WriteOutput);
            assert_eq!(required_scope(step.spec), PermissionScope::SceneMutate);
        }
        assert!(!out.exists());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_file_grant_is_rechecked_before_constructing_the_application() {
        use std::fs;
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("studio-read-roles-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let out = root.join("out");
        let elsewhere = root.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let mut tools = StudioTools::new(Some(&out));
        let probe = tools
            .step(spec("eda_verify"), vec!["bundle".into()])
            .unwrap();
        let policy = tools.sandbox().unwrap();
        assert!(policy.check(Path::new("bundle")).is_err());
        assert!(policy.check(&out.join("bundle")).is_ok());
        symlink(&elsewhere, &out).unwrap();
        assert!(matches!(tools.prepare(&probe), Err(StudioError::Denied(_))));
        assert!(policy.check(&out.join("bundle")).is_err());
        assert!(tools.app.is_none());
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
        fs::remove_file(out).unwrap();
        fs::remove_dir(elsewhere).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn optional_arguments_bind_from_the_left_only_when_there_are_enough() {
        let texts = |name: &str, count: usize| -> Vec<&'static str> {
            let slots = placeholders(spec(name)).unwrap();
            bind(spec(name), &slots, count)
                .unwrap()
                .iter()
                .map(|slot| slot.text)
                .collect()
        };
        assert_eq!(texts("workflow_diff", 2), ["before.json", "after.json"]);
        assert_eq!(
            texts("workflow_diff", 3),
            ["name", "before.json", "after.json"]
        );
        assert_eq!(texts("media_mograph", 3), ["name", "title", "title"]);
        assert_eq!(texts("study_cam", 2), ["x_mm y_mm", "x_mm y_mm"]);
        let slots = placeholders(spec("study_cam")).unwrap();
        assert!(bind(spec("study_cam"), &slots, 1).is_err());
        assert!(bind(spec("project_save"), &[], 1).is_err());
    }

    #[test]
    fn script_lines_read_back_as_the_given_arguments() {
        for args in [
            &["plain"][..],
            &["two words", "#hash", ""],
            &["it's", "it's a \"test\"", r"it's C:\dir\", r#"' \" \\" "#],
        ] {
            let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
            let line = script_line(spec("daw_save"), &args);
            let tokens = script_lexer::tokenize(&line).unwrap();
            assert_eq!(tokens[1..], args[..], "{line}");
        }
    }

    #[test]
    fn deny_names_cover_the_verb_its_aliases_and_the_matching_tool() {
        assert_eq!(
            policy_names(spec("sim_fluid")),
            ["fluid_sim_bridge", "sim_fluid"]
        );
        assert!(policy_names(spec("project_save_as")).contains(&TOOL_SAVE_PROJECT));
        assert!(policy_names(spec("save_session")).contains(&TOOL_SAVE_PROJECT));
        assert!(policy_names(spec("load_session")).contains(&TOOL_OPEN_PROJECT));
        assert!(!policy_names(spec("project_new")).contains(&TOOL_OPEN_PROJECT));
    }
}
