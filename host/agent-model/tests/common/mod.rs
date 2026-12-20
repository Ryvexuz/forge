//! Shared helpers for agent-model integration tests.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_api::mcp::json_obj;
use agent_api::{JsonValue, PermissionScope, parse_json};
use agent_model::{BrepBackend, McpServer, ModelSession, ServerConfig, SessionConfig};

/// A flanged plate with four through holes, a flush-mounted flange, a boss and a bore.
pub const FLANGED_PLATE: &str = "\
# flanged plate with holes
units mm
kernel brep
plate = box(80, 50, 8)
  | holes(d=6.6, at=[(10,10), (70,10), (10,40), (70,40)], through=true)
flange = box(80, 8, 30, at=(0, 0, 8))
part = plate | union(flange)
boss = cylinder(d=24, h=20, at=(40, 30, 7.99))
part = part | union(boss) | holes(d=10, at=[(40, 30)])
name(part, \"flanged_plate\")
";

/// Backends every brep test runs on: OCCT when the bridge loads (auto) and the faceted fallback.
pub fn backends() -> Vec<BrepBackend> {
    vec![BrepBackend::Auto, BrepBackend::Faceted]
}

pub fn session(backend: BrepBackend) -> ModelSession {
    ModelSession::new(SessionConfig {
        brep_backend: backend,
        ..SessionConfig::default()
    })
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Fresh, empty directory under the Forge scratch root.
pub fn scratch(name: &str) -> PathBuf {
    let base = foundation::native::resolve_scratch_dir(Some(Path::new(env!("CARGO_MANIFEST_DIR"))));
    let dir = base.join(format!(
        "agent-model-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

pub fn s(v: &str) -> JsonValue {
    JsonValue::String(v.to_string())
}

pub fn get<'a>(v: &'a JsonValue, path: &[&str]) -> &'a JsonValue {
    let mut cur = v;
    for k in path {
        cur = cur
            .get(k)
            .unwrap_or_else(|| panic!("missing `{k}` in {}", text(v)));
    }
    cur
}

pub fn text(v: &JsonValue) -> String {
    agent_api::to_json_canonical(v).unwrap_or_default()
}

pub fn f(v: &JsonValue) -> f64 {
    v.as_f64()
        .unwrap_or_else(|| panic!("not a number: {}", text(v)))
}

/// In-process MCP client speaking JSON-RPC lines to [`McpServer`].
pub struct Client {
    pub server: McpServer,
    next_id: i64,
}

impl Client {
    pub fn new(backend: BrepBackend, scopes: &[PermissionScope], out: Option<PathBuf>) -> Self {
        let cfg = ServerConfig {
            scopes: scopes.iter().copied().collect(),
            deny: Default::default(),
            out_root: out,
            create_out_root: false,
        };
        Self {
            server: McpServer::new(session(backend), cfg),
            next_id: 1,
        }
    }

    /// Client with `initialize` already done, `scene_mutate` granted and an export root.
    pub fn ready(backend: BrepBackend, out: Option<PathBuf>) -> Self {
        let mut c = Self::new(
            backend,
            &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
            out,
        );
        let r = c.rpc(
            "initialize",
            json_obj(vec![("protocolVersion", s("2025-06-18"))]),
        );
        assert!(r.get("result").is_some(), "initialize failed: {}", text(&r));
        c
    }

    /// Sends one request line; returns the parsed response object.
    pub fn rpc(&mut self, method: &str, params: JsonValue) -> JsonValue {
        let id = self.next_id;
        self.next_id += 1;
        let req = json_obj(vec![
            ("jsonrpc", s("2.0")),
            ("id", JsonValue::Int(id)),
            ("method", s(method)),
            ("params", params),
        ]);
        let line = self
            .server
            .handle_line(&text(&req))
            .expect("request with id gets a reply");
        let resp = parse_json(&line).expect("reply is JSON");
        assert_eq!(resp.get("id").and_then(JsonValue::as_i64), Some(id));
        resp
    }

    /// Calls a tool; returns `(structuredContent, isError)`. Panics on JSON-RPC errors.
    pub fn tool(&mut self, name: &str, args: JsonValue) -> (JsonValue, bool) {
        let resp = self.rpc(
            "tools/call",
            json_obj(vec![("name", s(name)), ("arguments", args)]),
        );
        let result = resp
            .get("result")
            .unwrap_or_else(|| panic!("tools/call {name} returned an RPC error: {}", text(&resp)));
        let is_error = get(result, &["isError"]).as_bool().unwrap_or(true);
        let content = get(result, &["content"]).as_array().expect("content array");
        let body = content[0]
            .get("text")
            .and_then(JsonValue::as_str)
            .expect("text content");
        let parsed = parse_json(body).expect("tool text is JSON");
        assert_eq!(&parsed, get(result, &["structuredContent"]));
        (parsed, is_error)
    }

    /// Calls a tool expecting a JSON-RPC error; returns `(code, data.code)`.
    pub fn tool_rpc_error(&mut self, name: &str, args: JsonValue) -> (i64, String) {
        let resp = self.rpc(
            "tools/call",
            json_obj(vec![("name", s(name)), ("arguments", args)]),
        );
        let err = resp
            .get("error")
            .unwrap_or_else(|| panic!("expected an RPC error, got {}", text(&resp)));
        (
            get(err, &["code"]).as_i64().unwrap_or(0),
            err.get("data")
                .and_then(|d| d.get("code"))
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
        )
    }

    pub fn eval(&mut self, code: &str) -> (JsonValue, bool) {
        self.tool("eval", json_obj(vec![("code", s(code))]))
    }
}

/// Parses a binary STL; returns `(triangle count, signed volume mm^3)` after structural checks.
pub fn check_binary_stl(bytes: &[u8]) -> (usize, f64) {
    assert!(bytes.len() >= 84, "STL shorter than its header");
    let n = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
    assert!(n > 0, "STL has no facets");
    assert_eq!(bytes.len(), 84 + 50 * n, "STL size matches its facet count");
    let rd =
        |o: usize| f32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]) as f64;
    let mut vol6 = 0.0;
    for i in 0..n {
        let base = 84 + 50 * i;
        let vals: Vec<f64> = (0..12).map(|k| rd(base + 4 * k)).collect();
        assert!(
            vals.iter().all(|x| x.is_finite()),
            "STL facet {i} has non-finite values"
        );
        let nl = (vals[0] * vals[0] + vals[1] * vals[1] + vals[2] * vals[2]).sqrt();
        assert!(
            (nl - 1.0).abs() < 1e-3,
            "STL facet {i} normal is not unit ({nl})"
        );
        let a = [vals[3], vals[4], vals[5]];
        let b = [vals[6], vals[7], vals[8]];
        let c = [vals[9], vals[10], vals[11]];
        vol6 += a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
            + a[2] * (b[0] * c[1] - b[1] * c[0]);
    }
    (n, vol6 / 6.0)
}

/// Validates STEP bytes by reading them back: with OCCT when the bridge loads, and with
/// Forge's own STEP reader for faceted (planar) output. Returns the read-back volume (mm^3).
pub fn check_step(bytes: &[u8], faceted: bool) -> f64 {
    let text = std::str::from_utf8(bytes).expect("STEP is ASCII");
    assert!(text.starts_with("ISO-10303-21;"), "STEP header");
    assert!(text.contains("MANIFOLD_SOLID_BREP"), "STEP has a solid");
    assert!(
        text.trim_end().ends_with("END-ISO-10303-21;"),
        "STEP trailer"
    );
    let mut volume = None;
    if faceted {
        let cfg = agent_model::kernel::faceted::faceted_config().unwrap();
        let rep =
            brep_kernel::step::import_step_solid(text, &cfg).expect("Forge STEP reader accepts it");
        volume = Some(rep.solid.mass_properties().unwrap().volume_mm3);
    }
    if agent_model::kernel::occt::available() {
        let imp = brep_kernel::occt_native::OcctShape::from_step_bytes(bytes, true)
            .expect("OCCT STEP reader accepts it as a closed solid");
        assert!(imp.shape.is_valid().unwrap(), "OCCT: shape valid");
        let v = imp.shape.mass_properties().unwrap().volume_mm3;
        if let Some(prev) = volume {
            assert!(
                (prev - v).abs() <= 1e-6 * prev.abs().max(1.0),
                "readers agree: {prev} vs {v}"
            );
        }
        volume = Some(v);
    }
    volume.expect("at least one STEP reader ran")
}
