//! Both standalone policies advertise the modeling tools. Only the grant can authorize edits.
mod common;
use agent_api::{JsonValue, PermissionScope, mcp::json_obj};
use agent_model::{BrepBackend, diff::estimate_tokens, mcp::POLICY_DENIED};
use common::{Client, get, s, text};

#[test]
fn standalone_discovery_and_effects_are_distinct_from_the_studio_bridge() {
    let mut read = Client::new(BrepBackend::Faceted, &[PermissionScope::ReadOnly], None);
    let mut edit = Client::new(
        BrepBackend::Faceted,
        &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
        None,
    );
    for c in [&mut read, &mut edit] {
        let init = c.rpc(
            "initialize",
            json_obj(vec![("protocolVersion", s("2025-06-18"))]),
        );
        assert!(init.get("result").is_some(), "{init:?}");
        let result = c.rpc("tools/list", json_obj(vec![]));
        let catalog = get(&result, &["result"]);
        let tools = get(catalog, &["tools"]).as_array().unwrap();
        let names = tools
            .iter()
            .map(|t| {
                assert_eq!(get(t, &["inputSchema", "type"]).as_str(), Some("object"));
                get(t, &["name"]).as_str().unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(names, ["eval", "inspect", "tx", "export", "asset_gen"]);
        let json = text(catalog);
        let tokens = estimate_tokens(&json);
        eprintln!(
            "standalone {:?} entries={} bytes={} estimated_tokens={tokens}",
            c.server.config().scopes,
            tools.len(),
            json.len()
        );
        assert!(tokens <= 880);
        assert_eq!(c.server.session().rev(), 0);
    }
    let args = json_obj(vec![("code", s("panel = box(1,2,3)"))]);
    let (code, kind) = read.tool_rpc_error("eval", args.clone());
    assert_eq!((code, kind.as_str()), (POLICY_DENIED, "policy_denied"));
    let (diff, err) = edit.tool("eval", args);
    assert!(
        !err && get(&diff, &["ok"]) == &JsonValue::Bool(true),
        "{diff:?}"
    );
    assert_eq!(get(&diff, &["panel", "volume_mm3"]).as_f64(), Some(6.0));
    assert_eq!(edit.server.session().rev(), 1);
    assert!(edit.server.session().part("panel").is_some());
    assert!(read.server.session().part("panel").is_none());
    assert_eq!(read.server.session().rev(), 0);
}
