//! Measure the protocol envelope separately from the advertised tool definitions.
#[path = "agent_protocol/client.rs"]
pub mod client;
use agent_api::{JsonValue, mcp::json_obj, to_json_canonical};
use agent_model::diff::estimate_tokens;
use client::{AgentSessionClient, Scratch, s, str_array};
use desktop_studio::agent_stdio::POLICY_DENIED;
use desktop_studio::agent_studio_tools::TOOL_RUN_VERB;
use std::collections::BTreeSet;

#[test]
fn stalled_child_is_closed_and_reaped_on_reply_timeout() {
    let scratch = Scratch::new("stalled");
    let mut client = AgentSessionClient::spawn(&scratch, &["--agent", "--mcp"]);
    client.initialize();
    client.verify_stalled_read_cleanup();
    assert!(!scratch.out.exists());
}

#[test]
fn default_opt_in_and_restricted_sessions_expose_the_expected_tools_and_costs() {
    let scratch = Scratch::new("matrix");
    let out = scratch.out.to_str().unwrap();
    let mut default_result = None;
    for (mode, extra) in [
        ("default", &[][..]),
        ("model", &["--model-tools"][..]),
        (
            "restricted",
            &[
                "--grant",
                "scene_mutate",
                "--out",
                out,
                "--deny",
                "sim_fluid",
                "--deny",
                "cad_part_export_step",
            ][..],
        ),
    ] {
        let args = [&["--agent", "--mcp"][..], extra].concat();
        let mut c = AgentSessionClient::spawn(&scratch, &args);
        c.initialize();
        let response = c.request("tools/list", json_obj(vec![]));
        let wire_bytes = c.last_reply_bytes;
        let result = response.get("result").unwrap();
        let tools = result.get("tools").unwrap().as_array().unwrap();
        let mut expected: BTreeSet<&str> = [
            "studio.capabilities",
            "habit.build_level",
            "habit.playtest_level",
            "capability.invoke",
            "studio.open_project",
            "studio.save_project",
            "studio.run_verb",
            "studio.run_workflow",
        ]
        .into_iter()
        .collect();
        if mode == "model" {
            expected.extend(["model.eval", "model.inspect", "model.tx", "model.export"]);
        }
        let actual: BTreeSet<_> = tools
            .iter()
            .map(|tool| {
                assert_eq!(
                    tool.get("inputSchema")
                        .unwrap()
                        .get("type")
                        .and_then(JsonValue::as_str),
                    Some("object")
                );
                tool.get("name").unwrap().as_str().unwrap()
            })
            .collect();
        assert_eq!(actual, expected, "{mode}");
        assert_eq!(tools.len(), expected.len());
        assert!(tools.len() <= 900);
        let canonical = to_json_canonical(result).unwrap();
        let tokens = estimate_tokens(&canonical);
        println!(
            "studio_mcp mode={mode} wire_bytes={wire_bytes} result_bytes={} entries={} estimated_tokens={tokens}",
            canonical.len(),
            tools.len()
        );
        assert!(wire_bytes > canonical.len());
        if mode != "model" {
            assert!(tokens <= 900, "{mode} used ~{tokens} tokens");
        }
        if mode == "default" {
            default_result = Some(canonical);
        } else if mode == "restricted" {
            assert_eq!(default_result.as_ref(), Some(&canonical));
            let cad = c.run_verb_reply("help", &["cad"]);
            assert!(cad.contains("cad_new") && !cad.contains("cad_part_export_step"));
            assert!(
                !c.run_verb_reply("help", &["iw8"])
                    .contains("fluid_sim_bridge")
            );
        }
        for verb in ["cad_part_export_step", "fluid_sim_bridge", "sim_fluid"] {
            let (code, _) = c.call_tool_rpc_error(
                TOOL_RUN_VERB,
                json_obj(vec![("verb", s(verb)), ("args", str_array(&["denied"]))]),
            );
            assert_eq!(code, POLICY_DENIED, "{mode} {verb}");
        }
        assert_eq!(c.commands_used(), 0);
        assert!(!scratch.out.exists());
        c.close();
    }
}
