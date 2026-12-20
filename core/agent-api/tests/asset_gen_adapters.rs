use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_api::asset_gen::adapters::http::{
    HttpClient, HttpClientConfig, HttpMethod, HttpUrl, base64_decode, base64_encode,
};
use agent_api::asset_gen::{
    AssetGenArtifactKind, AssetGenErrorKind, AssetGenHealthState, AssetGenJobId,
    AssetGenJobState, AssetGenOperation, AssetGenProvider, AssetGenRegistry, ComfyUiAdapter,
    ComfyUiConfig, DeterministicMockProvider, DiffusersAdapter, DiffusersConfig, EditImageRequest,
    FallbackPolicy, GenerateImageRequest, ImageTo3dRequest, MockProviderConfig,
    OFFLINE_PROVIDER_ID, OnnxTrtAdapter, OnnxTrtConfig, RemoveBgRequest, sha256_hex,
};
use agent_api::json::{JsonValue, parse_json};

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const SAMPLE_PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRfake-png-payload";
const SAMPLE_GLB_BYTES: &[u8] = b"glTF\x02\x00\x00\x00\x14\x00\x00\x00fake-glb-mesh-bytes";
const SAMPLE_RGBA_PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRfake-rgba-cutout";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct CapturedRequest {
    method: String,
    target: String,
    body: Vec<u8>,
}

struct MockResponse {
    raw_bytes: Vec<u8>,
}

impl MockResponse {
    fn json(status_code: u16, reason: &str, body: &str) -> Self {
        Self::bytes(status_code, reason, "application/json", body.as_bytes())
    }

    fn bytes(status_code: u16, reason: &str, content_type: &str, body: &[u8]) -> Self {
        let header = format!(
            "HTTP/1.1 {status_code} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let mut raw_bytes = header.into_bytes();
        raw_bytes.extend_from_slice(body);
        Self { raw_bytes }
    }

    fn chunked(status_code: u16, reason: &str, content_type: &str, chunks: &[&[u8]]) -> Self {
        let mut raw_bytes = format!(
            "HTTP/1.1 {status_code} {reason}\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        for (i, chunk) in chunks.iter().enumerate() {
            if !chunk.is_empty() {
                let size_line = format!("{:x};ext={i}\r\n", chunk.len());
                raw_bytes.extend_from_slice(size_line.as_bytes());
                raw_bytes.extend_from_slice(chunk);
                raw_bytes.extend_from_slice(b"\r\n");
            }
        }
        raw_bytes.extend_from_slice(b"0\r\nX-Trailer: done\r\n\r\n");
        Self { raw_bytes }
    }
}

struct MockHttpServer {
    addr: String,
    shutdown: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
    handle: Option<JoinHandle<()>>,
}

impl MockHttpServer {
    fn start<F>(handler: F) -> Self
    where
        F: Fn(&CapturedRequest) -> MockResponse + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback mock server");
        let local_addr = listener.local_addr().expect("mock server local_addr");
        let addr = format!("127.0.0.1:{}", local_addr.port());
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_bg = Arc::clone(&shutdown);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let requests_bg = Arc::clone(&requests);

        let handle = thread::spawn(move || {
            for incoming in listener.incoming() {
                if shutdown_bg.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = incoming else {
                    if shutdown_bg.load(Ordering::Acquire) {
                        break;
                    }
                    continue;
                };
                if shutdown_bg.load(Ordering::Acquire) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

                let Some(req) = read_http_request(&stream) else {
                    continue;
                };
                let resp = handler(&req);
                requests_bg
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(req);

                let mut writer = stream;
                let _ = writer.write_all(&resp.raw_bytes);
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

    fn requests(&self) -> Vec<(String, String, Vec<u8>)> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|r| (r.method.clone(), r.target.clone(), r.body.clone()))
            .collect()
    }
}

impl Drop for MockHttpServer {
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

fn read_http_request(stream: &TcpStream) -> Option<CapturedRequest> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    match reader.read_line(&mut request_line) {
        Ok(0) | Err(_) => return None,
        Ok(_) => {}
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();

    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
            && let Ok(len) = value.trim().parse::<usize>()
        {
            content_length = len;
        }
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        return None;
    }

    Some(CapturedRequest {
        method,
        target,
        body,
    })
}

fn unused_loopback_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("ephemeral local_addr").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    fn create(name: &str, bytes: &[u8]) -> Self {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "forge-agent-api-test-{}-{seq}-{nanos}-{name}",
            std::process::id()
        ));
        std::fs::write(&path, bytes).expect("write temp artifact file");
        Self { path }
    }

    fn path(&self) -> &PathBuf {
        &self.path
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn valid_generate_req(prompt: &str) -> GenerateImageRequest {
    GenerateImageRequest {
        prompt: prompt.to_owned(),
        negative_prompt: Some("blurry".to_owned()),
        width: 64,
        height: 64,
        seed: Some(7),
        steps: Some(4),
        guidance_scale: Some(7.5),
        ..Default::default()
    }
}

fn valid_edit_req(prompt: &str) -> EditImageRequest {
    EditImageRequest {
        source_image: vec![1, 2, 3, 4],
        mask_image: Some(vec![255, 0, 255, 0]),
        prompt: prompt.to_owned(),
        strength: 0.5,
        seed: Some(11),
        steps: Some(4),
        ..Default::default()
    }
}

fn valid_image_to_3d_req() -> ImageTo3dRequest {
    ImageTo3dRequest {
        source_image: vec![9, 8, 7, 6],
        prompt: Some("low-poly crate".to_owned()),
        target_polycount: Some(256),
        seed: Some(13),
        ..Default::default()
    }
}

fn valid_remove_bg_req() -> RemoveBgRequest {
    RemoveBgRequest {
        source_image: vec![5, 4, 3, 2],
        alpha_matting: true,
        ..Default::default()
    }
}

fn single_quoted_sh(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn artifact_json_inline(id: &str, kind: &str, mime: &str, filename: &str, bytes: &[u8]) -> String {
    let b64 = base64_encode(bytes);
    let sha = sha256_hex(bytes);
    format!(
        r#"{{"id":"{id}","kind":"{kind}","mime_type":"{mime}","filename":"{filename}","data_base64":"{b64}","sha256_hex":"{sha}","width":64,"height":64}}"#
    )
}

#[test]
fn base64_round_trip_padding_and_invalid_rejection() {
    let cases: &[&[u8]] = &[
        b"",
        b"f",
        b"fo",
        b"foo",
        b"foob",
        b"fooba",
        b"foobar",
        &[0x00, 0x01, 0x02, 0xFE, 0xFF, 0x80, 0x7F, 0xAA, 0x55],
        PNG_MAGIC,
    ];
    for input in cases {
        let encoded = base64_encode(input);
        let decoded = base64_decode(&encoded).expect("valid base64 should decode");
        assert_eq!(decoded.as_slice(), *input);
    }

    // Specific RFC 4648 padding checks.
    assert_eq!(base64_encode(b""), "");
    assert_eq!(base64_encode(b"f"), "Zg==");
    assert_eq!(base64_encode(b"fo"), "Zm8=");
    assert_eq!(base64_encode(b"foo"), "Zm9v");
    // ASCII whitespace should be ignored cleanly.
    assert_eq!(base64_decode(" Zm9v \r\n ").unwrap(), b"foo");

    // Invalid inputs must be rejected cleanly.
    for invalid in [
        "a",        // bad length
        "ab",       // bad length
        "abc",      // bad length
        "====",     // padding in wrong position
        "Zm=v",     // non-final padding
        "Zm==Zm9v", // padding before final quantum
        "Zm9$",     // illegal character
        "Zh==",     // non-canonical padding bits
    ] {
        assert!(
            base64_decode(invalid).is_err(),
            "expected base64_decode to reject {invalid:?}"
        );
    }
}

#[test]
fn http_url_parse_valid_and_invalid_cases() {
    let simple = HttpUrl::parse("http://127.0.0.1:8188/prompt", Some("test")).unwrap();
    assert_eq!(simple.host, "127.0.0.1");
    assert_eq!(simple.port, 8188);
    assert_eq!(simple.path, "/prompt");
    assert_eq!(simple.host_header(), "127.0.0.1:8188");

    let default_port = HttpUrl::parse("http://localhost", None).unwrap();
    assert_eq!(default_port.host, "localhost");
    assert_eq!(default_port.port, 80);
    assert_eq!(default_port.path, "/");
    assert_eq!(default_port.host_header(), "localhost");

    let with_query = HttpUrl::parse("http://127.0.0.1:8000/view?filename=a.png#frag", None).unwrap();
    assert_eq!(with_query.path, "/view?filename=a.png");

    let ipv6 = HttpUrl::parse("http://[::1]:9000/v1/infer", None).unwrap();
    assert_eq!(ipv6.host, "::1");
    assert_eq!(ipv6.port, 9000);
    assert_eq!(ipv6.path, "/v1/infer");
    assert_eq!(ipv6.host_header(), "[::1]:9000");

    for bad in [
        "",
        "https://127.0.0.1:8000/health",
        "ftp://localhost/file",
        "http:///no-host",
        "http://:8080/path",
        "http://127.0.0.1:0/path",
        "http://127.0.0.1:99999/path",
        "http://127.0.0.1:abc/path",
        "http://127.0.0.1:8000/bad path",
        "http://127.0.0.1:8000/bad\r\nheader",
        "http://user:pass@127.0.0.1:8000/",
        "http://[::1/path",
    ] {
        let err = HttpUrl::parse(bad, Some("url_test")).unwrap_err();
        assert_eq!(
            err.kind,
            AssetGenErrorKind::InvalidRequest,
            "expected InvalidRequest for URL {bad:?}, got {err:?}"
        );
    }
}

#[test]
fn http_client_decodes_content_length_chunked_and_enforces_max_size() {
    let chunk_a = br#"{"status":"ok","#;
    let chunk_b = br#""chunks":2}"#;
    let big_payload = vec![b'x'; 2048];
    let big_payload_clone = big_payload.clone();

    let server = MockHttpServer::start(move |req| match (req.method.as_str(), req.target.as_str()) {
        ("GET", "/content-length") => {
            MockResponse::json(200, "OK", r#"{"mode":"content_length","n":42}"#)
        }
        ("GET", "/chunked") => MockResponse::chunked(200, "OK", "application/json", &[chunk_a, chunk_b]),
        ("GET", "/big-cl") => {
            MockResponse::bytes(200, "OK", "application/octet-stream", &big_payload_clone)
        }
        ("GET", "/big-chunked") => {
            MockResponse::chunked(200, "OK", "application/octet-stream", &[&big_payload_clone[..1024], &big_payload_clone[1024..]])
        }
        _ => MockResponse::json(404, "Not Found", r#"{"error":"not found"}"#),
    });

    let client = HttpClient::with_timeout_ms(2_000);
    let cl_json = client
        .get_json(&format!("{}/content-length", server.base_url()), Some("http_test"))
        .unwrap();
    assert_eq!(
        cl_json.as_object().unwrap().get("mode").and_then(JsonValue::as_str),
        Some("content_length")
    );
    assert_eq!(
        cl_json.as_object().unwrap().get("n").and_then(JsonValue::as_i64),
        Some(42)
    );

    let chunked_json = client
        .get_json(&format!("{}/chunked", server.base_url()), Some("http_test"))
        .unwrap();
    assert_eq!(
        chunked_json.as_object().unwrap().get("status").and_then(JsonValue::as_str),
        Some("ok")
    );
    assert_eq!(
        chunked_json.as_object().unwrap().get("chunks").and_then(JsonValue::as_i64),
        Some(2)
    );

    // Enforce max_response_bytes on both Content-Length and Transfer-Encoding: chunked.
    let small_client = HttpClient::new(HttpClientConfig {
        connect_timeout: Duration::from_millis(2_000),
        read_timeout: Duration::from_millis(2_000),
        write_timeout: Duration::from_millis(2_000),
        max_response_bytes: 512,
    });
    let cl_err = small_client
        .request(
            HttpMethod::Get,
            &format!("{}/big-cl", server.base_url()),
            None,
            Some("http_test"),
        )
        .unwrap_err();
    assert_eq!(cl_err.kind, AssetGenErrorKind::Transport);

    let chunk_err = small_client
        .request(
            HttpMethod::Get,
            &format!("{}/big-chunked", server.base_url()),
            None,
            Some("http_test"),
        )
        .unwrap_err();
    assert_eq!(chunk_err.kind, AssetGenErrorKind::Transport);
}

#[test]
fn diffusers_http_round_trips_all_ops_and_handles_unreachable_port() {
    let server = MockHttpServer::start(|req| match (req.method.as_str(), req.target.as_str()) {
        ("GET", "/health") => {
            MockResponse::json(200, "OK", r#"{"status":"healthy","active_jobs":1,"message":"ready"}"#)
        }
        ("POST", "/v1/generate_image") => {
            let art = artifact_json_inline("gen-1", "image_png", "image/png", "gen.png", SAMPLE_PNG_BYTES);
            MockResponse::json(
                200,
                "OK",
                &format!(r#"{{"job_id":"diff-gen-1","status":"completed","seed_used":7,"artifacts":[{art}]}}"#),
            )
        }
        ("POST", "/v1/edit_image") => {
            let art = artifact_json_inline("edit-1", "image_png", "image/png", "edit.png", SAMPLE_PNG_BYTES);
            MockResponse::json(
                200,
                "OK",
                &format!(r#"{{"job_id":"diff-edit-1","status":"succeeded","artifacts":[{art}]}}"#),
            )
        }
        ("POST", "/v1/image_to_3d") => {
            let art = artifact_json_inline("mesh-1", "mesh_glb", "model/gltf-binary", "mesh.glb", SAMPLE_GLB_BYTES);
            MockResponse::json(
                200,
                "OK",
                &format!(r#"{{"job_id":"diff-3d-1","status":"completed","artifacts":[{art}]}}"#),
            )
        }
        ("POST", "/v1/remove_bg") => {
            let art = artifact_json_inline("bg-1", "image_png", "image/png", "cutout.png", SAMPLE_RGBA_PNG_BYTES);
            MockResponse::json(
                200,
                "OK",
                &format!(r#"{{"job_id":"diff-bg-1","status":"completed","artifacts":[{art}]}}"#),
            )
        }
        ("GET", "/v1/jobs/diff-gen-1") => {
            let art = artifact_json_inline("gen-1", "image_png", "image/png", "gen.png", SAMPLE_PNG_BYTES);
            MockResponse::json(
                200,
                "OK",
                &format!(r#"{{"job_id":"diff-gen-1","operation":"generate_image","status":"completed","progress":1.0,"artifacts":[{art}]}}"#),
            )
        }
        ("POST", "/v1/jobs/diff-gen-1/cancel") => MockResponse::json(
            200,
            "OK",
            r#"{"job_id":"diff-gen-1","operation":"generate_image","status":"cancelled","progress":0.25,"message":"stopped"}"#,
        ),
        _ => MockResponse::json(404, "Not Found", r#"{"error":"missing"}"#),
    });

    let adapter = DiffusersAdapter::new(DiffusersConfig::http("diff-http", server.base_url()));
    assert_eq!(adapter.info().kind, "diffusers");

    let health = adapter.health_check();
    assert_eq!(health.state, AssetGenHealthState::Healthy);
    assert_eq!(health.active_jobs, 1);

    let generated = adapter.generate_image(&valid_generate_req("sandstone")).unwrap();
    assert_eq!(generated.job_id.as_ref(), "diff-gen-1");
    assert_eq!(generated.state, AssetGenJobState::Succeeded);
    assert_eq!(generated.artifacts[0].bytes, SAMPLE_PNG_BYTES);
    assert_eq!(generated.artifacts[0].sha256_hex, sha256_hex(SAMPLE_PNG_BYTES));

    let edit = adapter.edit_image(&valid_edit_req("add moss")).unwrap();
    assert_eq!(edit.job_id.as_ref(), "diff-edit-1");
    assert_eq!(edit.artifacts[0].bytes, SAMPLE_PNG_BYTES);
    assert_eq!(edit.artifacts[0].sha256_hex, sha256_hex(SAMPLE_PNG_BYTES));

    let mesh = adapter.image_to_3d(&valid_image_to_3d_req()).unwrap();
    assert_eq!(mesh.job_id.as_ref(), "diff-3d-1");
    assert_eq!(mesh.artifacts[0].kind, AssetGenArtifactKind::MeshGlb);
    assert_eq!(mesh.artifacts[0].bytes, SAMPLE_GLB_BYTES);
    assert_eq!(mesh.artifacts[0].sha256_hex, sha256_hex(SAMPLE_GLB_BYTES));

    let rm = adapter.remove_bg(&valid_remove_bg_req()).unwrap();
    assert_eq!(rm.job_id.as_ref(), "diff-bg-1");
    assert_eq!(rm.artifacts[0].bytes, SAMPLE_RGBA_PNG_BYTES);
    assert_eq!(rm.artifacts[0].sha256_hex, sha256_hex(SAMPLE_RGBA_PNG_BYTES));

    let status = adapter.job_status(&AssetGenJobId("diff-gen-1".to_owned())).unwrap();
    assert_eq!(status.state, AssetGenJobState::Succeeded);
    assert_eq!(status.artifacts[0].sha256_hex, sha256_hex(SAMPLE_PNG_BYTES));

    let cancelled = adapter.cancel_job(&AssetGenJobId("diff-gen-1".to_owned())).unwrap();
    assert_eq!(cancelled.state, AssetGenJobState::Cancelled);

    // Unreachable port reports Offline for health and ops.
    let dead = DiffusersAdapter::new(DiffusersConfig::http("diff-dead", unused_loopback_url()));
    assert_eq!(dead.health_check().state, AssetGenHealthState::Offline);
    assert_eq!(
        dead.generate_image(&valid_generate_req("sandstone")).unwrap_err().kind,
        AssetGenErrorKind::Offline
    );
}

#[test]
fn diffusers_subprocess_round_trip_missing_binary_and_nonzero_exit() {
    let art = artifact_json_inline("sub-1", "image_png", "image/png", "sub.png", SAMPLE_PNG_BYTES);
    let gen_resp = format!(
        r#"{{"job_id":"diff-sub-1","status":"completed","seed_used":7,"artifacts":[{art}]}}"#
    );
    let health_resp = r#"{"status":"healthy","active_jobs":0,"message":"worker ok"}"#;
    let script = format!(
        "IFS= read -r line || exit 1; case \"$line\" in *'\"op\":\"health\"'*) printf '%s\\n' {} ;; *'\"op\":\"generate_image\"'*'\"prompt\":\"crystal\"'*) printf '%s\\n' {} ;; *) printf '%s\\n' 'unexpected request' >&2; exit 3 ;; esac",
        single_quoted_sh(health_resp),
        single_quoted_sh(&gen_resp),
    );

    let adapter = DiffusersAdapter::new(DiffusersConfig::subprocess(
        "diff-sub",
        "/bin/sh",
        vec!["-c".to_owned(), script],
    ));
    assert_eq!(adapter.health_check().state, AssetGenHealthState::Healthy);

    let resp = adapter.generate_image(&valid_generate_req("crystal")).unwrap();
    assert_eq!(resp.job_id.as_ref(), "diff-sub-1");
    assert_eq!(resp.state, AssetGenJobState::Succeeded);
    assert_eq!(resp.artifacts[0].bytes, SAMPLE_PNG_BYTES);
    assert_eq!(resp.artifacts[0].sha256_hex, sha256_hex(SAMPLE_PNG_BYTES));

    // Missing binary => Offline.
    let missing = DiffusersAdapter::new(DiffusersConfig::subprocess(
        "diff-missing",
        "/nonexistent/forge-diffusers-missing-bin",
        Vec::new(),
    ));
    assert_eq!(missing.health_check().state, AssetGenHealthState::Offline);
    assert_eq!(
        missing.generate_image(&valid_generate_req("crystal")).unwrap_err().kind,
        AssetGenErrorKind::Offline
    );

    // Non-zero exit => BackendFailure.
    let failing = DiffusersAdapter::new(DiffusersConfig::subprocess(
        "diff-fail",
        "/bin/sh",
        vec![
            "-c".to_owned(),
            "IFS= read -r _line; printf '%s\\n' 'simulated crash' >&2; exit 2".to_owned(),
        ],
    ));
    let err = failing.generate_image(&valid_generate_req("crystal")).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::BackendFailure);
    assert!(
        err.message.contains("simulated crash"),
        "expected stderr snippet in error message, got: {}",
        err.message
    );
}

#[test]
fn onnx_trt_cli_inline_base64_artifact_path_and_missing_binary() {
    let inline_art =
        artifact_json_inline("onnx-inline-1", "image_png", "image/png", "inline.png", SAMPLE_PNG_BYTES);
    let inline_resp = format!(
        r#"{{"job_id":"onnx-job-inline","operation":"generate_image","state":"succeeded","artifacts":[{inline_art}]}}"#
    );
    let inline_script = format!(
        "IFS= read -r line || exit 1; case \"$line\" in *'\"op\":\"health\"'*) printf '%s\\n' '{{\"state\":\"healthy\",\"message\":\"onnx ready\"}}' ;; *'\"op\":\"generate_image\"'*) printf '%s\\n' {} ;; *) exit 4 ;; esac",
        single_quoted_sh(&inline_resp),
    );
    let inline_adapter = OnnxTrtAdapter::new(OnnxTrtConfig::cli(
        "onnx-cli-inline",
        "/bin/sh",
        vec!["-c".to_owned(), inline_script],
    ));
    assert_eq!(inline_adapter.info().kind, "onnx_trt");
    assert_eq!(inline_adapter.health_check().state, AssetGenHealthState::Healthy);

    let inline_res = inline_adapter.generate_image(&valid_generate_req("basalt")).unwrap();
    assert_eq!(inline_res.job_id.as_ref(), "onnx-job-inline");
    assert_eq!(inline_res.artifacts[0].bytes, SAMPLE_PNG_BYTES);
    assert_eq!(inline_res.artifacts[0].sha256_hex, sha256_hex(SAMPLE_PNG_BYTES));

    // Artifact file path mode with guaranteed cleanup via TempFileGuard.
    let guard = TempFileGuard::create("onnx-cutout.png", SAMPLE_RGBA_PNG_BYTES);
    let path_str = guard.path().to_string_lossy().into_owned();
    let temp_path_check = guard.path().clone();
    let expected_sha = sha256_hex(SAMPLE_RGBA_PNG_BYTES);
    let file_resp = format!(
        r#"{{"job_id":"onnx-job-file","operation":"remove_bg","state":"completed","artifacts":[{{"id":"onnx-file-1","kind":"image_png","mime_type":"image/png","filename":"cutout.png","path":"{path_str}","sha256_hex":"{expected_sha}"}}]}}"#
    );
    let file_script = format!(
        "IFS= read -r line || exit 1; printf '%s\\n' {}",
        single_quoted_sh(&file_resp),
    );
    let file_adapter = OnnxTrtAdapter::new(OnnxTrtConfig::cli(
        "onnx-cli-file",
        "/bin/sh",
        vec!["-c".to_owned(), file_script],
    ));
    let file_res = file_adapter.remove_bg(&valid_remove_bg_req()).unwrap();
    assert_eq!(file_res.job_id.as_ref(), "onnx-job-file");
    assert_eq!(file_res.artifacts[0].bytes, SAMPLE_RGBA_PNG_BYTES);
    assert_eq!(file_res.artifacts[0].sha256_hex, expected_sha);
    drop(guard);
    assert!(!temp_path_check.exists(), "temp artifact file should be cleaned up");

    // Missing binary => Offline.
    let missing = OnnxTrtAdapter::new(OnnxTrtConfig::cli(
        "onnx-missing",
        "/nonexistent/forge-onnx-trt-missing-bin",
        Vec::new(),
    ));
    assert_eq!(missing.health_check().state, AssetGenHealthState::Offline);
    assert_eq!(
        missing.generate_image(&valid_generate_req("basalt")).unwrap_err().kind,
        AssetGenErrorKind::Offline
    );
}

#[test]
fn onnx_trt_http_mode_and_unreachable_port() {
    let server = MockHttpServer::start(|req| match (req.method.as_str(), req.target.as_str()) {
        ("GET", "/health") => {
            MockResponse::json(200, "OK", r#"{"state":"healthy","active_jobs":0,"message":"trt ok"}"#)
        }
        ("POST", "/v1/infer") => {
            let art = artifact_json_inline("trt-1", "mesh_glb", "model/gltf-binary", "prop.glb", SAMPLE_GLB_BYTES);
            MockResponse::json(
                200,
                "OK",
                &format!(r#"{{"job_id":"trt-job-1","op":"image_to_3d","state":"succeeded","artifacts":[{art}]}}"#),
            )
        }
        ("GET", "/v1/jobs/trt-job-1") => {
            let art = artifact_json_inline("trt-1", "mesh_glb", "model/gltf-binary", "prop.glb", SAMPLE_GLB_BYTES);
            MockResponse::json(
                200,
                "OK",
                &format!(r#"{{"job_id":"trt-job-1","op":"image_to_3d","state":"succeeded","progress":1.0,"artifacts":[{art}]}}"#),
            )
        }
        ("DELETE", "/v1/jobs/trt-job-1") => MockResponse::json(
            200,
            "OK",
            r#"{"job_id":"trt-job-1","op":"image_to_3d","state":"cancelled","message":"deleted"}"#,
        ),
        _ => MockResponse::json(404, "Not Found", r#"{"error":"not found"}"#),
    });

    let adapter = OnnxTrtAdapter::new(OnnxTrtConfig::http("onnx-http", server.base_url()));
    assert_eq!(adapter.health_check().state, AssetGenHealthState::Healthy);

    let mesh = adapter.image_to_3d(&valid_image_to_3d_req()).unwrap();
    assert_eq!(mesh.job_id.as_ref(), "trt-job-1");
    assert_eq!(mesh.artifacts[0].bytes, SAMPLE_GLB_BYTES);
    assert_eq!(mesh.artifacts[0].sha256_hex, sha256_hex(SAMPLE_GLB_BYTES));

    let status = adapter.job_status(&AssetGenJobId("trt-job-1".to_owned())).unwrap();
    assert_eq!(status.state, AssetGenJobState::Succeeded);

    let cancelled = adapter.cancel_job(&AssetGenJobId("trt-job-1".to_owned())).unwrap();
    assert_eq!(cancelled.state, AssetGenJobState::Cancelled);

    assert!(
        server
            .requests()
            .iter()
            .any(|(m, t, _)| m == "DELETE" && t == "/v1/jobs/trt-job-1"),
        "expected DELETE /v1/jobs/trt-job-1 request"
    );

    let dead = OnnxTrtAdapter::new(OnnxTrtConfig::http("onnx-dead", unused_loopback_url()));
    assert_eq!(dead.health_check().state, AssetGenHealthState::Offline);
    assert_eq!(
        dead.image_to_3d(&valid_image_to_3d_req()).unwrap_err().kind,
        AssetGenErrorKind::Offline
    );
}

#[test]
fn comfyui_immediate_queued_cancel_escaping_unreachable_and_unsupported() {
    let prompt_counter = Arc::new(AtomicU64::new(0));
    let prompt_counter_srv = Arc::clone(&prompt_counter);
    let pending_polled = Arc::new(AtomicBool::new(false));
    let pending_polled_srv = Arc::clone(&pending_polled);

    let server = MockHttpServer::start(move |req| match (req.method.as_str(), req.target.as_str()) {
        ("GET", "/system_stats") => {
            MockResponse::json(200, "OK", r#"{"system":{"os":"linux","comfyui_version":"0.3.0"}}"#)
        }
        ("POST", "/prompt") => {
            let idx = prompt_counter_srv.fetch_add(1, Ordering::Relaxed);
            let id = if idx == 0 { "prompt-imm" } else { "prompt-queued" };
            MockResponse::json(200, "OK", &format!(r#"{{"prompt_id":"{id}"}}"#))
        }
        ("GET", "/history/prompt-imm") => MockResponse::json(
            200,
            "OK",
            r#"{"prompt-imm":{"status":{"status_str":"success","completed":true},"outputs":{"9":{"images":[{"filename":"imm.png","subfolder":"sub","type":"output"}]}}}}"#,
        ),
        ("GET", "/history/prompt-queued") => {
            if pending_polled_srv.load(Ordering::Acquire) {
                MockResponse::json(
                    200,
                    "OK",
                    r#"{"prompt-queued":{"status":{"status_str":"success","completed":true},"outputs":{"9":{"images":[{"filename":"queued.png","subfolder":"","type":"output"}]}}}}"#,
                )
            } else {
                MockResponse::json(200, "OK", "{}")
            }
        }
        ("GET", target) if target.starts_with("/view?filename=imm.png") => {
            MockResponse::bytes(200, "OK", "image/png", SAMPLE_PNG_BYTES)
        }
        ("GET", target) if target.starts_with("/view?filename=queued.png") => {
            MockResponse::bytes(200, "OK", "image/png", SAMPLE_RGBA_PNG_BYTES)
        }
        ("GET", "/queue") => {
            pending_polled_srv.store(true, Ordering::Release);
            MockResponse::json(
                200,
                "OK",
                r#"{"queue_running":[],"queue_pending":[[1,"prompt-queued"]]}"#,
            )
        }
        ("POST", "/interrupt") => MockResponse::json(200, "OK", "{}"),
        ("POST", "/queue") => MockResponse::json(200, "OK", "{}"),
        _ => MockResponse::json(404, "Not Found", r#"{"error":"not found"}"#),
    });

    let mut cfg = ComfyUiConfig::new("comfy-local", server.base_url());
    cfg.workflow_templates.insert(
        AssetGenOperation::GenerateImage,
        r#"{"1":{"inputs":{"text":"{{prompt}}","width":{{width}},"height":{{height}},"seed":{{seed}}}}}"#.to_owned(),
    );
    let adapter = ComfyUiAdapter::new(cfg);
    assert_eq!(adapter.info().kind, "comfyui");
    assert_eq!(adapter.health_check().state, AssetGenHealthState::Healthy);

    // Immediate completion with prompt requiring JSON escaping (quotes + newline).
    let special_prompt = "stone \"brick\"\nwall \\ mossy";
    let imm = adapter.generate_image(&valid_generate_req(special_prompt)).unwrap();
    assert_eq!(imm.job_id.as_ref(), "prompt-imm");
    assert_eq!(imm.state, AssetGenJobState::Succeeded);
    assert_eq!(imm.artifacts.len(), 1);
    assert_eq!(imm.artifacts[0].bytes, SAMPLE_PNG_BYTES);
    assert_eq!(imm.artifacts[0].sha256_hex, sha256_hex(SAMPLE_PNG_BYTES));

    // Verify rendered workflow JSON sent to POST /prompt preserved the exact escaped prompt.
    let recorded = server.requests();
    let prompt_body = recorded
        .iter()
        .find(|(m, t, _)| m == "POST" && t == "/prompt")
        .map(|(_, _, body)| std::str::from_utf8(body).expect("utf8 prompt body"))
        .expect("POST /prompt captured");
    let parsed_prompt = parse_json(prompt_body).expect("POST /prompt JSON valid");
    let rendered_text = parsed_prompt
        .as_object()
        .and_then(|m| m.get("prompt"))
        .and_then(JsonValue::as_object)
        .and_then(|m| m.get("1"))
        .and_then(JsonValue::as_object)
        .and_then(|m| m.get("inputs"))
        .and_then(JsonValue::as_object)
        .and_then(|m| m.get("text"))
        .and_then(JsonValue::as_str);
    assert_eq!(rendered_text, Some(special_prompt));

    // Queued flow: submit -> Queued -> job_status sees /queue (Queued) -> job_status sees /history (Succeeded).
    let queued = adapter.generate_image(&valid_generate_req("queued sky")).unwrap();
    assert_eq!(queued.job_id.as_ref(), "prompt-queued");
    assert_eq!(queued.state, AssetGenJobState::Queued);
    assert!(queued.artifacts.is_empty());

    let st_queued = adapter.job_status(&queued.job_id).unwrap();
    assert_eq!(st_queued.state, AssetGenJobState::Queued);

    let st_done = adapter.job_status(&queued.job_id).unwrap();
    assert_eq!(st_done.state, AssetGenJobState::Succeeded);
    assert_eq!(st_done.artifacts[0].bytes, SAMPLE_RGBA_PNG_BYTES);
    assert_eq!(st_done.artifacts[0].sha256_hex, sha256_hex(SAMPLE_RGBA_PNG_BYTES));

    // Cancel sends POST /interrupt and returns Cancelled.
    let cancelled = adapter.cancel_job(&queued.job_id).unwrap();
    assert_eq!(cancelled.state, AssetGenJobState::Cancelled);
    assert!(
        server
            .requests()
            .iter()
            .any(|(m, t, _)| m == "POST" && t == "/interrupt"),
        "expected POST /interrupt on cancel"
    );

    // Unconfigured operation template => UnsupportedOperation.
    let unsup = adapter.remove_bg(&valid_remove_bg_req()).unwrap_err();
    assert_eq!(unsup.kind, AssetGenErrorKind::UnsupportedOperation);

    // Unreachable port => Offline.
    let mut dead_cfg = ComfyUiConfig::new("comfy-dead", unused_loopback_url());
    dead_cfg.workflow_templates.insert(
        AssetGenOperation::GenerateImage,
        r#"{"prompt":"{{prompt}}"}"#.to_owned(),
    );
    let dead = ComfyUiAdapter::new(dead_cfg);
    assert_eq!(dead.health_check().state, AssetGenHealthState::Offline);
    assert_eq!(
        dead.generate_image(&valid_generate_req("offline")).unwrap_err().kind,
        AssetGenErrorKind::Offline
    );
}

#[test]
fn registry_failover_with_offline_adapters_and_fallback_policies() {
    let mut comfy_cfg = ComfyUiConfig::new("0_comfy_offline", unused_loopback_url());
    comfy_cfg.workflow_templates = BTreeMap::from([(
        AssetGenOperation::GenerateImage,
        r#"{"prompt":"{{prompt}}"}"#.to_owned(),
    )]);

    // Policy: FallbackToFirstHealthy fails over from offline adapters to healthy mock.
    let mut reg_healthy = AssetGenRegistry::new();
    reg_healthy.set_fallback_policy(FallbackPolicy::FallbackToFirstHealthy);
    reg_healthy.register(Box::new(ComfyUiAdapter::new(comfy_cfg.clone())));
    reg_healthy.register(Box::new(DiffusersAdapter::new(DiffusersConfig::http(
        "1_diffusers_offline",
        unused_loopback_url(),
    ))));
    reg_healthy.register(Box::new(OnnxTrtAdapter::new(OnnxTrtConfig::cli(
        "2_onnx_missing",
        "/nonexistent/forge-onnx-trt-missing-bin",
        Vec::new(),
    ))));
    reg_healthy.register(Box::new(DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "3_mock_healthy".to_owned(),
        ..Default::default()
    })));
    reg_healthy.set_active("0_comfy_offline").unwrap();

    let resp = reg_healthy.generate_image(&valid_generate_req("granite")).unwrap();
    assert_eq!(resp.provider_id, "3_mock_healthy");
    assert_eq!(resp.state, AssetGenJobState::Succeeded);
    assert_eq!(reg_healthy.job_provider(&resp.job_id), Some("3_mock_healthy"));

    // Policy: FallbackToOffline routes all-offline adapters to OfflineFallbackProvider.
    let mut reg_offline = AssetGenRegistry::new();
    reg_offline.set_fallback_policy(FallbackPolicy::FallbackToOffline);
    reg_offline.register(Box::new(ComfyUiAdapter::new(comfy_cfg)));
    reg_offline.register(Box::new(DiffusersAdapter::new(DiffusersConfig::http(
        "1_diffusers_offline",
        unused_loopback_url(),
    ))));
    reg_offline.register(Box::new(OnnxTrtAdapter::new(OnnxTrtConfig::cli(
        "2_onnx_missing",
        "/nonexistent/forge-onnx-trt-missing-bin",
        Vec::new(),
    ))));
    reg_offline.set_active("1_diffusers_offline").unwrap();

    let err = reg_offline.generate_image(&valid_generate_req("granite")).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::Offline);
    assert_eq!(err.provider_id.as_deref(), Some(OFFLINE_PROVIDER_ID));
}
