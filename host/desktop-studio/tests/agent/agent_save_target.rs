//! All agent Save As entry points must authorize the destination Studio actually writes.

use std::fs;
use std::path::{Path, PathBuf};

use agent_api::mcp::{INTERNAL_ERROR, INVALID_PARAMS, json_obj};
use agent_api::{JsonValue, PermissionScope, parse_json, to_json_canonical};
use desktop_studio::StudioSessionData;
use desktop_studio::agent_stdio::{AgentGrant, AgentStdioServer, POLICY_DENIED};
use desktop_studio::agent_studio_tools::{TOOL_RUN_VERB, TOOL_RUN_WORKFLOW, TOOL_SAVE_PROJECT};
use live_link::level::LevelBiome;

use crate::scratch;

#[derive(Clone, Copy, Debug)]
enum Route {
    Tool,
    Verb,
    Workflow,
}
const ROUTES: [Route; 3] = [Route::Tool, Route::Verb, Route::Workflow];

impl Route {
    fn numeric_name(self) -> &'static str {
        match self {
            Self::Tool | Self::Verb => "part v1.2",
            // Workflow v1 forbids whitespace in arguments, even within quotes.
            Self::Workflow => "part-v1.2",
        }
    }
}

fn text(value: &str) -> JsonValue {
    JsonValue::String(value.into())
}

fn args(verb: &str, arg: &str) -> JsonValue {
    json_obj(vec![
        ("verb", text(verb)),
        ("args", JsonValue::Array(vec![text(arg)])),
    ])
}

struct Session {
    root: PathBuf,
    server: AgentStdioServer,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Session {
    fn new(granted: bool) -> Self {
        let root = scratch::create_dir(env!("CARGO_TARGET_TMPDIR"), "agent-path");
        let out = root.join("shared projects");
        fs::create_dir(&out).unwrap();
        let mut grant = AgentGrant {
            out_dir: Some(out),
            ..Default::default()
        };
        if granted {
            grant.scopes.insert(PermissionScope::SceneMutate);
        }
        Self {
            root,
            server: AgentStdioServer::new(grant, false),
        }
    }

    fn out(&self) -> PathBuf {
        self.root.join("shared projects")
    }

    fn call(&mut self, method: &str, params: JsonValue) -> Result<JsonValue, (i64, String)> {
        let request = json_obj(vec![
            ("jsonrpc", text("2.0")),
            ("method", text(method)),
            ("params", params),
            ("id", JsonValue::Int(1)),
        ]);
        let reply = self
            .server
            .handle_line(&to_json_canonical(&request).unwrap())
            .unwrap();
        let value = parse_json(&reply).unwrap();
        if let Some(result) = value.get("result") {
            return Ok(result.clone());
        }
        let error = value.get("error").unwrap();
        Err((
            error.get("code").unwrap().as_i64().unwrap(),
            error.get("message").unwrap().as_str().unwrap().to_owned(),
        ))
    }

    fn save(&mut self, route: Route, path: &str) -> Result<JsonValue, (i64, String)> {
        match route {
            Route::Tool => self.call(TOOL_SAVE_PROJECT, json_obj(vec![("path", text(path))])),
            Route::Verb => self.call(TOOL_RUN_VERB, args("project_save_as", path)),
            Route::Workflow => {
                let step = |id: &str, verb: &str, arg: &str, after: Vec<JsonValue>| {
                    json_obj(vec![
                        ("id", text(id)),
                        ("studio", text("dcc")),
                        ("verb", text(verb)),
                        ("args", JsonValue::Array(vec![text(arg)])),
                        ("depends_on", JsonValue::Array(after)),
                        ("produces", JsonValue::Array(vec![])),
                    ])
                };
                // If planning rejects the target, even the first edit must not run.
                let manifest = json_obj(vec![
                    ("schema", text("forge.workflow.v1")),
                    ("name", text("save as")),
                    (
                        "steps",
                        JsonValue::Array(vec![
                            step("edit", "set_biome", "forest", vec![]),
                            step("save", "project_save_as", path, vec![text("edit")]),
                        ]),
                    ),
                ]);
                fs::write(
                    self.out().join("save.json"),
                    to_json_canonical(&manifest).unwrap(),
                )
                .unwrap();
                self.call(
                    TOOL_RUN_WORKFLOW,
                    json_obj(vec![("manifest", text("save.json"))]),
                )
            }
        }
    }
}

#[test]
fn saved_bytes_and_report_use_the_same_project_name() {
    for route in ROUTES {
        let mut agent = Session::new(true);
        agent
            .call(TOOL_RUN_VERB, args("set_biome", "forest"))
            .unwrap();
        let names = match route {
            Route::Tool | Route::Verb => [
                ("part v1.2", "part v1.2.bssession"),
                ("painted part.bs", "painted part.bs"),
                ("another.v2", "another.v2"),
                ("'my draft.1'", "my draft.1.bssession"),
                ("\"driver's edit 2.v2\"", "driver's edit 2.v2"),
                ("'a folder/draft 2.bs'", "a folder/draft 2.bs"),
            ],
            Route::Workflow => [
                ("part-v1.2", "part-v1.2.bssession"),
                ("painted-part.bs", "painted-part.bs"),
                ("another.v2", "another.v2"),
                ("'my-draft.1'", "my-draft.1.bssession"),
                ("\"driver's-edit-2.v2\"", "driver's-edit-2.v2"),
                ("'a-folder/draft-2.bs'", "a-folder/draft-2.bs"),
            ],
        };
        for (typed, name) in names {
            let saved = agent
                .save(route, typed)
                .unwrap_or_else(|e| panic!("{route:?} {typed}: {e:?}"));
            let file = agent.out().join(name);
            let project = saved.get("project").unwrap().as_str().unwrap();
            assert_eq!(Path::new(project), file, "{route:?} {typed}");
            let reply = match route {
                Route::Workflow => saved.get("steps").unwrap().as_array().unwrap()[1]
                    .get("reply")
                    .unwrap(),
                _ => &saved.get("replies").unwrap().as_array().unwrap()[0],
            };
            assert_eq!(reply.as_str(), Some(project));
            let session = StudioSessionData::load_from_path(&file).unwrap();
            assert_eq!(session.biome, LevelBiome::Forest);
            assert_eq!(saved.get("unsaved"), Some(&JsonValue::Bool(false)));
            if typed != name {
                assert!(!agent.out().join(typed).exists());
            }
        }
    }
}

#[test]
fn workflow_v1_rejects_spaced_arguments_before_any_step_runs() {
    let mut agent = Session::new(true);
    for name in [
        "part v1.2",
        "'part v1.2'",
        "\"part v1.2\"",
        "'../outside v1.2'",
    ] {
        let error = agent.save(Route::Workflow, name).unwrap_err();
        assert_eq!(error.0, INVALID_PARAMS, "{error:?}");
        assert!(error.1.contains("whitespace"), "{error:?}");
        assert_eq!(agent.server.commands_used(), 0);
    }
    assert_eq!(fs::read_dir(agent.out()).unwrap().count(), 1);
    assert!(agent.out().join("save.json").is_file());
    assert!(!agent.root.join("outside v1.2.bssession").exists());
}

#[test]
fn an_existing_normalized_destination_is_never_replaced() {
    for route in ROUTES {
        let mut agent = Session::new(true);
        let name = route.numeric_name();
        let final_path = agent.out().join(format!("{name}.bssession"));
        fs::write(&final_path, b"prior content").unwrap();
        let error = agent.save(route, &format!("'{name}'")).unwrap_err();
        assert_eq!(error.0, INTERNAL_ERROR, "{route:?}: {error:?}");
        assert_eq!(fs::read(&final_path).unwrap(), b"prior content");
        assert!(!agent.out().join(name).exists());
        assert!(!agent.out().join(format!("'{name}'.bssession")).exists());
        let query = agent.call(TOOL_RUN_VERB, args("query", "project")).unwrap();
        assert_eq!(query.get("project"), Some(&JsonValue::Null));
    }
}

#[test]
fn grants_and_path_restrictions_still_apply_to_quoted_names() {
    for route in ROUTES {
        let mut reader = Session::new(false);
        assert_eq!(
            reader.save(route, "part v1.2").unwrap_err().0,
            POLICY_DENIED
        );
        assert_eq!(reader.server.commands_used(), 0);
        assert!(!reader.out().join("part v1.2.bssession").exists());

        let mut writer = Session::new(true);
        let outside = match route {
            Route::Tool | Route::Verb => "outside v1.2",
            Route::Workflow => "outside-v1.2",
        };
        for denied in [
            "\"NUL\"",
            "dots...",
            &format!("'../{outside}'"),
            &format!("outside/../{}", route.numeric_name()),
        ] {
            let error = writer.save(route, denied).unwrap_err();
            assert_eq!(error.0, POLICY_DENIED, "{route:?} {denied}: {error:?}");
            assert_eq!(writer.server.commands_used(), 0);
        }
        assert!(!writer.root.join(format!("{outside}.bssession")).exists());
    }
}

#[cfg(unix)]
#[test]
fn a_link_at_the_final_numeric_name_is_refused_during_planning() {
    use std::os::unix::fs::symlink;
    for route in ROUTES {
        let mut agent = Session::new(true);
        let outside = agent.root.join("outside");
        fs::write(&outside, b"untouched").unwrap();
        let name = route.numeric_name();
        let final_name = format!("{name}.bssession");
        let final_path = agent.out().join(&final_name);
        symlink(&outside, &final_path).unwrap();
        for input in [name.to_owned(), format!("\"{name}\"")] {
            let error = agent.save(route, &input).unwrap_err();
            assert_eq!(error.0, POLICY_DENIED, "{route:?}: {error:?}");
            assert!(error.1.contains(&final_name), "{error:?}");
            assert_eq!(agent.server.commands_used(), 0, "{route:?}");
        }
        assert_eq!(fs::read_link(&final_path).unwrap(), outside);
        assert_eq!(fs::read(&outside).unwrap(), b"untouched");
        assert!(!agent.out().join(name).exists());

        // A link occupying only the spelling before normalization is unrelated.
        let next = format!("next-{name}");
        let unrelated = agent.out().join(&next);
        symlink(&outside, &unrelated).unwrap();
        let saved = agent.save(route, &next).unwrap();
        let target = agent.out().join(format!("{next}.bssession"));
        assert_eq!(saved.get("project").unwrap().as_str(), target.to_str());
        StudioSessionData::load_from_path(&target).unwrap();
        assert_eq!(fs::read_link(unrelated).unwrap(), outside);
        assert_eq!(fs::read(outside).unwrap(), b"untouched");
    }
}
