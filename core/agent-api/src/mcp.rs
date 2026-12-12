//! Shared JSON-RPC 2.0 and MCP stdio framing helpers (`core/agent-api`).
//!
//! Pure `foundation::json` transport/protocol utilities with zero domain dependencies.

use foundation::json::{parse_json, to_json_compact, JsonValue};
use std::collections::BTreeMap;

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

/// Supported MCP protocol versions, newest last.
pub const MCP_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpToolSpec {
    pub name: &'static str,
    pub description: &'static str,
}

pub fn json_obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    let mut map = BTreeMap::new();
    for (k, v) in entries {
        map.insert(k.to_owned(), v);
    }
    JsonValue::Object(map)
}

pub fn parse_rpc_line(line: &str) -> Result<JsonValue, String> {
    parse_json(line).map_err(|e| format!("JSON parse error: {e}"))
}

pub fn rpc_result(id: JsonValue, result: JsonValue) -> String {
    let payload = json_obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", id),
        ("result", result),
    ]);
    to_json_compact(&payload).unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"encode failed\"}}".into())
}

pub fn rpc_error(id: JsonValue, code: i64, message: &str, data: Option<JsonValue>) -> String {
    let mut err_entries = vec![
        ("code", JsonValue::Int(code)),
        ("message", JsonValue::String(message.to_owned())),
    ];
    if let Some(d) = data {
        err_entries.push(("data", d));
    }
    let payload = json_obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", id),
        ("error", json_obj(err_entries)),
    ]);
    to_json_compact(&payload).unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"encode failed\"}}".into())
}

pub fn negotiate_mcp_version(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|v| MCP_VERSIONS.iter().copied().find(|&c| c == v))
        .unwrap_or(MCP_VERSIONS[MCP_VERSIONS.len() - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_round_trip_uses_foundation_json() {
        let parsed = parse_rpc_line(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#).unwrap();
        let id = parsed.get("id").cloned().unwrap_or(JsonValue::Null);
        let out = rpc_result(id, json_obj(vec![("ok", JsonValue::Bool(true))]));
        let reparsed = parse_json(&out).unwrap();
        assert_eq!(reparsed.get("id").and_then(JsonValue::as_i64), Some(7));
        assert_eq!(
            reparsed.get("result").and_then(|r| r.get("ok")).and_then(JsonValue::as_bool),
            Some(true)
        );
    }

    #[test]
    fn negotiate_falls_back_to_newest() {
        assert_eq!(negotiate_mcp_version(Some("2025-03-26")), "2025-03-26");
        assert_eq!(negotiate_mcp_version(Some("unknown")), "2025-11-25");
        assert_eq!(negotiate_mcp_version(None), "2025-11-25");
    }
}
