//! Cross-layer Wave 3 asset-generation end-to-end tests.
//!
//! Exercises the whole stack together:
//! - `agent-api`: `AssetGenRegistry`, offline fallback, and the Diffusers HTTP adapter talking to
//!   a real loopback TCP/HTTP server in this process;
//! - `desktop-studio`: the asset-gen panel controller (actions, snapshots, offline banner) and the
//!   workspace artifact importer;
//! - `agent-model`: the MCP server's compact `asset_gen` tool over newline-delimited JSON-RPC
//!   (`initialize`, `tools/list`, `tools/call`) with its `--out` root and permission policy,
//!   whose saved artifacts are then imported into the studio workspace.

use crate::scratch;

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use agent_api::PermissionScope;
use agent_api::asset_gen::adapters::base64_encode;
use agent_api::asset_gen::{
    AssetGenArtifactKind, AssetGenHealthState, AssetGenJobId, AssetGenJobState, AssetGenRegistry,
    DiffusersAdapter, DiffusersConfig, FallbackPolicy, OFFLINE_PROVIDER_ID, sha256_hex,
};
use agent_api::mcp::{INVALID_PARAMS, json_obj};
use agent_model::asset_gen_tools::{ASSET_GEN_OPS, TOOL_ASSET_GEN};
use agent_model::mcp::POLICY_DENIED;
use agent_model::{McpServer, ModelSession, ServerConfig, SessionConfig};
use desktop_studio::asset_gen::{
    ArtifactImportError, ArtifactImporter, AssetGenPanelAction, AssetGenPanelEvent,
    AssetGenPanelTab, AssetGenStudioController, SavedArtifactRef, StudioImportTarget,
};
use foundation::json::{JsonValue, parse_json, to_json_compact};

const PROVIDER_ID: &str = "diffusers-loopback";
const GEN_JOB_ID: &str = "e2e-gen-1";
const MESH_JOB_ID: &str = "e2e-mesh-1";
/// A minimal well-formed PNG signature + IHDR chunk header + IEND marker.
const PNG_BYTES: &[u8] =
    b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x40\x00\x00\x00\x40\x08\x06\x00\x00\x00e2e-pixels\x00\x00\x00\x00IEND\xaeB`\x82";
/// A GLB 2.0 header (magic, version 2, total length 20) plus 8 payload bytes.
const GLB_BYTES: &[u8] = b"glTF\x02\x00\x00\x00\x14\x00\x00\x00mesh-e2e";

// ---------------------------------------------------------------------------------------------
// Loopback Diffusers-compatible HTTP server
// ---------------------------------------------------------------------------------------------

struct Captured {
    method: String,
    target: String,
    body: String,
}

/// A real TCP listener on 127.0.0.1 speaking the Diffusers adapter's HTTP/1.1 JSON protocol.
///
/// `generate_image` is asynchronous (the submit answers `queued`, a later `GET /v1/jobs/<id>`
/// answers `completed` with the PNG artifact); `image_to_3d` completes synchronously with a GLB.
struct LoopbackDiffusers {
    addr: String,
    shutdown: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<Captured>>>,
    handle: Option<JoinHandle<()>>,
}

impl LoopbackDiffusers {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback server");
        let addr = format!(
            "127.0.0.1:{}",
            listener.local_addr().expect("loopback local_addr").port()
        );
        let shutdown = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (shutdown_bg, requests_bg) = (Arc::clone(&shutdown), Arc::clone(&requests));
        let handle = thread::spawn(move || {
            for stream in listener.incoming() {
                if shutdown_bg.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let Some(req) = read_request(&stream) else {
                    continue;
                };
                let response = respond(&req);
                requests_bg
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(req);
                let mut writer = stream;
                let _ = writer.write_all(&response);
                let _ = writer.flush();
            }
        });
        Self {
            addr,
            shutdown,
            requests,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<(String, String, String)> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|r| (r.method.clone(), r.target.clone(), r.body.clone()))
            .collect()
    }
}

impl Drop for LoopbackDiffusers {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Ok(addr) = self.addr.parse() {
            let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_request(stream: &TcpStream) -> Option<Captured> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).ok()? == 0 {
        return None;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body).ok()?;
    Some(Captured {
        method,
        target,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn artifact_entry(id: &str, kind: &str, mime: &str, filename: &str, bytes: &[u8]) -> String {
    format!(
        r#"{{"id":"{id}","kind":"{kind}","mime_type":"{mime}","filename":"{filename}","data_base64":"{}","sha256_hex":"{}","width":64,"height":64}}"#,
        base64_encode(bytes),
        sha256_hex(bytes)
    )
}

fn respond(req: &Captured) -> Vec<u8> {
    let png = || {
        artifact_entry(
            "png-1",
            "image_png",
            "image/png",
            "generated.png",
            PNG_BYTES,
        )
    };
    let (status, body) = match (req.method.as_str(), req.target.as_str()) {
        ("GET", "/health") => (
            "200 OK",
            r#"{"status":"healthy","active_jobs":0,"message":"loopback ready"}"#.to_owned(),
        ),
        ("POST", "/v1/generate_image") => (
            "200 OK",
            format!(
                r#"{{"job_id":"{GEN_JOB_ID}","status":"queued","seed_used":42,"artifacts":[]}}"#
            ),
        ),
        ("GET", target) if target == format!("/v1/jobs/{GEN_JOB_ID}") => (
            "200 OK",
            format!(
                r#"{{"job_id":"{GEN_JOB_ID}","operation":"generate_image","status":"completed","progress":1.0,"message":"done","artifacts":[{}]}}"#,
                png()
            ),
        ),
        ("POST", target) if target == format!("/v1/jobs/{GEN_JOB_ID}/cancel") => (
            "200 OK",
            format!(
                r#"{{"job_id":"{GEN_JOB_ID}","operation":"generate_image","status":"cancelled"}}"#
            ),
        ),
        ("POST", "/v1/image_to_3d") => (
            "200 OK",
            format!(
                r#"{{"job_id":"{MESH_JOB_ID}","status":"completed","artifacts":[{}]}}"#,
                artifact_entry(
                    "glb-1",
                    "mesh_glb",
                    "model/gltf-binary",
                    "crate.glb",
                    GLB_BYTES
                )
            ),
        ),
        _ => ("404 Not Found", r#"{"error":"not found"}"#.to_owned()),
    };
    let mut raw = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(body.as_bytes());
    raw
}

fn unused_loopback_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("ephemeral local_addr").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

fn diffusers_registry(base_url: String) -> AssetGenRegistry {
    let mut registry = AssetGenRegistry::with_offline_default();
    registry.register(Box::new(DiffusersAdapter::new(DiffusersConfig::http(
        PROVIDER_ID,
        base_url,
    ))));
    registry
        .set_active(PROVIDER_ID)
        .expect("activate loopback diffusers");
    registry
}

// ---------------------------------------------------------------------------------------------
// Scratch directories and MCP JSON-RPC helpers
// ---------------------------------------------------------------------------------------------

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(prefix: &str) -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            prefix,
        ))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn compact(value: &JsonValue) -> String {
    to_json_compact(value).expect("serialize JSON")
}

fn s(value: &str) -> JsonValue {
    JsonValue::String(value.to_owned())
}

fn get<'a>(value: &'a JsonValue, path: &[&str]) -> &'a JsonValue {
    path.iter().fold(value, |v, key| {
        v.get(key)
            .unwrap_or_else(|| panic!("missing key {key:?} in {}", compact(value)))
    })
}

fn rpc_line(id: i64, method: &str, params: JsonValue) -> String {
    compact(&json_obj(vec![
        ("jsonrpc", s("2.0")),
        ("id", JsonValue::Int(id)),
        ("method", s(method)),
        ("params", params),
    ]))
}

fn call_line(id: i64, args: JsonValue) -> String {
    rpc_line(
        id,
        "tools/call",
        json_obj(vec![("name", s(TOOL_ASSET_GEN)), ("arguments", args)]),
    )
}

fn mcp_server(
    scopes: &[PermissionScope],
    deny: &[&str],
    out_root: Option<&Path>,
    registry: AssetGenRegistry,
) -> McpServer {
    let cfg = ServerConfig {
        scopes: scopes.iter().copied().collect(),
        deny: deny
            .iter()
            .map(|d| (*d).to_owned())
            .collect::<BTreeSet<_>>(),
        out_root: out_root.map(Path::to_path_buf),
        create_out_root: false,
    };
    McpServer::new(ModelSession::new(SessionConfig::default()), cfg)
        .with_asset_gen_registry(registry)
}

/// Feeds `lines` through the server's newline-delimited stdio loop and returns each reply.
fn serve_lines(server: &mut McpServer, lines: &[String]) -> Vec<JsonValue> {
    let input = lines.iter().map(|l| format!("{l}\n")).collect::<String>();
    let mut output = Vec::new();
    server
        .serve(Cursor::new(input.into_bytes()), &mut output)
        .expect("serve stdio loop");
    String::from_utf8(output)
        .expect("replies are UTF-8")
        .lines()
        .map(|line| parse_json(line).expect("reply is JSON"))
        .collect()
}

/// `(structuredContent, isError)` of a `tools/call` reply; panics on a JSON-RPC error.
fn tool_result(reply: &JsonValue) -> (&JsonValue, bool) {
    let result = reply
        .get("result")
        .unwrap_or_else(|| panic!("expected a tool result, got {}", compact(reply)));
    let structured = get(result, &["structuredContent"]);
    let text = get(result, &["content"]).as_array().expect("content array")[0]
        .get("text")
        .and_then(JsonValue::as_str)
        .expect("text content");
    assert_eq!(&parse_json(text).expect("tool text is JSON"), structured);
    (
        structured,
        get(result, &["isError"]).as_bool() == Some(true),
    )
}

/// `(error.code, error.data.code)` of a JSON-RPC error reply.
fn rpc_error(reply: &JsonValue) -> (i64, String) {
    let err = reply
        .get("error")
        .unwrap_or_else(|| panic!("expected an RPC error, got {}", compact(reply)));
    (
        get(err, &["code"]).as_i64().unwrap_or(0),
        err.get("data")
            .and_then(|d| d.get("code"))
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned(),
    )
}

fn initialize_line() -> String {
    rpc_line(
        1,
        "initialize",
        json_obj(vec![("protocolVersion", s("2025-06-18"))]),
    )
}

// ---------------------------------------------------------------------------------------------
// (a) + (d): studio panel -> registry -> loopback Diffusers -> workspace import
// ---------------------------------------------------------------------------------------------

#[test]
fn studio_panel_generates_through_loopback_diffusers_and_imports_into_workspace() {
    let server = LoopbackDiffusers::start();
    let staging = ScratchDir::new("asset-gen-e2e-studio");

    let mut studio = AssetGenStudioController::with_registry(diffusers_registry(server.base_url()));
    studio.set_staging_dir(Some(staging.path().to_path_buf()));

    let snap = studio.snapshot();
    assert_eq!(snap.active_provider_badge.id, PROVIDER_ID);
    assert_eq!(snap.active_provider_badge.kind, "diffusers");
    assert_eq!(
        snap.active_provider_badge.health_state,
        AssetGenHealthState::Healthy
    );
    assert_eq!(
        snap.offline_banner, None,
        "healthy loopback provider shows no offline banner"
    );
    assert!(
        snap.providers
            .iter()
            .any(|p| p.id == PROVIDER_ID && p.is_active),
        "loopback provider is listed as active: {:?}",
        snap.providers
    );

    for action in [
        AssetGenPanelAction::SelectTab(AssetGenPanelTab::GenerateImage),
        AssetGenPanelAction::SetPrompt("weathered sandstone tile".to_owned()),
        AssetGenPanelAction::SetResolution {
            width: 64,
            height: 64,
        },
        AssetGenPanelAction::SetSeed(Some(42)),
    ] {
        assert_eq!(studio.dispatch(action), AssetGenPanelEvent::StateUpdated);
    }
    assert!(studio.snapshot().can_submit);

    let job_id = AssetGenJobId::from(GEN_JOB_ID.to_owned());
    assert_eq!(
        studio.dispatch(AssetGenPanelAction::Submit),
        AssetGenPanelEvent::JobSubmitted {
            job_id: job_id.clone(),
            state: AssetGenJobState::Queued,
        }
    );
    let queued = &studio.snapshot().jobs[0];
    assert_eq!(queued.status_badge, "Queued");
    assert_eq!(queued.importable_artifact_count, 0);
    assert!(queued.cancellable);

    assert_eq!(
        studio.dispatch(AssetGenPanelAction::PollJobs),
        AssetGenPanelEvent::JobsPolled { updated_count: 1 }
    );
    let snap = studio.snapshot();
    let row = &snap.jobs[0];
    assert_eq!(row.job_id, job_id);
    assert_eq!(row.provider_id, PROVIDER_ID);
    assert_eq!(row.state, AssetGenJobState::Succeeded);
    assert_eq!(row.progress_percent, 100);
    assert_eq!(row.artifact_filenames, ["generated.png"]);
    assert!(!row.cancellable);

    // The adapter really spoke HTTP to the loopback server with the panel's draft.
    let requests = server.requests();
    let submit = requests
        .iter()
        .find(|(m, t, _)| m == "POST" && t == "/v1/generate_image")
        .expect("generate_image request reached the loopback server");
    let payload = parse_json(&submit.2).expect("request body is JSON");
    assert_eq!(
        get(&payload, &["prompt"]).as_str(),
        Some("weathered sandstone tile")
    );
    assert_eq!(get(&payload, &["width"]).as_i64(), Some(64));
    assert!(
        requests
            .iter()
            .any(|(m, t, _)| m == "GET" && t == &format!("/v1/jobs/{GEN_JOB_ID}")),
        "poll reached the loopback job endpoint"
    );

    // (d) Import into the material workspace through the panel action.
    let event = studio.dispatch(AssetGenPanelAction::ImportArtifact {
        job_id: job_id.clone(),
        artifact_index: 0,
        target_workspace: StudioImportTarget::MaterialTexture,
    });
    let AssetGenPanelEvent::ArtifactImported(record) = event else {
        panic!("expected ArtifactImported, got {event:?}");
    };
    assert_eq!(record.job_id, job_id);
    assert_eq!(record.kind, AssetGenArtifactKind::ImagePng);
    assert_eq!(
        record.asset_uri,
        "assetdb://generated/material_texture/generated.png"
    );
    assert_eq!(record.sha256_hex, sha256_hex(PNG_BYTES));
    assert_eq!(record.byte_len, PNG_BYTES.len());
    let saved = record.saved_path.clone().expect("staged into workspace");
    assert_eq!(
        saved,
        staging
            .path()
            .join("material_texture")
            .join("generated.png")
    );
    assert_eq!(fs::read(&saved).expect("read staged artifact"), PNG_BYTES);

    let snap = studio.snapshot();
    assert_eq!(snap.imported_assets, std::slice::from_ref(&record));
    assert_eq!(snap.jobs[0].imported_target.as_ref(), Some(&record));
    assert_eq!(snap.last_error, None);
    assert!(
        snap.last_notice
            .as_deref()
            .is_some_and(|n| n.contains("Material Texture"))
    );
    let json = compact(&snap.to_json());
    assert!(json.contains("assetdb://generated/material_texture/generated.png"));

    // A PNG cannot land in the CAD reference workspace; the panel reports it without panicking.
    let event = studio.dispatch(AssetGenPanelAction::ImportArtifact {
        job_id,
        artifact_index: 0,
        target_workspace: StudioImportTarget::CadReference,
    });
    assert!(matches!(event, AssetGenPanelEvent::Error(ref m) if m.contains("cad_reference")));
    assert_eq!(studio.snapshot().imported_assets.len(), 1);
}

// ---------------------------------------------------------------------------------------------
// Distinct provider registrations with the same provider-native job ID.
// ---------------------------------------------------------------------------------------------

fn two_services() -> (
    LoopbackDiffusers,
    LoopbackDiffusers,
    AssetGenStudioController,
) {
    let first = LoopbackDiffusers::start();
    let second = LoopbackDiffusers::start();
    let mut registry = diffusers_registry(first.base_url());
    registry.register(Box::new(DiffusersAdapter::new(DiffusersConfig::http(
        "other",
        second.base_url(),
    ))));
    let mut studio = AssetGenStudioController::with_registry(registry);
    studio.draft_mut().prompt = "first".into();
    (first, second, studio)
}

#[test]
fn ambiguous_provider_job_cannot_stage_import_cancel_or_send_the_wrong_source() {
    let (first, second, mut studio) = two_services();
    let staging = ScratchDir::new("asset-gen-ambiguous");
    studio.set_staging_dir(Some(staging.path().to_path_buf()));
    let id = studio.submit_active_tab().unwrap();
    studio.poll_active_jobs();
    assert_eq!(studio.jobs()[0].artifacts[0].bytes, PNG_BYTES);
    studio.select_provider("other").unwrap();
    studio.draft_mut().prompt = "second".into();
    let submitted = studio.dispatch(AssetGenPanelAction::Submit);
    assert_eq!(studio.jobs()[1].job_id, id);
    assert_eq!(studio.jobs()[1].state, AssetGenJobState::Queued);
    let before = (first.requests(), second.requests());

    let imported = studio.import_artifact(&id, 0, StudioImportTarget::MaterialTexture);
    let cancelled = studio.cancel_job(&id);
    let mut app = desktop_studio::DesktopStudioApp::new_cpu_preview();
    *app.asset_gen_mut() = studio;
    let source = app.run_script_text("asset_gen_to_3d last obj");
    assert!(
        imported.unwrap_err().contains("ambiguous"),
        "the first matching PNG must not be staged"
    );
    assert!(cancelled.unwrap_err().message.contains("ambiguous"));
    assert!(source.unwrap_err().contains("ambiguous"));
    assert!(app.asset_gen().imported_assets().is_empty());
    assert!(app.asset_gen().draft().source_image_bytes.is_empty());
    assert!(fs::read_dir(staging.path()).unwrap().next().is_none());
    assert_eq!((first.requests(), second.requests()), before);
    assert_eq!(
        submitted,
        AssetGenPanelEvent::JobSubmitted {
            job_id: id,
            state: AssetGenJobState::Queued,
        }
    );
}

#[test]
fn qualified_cancel_and_import_only_affect_the_selected_provider() {
    let (first, second, mut studio) = two_services();
    let staging = ScratchDir::new("asset-gen-qualified");
    studio.set_staging_dir(Some(staging.path().to_path_buf()));
    let id = studio.submit_active_tab().unwrap();
    studio.select_provider("other").unwrap();
    studio.draft_mut().prompt = "second".into();
    assert_eq!(studio.submit_active_tab().unwrap(), id);
    let first_calls = first.requests();
    studio.cancel_job_for("other", &id).unwrap();
    assert_eq!(studio.jobs()[0].state, AssetGenJobState::Queued);
    assert_eq!(studio.jobs()[1].state, AssetGenJobState::Cancelled);
    assert_eq!(first.requests(), first_calls);
    let second_calls = second.requests();
    assert_eq!(
        second_calls.last().unwrap().1,
        format!("/v1/jobs/{GEN_JOB_ID}/cancel")
    );
    assert_eq!(studio.clear_completed_jobs(), 1);
    studio.poll_active_jobs();
    assert_eq!(studio.jobs()[0].state, AssetGenJobState::Succeeded);
    let target = StudioImportTarget::MaterialTexture;
    let error = studio.import_artifact(&id, 0, target).unwrap_err();
    assert!(error.contains("ambiguous"), "{error}");
    assert!(studio.imported_assets().is_empty());
    let imported = studio
        .import_artifact_for(PROVIDER_ID, &id, 0, target)
        .unwrap();
    assert_eq!(fs::read(imported.saved_path.unwrap()).unwrap(), PNG_BYTES);
    assert_eq!(studio.registry().active_provider_id(), Some("other"));
    assert_eq!(second.requests(), second_calls);
}

#[test]
fn poll_uses_the_provider_recorded_on_each_row() {
    let (first, second, mut studio) = two_services();
    let id = studio.submit_active_tab().unwrap();
    studio.select_provider("other").unwrap();
    studio.draft_mut().prompt = "second".into();
    assert_eq!(studio.submit_active_tab().unwrap(), id);
    studio.poll_active_jobs();
    for (i, (provider, server)) in [(PROVIDER_ID, first), ("other", second)].iter().enumerate() {
        let job = &studio.jobs()[i];
        assert_eq!(job.provider_id, *provider);
        assert_eq!(job.state, AssetGenJobState::Succeeded);
        assert_eq!(job.artifacts[0].bytes, PNG_BYTES);
        let requests = server.requests();
        let polls = requests
            .iter()
            .filter(|(method, target, _)| {
                method == "GET" && target == &format!("/v1/jobs/{GEN_JOB_ID}")
            })
            .count();
        assert_eq!(polls, 1, "{provider}");
    }
}

// ---------------------------------------------------------------------------------------------
// (b): unavailable / unconfigured providers degrade to a clean offline notice
// ---------------------------------------------------------------------------------------------

#[test]
fn unavailable_or_unconfigured_providers_show_offline_notice_without_crashing() {
    // Unconfigured: an empty registry has no active provider at all.
    let mut bare = AssetGenStudioController::with_registry(AssetGenRegistry::new());
    let banner = bare
        .snapshot()
        .offline_banner
        .expect("offline banner when unconfigured");
    assert!(
        banner.contains("no asset-generation provider is selected"),
        "{banner}"
    );
    bare.dispatch(AssetGenPanelAction::SetPrompt("crate".to_owned()));
    assert!(matches!(
        bare.dispatch(AssetGenPanelAction::Submit),
        AssetGenPanelEvent::Error(_)
    ));

    // Default studio: only the built-in offline fallback provider.
    let offline = AssetGenStudioController::new();
    let snap = offline.snapshot();
    assert_eq!(
        snap.active_provider_badge.health_state,
        AssetGenHealthState::Offline
    );
    assert!(
        snap.offline_banner
            .as_deref()
            .is_some_and(|b| b.starts_with("Offline mode"))
    );

    // Unavailable: a configured Diffusers endpoint whose loopback port has no listener.
    let mut registry = diffusers_registry(unused_loopback_url());
    registry.set_fallback_policy(FallbackPolicy::Strict);
    let mut studio = AssetGenStudioController::with_registry(registry);
    let snap = studio.snapshot();
    assert_eq!(snap.active_provider_badge.id, PROVIDER_ID);
    assert_eq!(
        snap.active_provider_badge.health_state,
        AssetGenHealthState::Offline
    );
    let banner = snap
        .offline_banner
        .expect("offline banner for unreachable provider");
    assert!(
        banner.contains(&format!(
            "Provider '{PROVIDER_ID}' is offline or unreachable"
        )),
        "{banner}"
    );
    // Submission stays enabled so the user gets explicit feedback in the queue.
    studio.dispatch(AssetGenPanelAction::SetPrompt("crate".to_owned()));
    assert!(studio.snapshot().can_submit);

    for policy in [FallbackPolicy::Strict, FallbackPolicy::FallbackToOffline] {
        studio.dispatch(AssetGenPanelAction::SetFallbackPolicy(policy));
        let event = studio.dispatch(AssetGenPanelAction::Submit);
        let AssetGenPanelEvent::Error(message) = event else {
            panic!("offline submit under {policy:?} must report an error, got {event:?}");
        };
        assert!(!message.trim().is_empty());
    }
    let snap = studio.snapshot();
    assert_eq!(snap.jobs.len(), 2);
    for row in &snap.jobs {
        assert_eq!(row.state, AssetGenJobState::Failed);
        assert!(
            row.job_id.0.starts_with("offline-"),
            "job id {}",
            row.job_id.0
        );
        assert_eq!(row.importable_artifact_count, 0);
    }
    assert!(snap.last_error.is_some());
    assert!(snap.offline_banner.is_some());

    // Polling and clearing the failed queue keep working.
    assert_eq!(
        studio.dispatch(AssetGenPanelAction::PollJobs),
        AssetGenPanelEvent::JobsPolled { updated_count: 0 }
    );
    assert_eq!(
        studio.dispatch(AssetGenPanelAction::ClearCompleted),
        AssetGenPanelEvent::CompletedCleared { removed_count: 2 }
    );

    // The MCP tool over the same unreachable provider answers a structured offline error and
    // the server keeps serving.
    let mut registry = diffusers_registry(unused_loopback_url());
    registry.set_fallback_policy(FallbackPolicy::Strict);
    let mut mcp = mcp_server(
        &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
        &[],
        None,
        registry,
    );
    let replies = serve_lines(
        &mut mcp,
        &[
            initialize_line(),
            call_line(
                2,
                json_obj(vec![("op", s("generate_image")), ("prompt", s("crate"))]),
            ),
            call_line(3, json_obj(vec![("op", s("health"))])),
        ],
    );
    assert_eq!(replies.len(), 3);
    let (offline_err, is_err) = tool_result(&replies[1]);
    assert!(is_err);
    assert_eq!(get(offline_err, &["ok"]), &JsonValue::Bool(false));
    assert_eq!(
        get(offline_err, &["error", "kind"]).as_str(),
        Some("offline")
    );
    assert!(
        !get(offline_err, &["error", "hint"])
            .as_str()
            .unwrap()
            .trim()
            .is_empty()
    );
    let (health, is_err) = tool_result(&replies[2]);
    assert!(!is_err);
    assert_eq!(
        get(health, &["active_provider_id"]).as_str(),
        Some(PROVIDER_ID)
    );
    assert_eq!(
        get(health, &["selected_health", "state"]).as_str(),
        Some("offline")
    );
}

// ---------------------------------------------------------------------------------------------
// (c) + (d): agent-model MCP `asset_gen` with `--out` and policy -> studio workspace import
// ---------------------------------------------------------------------------------------------

#[test]
fn mcp_asset_gen_tool_writes_under_out_and_studio_imports_saved_artifacts() {
    let server = LoopbackDiffusers::start();
    let out = ScratchDir::new("asset-gen-e2e-out");
    let workspace = ScratchDir::new("asset-gen-e2e-workspace");
    let grant = [PermissionScope::ReadOnly, PermissionScope::SceneMutate];

    // Policy: the default read-only grant and `--deny asset_gen` both refuse generation, and a
    // scene_mutate grant without `--out` refuses filesystem writes.
    let generate_save = |id: i64, rel: &str| {
        call_line(
            id,
            json_obj(vec![
                ("op", s("generate_image")),
                ("prompt", s("mossy crate")),
                ("width", JsonValue::Int(64)),
                ("height", JsonValue::Int(64)),
                ("seed", JsonValue::Int(42)),
                ("save_rel_path", s(rel)),
            ]),
        )
    };
    let refusals = [
        (&[PermissionScope::ReadOnly][..], &[][..], Some(out.path())),
        (&grant[..], &[TOOL_ASSET_GEN][..], Some(out.path())),
        (&grant[..], &[][..], None),
    ];
    for (scopes, deny, out_root) in refusals {
        let mut mcp = mcp_server(
            scopes,
            deny,
            out_root,
            diffusers_registry(server.base_url()),
        );
        let replies = serve_lines(&mut mcp, &[initialize_line(), generate_save(2, "x.png")]);
        assert_eq!(
            rpc_error(&replies[1]),
            (POLICY_DENIED, "policy_denied".to_owned()),
            "scopes {scopes:?} deny {deny:?} out {out_root:?}"
        );
    }
    assert!(
        fs::read_dir(out.path()).unwrap().next().is_none(),
        "refused calls must not write under --out"
    );
    assert!(
        !server.requests().iter().any(|(m, _, _)| m == "POST"),
        "refused calls must not reach the provider"
    );

    // Granted server with --out: tools/list, a traversal refusal, then real generation.
    let mut mcp = mcp_server(
        &grant,
        &[],
        Some(out.path()),
        diffusers_registry(server.base_url()),
    );
    let png_b64 = base64_encode(PNG_BYTES);
    let replies = serve_lines(
        &mut mcp,
        &[
            initialize_line(),
            rpc_line(2, "tools/list", json_obj(vec![])),
            generate_save(3, "../escape.png"),
            generate_save(4, "textures/crate.png"),
            call_line(
                5,
                json_obj(vec![
                    ("op", s("image_to_3d")),
                    ("source_image_base64", s(&png_b64)),
                    ("target_polycount", JsonValue::Int(500)),
                    ("save_rel_path", s("meshes/crate.glb")),
                ]),
            ),
        ],
    );
    assert_eq!(replies.len(), 5);

    let tools = get(&replies[1], &["result", "tools"]).as_array().unwrap();
    let asset_gen = tools
        .iter()
        .find(|t| t.get("name").and_then(JsonValue::as_str) == Some(TOOL_ASSET_GEN))
        .expect("tools/list advertises asset_gen");
    let ops: Vec<&str> = get(asset_gen, &["inputSchema", "properties", "op", "enum"])
        .as_array()
        .unwrap()
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert_eq!(ops, ASSET_GEN_OPS);

    assert_eq!(
        rpc_error(&replies[2]).0,
        INVALID_PARAMS,
        "traversal is refused"
    );
    assert!(!out.path().parent().unwrap().join("escape.png").exists());

    let out_canon = foundation::path::canonicalize(out.path()).unwrap();
    let (generated, is_err) = tool_result(&replies[3]);
    assert!(!is_err, "generate failed: {}", compact(generated));
    assert_eq!(get(generated, &["provider_id"]).as_str(), Some(PROVIDER_ID));
    assert_eq!(get(generated, &["job_id"]).as_str(), Some(GEN_JOB_ID));
    // The provider answered `queued`: the MCP response carries no artifact yet.
    assert_eq!(get(generated, &["state"]).as_str(), Some("queued"));
    assert!(
        get(generated, &["artifacts"])
            .as_array()
            .unwrap()
            .is_empty()
    );

    let (mesh, is_err) = tool_result(&replies[4]);
    assert!(!is_err, "image_to_3d failed: {}", compact(mesh));
    assert_eq!(get(mesh, &["state"]).as_str(), Some("succeeded"));
    let mesh_artifact = &get(mesh, &["artifacts"]).as_array().unwrap()[0];
    assert!(
        mesh_artifact.get("bytes").is_none(),
        "artifact JSON must not embed bytes"
    );
    assert_eq!(
        get(mesh_artifact, &["saved_rel_path"]).as_str(),
        Some("meshes/crate.glb")
    );
    let mesh_path = PathBuf::from(get(mesh_artifact, &["saved_path"]).as_str().unwrap());
    assert!(
        mesh_path.starts_with(&out_canon),
        "{} escaped --out",
        mesh_path.display()
    );
    assert_eq!(fs::read(&mesh_path).unwrap(), GLB_BYTES);

    // The loopback server saw the decoded source image forwarded as base64.
    let requests = server.requests();
    let to_3d = requests
        .iter()
        .find(|(m, t, _)| m == "POST" && t == "/v1/image_to_3d")
        .expect("image_to_3d reached the loopback server");
    assert!(to_3d.2.contains(&png_b64));

    // (d) Import the MCP-saved mesh into the studio DCC scene workspace.
    let mut studio = AssetGenStudioController::new();
    studio.set_staging_dir(Some(workspace.path().to_path_buf()));
    let saved = SavedArtifactRef::from_tool_json(mesh_artifact).expect("parse saved artifact");
    assert_eq!(saved.kind, AssetGenArtifactKind::MeshGlb);
    assert_eq!(saved.saved_path, mesh_path);
    let mesh_job = AssetGenJobId::from(MESH_JOB_ID.to_owned());
    let record = studio
        .import_saved_artifact(&mesh_job, out.path(), &saved, StudioImportTarget::DccScene)
        .expect("import MCP mesh into DCC scene");
    assert_eq!(record.asset_uri, "assetdb://generated/dcc_scene/crate.glb");
    assert_eq!(record.sha256_hex, sha256_hex(GLB_BYTES));
    let staged = record.saved_path.clone().expect("staged into workspace");
    assert_eq!(staged, workspace.path().join("dcc_scene").join("crate.glb"));
    assert_eq!(fs::read(&staged).unwrap(), GLB_BYTES);

    // Poll the async generation over MCP until it completes, saving the PNG under --out.
    let replies = serve_lines(
        &mut mcp,
        &[call_line(
            6,
            json_obj(vec![("op", s("job_status")), ("job_id", s(GEN_JOB_ID))]),
        )],
    );
    let (status, is_err) = tool_result(&replies[0]);
    assert!(!is_err, "job_status failed: {}", compact(status));
    assert_eq!(get(status, &["state"]).as_str(), Some("succeeded"));
    let status_artifact = &get(status, &["artifacts"]).as_array().unwrap()[0];
    assert_eq!(
        get(status_artifact, &["sha256_hex"]).as_str(),
        Some(sha256_hex(PNG_BYTES).as_str())
    );

    // A second saved mesh, tampered with after the tool wrote it, fails the digest check.
    let replies = serve_lines(
        &mut mcp,
        &[call_line(
            7,
            json_obj(vec![
                ("op", s("image_to_3d")),
                ("source_image_base64", s(&png_b64)),
                ("save_rel_path", s("meshes/second.glb")),
            ]),
        )],
    );
    let (second, is_err) = tool_result(&replies[0]);
    assert!(!is_err);
    let second_artifact = &get(second, &["artifacts"]).as_array().unwrap()[0];
    let second_saved = SavedArtifactRef::from_tool_json(second_artifact).unwrap();

    fs::write(&second_saved.saved_path, b"glTF tampered").unwrap();
    let err = studio
        .import_saved_artifact(
            &mesh_job,
            out.path(),
            &second_saved,
            StudioImportTarget::GameAssets,
        )
        .expect_err("tampered artifact must be rejected");
    assert!(err.contains("sha256 mismatch"), "{err}");

    // Files outside the producer's --out root are refused.
    let err = ArtifactImporter::load_saved_artifact(workspace.path(), &saved)
        .expect_err("artifact outside source root");
    assert!(
        matches!(err, ArtifactImportError::InvalidSource { .. }),
        "{err}"
    );

    // A mesh cannot be imported as an image canvas.
    let err = studio
        .import_saved_artifact(
            &mesh_job,
            out.path(),
            &saved,
            StudioImportTarget::ImageCanvas,
        )
        .expect_err("incompatible target");
    assert!(err.contains("image_canvas"), "{err}");

    // Malformed descriptors are rejected before touching the filesystem.
    let mut bad = match mesh_artifact {
        JsonValue::Object(map) => map.clone(),
        other => panic!("artifact entry is not an object: {}", compact(other)),
    };
    bad.insert("kind".into(), s("mesh_fbx"));
    assert!(matches!(
        SavedArtifactRef::from_tool_json(&JsonValue::Object(bad.clone())),
        Err(ArtifactImportError::InvalidDescriptor { .. })
    ));
    bad.remove("saved_path");
    bad.insert("kind".into(), s("mesh_glb"));
    assert!(matches!(
        SavedArtifactRef::from_tool_json(&JsonValue::Object(bad)),
        Err(ArtifactImportError::InvalidDescriptor { .. })
    ));

    // Only the successful import landed in the studio workspace state.
    let snap = studio.snapshot();
    assert_eq!(snap.imported_assets, [record]);
    assert!(snap.last_error.is_some(), "last failed import is surfaced");
    assert!(
        snap.jobs.is_empty(),
        "externally produced jobs are not queued in the panel"
    );
    let ids: Vec<&str> = snap.providers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, [OFFLINE_PROVIDER_ID]);
}
