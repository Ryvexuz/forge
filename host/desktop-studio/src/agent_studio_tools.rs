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
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use agent_api::mcp::json_obj;
use agent_api::workflow_manifest::WorkflowManifest;
use agent_api::workflow_runner::{FailurePolicy, StepExecutionOutput, StepStatus, WorkflowRunner};
use agent_api::{JsonValue, PermissionScope};

use crate::DesktopStudioApp;
use crate::bridge_support::is_windows_reserved_name;
use crate::path_requests::{PathRequestKind, normalize_request_path};
use crate::studio_shell::ScriptOutput;
use crate::verb_registry::{self, PermissionScope as VerbScope, VerbArea, VerbSpec};

pub const TOOL_OPEN_PROJECT: &str = "studio.open_project";
pub const TOOL_SAVE_PROJECT: &str = "studio.save_project";
pub const TOOL_RUN_VERB: &str = "studio.run_verb";
pub const TOOL_RUN_WORKFLOW: &str = "studio.run_workflow";

/// Material library used until a project under `--out` brings its own folder.
const LIBRARY_DIR: &str = "material_library";
const MAX_PATH_BYTES: usize = 1024;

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
fn help(topic: Option<&str>, usable: &dyn Fn(&VerbSpec) -> bool) -> Result<String, String> {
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

/// One argument in a registry usage line, such as `<path>`, `[steps]` or `<title...>`.
#[derive(Debug, PartialEq, Eq)]
struct Placeholder {
    text: &'static str,
    /// Arguments it takes: `[x y]` takes two.
    width: usize,
    required: bool,
    repeats: bool,
}

impl Placeholder {
    /// The argument names a file or folder: `<path>`, `<dir>` or a file name pattern such
    /// as `<manifest.json>`.
    fn is_path(&self) -> bool {
        matches!(self.text, "path" | "dir" | "root" | "result") || self.text.contains('.')
    }

    /// The argument names what the verb writes, for a verb that writes files.
    fn is_destination(&self) -> bool {
        matches!(self.text, "path" | "dir") || self.text.starts_with("out.")
    }
}

/// Splits the arguments of a usage line. Alternatives such as `<a|b>` stay in one piece.
fn placeholders(spec: &VerbSpec) -> Vec<Placeholder> {
    let mut found = Vec::new();
    let mut rest = spec.usage;
    while let Some(start) = rest.find(['<', '[']) {
        let required = rest.as_bytes()[start] == b'<';
        let close = if required { '>' } else { ']' };
        let body = &rest[start + 1..];
        let Some(end) = body.find(close) else { break };
        let inner = &body[..end];
        rest = &body[end + 1..];
        let text = inner.trim_end_matches("...");
        found.push(Placeholder {
            text,
            width: text.split_whitespace().count().max(1),
            required,
            repeats: text.len() != inner.len() || rest.starts_with("..."),
        });
    }
    found
}

pub(crate) fn has_path_argument(spec: &VerbSpec) -> bool {
    placeholders(spec).iter().any(Placeholder::is_path)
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

/// The folder every studio tool path must stay in.
#[derive(Debug, Clone)]
struct Sandbox(PathBuf);

impl Sandbox {
    /// `raw` as an absolute path below `--out`. Accepts a relative path, or an absolute one
    /// that already starts with `--out`.
    fn resolve(&self, raw: &str, project_save_as: bool) -> Result<PathBuf, StudioError> {
        let shown = raw.escape_debug();
        if raw.is_empty() || raw.len() > MAX_PATH_BYTES {
            return Err(invalid(format!("path must be 1-{MAX_PATH_BYTES} bytes")));
        }
        let normalized;
        let given = if project_save_as {
            // Preserve the agent's rejection of Windows aliases even when
            // appending an extension would hide a trailing dot or space.
            if raw.ends_with(['.', ' ']) {
                return Err(denied(format!("path '{shown}' has an unsafe name")));
            }
            // Plan, check links and dispatch the same name as save_project_as.
            // For example, "part v1.2" is saved as "part v1.2.bssession".
            normalized =
                normalize_request_path(PathRequestKind::ProjectSaveAs, raw).map_err(invalid)?;
            normalized.as_path()
        } else {
            Path::new(raw)
        };
        let relative = given.strip_prefix(&self.0).unwrap_or(given);
        let mut path = self.0.clone();
        for part in relative.components() {
            let name = match part {
                Component::CurDir => continue,
                Component::Normal(name) => name.to_str().unwrap_or_default(),
                _ => return Err(denied(format!("path '{shown}' is outside --out"))),
            };
            // Windows gives these names another meaning: separators, streams, devices, and
            // trailing dots or spaces that it drops.
            if name.contains(['\\', ':'])
                || name.contains(char::is_control)
                || name.ends_with(['.', ' '])
                || is_windows_reserved_name(name)
            {
                return Err(denied(format!("path '{shown}' has an unsafe name")));
            }
            path.push(name);
        }
        if path == self.0 {
            return Err(denied(format!("path '{shown}' names --out itself")));
        }
        self.refuse_links(&path)?;
        Ok(path)
    }

    /// Fails when `path` is not below `--out` or reaches it through a link.
    fn refuse_links(&self, path: &Path) -> Result<(), StudioError> {
        let relative = path
            .strip_prefix(&self.0)
            .map_err(|_| denied(format!("{} is outside --out", path.display())))?;
        let mut current = self.0.clone();
        for part in relative.components() {
            if !matches!(part, Component::Normal(_)) {
                return Err(denied(format!("{} is outside --out", path.display())));
            }
            current.push(part);
            match fs::symlink_metadata(&current) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(denied(format!("{} is a link", current.display())));
                }
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => break,
                Err(e) => return Err(denied(format!("{}: {e}", current.display()))),
            }
        }
        Ok(())
    }

    /// Like [`Self::refuse_links`], and also refuses links anywhere inside `folder`.
    fn refuse_links_within(&self, folder: &Path) -> Result<(), StudioError> {
        self.refuse_links(folder)?;
        let mut pending = vec![folder.to_path_buf()];
        while let Some(dir) = pending.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                    continue;
                }
                Err(e) => return Err(denied(format!("{}: {e}", dir.display()))),
            };
            for entry in entries {
                let entry = entry.map_err(|e| denied(format!("{}: {e}", dir.display())))?;
                let kind = entry
                    .file_type()
                    .map_err(|e| denied(format!("{}: {e}", entry.path().display())))?;
                if kind.is_symlink() {
                    return Err(denied(format!("{} is a link", entry.path().display())));
                }
                if kind.is_dir() {
                    pending.push(entry.path());
                }
            }
        }
        Ok(())
    }
}

/// The studio session behind the tools. The app starts on the first call that runs.
#[derive(Default)]
pub(crate) struct StudioTools {
    out: Option<PathBuf>,
    app: Option<Box<DesktopStudioApp>>,
}

impl StudioTools {
    pub(crate) fn new(out: Option<&Path>) -> Self {
        Self {
            out: out.map(Path::to_path_buf),
            app: None,
        }
    }

    fn sandbox(&self) -> Result<Sandbox, StudioError> {
        let out = self
            .out
            .as_ref()
            .ok_or_else(|| denied("no output directory granted (start with --out <dir>)"))?;
        std::path::absolute(out)
            .map(Sandbox)
            .map_err(|e| denied(format!("--out {}: {e}", out.display())))
    }

    /// Checks everything that can be checked before running. Writes nothing.
    pub(crate) fn plan(&self, call: StudioCall) -> Result<StudioPlan, StudioError> {
        let step = self.step(call.spec, call.args)?;
        if step.spec.permission_scope != VerbScope::RunWorkflow {
            return Ok(StudioPlan(Work::Verb(step)));
        }
        let [path] = &step.paths[..] else {
            return Err(invalid(format!("usage: {}", step.spec.usage)));
        };
        let manifest =
            WorkflowManifest::from_path(path).map_err(|e| invalid(format!("workflow: {e}")))?;
        let mut steps = BTreeMap::new();
        for item in &manifest.steps {
            let in_step = |e| match e {
                StudioError::Invalid(m) => invalid(format!("workflow step '{}': {m}", item.id)),
                StudioError::Denied(m) => denied(format!("workflow step '{}': {m}", item.id)),
                failed @ StudioError::Failed(_) => failed,
            };
            let spec = registered(&item.verb).map_err(in_step)?;
            if spec.area == VerbArea::Workflow {
                return Err(in_step(invalid(format!("may not nest {}", spec.name))));
            }
            let step = self.step(spec, item.args.clone()).map_err(in_step)?;
            steps.insert(item.id.clone(), step);
        }
        Ok(StudioPlan(Work::Workflow { manifest, steps }))
    }

    /// Checks the arguments of one verb against its usage and confines its paths.
    fn step(&self, spec: &'static VerbSpec, mut args: Vec<String>) -> Result<Step, StudioError> {
        // A line break would start a second, unchecked script line.
        if args.iter().any(|arg| arg.contains(char::is_control)) {
            return Err(invalid("arguments may not contain control characters"));
        }
        let slots = placeholders(spec);
        let bound = bind(spec, &slots, args.len())?;
        // Without the argument these verbs use a file in the shared scratch folder.
        if let Some(slot) = slots
            .iter()
            .find(|s| matches!(s.text, "path" | "dir") && !bound.iter().any(|b| b == s))
        {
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
            if slot.is_path() {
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
    /// that failed may have done part of its work. `usable` says which verbs `help` may show.
    pub(crate) fn run(
        &mut self,
        plan: &StudioPlan,
        usable: &dyn Fn(&VerbSpec) -> bool,
    ) -> (usize, Result<JsonValue, StudioError>) {
        match &plan.0 {
            Work::Verb(step) => match self.prepare(step) {
                Ok(()) => {
                    let result = self
                        .run_line(step, usable)
                        .map(|out| self.verb_report(step.spec, &out));
                    (cost(step.spec), result)
                }
                Err(e) => (0, Err(e)),
            },
            Work::Workflow { manifest, steps } => self.run_workflow(manifest, steps, usable),
        }
    }

    fn run_workflow(
        &mut self,
        manifest: &WorkflowManifest,
        steps: &BTreeMap<String, Step>,
        usable: &dyn Fn(&VerbSpec) -> bool,
    ) -> (usize, Result<JsonValue, StudioError>) {
        let mut charged = 0;
        let journal = WorkflowRunner::new()
            .with_failure_policy(FailurePolicy::StopOnFirstFailure)
            .execute_with(manifest, None, |item| {
                let step = steps.get(&item.id).ok_or("step was not planned")?;
                self.prepare(step).map_err(message)?;
                charged += cost(step.spec);
                let out = self.run_line(step, usable).map_err(message)?;
                let db = &self.app().workspace.context.doc.db;
                if let Some(uri) = item.produces.iter().find(|u| db.get_by_uri(u).is_none()) {
                    return Err(format!("did not produce '{uri}'"));
                }
                let replies: Vec<&str> = out.queries.iter().map(|(_, r)| r.as_str()).collect();
                Ok(StepExecutionOutput::new(replies.join(" ")))
            });
        let journal = match journal {
            Ok(journal) => journal,
            Err(e) => return (charged, Err(StudioError::Failed(format!("workflow: {e}")))),
        };
        let ran = journal.count(StepStatus::Succeeded);
        if let Some(failed) = journal
            .steps
            .iter()
            .find(|step| step.status == StepStatus::Failed)
        {
            let error = format!(
                "workflow '{}' stopped at step '{}' after {ran} of {} steps: {}",
                manifest.name,
                failed.id,
                journal.steps.len(),
                failed.summary
            );
            return (charged, Err(StudioError::Failed(error)));
        }
        let steps = journal
            .steps
            .iter()
            .map(|step| {
                json_obj(vec![
                    ("id", JsonValue::String(step.id.clone())),
                    ("verb", JsonValue::String(step.verb.clone())),
                    ("reply", JsonValue::String(step.summary.clone())),
                ])
            })
            .collect();
        let mut report = vec![
            ("name", JsonValue::String(manifest.name.clone())),
            (
                "manifest_sha256",
                JsonValue::String(journal.manifest_sha256.clone()),
            ),
            ("steps", JsonValue::Array(steps)),
        ];
        report.extend(self.project_report());
        (charged, Ok(json_obj(report)))
    }

    fn app(&mut self) -> &mut DesktopStudioApp {
        self.app
            .get_or_insert_with(|| Box::new(DesktopStudioApp::new_cpu_preview()))
    }

    /// Last checks on the current session, then the output folder. Runs right before each
    /// step, because an earlier step can change the project.
    fn prepare(&mut self, step: &Step) -> Result<(), StudioError> {
        if step.spec.permission_scope == VerbScope::ReadOnly {
            return Ok(());
        }
        let sandbox = self.sandbox()?;
        let writes = step.spec.permission_scope == VerbScope::WriteOutput;
        let named = placeholders(step.spec)
            .iter()
            .any(Placeholder::is_destination);
        let app = self.app();
        // Saved materials and imported assets go to the library folder, whatever the scope.
        if sandbox.refuse_links(&app.material_library_dir()).is_err() {
            app.set_material_library_dir(&sandbox.0.join(LIBRARY_DIR));
        }
        // Imported assets are staged in subfolders of the library.
        sandbox.refuse_links_within(&app.material_library_dir().join("asset_gen"))?;
        match app.project_path() {
            Some(project) => {
                sandbox.refuse_links(&project)?;
                if let (Some(folder), Some(stem)) = (project.parent(), project.file_stem()) {
                    let mut name = stem.to_owned();
                    name.push("_artifacts");
                    sandbox.refuse_links_within(&folder.join(name))?;
                }
            }
            None if writes && !named && step.spec.area != VerbArea::MaterialGraph => {
                return Err(StudioError::Failed(format!(
                    "{} writes beside the project; save the project first with {TOOL_SAVE_PROJECT}",
                    step.spec.name
                )));
            }
            None => {}
        }
        for path in &step.paths {
            sandbox.refuse_links(path)?;
        }
        if writes {
            fs::create_dir_all(&sandbox.0)
                .map_err(|e| StudioError::Failed(format!("{}: {e}", sandbox.0.display())))?;
        }
        Ok(())
    }

    fn run_line(
        &mut self,
        step: &Step,
        usable: &dyn Fn(&VerbSpec) -> bool,
    ) -> Result<ScriptOutput, StudioError> {
        // The script handler lists the whole registry, so it is not used here.
        if step.spec.name == "help" {
            let text =
                help(step.args.first().map(String::as_str), usable).map_err(StudioError::Failed)?;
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

    fn verb_report(&mut self, spec: &VerbSpec, out: &ScriptOutput) -> JsonValue {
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

    fn project_report(&mut self) -> Vec<(&'static str, JsonValue)> {
        let app = self.app();
        vec![
            (
                "project",
                app.project_path().map_or(JsonValue::Null, |path| {
                    JsonValue::String(path.display().to_string())
                }),
            ),
            ("unsaved", JsonValue::Bool(app.project_is_dirty())),
        ]
    }
}

fn message(error: StudioError) -> String {
    match error {
        StudioError::Invalid(m) | StudioError::Denied(m) | StudioError::Failed(m) => m,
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
            let slots = placeholders(spec);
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
    fn optional_arguments_bind_from_the_left_only_when_there_are_enough() {
        let texts = |name: &str, count: usize| -> Vec<&'static str> {
            let slots = placeholders(spec(name));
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
        let slots = placeholders(spec("study_cam"));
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
