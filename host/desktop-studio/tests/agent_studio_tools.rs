//! Agent project and script tools (W11-D): open and save a project, run registry verbs and
//! run a workflow through the stdio server. Refused calls must change nothing, and nothing
//! may be written outside `--out`.

#[path = "../src/verb_registry.rs"]
mod verb_registry;

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use agent_api::mcp::{INTERNAL_ERROR, INVALID_PARAMS, json_obj};
use agent_api::{JsonValue, PermissionScope, parse_json, to_json_canonical};
use agent_model::diff::estimate_tokens;
use desktop_studio::agent_stdio::{AgentGrant, AgentStdioServer, BUDGET_EXCEEDED, POLICY_DENIED};
use desktop_studio::agent_studio_tools::{
    TOOL_OPEN_PROJECT, TOOL_RUN_VERB, TOOL_RUN_WORKFLOW, TOOL_SAVE_PROJECT,
};
use verb_registry::{PermissionScope as VerbScope, VERBS};

/// Most tools `tools/list` may return, and most tokens the default list may cost.
const TOOLS_LIST_LIMIT: usize = 900;

/// A folder removed on drop. `out()` does not exist until a tool creates it.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("bs-studio-tools-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn out(&self) -> PathBuf {
        self.0.join("out")
    }

    /// Every file, folder and link below the scratch folder, with file contents.
    fn listing(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        let mut pending = vec![self.0.clone()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let kind = entry.file_type().unwrap();
                let bytes = if kind.is_file() {
                    fs::read(entry.path()).unwrap()
                } else {
                    Vec::new()
                };
                if kind.is_dir() {
                    pending.push(entry.path());
                }
                found.push((entry.path(), bytes));
            }
        }
        found.sort();
        found
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn s(text: &str) -> JsonValue {
    JsonValue::String(text.into())
}

fn verb_args(verb: &str, args: &[&str]) -> JsonValue {
    json_obj(vec![
        ("verb", s(verb)),
        (
            "args",
            JsonValue::Array(args.iter().map(|a| s(a)).collect()),
        ),
    ])
}

fn request(id: i64, method: &str, params: JsonValue) -> String {
    to_json_canonical(&json_obj(vec![
        ("jsonrpc", s("2.0")),
        ("id", JsonValue::Int(id)),
        ("method", s(method)),
        ("params", params),
    ]))
    .unwrap()
}

/// A server without MCP framing, so every tool is a method and every failure an error code.
struct Client(AgentStdioServer);

impl Client {
    fn new(out: Option<PathBuf>, scopes: &[PermissionScope]) -> Self {
        Self::with(out, scopes, |_| {})
    }

    fn with(
        out: Option<PathBuf>,
        scopes: &[PermissionScope],
        edit: impl FnOnce(&mut AgentGrant),
    ) -> Self {
        let mut grant = AgentGrant {
            out_dir: out,
            ..AgentGrant::default()
        };
        grant.scopes.extend(scopes);
        edit(&mut grant);
        Self(AgentStdioServer::new(grant, false))
    }

    fn call(&mut self, tool: &str, params: JsonValue) -> Result<JsonValue, (i64, String)> {
        let reply = self.0.handle_line(&request(1, tool, params)).unwrap();
        let reply = parse_json(&reply).unwrap();
        if let Some(result) = reply.get("result") {
            return Ok(result.clone());
        }
        let error = reply.get("error").unwrap();
        Err((
            error.get("code").unwrap().as_i64().unwrap(),
            error.get("message").unwrap().as_str().unwrap().to_owned(),
        ))
    }

    fn verb(&mut self, verb: &str, args: &[&str]) -> Result<JsonValue, (i64, String)> {
        self.call(TOOL_RUN_VERB, verb_args(verb, args))
    }

    fn query(&mut self, args: &[&str]) -> String {
        reply_text(&self.verb("query", args).unwrap())
    }

    fn save(&mut self, path: &str) -> Result<JsonValue, (i64, String)> {
        self.call(TOOL_SAVE_PROJECT, json_obj(vec![("path", s(path))]))
    }

    fn open(&mut self, path: &str) -> Result<JsonValue, (i64, String)> {
        self.call(TOOL_OPEN_PROJECT, json_obj(vec![("path", s(path))]))
    }

    fn workflow(&mut self, path: &str) -> Result<JsonValue, (i64, String)> {
        self.call(TOOL_RUN_WORKFLOW, json_obj(vec![("manifest", s(path))]))
    }

    /// What a refused call must leave alone.
    fn state(&mut self) -> [String; 5] {
        [
            self.query(&["project"]),
            self.query(&["biome"]),
            self.query(&["theme"]),
            self.query(&["asset_count"]),
            self.0.commands_used().to_string(),
        ]
    }
}

fn reply_text(result: &JsonValue) -> String {
    let replies = result.get("replies").unwrap().as_array().unwrap();
    replies[0].as_str().unwrap().to_owned()
}

fn code(result: Result<JsonValue, (i64, String)>) -> i64 {
    match result {
        Ok(value) => panic!("call succeeded: {value:?}"),
        Err((code, _)) => code,
    }
}

fn step(id: &str, verb: &str, args: &[&str], after: &[&str], produces: &[&str]) -> JsonValue {
    let list = |items: &[&str]| JsonValue::Array(items.iter().map(|i| s(i)).collect());
    json_obj(vec![
        ("id", s(id)),
        ("studio", s("dcc")),
        ("verb", s(verb)),
        ("args", list(args)),
        ("depends_on", list(after)),
        ("produces", list(produces)),
    ])
}

fn write_workflow(path: &Path, steps: Vec<JsonValue>) {
    let manifest = json_obj(vec![
        ("schema", s("forge.workflow.v1")),
        ("name", s("agent chain")),
        ("steps", JsonValue::Array(steps)),
    ]);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, to_json_canonical(&manifest).unwrap()).unwrap();
}

const MUTATE: &[PermissionScope] = &[PermissionScope::SceneMutate];

#[test]
fn a_project_saves_reopens_and_saves_in_place() {
    let dir = Scratch::new("project");
    let mut c = Client::new(Some(dir.out()), MUTATE);
    c.verb("set_biome", &["volcanic"]).unwrap();
    // An untitled project needs a name first.
    let untitled = c.call(TOOL_SAVE_PROJECT, json_obj(vec![]));
    assert_eq!(code(untitled), INTERNAL_ERROR);
    assert!(!dir.out().exists());

    let saved = c.save("demo").unwrap();
    let file = dir.out().join("demo.bssession");
    assert!(file.is_file(), "{saved:?}");
    assert_eq!(saved.get("unsaved"), Some(&JsonValue::Bool(false)));
    let shown = saved.get("project").unwrap().as_str().unwrap().to_owned();
    assert_eq!(Path::new(&shown), file);

    let first = fs::read(&file).unwrap();
    c.verb("set_biome", &["forest"]).unwrap();
    // Unsaved work is not thrown away.
    let refused = c.open("demo.bssession");
    assert_eq!(code(refused), INTERNAL_ERROR);
    assert_eq!(c.query(&["biome"]), "forest");
    c.call(TOOL_SAVE_PROJECT, json_obj(vec![])).unwrap();
    assert_ne!(fs::read(&file).unwrap(), first);

    // Another session reads it back, by relative path and by the path a reply showed.
    for path in ["demo.bssession", shown.as_str()] {
        let mut other = Client::new(Some(dir.out()), MUTATE);
        other.open(path).unwrap();
        assert_eq!(other.query(&["biome"]), "forest");
    }
    // Save As never replaces another file.
    let mut other = Client::new(Some(dir.out()), MUTATE);
    let before = fs::read(&file).unwrap();
    assert_eq!(code(other.save("demo")), INTERNAL_ERROR);
    assert_eq!(fs::read(&file).unwrap(), before);
    assert_eq!(code(other.open("missing.bssession")), INTERNAL_ERROR);
}

#[test]
fn granted_verbs_run_and_keep_their_arguments_whole() {
    let dir = Scratch::new("verbs");
    // Read-only verbs need neither a grant nor --out, and cost nothing.
    let mut reader = Client::new(None, &[]);
    let start: usize = reader.query(&["asset_count"]).parse().unwrap();
    assert_eq!(reader.0.commands_used(), 0);

    let mut c = Client::new(Some(dir.out()), MUTATE);
    c.verb(
        "create_asset",
        &["textures://a.png", "texture", "two words", "# x"],
    )
    .unwrap();
    assert_eq!(c.query(&["asset_count"]), (start + 1).to_string());
    assert_eq!(c.query(&["asset_version", "textures://a.png"]), "1");
    c.verb("set_theme", &["daylight"]).unwrap();
    assert_eq!(c.query(&["theme"]), "daylight");
    assert_eq!(c.0.commands_used(), 2);

    // A file name with spaces and quotes reaches the handler as one argument.
    c.verb("model_new", &[]).unwrap();
    c.verb("model_save", &["it's a model.model"]).unwrap();
    assert!(dir.out().join("it's a model.model").is_file());

    // Wrong arity and wrong types are caught before anything runs.
    let before = c.state();
    for args in [&[][..], &["a", "b"]] {
        assert_eq!(code(c.verb("set_biome", args)), INVALID_PARAMS);
    }
    let not_strings = json_obj(vec![
        ("verb", s("set_biome")),
        ("args", JsonValue::Array(vec![JsonValue::Int(1)])),
    ]);
    assert_eq!(code(c.call(TOOL_RUN_VERB, not_strings)), INVALID_PARAMS);
    // A line break would smuggle in a second verb.
    for args in [&["forest\nset_theme dark"][..], &["forest\r"]] {
        assert_eq!(code(c.verb("set_biome", args)), INVALID_PARAMS);
    }
    assert_eq!(c.state(), before);
}

#[test]
fn a_workflow_runs_in_order_and_reports_each_step() {
    let dir = Scratch::new("workflow");
    // Listed out of order; `depends_on` decides.
    write_workflow(
        &dir.out().join("flows/chain.json"),
        vec![
            step("save", "project_save_as", &["flows/made"], &["asset"], &[]),
            step(
                "asset",
                "create_asset",
                &["textures://w.png", "texture", "x"],
                &["biome"],
                &["textures://w.png"],
            ),
            step("biome", "set_biome", &["volcanic"], &[], &[]),
        ],
    );
    let mut c = Client::new(Some(dir.out()), MUTATE);
    let result = c.workflow("flows/chain.json").unwrap();
    let steps = result.get("steps").unwrap().as_array().unwrap();
    let ids: Vec<&str> = steps
        .iter()
        .map(|step| step.get("id").unwrap().as_str().unwrap())
        .collect();
    assert_eq!(ids, ["biome", "asset", "save"]);
    assert_eq!(c.0.commands_used(), 3);
    assert_eq!(c.query(&["biome"]), "volcanic");
    assert!(dir.out().join("flows/made.bssession").is_file());

    // A step that fails, or does not make what it declares, stops the run.
    write_workflow(
        &dir.out().join("flows/bad.json"),
        vec![
            step("a", "set_biome", &["forest"], &[], &["textures://none.png"]),
            step("b", "set_theme", &["daylight"], &["a"], &[]),
        ],
    );
    let theme = c.query(&["theme"]);
    let (error, message) = c.workflow("flows/bad.json").unwrap_err();
    assert_eq!(error, INTERNAL_ERROR);
    assert!(message.contains("step 'a'"), "{message}");
    assert!(message.contains("textures://none.png"), "{message}");
    assert_eq!(c.query(&["theme"]), theme);
    assert_eq!(c.0.commands_used(), 4, "only the step that ran is charged");
}

#[test]
fn unknown_verbs_are_denied_with_no_side_effects() {
    let dir = Scratch::new("unknown");
    let all = [
        PermissionScope::SceneMutate,
        PermissionScope::Compute,
        PermissionScope::Destructive,
    ];
    let mut c = Client::new(Some(dir.out()), &all);
    let before = c.state();
    for verb in [
        "",
        "nope",
        "Set_Biome",
        " set_biome",
        "set_biome forest",
        "nope\nset_biome forest",
        "#",
        "study_",
        "workflow_",
    ] {
        assert!(verb_registry::find(verb).is_none());
        let (error, message) = c.verb(verb, &["forest"]).unwrap_err();
        assert_eq!(error, POLICY_DENIED, "{verb:?}");
        assert!(message.contains("unknown verb"), "{message}");
    }
    assert_eq!(c.state(), before);
    assert!(dir.listing().is_empty());

    // Also inside a workflow, before its first step.
    write_workflow(
        &dir.out().join("w.json"),
        vec![
            step("a", "set_biome", &["forest"], &[], &[]),
            step("b", "nope", &[], &["a"], &[]),
        ],
    );
    let files = dir.listing();
    let (error, message) = c.workflow("w.json").unwrap_err();
    assert_eq!(error, POLICY_DENIED);
    assert!(message.contains("step 'b'"), "{message}");
    assert_eq!(c.state(), before);
    assert_eq!(dir.listing(), files);
}

/// Every verb in the registry against every grant that does not cover its scope.
#[test]
fn every_scope_denial_has_no_side_effects() {
    let dir = Scratch::new("scopes");
    let grants: [(&[PermissionScope], &[VerbScope]); 4] = [
        (&[], &[VerbScope::ReadOnly]),
        (&[PermissionScope::Compute], &[VerbScope::ReadOnly]),
        (
            MUTATE,
            &[
                VerbScope::ReadOnly,
                VerbScope::ViewState,
                VerbScope::MutateDocument,
                VerbScope::WriteOutput,
                VerbScope::RunWorkflow,
            ],
        ),
        (
            &[PermissionScope::Destructive],
            &[VerbScope::ReadOnly, VerbScope::External],
        ),
    ];
    let mut denied = BTreeSet::new();
    for (scopes, covered) in grants {
        let mut c = Client::new(Some(dir.out()), scopes);
        let before = c.state();
        for spec in VERBS {
            if covered.contains(&spec.permission_scope) {
                continue;
            }
            for name in std::iter::once(&spec.name).chain(spec.aliases) {
                assert_eq!(code(c.verb(name, &["x", "y"])), POLICY_DENIED, "{name}");
            }
            denied.insert(format!("{:?}", spec.permission_scope));
        }
        if !covered.contains(&VerbScope::WriteOutput) {
            for refused in [
                c.save("demo"),
                c.call(TOOL_SAVE_PROJECT, json_obj(vec![])),
                c.open("demo.bssession"),
                c.workflow("w.json"),
            ] {
                assert_eq!(code(refused), POLICY_DENIED);
            }
        }
        assert_eq!(c.state(), before);
        assert_eq!(c.0.commands_used(), 0);
        assert!(dir.listing().is_empty(), "a refused call wrote files");
    }
    assert_eq!(denied.len(), 5, "every scope above read-only: {denied:?}");
}

#[test]
fn a_workflow_needs_the_scope_of_every_step_before_it_starts() {
    let dir = Scratch::new("workflow-scope");
    write_workflow(
        &dir.out().join("w.json"),
        vec![
            step("a", "set_biome", &["volcanic"], &[], &[]),
            step("b", "project_save_as", &["made"], &["a"], &[]),
            step("c", "daw_scan_plugins", &[], &["b"], &[]),
        ],
    );
    write_workflow(
        &dir.out().join("nested.json"),
        vec![
            step("a", "set_biome", &["volcanic"], &[], &[]),
            step("b", "workflow_run", &["w.json"], &["a"], &[]),
        ],
    );
    write_workflow(
        &dir.out().join("escape.json"),
        vec![
            step("a", "set_biome", &["volcanic"], &[], &[]),
            step("b", "project_save_as", &["../made"], &["a"], &[]),
        ],
    );
    let files = dir.listing();
    let mut c = Client::new(Some(dir.out()), MUTATE);
    let before = c.state();
    let (error, message) = c.workflow("w.json").unwrap_err();
    assert_eq!(error, POLICY_DENIED);
    assert!(message.contains("destructive"), "{message}");
    assert_eq!(code(c.workflow("nested.json")), INVALID_PARAMS);
    assert_eq!(code(c.workflow("escape.json")), POLICY_DENIED);
    // The other workflow verbs would run steps the gate never sees.
    for (verb, args) in [
        ("workflow_run", &["w.json"][..]),
        ("workflow_run_cached", &["w.json", "j.json"]),
        ("workflow_schedule", &["w.json"]),
    ] {
        assert_eq!(code(c.verb(verb, args)), POLICY_DENIED, "{verb}");
    }
    assert_eq!(c.state(), before);
    assert_eq!(dir.listing(), files);
}

#[test]
fn deny_list_and_budget_cover_the_tools_and_the_verbs_behind_them() {
    let dir = Scratch::new("policy");
    write_workflow(
        &dir.out().join("w.json"),
        vec![
            step("a", "set_biome", &["forest"], &[], &[]),
            step("b", "project_save_as", &["made"], &["a"], &[]),
        ],
    );
    let files = dir.listing();
    let mut c = Client::with(Some(dir.out()), MUTATE, |grant| {
        let denied = &mut grant.budget.denied_commands;
        denied.insert(TOOL_SAVE_PROJECT.into());
        denied.insert("sim_fluid".into());
    });
    let before = c.state();
    assert_eq!(code(c.save("made")), POLICY_DENIED);
    assert_eq!(code(c.verb("project_save_as", &["made"])), POLICY_DENIED);
    assert_eq!(code(c.verb("save_session", &["made"])), POLICY_DENIED);
    assert_eq!(code(c.workflow("w.json")), POLICY_DENIED);
    // Denying an alias denies the verb.
    assert_eq!(code(c.verb("fluid_sim_bridge", &["x"])), POLICY_DENIED);
    assert_eq!(c.state(), before);

    let mut c = Client::with(Some(dir.out()), MUTATE, |grant| {
        grant.budget.max_commands = 1;
    });
    let before = c.state();
    assert_eq!(code(c.workflow("w.json")), BUDGET_EXCEEDED);
    assert_eq!(c.state(), before);
    c.verb("set_biome", &["forest"]).unwrap();
    assert_eq!(code(c.verb("set_theme", &["daylight"])), BUDGET_EXCEEDED);
    assert_eq!(dir.listing(), files);
}

#[test]
fn paths_that_leave_out_are_refused_for_every_verb_that_takes_one() {
    let dir = Scratch::new("escape");
    let outside = dir.0.join("outside.bssession");
    let outside = outside.to_str().unwrap();
    let inside_then_out = dir.out().join("..").join("outside");
    let inside_then_out = inside_then_out.to_str().unwrap();
    let bad = [
        "../outside",
        "a/../../outside",
        "..",
        ".",
        "/outside",
        r"..\outside",
        r"C:\outside",
        "C:outside",
        "file:stream",
        "NUL",
        "a/con.txt",
        "dots...",
        outside,
        inside_then_out,
    ];
    let all = [PermissionScope::SceneMutate, PermissionScope::Destructive];
    let mut c = Client::new(Some(dir.out()), &all);
    let before = c.state();
    for path in bad {
        assert_eq!(code(c.save(path)), POLICY_DENIED, "save {path}");
        assert_eq!(code(c.open(path)), POLICY_DENIED, "open {path}");
        assert_eq!(code(c.workflow(path)), POLICY_DENIED, "workflow {path}");
        // The registry's one-path verbs, whatever their scope.
        for spec in VERBS {
            let one_path = ["<path>", "[path]", "<dir>", "[dir]", "<manifest.json>"]
                .iter()
                .any(|arg| spec.usage == format!("{} {arg}", spec.name));
            if one_path {
                assert_eq!(code(c.verb(spec.name, &[path])), POLICY_DENIED, "{path}");
            }
        }
        assert_eq!(code(c.verb("media_deliver", &[path])), POLICY_DENIED);
        let args = [path, "b.json"];
        assert_eq!(code(c.verb("workflow_diff", &args)), POLICY_DENIED);
    }
    // Names that a verb joins to its output folder may not climb out of it either.
    for name in ["../x", "/x", r"..\x", "a/../../x"] {
        assert_eq!(code(c.verb("graph_save", &[name])), POLICY_DENIED);
        assert_eq!(code(c.verb("fluid_sim_bridge", &[name])), POLICY_DENIED);
    }
    assert_eq!(code(c.save("")), INVALID_PARAMS);
    // Left out, these paths default to a scratch folder shared by all sessions.
    for verb in ["model_save", "study_save", "eda_save", "model_open"] {
        assert_eq!(code(c.verb(verb, &[])), INVALID_PARAMS, "{verb}");
    }
    assert_eq!(c.state(), before);
    assert!(dir.listing().is_empty());

    // Without --out nothing may change, even in memory.
    let mut c = Client::new(None, MUTATE);
    let before = c.state();
    assert_eq!(code(c.save("demo")), POLICY_DENIED);
    assert_eq!(code(c.verb("set_biome", &["forest"])), POLICY_DENIED);
    assert_eq!(c.state(), before);
}

#[cfg(unix)]
#[test]
fn links_under_out_are_not_followed() {
    use std::os::unix::fs::symlink;

    let dir = Scratch::new("links");
    let outside = dir.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(dir.out()).unwrap();
    let mut c = Client::new(Some(dir.out()), MUTATE);
    c.save("demo").unwrap();
    symlink(&outside, dir.out().join("linked")).unwrap();
    symlink(outside.join("new"), dir.out().join("file.bssession")).unwrap();
    symlink(&outside, dir.out().join("demo_artifacts")).unwrap();
    let files = dir.listing();
    let before = c.state();
    assert_eq!(code(c.save("linked/x")), POLICY_DENIED);
    assert_eq!(code(c.save("file.bssession")), POLICY_DENIED);
    // The extension that Save As adds must not hide the link.
    assert_eq!(code(c.save("file")), POLICY_DENIED);
    assert_eq!(code(c.verb("workflow_catalog", &["x"])), POLICY_DENIED);
    assert_eq!(c.state(), before);
    assert_eq!(dir.listing(), files);

    // A link that no verb writes through does not block a project beside it.
    fs::create_dir_all(dir.out().join("sub")).unwrap();
    symlink(&outside, dir.out().join("sub/unrelated")).unwrap();
    let mut c = Client::new(Some(dir.out()), MUTATE);
    c.save("sub/own").unwrap();
    c.open("sub/own.bssession").unwrap();
    c.verb("graph_save", &["steel"]).unwrap();
    // Imported assets are staged in this folder, whatever the scope of the verb.
    symlink(&outside, dir.out().join("sub/asset_gen")).unwrap();
    assert_eq!(
        code(c.verb("asset_gen_import", &["j", "0", "dcc"])),
        POLICY_DENIED
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn a_linked_folder_above_out_is_followed_once() {
    use std::os::unix::fs::symlink;

    let dir = Scratch::new("linked-above-out");
    let real = dir.0.join("real");
    let other = dir.0.join("other");
    fs::create_dir_all(real.join("out")).unwrap();
    fs::create_dir_all(other.join("out")).unwrap();
    let via = dir.0.join("via");
    symlink(&real, &via).unwrap();
    let mut c = Client::new(Some(via.join("out")), MUTATE);
    c.save("demo").unwrap();
    // Paths may be spelled below `--out` as it was typed, or below its real path.
    c.open(via.join("out/demo.bssession").to_str().unwrap())
        .unwrap();
    c.save(real.join("out/second").to_str().unwrap()).unwrap();

    // Retargeting the link does not move the grant.
    fs::remove_file(&via).unwrap();
    symlink(&other, &via).unwrap();
    c.save("third").unwrap();
    for name in ["demo", "second", "third"] {
        assert!(real.join("out").join(format!("{name}.bssession")).is_file());
    }
    assert_eq!(fs::read_dir(other.join("out")).unwrap().count(), 0);
}

/// A real server process with its working and scratch folders under watch. Verbs that name
/// no output file fall back to the scratch folder when no project is open.
#[test]
fn a_server_process_writes_only_under_out() {
    let dir = Scratch::new("process");
    let cwd = dir.0.join("cwd");
    fs::create_dir_all(&cwd).unwrap();
    let out = dir.out();
    let save = |path: &str| json_obj(vec![("path", s(path))]);
    let calls = [
        (TOOL_RUN_VERB, verb_args("workflow_catalog", &["early"])),
        (TOOL_RUN_VERB, verb_args("dev_asset_lineage", &["early"])),
        (TOOL_SAVE_PROJECT, save("../escaped")),
        (TOOL_RUN_VERB, verb_args("graph_save", &["steel"])),
        (TOOL_SAVE_PROJECT, save("demo")),
        (TOOL_RUN_VERB, verb_args("workflow_catalog", &["caps"])),
        (TOOL_RUN_VERB, verb_args("dev_asset_lineage", &["graph"])),
        (TOOL_RUN_VERB, verb_args("project_new", &[])),
        (TOOL_RUN_VERB, verb_args("graph_save", &["copper"])),
    ];
    let mut child = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .args(["--agent", "--grant", "scene_mutate", "--out"])
        .arg(&out)
        .current_dir(&cwd)
        .env("FORGE_SCRATCH_DIR", dir.0.join("shared-scratch"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for (id, (tool, params)) in calls.into_iter().enumerate() {
        writeln!(stdin, "{}", request(id as i64, tool, params)).unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let text = String::from_utf8(output.stdout).unwrap();
    let ok: Vec<bool> = text
        .lines()
        .map(|line| parse_json(line).unwrap().get("result").is_some())
        .collect();
    assert_eq!(
        ok,
        [false, false, false, true, true, true, true, true, true],
        "{text}"
    );

    for made in [
        "demo.bssession",
        "demo_artifacts/catalog/caps.catalog.json",
        "demo_artifacts/lineage",
        "material_library",
    ] {
        assert!(out.join(made).exists(), "{made}: {text}");
    }
    for (path, _) in dir.listing() {
        assert!(path.starts_with(&out) || path == cwd, "{}", path.display());
    }
}

fn help(c: &mut Client, topic: &[&str]) -> String {
    reply_text(&c.verb("help", topic).unwrap())
}

/// Every verb `help` shows, gathered area by area, plus the area overview it came from.
fn shown(c: &mut Client) -> BTreeSet<String> {
    let overview = help(c, &[]);
    let areas = overview
        .strip_prefix("areas: ")
        .and_then(|rest| rest.split_once(';'))
        .unwrap()
        .0;
    let mut found = BTreeSet::new();
    for area in areas.split(", ") {
        let (name, count) = area.split_once(" (").unwrap();
        let listed = help(c, &[name]);
        let verbs: Vec<&str> = listed
            .split_once(" verbs: ")
            .unwrap()
            .1
            .split(", ")
            .collect();
        assert_eq!(format!("{})", verbs.len()), count, "{name}");
        found.extend(verbs.into_iter().map(str::to_owned));
    }
    found
}

/// The registry's verbs in these scopes. Of the verbs that run other verbs, agents reach
/// only `workflow_run`.
fn registry_verbs(scopes: &[VerbScope]) -> BTreeSet<String> {
    VERBS
        .iter()
        .filter(|spec| scopes.contains(&spec.permission_scope))
        .filter(|spec| {
            spec.permission_scope != VerbScope::RunWorkflow || spec.name == "workflow_run"
        })
        .map(|spec| spec.name.to_owned())
        .collect()
}

/// The read-only verbs that take a file or folder, so they need --out as well.
const READ_ONLY_PATH_VERBS: [&str; 4] = [
    "study_cam_verify",
    "eda_verify",
    "eda_doc_verify",
    "workflow_inspect",
];

const EDITS: [VerbScope; 5] = [
    VerbScope::ReadOnly,
    VerbScope::ViewState,
    VerbScope::MutateDocument,
    VerbScope::WriteOutput,
    VerbScope::RunWorkflow,
];

#[test]
fn help_shows_only_what_the_session_may_run() {
    let dir = Scratch::new("help");
    let read = [VerbScope::ReadOnly];
    let external = [VerbScope::ReadOnly, VerbScope::External];
    let all: Vec<VerbScope> = EDITS.into_iter().chain([VerbScope::External]).collect();
    let both = [PermissionScope::SceneMutate, PermissionScope::Destructive];
    let cases: [(Option<PathBuf>, &[PermissionScope], &[VerbScope]); 6] = [
        (None, &[], &read),
        (Some(dir.out()), &[PermissionScope::Compute], &read),
        (Some(dir.out()), MUTATE, &EDITS),
        (Some(dir.out()), &[PermissionScope::Destructive], &external),
        (Some(dir.out()), &both, &all),
        // Without --out only read-only verbs that take no path run, whatever is granted.
        (None, &both, &read),
    ];
    for (out, scopes, covered) in cases {
        let has_out = out.is_some();
        let mut c = Client::new(out, scopes);
        let mut expected = registry_verbs(covered);
        if !has_out {
            expected.retain(|name| !READ_ONLY_PATH_VERBS.contains(&name.as_str()));
        }
        assert_eq!(shown(&mut c), expected, "{scopes:?}");
        for spec in VERBS {
            for name in std::iter::once(&spec.name).chain(spec.aliases) {
                let reply = c.verb("help", &[name]);
                // An area of the same name is answered first.
                if let Ok(reply) = &reply
                    && reply_text(reply).starts_with(&format!("{name} verbs: "))
                {
                    continue;
                }
                if expected.contains(spec.name) {
                    let text = reply_text(&reply.unwrap());
                    assert!(text.starts_with(spec.usage), "{name}: {text}");
                } else {
                    assert_eq!(code(reply), INTERNAL_ERROR, "{name}");
                }
            }
        }
        assert_eq!(c.0.commands_used(), 0, "help is free");
    }
    assert!(dir.listing().is_empty());
}

#[test]
fn without_out_every_listed_verb_is_runnable() {
    const NO_OUT: &str = "no output directory granted";
    let mut c = Client::new(None, &[]);
    let listed = shown(&mut c);
    for name in READ_ONLY_PATH_VERBS {
        assert!(!listed.contains(name), "{name}");
        let (code, message) = c.verb(name, &["x"]).unwrap_err();
        assert_eq!(code, POLICY_DENIED, "{name}: {message}");
        assert!(message.contains(NO_OUT), "{name}: {message}");
    }
    // Verbs may fail on these arguments, but never for want of --out. Several counts, so
    // that each verb gets past its usage check.
    for name in &listed {
        for count in 0..=4 {
            if let Err((_, message)) = c.verb(name, &["x"; 4][..count]) {
                assert!(!message.contains(NO_OUT), "{name}: {message}");
            }
        }
    }
}

#[test]
fn help_does_not_tell_a_hidden_verb_from_a_missing_one() {
    let mut c = Client::new(None, &[]);
    let refusal = |c: &mut Client, topic: &str| {
        let (code, message) = c.verb("help", &[topic]).unwrap_err();
        assert_eq!(code, INTERNAL_ERROR);
        message.replace(topic, "_")
    };
    let missing = refusal(&mut c, "no_such_verb");
    assert_eq!(refusal(&mut c, "set_biome"), missing);
    assert_eq!(refusal(&mut c, "daw_scan_plugins"), missing);
    assert_eq!(code(c.verb("help", &["a", "b"])), INVALID_PARAMS);
}

#[test]
fn help_leaves_out_denied_verbs() {
    let dir = Scratch::new("help-deny");
    let mut c = Client::with(Some(dir.out()), MUTATE, |grant| {
        let denied = &mut grant.budget.denied_commands;
        denied.insert("sim_fluid".into());
        denied.insert(TOOL_SAVE_PROJECT.into());
        denied.insert(TOOL_RUN_WORKFLOW.into());
    });
    let visible = shown(&mut c);
    for hidden in [
        "fluid_sim_bridge",
        "project_save",
        "project_save_as",
        "save_session",
        "workflow_run",
    ] {
        assert!(!visible.contains(hidden), "{hidden}");
        assert_eq!(code(c.verb("help", &[hidden])), INTERNAL_ERROR, "{hidden}");
    }
    assert!(visible.contains("project_open"));
}

#[test]
fn help_in_a_workflow_is_filtered_too() {
    let dir = Scratch::new("help-workflow");
    write_workflow(
        &dir.out().join("w.json"),
        vec![
            step("all", "help", &[], &[], &[]),
            step("live", "help", &["daw"], &["all"], &[]),
        ],
    );
    write_workflow(
        &dir.out().join("hidden.json"),
        vec![step("a", "help", &["daw_scan_plugins"], &[], &[])],
    );
    let mut c = Client::new(Some(dir.out()), MUTATE);
    let report = c.workflow("w.json").unwrap();
    let replies: Vec<&str> = report
        .get("steps")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step.get("reply").unwrap().as_str().unwrap())
        .collect();
    assert_eq!(replies, [help(&mut c, &[]), help(&mut c, &["daw"])]);
    assert!(!replies[1].contains("daw_scan_plugins"), "{}", replies[1]);
    assert_eq!(code(c.workflow("hidden.json")), INTERNAL_ERROR);
}

#[test]
fn the_capability_report_points_at_help() {
    let report = |c: &mut Client| {
        let report = c.call("studio.capabilities", json_obj(vec![])).unwrap();
        report.get("verb_help").unwrap().clone()
    };
    let mut c = Client::new(None, &[]);
    let hint = report(&mut c);
    let hint = hint.as_str().unwrap();
    assert!(
        hint.contains(TOOL_RUN_VERB) && hint.contains("help"),
        "{hint}"
    );
    for denied in ["help", TOOL_RUN_VERB] {
        let mut c = Client::with(None, &[], |grant| {
            grant.budget.denied_commands.insert(denied.into());
        });
        assert_eq!(report(&mut c), JsonValue::Null, "{denied}");
    }
}

#[test]
fn tools_list_stays_small() {
    for model_tools in [false, true] {
        let mut c = Client::with(None, &[], |grant| grant.model_tools = model_tools);
        let list = c.call("tools/list", json_obj(vec![])).unwrap();
        let tools = list.get("tools").unwrap().as_array().unwrap();
        let names: BTreeSet<&str> = tools
            .iter()
            .map(|tool| tool.get("name").unwrap().as_str().unwrap())
            .collect();
        assert_eq!(names.len(), tools.len(), "duplicate tool names");
        for tool in [
            TOOL_OPEN_PROJECT,
            TOOL_SAVE_PROJECT,
            TOOL_RUN_VERB,
            TOOL_RUN_WORKFLOW,
        ] {
            assert!(names.contains(tool), "{tool}");
        }
        let tokens = estimate_tokens(&to_json_canonical(&list).unwrap());
        println!(
            "tools/list (model tools {model_tools}): {} entries, ~{tokens} tokens",
            tools.len()
        );
        assert!(tools.len() <= TOOLS_LIST_LIMIT);
        // The model tools are opt-in and have a budget of their own in `agent-model`.
        if !model_tools {
            assert!(tokens <= TOOLS_LIST_LIMIT, "~{tokens} tokens");
        }
    }
}

#[test]
fn open_part_step_obeys_discovery_grants_and_the_existing_verb_tool() {
    use brep_kernel::occt_native::OcctShape;
    let dir = Scratch::new("agent-step");
    let name = "cad_part_export_step";
    let filename = "project's new part.step";
    let destination = dir.out().join(filename);
    let denied = Client::with(Some(dir.out()), MUTATE, |grant| {
        grant.budget.denied_commands.insert(name.into());
    });
    let mut denied_tool = Client::with(Some(dir.out()), MUTATE, |grant| {
        grant.budget.denied_commands.insert(TOOL_RUN_VERB.into());
    });
    assert_eq!(code(denied_tool.verb(name, &[filename])), POLICY_DENIED);
    for mut client in [
        Client::new(None, MUTATE),
        Client::new(Some(dir.out()), &[]),
        denied,
    ] {
        assert_eq!(code(client.verb(name, &[filename])), POLICY_DENIED);
        assert_eq!(code(client.verb("help", &[name])), INTERNAL_ERROR);
        assert_eq!(client.0.commands_used(), 0);
    }
    assert!(dir.listing().is_empty());
    let mut c = Client::new(Some(dir.out()), MUTATE);
    assert!(help(&mut c, &["cad"]).contains(name));
    assert!(help(&mut c, &[name]).contains("write_output"));
    assert_eq!(code(c.verb(name, &[])), INVALID_PARAMS);
    assert_eq!(code(c.verb(name, &["../escape.step"])), POLICY_DENIED);
    assert_eq!(c.0.commands_used(), 0);
    c.verb("cad_new", &["occt_chamfered_block"]).unwrap();
    c.verb("cad_edit", &["h", "52.875"]).unwrap();
    let exported = c.verb(name, &[filename]).unwrap();
    assert!(reply_text(&exported).contains("STEP"));
    assert_eq!(c.0.commands_used(), 3);
    let file = OcctShape::from_step_file(&destination, true).unwrap();
    assert_eq!(file.file_unit, "millimetre");
    let props = file.shape.mass_properties().unwrap();
    assert!((props.bbox_max[2] - props.bbox_min[2] - 52.875).abs() < 1e-4);
    let before = dir.listing();
    assert_eq!(code(c.verb(name, &[filename])), INTERNAL_ERROR);
    assert_eq!(c.0.commands_used(), 4);
    assert_eq!(dir.listing(), before);
}
