//! Workflow diagnostics must agree with what the authorized Studio actually did.
use crate::scratch;

use agent_api::mcp::{INTERNAL_ERROR, INVALID_PARAMS, json_obj};
use agent_api::{JsonValue, PermissionScope, parse_json, to_json_canonical};
use desktop_studio::agent_stdio::{AgentGrant, AgentStdioServer, BUDGET_EXCEEDED, POLICY_DENIED};
use desktop_studio::agent_studio_tools::{TOOL_RUN_VERB, TOOL_RUN_WORKFLOW};
use std::{fs, path::PathBuf};

struct Client {
    root: PathBuf,
    server: AgentStdioServer,
}

impl Drop for Client {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn s(value: &str) -> JsonValue {
    JsonValue::String(value.to_owned())
}

fn list(items: &[&str]) -> JsonValue {
    JsonValue::Array(items.iter().map(|value| s(value)).collect())
}

fn step(id: &str, verb: &str, args: &[&str], after: &[&str], produces: &[&str]) -> JsonValue {
    json_obj(vec![
        ("id", s(id)),
        ("studio", s("dcc")),
        ("verb", s(verb)),
        ("args", list(args)),
        ("depends_on", list(after)),
        ("produces", list(produces)),
    ])
}

type Reply = Result<JsonValue, (i64, String)>;

impl Client {
    fn new(denied: &[&str], budget: usize) -> Self {
        let root = scratch::create_dir(env!("CARGO_TARGET_TMPDIR"), "workflow attempts");
        let mut grant = AgentGrant {
            out_dir: Some(root.clone()),
            ..AgentGrant::default()
        };
        grant.scopes.insert(PermissionScope::SceneMutate);
        grant.budget.max_commands = budget;
        grant
            .budget
            .denied_commands
            .extend(denied.iter().copied().map(str::to_owned));
        Self {
            root,
            server: AgentStdioServer::new(grant, false),
        }
    }

    fn call(&mut self, tool: &str, params: JsonValue) -> Reply {
        let request = json_obj(vec![
            ("jsonrpc", s("2.0")),
            ("id", JsonValue::Int(1)),
            ("method", s(tool)),
            ("params", params),
        ]);
        let text = self
            .server
            .handle_line(&to_json_canonical(&request).unwrap())
            .unwrap();
        let reply = parse_json(&text).unwrap();
        if let Some(error) = reply.get("error") {
            return Err((
                error.get("code").unwrap().as_i64().unwrap(),
                error.get("message").unwrap().as_str().unwrap().to_owned(),
            ));
        }
        Ok(reply.get("result").unwrap().clone())
    }

    fn verb(&mut self, name: &str, args: &[&str]) -> Reply {
        self.call(
            TOOL_RUN_VERB,
            json_obj(vec![("verb", s(name)), ("args", list(args))]),
        )
    }

    fn query(&mut self, args: &[&str]) -> String {
        let reply = self.verb("query", args).unwrap();
        reply.get("replies").unwrap().as_array().unwrap()[0]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn run(&mut self, steps: Vec<JsonValue>) -> Reply {
        let body = json_obj(vec![
            ("schema", s("forge.workflow.v1")),
            ("name", s("edits")),
            ("steps", JsonValue::Array(steps)),
        ]);
        fs::write(
            self.root.join("run.json"),
            to_json_canonical(&body).unwrap(),
        )
        .unwrap();
        self.call(
            TOOL_RUN_WORKFLOW,
            json_obj(vec![("manifest", s("run.json"))]),
        )
    }
}

#[test]
fn failure_observes_prior_new_and_modified_records_and_keeps_the_charge_on_retry() {
    const PRIOR: &str = "textures://previous.png";
    const FRESH: &str = "textures://fresh.png";
    const EDIT: &str = "textures://edit.png";
    const MISSING: &str = "textures://missing.png";
    let mut c = Client::new(&[], 12);
    for uri in [PRIOR, EDIT] {
        c.verb("create_asset", &[uri, "texture", "seed"]).unwrap();
    }
    let start = c.query(&["theme"]);
    let run = |require_missing| {
        vec![
            step("observe", "query", &["asset_version", PRIOR], &[], &[PRIOR]),
            step(
                "make",
                "create_asset",
                &[FRESH, "texture", "pixels"],
                &["observe"],
                &[FRESH],
            ),
            step(
                "change",
                "create_asset",
                &[EDIT, "texture", "updated"],
                &["make"],
                if require_missing {
                    &[EDIT, MISSING]
                } else {
                    &[EDIT]
                },
            ),
            step("tail", "set_theme", &["daylight"], &["change"], &[]),
        ]
    };
    for (attempt, evidence) in [
        (1, "new=1 changed=1 unchanged=1 missing=1"),
        (2, "new=0 changed=0 unchanged=3 missing=1"),
    ] {
        let (code, text) = c.run(run(true)).unwrap_err();
        assert_eq!(code, INTERNAL_ERROR);
        assert!(
            text.contains("step 'change'") && text.contains(MISSING),
            "{text}"
        );
        assert_eq!(c.server.commands_used(), 2 + attempt * 2);
        assert_eq!(c.query(&["theme"]), start);
        assert_eq!(c.query(&["asset_version", PRIOR]), "1");
        assert_eq!(c.query(&["asset_version", FRESH]), "1");
        assert_eq!(c.query(&["asset_version", EDIT]), "2");
        assert!(text.contains("attempted=3 ran=3 charged=2"), "{text}");
        assert!(text.contains(evidence), "{text}");
        assert!(!text.to_ascii_lowercase().contains("rolled back"));
    }
    // Presence is still enough for a declaration, even on a read-only step.
    let report = c.run(run(false)).unwrap();
    assert_eq!(c.server.commands_used(), 9);
    assert_eq!(c.query(&["theme"]), "daylight");
    let steps = report.get("steps").unwrap().as_array().unwrap();
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[0].get("reply").unwrap().as_str(), Some("1"));
    assert_eq!(steps[1].get("reply").unwrap().as_str(), Some(""));
    assert_eq!(steps[2].get("reply").unwrap().as_str(), Some(""));
    assert_eq!(steps[3].get("reply").unwrap().as_str(), Some(""));
}

#[test]
fn a_preparation_failure_does_not_charge_the_unrun_alias_or_undo_an_earlier_step() {
    let mut c = Client::new(&[], 2);
    let (code, text) = c
        .run(vec![
            step("edit", "set_biome", &["volcanic"], &[], &[]),
            step("solver", "sim_fluid", &["case"], &["edit"], &[]),
        ])
        .unwrap_err();
    assert_eq!(code, INTERNAL_ERROR);
    assert_eq!(c.query(&["biome"]), "volcanic");
    assert_eq!(c.server.commands_used(), 1);
    for part in [
        "step 'solver'",
        "save the project first",
        "fluid_sim_bridge",
        "attempted=2 ran=1 charged=1",
    ] {
        assert!(text.contains(part), "{text}");
    }
}

#[test]
fn aliases_budget_nesting_and_script_only_operations_are_refused_before_editing() {
    for (denied, limit, verb, args, expected) in [
        (
            "fluid_sim_bridge",
            4,
            "sim_fluid",
            &["case"][..],
            POLICY_DENIED,
        ),
        (
            "sim_fluid",
            4,
            "fluid_sim_bridge",
            &["case"][..],
            POLICY_DENIED,
        ),
        ("", 1, "set_theme", &["daylight"][..], BUDGET_EXCEEDED),
        ("", 4, "workflow_run", &["run.json"][..], INVALID_PARAMS),
        (
            "",
            4,
            "workflow_run_cached",
            &["run.json", "cache.json"][..],
            INVALID_PARAMS,
        ),
        (
            "",
            4,
            "workflow_schedule",
            &["plan.json"][..],
            INVALID_PARAMS,
        ),
    ] {
        let mut c = Client::new(
            if denied.is_empty() {
                &[]
            } else {
                std::slice::from_ref(&denied)
            },
            limit,
        );
        let prior = c.query(&["biome"]);
        let (code, _) = c
            .run(vec![
                step("edit", "set_biome", &["volcanic"], &[], &[]),
                step("stop", verb, args, &["edit"], &[]),
            ])
            .unwrap_err();
        assert_eq!(code, expected, "{verb}");
        assert_eq!(c.query(&["biome"]), prior);
        assert_eq!(c.server.commands_used(), 0);
        assert_eq!(fs::read_dir(&c.root).unwrap().count(), 1);
    }
    let mut c = Client::new(&[], 1);
    for (name, args) in [
        ("workflow_run_cached", &["run.json", "cache.json"][..]),
        ("workflow_schedule", &["plan.json"][..]),
    ] {
        assert_eq!(c.verb(name, args).unwrap_err().0, POLICY_DENIED);
    }
    c.run(vec![step("only", "set_biome", &["alpine"], &[], &[])])
        .unwrap();
    assert_eq!(c.query(&["biome"]), "alpine");
    let next = c.run(vec![step("second", "set_biome", &["forest"], &[], &[])]);
    assert_eq!(next.unwrap_err().0, BUDGET_EXCEEDED);
    assert_eq!(c.server.commands_used(), 1);
    assert_eq!(c.query(&["biome"]), "alpine");
}

#[test]
fn handler_errors_preserve_the_first_diagnostic_and_charge_only_dispatched_mutations() {
    let mut c = Client::new(&[], 3);
    for (verb, args, expected, charge) in [
        ("set_theme", &["definitely_unknown"][..], "unknown theme", 1),
        (
            "query",
            &["asset_version", "textures://absent.png"][..],
            "missing asset",
            0,
        ),
    ] {
        let before = c.server.commands_used();
        let before_theme = c.query(&["theme"]);
        let (code, text) = c
            .run(vec![
                step("failed", verb, args, &[], &["textures://unmade.png"]),
                step("later", "set_theme", &["daylight"], &["failed"], &[]),
            ])
            .unwrap_err();
        assert_eq!(code, INTERNAL_ERROR);
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains("did not produce"), "{text}");
        assert!(
            text.contains(&format!("attempted=1 ran=1 charged={charge}")),
            "{text}"
        );
        assert!(text.contains("missing=1"), "{text}");
        assert_eq!(c.server.commands_used(), before + charge);
        assert_eq!(c.query(&["theme"]), before_theme);
    }
}
