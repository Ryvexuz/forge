//! Exercise the open-part action through the actual Studio protocol, including a cold open.
#[path = "agent_protocol/client.rs"]
pub mod client;
use agent_api::mcp::json_obj;
use brep_kernel::occt_native::{OcctMassProps, OcctShape};
use client::{AgentSessionClient, Scratch, s, str_array};
use desktop_studio::agent_stdio::{BUDGET_EXCEEDED, POLICY_DENIED};
use desktop_studio::agent_studio_tools::{TOOL_OPEN_PROJECT, TOOL_RUN_VERB, TOOL_SAVE_PROJECT};
use std::{fs, path::Path};

const STEP: &str = "cad_part_export_step";

fn height(c: &mut AgentSessionClient) -> f64 {
    c.run_verb_reply("cad_dimensions", &[])
        .split(';')
        .find_map(|token| token.strip_prefix("h="))
        .unwrap()
        .parse()
        .unwrap()
}

fn read_part(path: &Path, height: f64) -> OcctMassProps {
    let import = OcctShape::from_step_file(path, true).unwrap();
    assert_eq!(import.root_count, 1);
    assert_eq!(import.file_unit, "millimetre");
    assert!(import.shape.is_valid().unwrap());
    assert_eq!(import.shape.counts().unwrap().solids, 1);
    let mass = import.shape.mass_properties().unwrap();
    assert!((mass.bbox_max[2] - mass.bbox_min[2] - height).abs() < 1e-4);
    assert!(mass.volume_mm3.is_finite() && mass.volume_mm3 > 0.0);
    mass
}

fn verb_error(c: &mut AgentSessionClient, name: &str, path: &str) -> i64 {
    c.call_tool_rpc_error(
        TOOL_RUN_VERB,
        json_obj(vec![("verb", s(name)), ("args", str_array(&[path]))]),
    )
    .0
}

#[test]
fn a_saved_edit_and_a_fresh_agent_export_the_same_solid() {
    let scratch = Scratch::new("step");
    let out = scratch.out.to_str().unwrap();
    let args = ["--agent", "--mcp", "--grant", "scene_mutate", "--out", out];
    let mut first = AgentSessionClient::spawn(&scratch, &args);
    first.initialize();
    assert!(
        first
            .run_verb_reply("help", &[STEP])
            .contains("write_output")
    );
    first.run_verb_ok("switch_mode", &["cad"]);
    first.run_verb_ok("cad_new", &["occt_chamfered_block"]);
    let original = height(&mut first);
    let before = "part before.step";
    let after = "editor's new part.step";
    first.run_verb_ok(STEP, &[before]);
    let small = read_part(&scratch.out.join(before), original);
    first.run_verb_ok("cad_edit", &["h", &(original * 2.0).to_string()]);
    first.run_verb_ok(STEP, &[after]);
    let large = read_part(&scratch.out.join(after), original * 2.0);
    assert!((large.volume_mm3 - 2.0 * small.volume_mm3).abs() < 1e-6 * large.volume_mm3);
    let incumbent = fs::read(scratch.out.join(before)).unwrap();
    assert!(
        first
            .run_verb_failed(STEP, &[before])
            .contains("refusing to overwrite")
    );
    assert_eq!(fs::read(scratch.out.join(before)).unwrap(), incumbent);
    assert_eq!(
        verb_error(&mut first, STEP, "../outside.step"),
        POLICY_DENIED
    );
    first.call_tool_ok(TOOL_SAVE_PROJECT, json_obj(vec![("path", s("part study"))]));
    assert_eq!(first.commands_used(), 7);
    first.close();

    let mut second = AgentSessionClient::spawn(&scratch, &args);
    second.initialize();
    assert!(
        second
            .run_verb_failed(STEP, &["no part.step"])
            .contains("no CAD part")
    );
    assert!(!scratch.out.join("no part.step").exists());
    second.call_tool_ok(
        TOOL_OPEN_PROJECT,
        json_obj(vec![("path", s("part study.bssession"))]),
    );
    assert_eq!(height(&mut second), original * 2.0);
    second.run_verb_ok(STEP, &["restored.step"]);
    let restored = read_part(&scratch.out.join("restored.step"), original * 2.0);
    assert!((restored.volume_mm3 - large.volume_mm3).abs() < 1e-6 * large.volume_mm3);
    assert_eq!(second.commands_used(), 3);
    second.close();
    scratch.assert_contained_in_out();
}

#[test]
fn deny_or_exhaustion_prevents_publication_before_dispatch() {
    let scratch = Scratch::new("step-budget");
    let out = scratch.out.to_str().unwrap();
    for (option, value, expected) in [
        ("--deny", STEP, POLICY_DENIED),
        ("--max-commands", "1", BUDGET_EXCEEDED),
    ] {
        let mut c = AgentSessionClient::spawn(
            &scratch,
            &[
                "--agent",
                "--mcp",
                "--grant",
                "scene_mutate",
                "--out",
                out,
                option,
                value,
            ],
        );
        c.initialize();
        c.run_verb_ok("cad_new", &["occt_chamfered_block"]);
        let h = height(&mut c);
        assert_eq!(verb_error(&mut c, STEP, "denied.step"), expected);
        assert_eq!(height(&mut c), h);
        assert_eq!(c.commands_used(), 1);
        assert!(!scratch.out.join("denied.step").exists());
        c.close();
    }
    scratch.assert_contained_in_out();
}
