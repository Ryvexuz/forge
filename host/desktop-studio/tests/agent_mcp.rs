//! Node 5.3: a piped `broadsword-studio --agent --mcp` process builds two distinct playable
//! Habit `.bslevel` levels from text briefs, reloads and completes both playtests, and
//! refuses over-budget, out-of-scope and denied calls with zero side effects.
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use agent_api::mcp::INVALID_PARAMS as INVALID_PARAMS_CODE;
use agent_api::{JsonValue, parse_json, to_json_canonical};
use desktop_studio::agent_stdio::{BUDGET_EXCEEDED, POLICY_DENIED};
use desktop_studio::habit_editor::brief::reload_and_playtest;
use live_link::level::PlayableLevel;

const VALLEY: &str = "Create Juniper Valley
Paint hero e86238
Start at 1.5 16.5
Line 3 crystals from 1.5 7.5 to 1.5 -19.5
Move crystal-2 to 1.5 -4.5
Place prop Tower at -7.5 4.5
Hill at 10 4 radius 5 height 1.5
Sprint after 1
Play forward for 30 ticks
Play sprint for 300 ticks";

const COVE: &str = "Create Rain Cove
Start at -10.5 -10.5
Paint hero 56afdf
Place prop Lighthouse at 7.5 10.5
Place crystal Lagoon at -10.5 -1.5
Place crystal Pier at -10.5 4.5
Move Pier to -10.5 7.5
Sprint after 2
Play forward for 250 ticks";

fn temp(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bs-agent-mcp-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn s(v: &str) -> JsonValue {
    JsonValue::String(v.into())
}

fn obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

fn request(id: Option<i64>, method: &str, params: JsonValue) -> String {
    let mut entries = vec![
        ("jsonrpc", s("2.0")),
        ("method", s(method)),
        ("params", params),
    ];
    if let Some(id) = id {
        entries.push(("id", JsonValue::Int(id)));
    }
    to_json_canonical(&obj(entries)).unwrap()
}

fn call(id: i64, tool: &str, arguments: JsonValue) -> String {
    request(
        Some(id),
        "tools/call",
        obj(vec![("name", s(tool)), ("arguments", arguments)]),
    )
}

fn build(id: i64, name: &str, brief: &str) -> String {
    call(
        id,
        "habit.build_level",
        obj(vec![("name", s(name)), ("brief", s(brief))]),
    )
}

/// Run one server process over the given lines and return replies by id.
fn session(args: &[&str], lines: &[String]) -> BTreeMap<i64, JsonValue> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn broadsword-studio --agent");
    {
        let mut stdin = child.stdin.take().unwrap();
        for line in lines {
            writeln!(stdin, "{line}").unwrap();
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "server failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let mut replies = BTreeMap::new();
    for line in text.lines() {
        let reply = parse_json(line).unwrap();
        let id = reply
            .get("id")
            .and_then(JsonValue::as_i64)
            .expect("reply id");
        assert!(replies.insert(id, reply).is_none(), "duplicate reply {id}");
    }
    replies
}

fn structured<'a>(replies: &'a BTreeMap<i64, JsonValue>, id: i64) -> &'a JsonValue {
    let result = replies[&id]
        .get("result")
        .unwrap_or_else(|| panic!("{id}: {:?}", replies[&id]));
    assert_eq!(
        result.get("isError").and_then(JsonValue::as_bool),
        Some(false),
        "{id}: {result:?}"
    );
    result.get("structuredContent").unwrap()
}

fn rpc_error(replies: &BTreeMap<i64, JsonValue>, id: i64) -> (i64, String) {
    let error = replies[&id]
        .get("error")
        .unwrap_or_else(|| panic!("{id} succeeded: {:?}", replies[&id]));
    (
        error.get("code").and_then(JsonValue::as_i64).unwrap(),
        error
            .get("message")
            .and_then(JsonValue::as_str)
            .unwrap()
            .to_string(),
    )
}

fn listing(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    if !dir.exists() {
        return files;
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(dir).unwrap().display().to_string();
                files.push((rel, std::fs::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

fn int(v: &JsonValue, key: &str) -> i64 {
    v.get(key)
        .and_then(JsonValue::as_i64)
        .unwrap_or_else(|| panic!("{key} in {v:?}"))
}

#[test]
fn mcp_builds_two_playable_levels_and_refuses_with_zero_side_effects() {
    let out = temp("out");
    let out_arg = out.display().to_string();
    // Juniper Valley costs 12 commands and Rain Cove 9: 21 of 22 are used.
    let args = [
        "--agent",
        "--mcp",
        "--grant",
        "scene_mutate",
        "--out",
        &out_arg,
        "--max-commands",
        "22",
        "--deny",
        "eda.pcb_drc_and_fab",
    ];
    let phase_one = vec![
        request(
            Some(1),
            "initialize",
            obj(vec![("protocolVersion", s("2025-06-18"))]),
        ),
        request(None, "notifications/initialized", obj(vec![])),
        request(Some(2), "tools/list", obj(vec![])),
        build(3, "valley", VALLEY),
        build(4, "cove", COVE),
        call(5, "habit.playtest_level", obj(vec![("name", s("valley"))])),
        call(6, "habit.playtest_level", obj(vec![("name", s("cove"))])),
        call(7, "studio.capabilities", obj(vec![])),
    ];
    let replies = session(&args, &phase_one);
    assert_eq!(replies.len(), 7, "the notification must not be answered");
    assert_eq!(
        replies[&1]
            .get("result")
            .unwrap()
            .get("protocolVersion")
            .unwrap()
            .as_str(),
        Some("2025-06-18")
    );

    let valley = structured(&replies, 3);
    let cove = structured(&replies, 4);
    assert_eq!(
        valley.get("title").unwrap().as_str(),
        Some("Juniper Valley")
    );
    assert_eq!(cove.get("title").unwrap().as_str(), Some("Rain Cove"));
    assert_eq!((int(valley, "commands"), int(cove, "commands")), (12, 9));
    assert_eq!((int(valley, "crystals"), int(cove, "crystals")), (3, 2));
    assert_eq!(valley.get("pickups"), valley.get("reloaded_pickups"));
    assert_eq!(cove.get("pickups"), cove.get("reloaded_pickups"));
    assert_ne!(valley.get("bslevel_sha256"), cove.get("bslevel_sha256"));
    assert_ne!(valley.get("scene_sha256"), cove.get("scene_sha256"));
    for (id, level, crystals) in [(5, valley, 3), (6, cove, 2)] {
        let played = structured(&replies, id);
        assert_eq!(played.get("completed").unwrap().as_bool(), Some(true));
        assert_eq!(int(played, "crystals"), crystals);
        assert_eq!(played.get("pickups"), level.get("pickups"));
        assert_eq!(played.get("bslevel_sha256"), level.get("bslevel_sha256"));
    }
    let caps = structured(&replies, 7);
    assert_eq!(
        (int(caps, "commands_used"), int(caps, "remaining_commands")),
        (21, 1)
    );

    // The saved levels are real, distinct, loadable .bslevel files that finish in this process too.
    let mut titles = Vec::new();
    for name in ["valley", "cove"] {
        let dir = out.join(name);
        let level = PlayableLevel::load_from_path(&dir.join("level.bslevel")).unwrap();
        titles.push(level.name.clone());
        let report = reload_and_playtest(&dir).unwrap();
        assert_eq!(report.pickups.len(), report.crystals);
        println!(
            "{name}: {} pickups={:?} ticks={}",
            report.title, report.pickups, report.ticks
        );
    }
    assert_eq!(titles, ["Juniper Valley", "Rain Cove"]);
    let before = listing(&out);

    // Phase two: a fresh process with the same grant but only 1 command left is
    // emulated by a budget of 1, plus denied and out-of-scope calls.
    let args_two = [
        "--agent",
        "--mcp",
        "--grant",
        "scene_mutate",
        "--out",
        &out_arg,
        "--max-commands",
        "1",
        "--deny",
        "eda.pcb_drc_and_fab",
    ];
    let invoke = |id: i64, capability: &str, action: &str| {
        call(
            id,
            "capability.invoke",
            obj(vec![
                ("capability_id", s(capability)),
                ("action", s(action)),
            ]),
        )
    };
    let phase_two = vec![
        request(Some(1), "initialize", obj(vec![])),
        build(2, "over", VALLEY),
        invoke(3, "sim.fem_elasticity_solve", "solve_static"),
        invoke(4, "eda.pcb_drc_and_fab", "drc_and_gerber"),
        build(5, "cove", COVE),
        build(6, "../escape", COVE),
        call(7, "studio.capabilities", obj(vec![])),
    ];
    let replies = session(&args_two, &phase_two);
    let (code, message) = rpc_error(&replies, 2);
    assert_eq!(code, BUDGET_EXCEEDED, "{message}");
    let (code, message) = rpc_error(&replies, 3);
    assert_eq!(code, POLICY_DENIED, "{message}");
    assert!(message.contains("compute"), "{message}");
    let (code, message) = rpc_error(&replies, 4);
    assert_eq!(code, POLICY_DENIED, "{message}");
    assert!(message.contains("denied by policy"), "{message}");
    assert_eq!(rpc_error(&replies, 5).0, INVALID_PARAMS_CODE);
    assert_eq!(rpc_error(&replies, 6).0, INVALID_PARAMS_CODE);
    let caps = structured(&replies, 7);
    assert_eq!(
        int(caps, "commands_used"),
        0,
        "a refused call consumed budget"
    );
    assert_eq!(
        listing(&out),
        before,
        "a refused call changed the output directory"
    );
    assert!(!out.join("over").exists());

    // Fail closed: without --grant the server is read-only and writes nothing.
    let closed = temp("closed");
    let closed_arg = closed.display().to_string();
    let replies = session(
        &["--agent", "--mcp", "--out", &closed_arg],
        &[
            request(Some(1), "initialize", obj(vec![])),
            build(2, "valley", VALLEY),
        ],
    );
    assert_eq!(rpc_error(&replies, 2).0, POLICY_DENIED);
    assert!(!closed.exists());

    // Plain JSON-RPC (no MCP framing) exposes the same tools and policy.
    let replies = session(
        &["--agent"],
        &[
            request(Some(1), "studio.capabilities", obj(vec![])),
            request(Some(2), "tools/call", obj(vec![])),
        ],
    );
    assert!(
        replies[&1]
            .get("result")
            .unwrap()
            .get("capabilities")
            .is_some()
    );
    assert!(replies[&2].get("error").is_some());

    let _ = std::fs::remove_dir_all(&out);
}
