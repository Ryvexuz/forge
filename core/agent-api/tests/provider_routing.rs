//! Real Diffusers and ONNX HTTP adapters connected only to owned loopback
//! services. Each service owns its own job, cancellation state and PNG bytes.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use agent_api::asset_gen::{
    AssetGenJobId, AssetGenJobState, AssetGenProvider, AssetGenRegistry, DeterministicMockProvider,
    DiffusersAdapter, DiffusersConfig, FallbackPolicy, GenerateImageRequest, OnnxTrtAdapter,
    OnnxTrtConfig, adapters::base64_encode,
};

const NATIVE: &str = "job-42";

fn request(prompt: &str) -> GenerateImageRequest {
    GenerateImageRequest {
        prompt: prompt.to_owned(),
        width: 64,
        height: 64,
        seed: Some(7),
        ..Default::default()
    }
}

#[derive(Clone, Copy)]
enum Adapter {
    Diffusers,
    Onnx,
}

struct Endpoint {
    address: SocketAddr,
    adapter: Adapter,
    png: Vec<u8>,
    calls: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Endpoint {
    fn start(adapter: Adapter, reported: &'static str) -> Self {
        let (submit, cancel, color) = match adapter {
            Adapter::Diffusers => (
                "POST /v1/generate_image",
                "POST /v1/jobs/job-42/cancel",
                "umber",
            ),
            Adapter::Onnx => ("POST /v1/infer", "DELETE /v1/jobs/job-42", "azure"),
        };
        let png = DeterministicMockProvider::default()
            .generate_image(&request(color))
            .unwrap()
            .artifacts
            .remove(0)
            .bytes;
        let payload = base64_encode(&png);
        let completed = format!(
            r#"{{"job_id":"{reported}","operation":"generate_image","state":"succeeded","artifacts":[{{"id":"{color}","kind":"image_png","filename":"{color}.png","mime_type":"image/png","data_base64":"{payload}"}}]}}"#
        );
        let cancelled = format!(
            r#"{{"job_id":"{reported}","operation":"generate_image","state":"cancelled"}}"#
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&calls);
        let stopping = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            let mut submitted = false;
            let mut stopped = false;
            for incoming in listener.incoming() {
                if stopping.load(Ordering::Acquire) {
                    break;
                }
                let mut stream = incoming.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let call = read_call(&stream).unwrap();
                seen.lock().unwrap().push(call.clone());
                let response = match call.as_str() {
                    "GET /health" => r#"{"state":"healthy","status":"healthy"}"#,
                    op if op == submit => {
                        submitted = true;
                        stopped = false;
                        r#"{"job_id":"job-42","operation":"generate_image","state":"queued","artifacts":[]}"#
                    }
                    "GET /v1/jobs/job-42" if submitted => {
                        if stopped {
                            &cancelled
                        } else {
                            &completed
                        }
                    }
                    op if op == cancel && submitted => {
                        stopped = true;
                        &cancelled
                    }
                    _ => r#"{"error":"unknown job or endpoint"}"#,
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            }
        });
        Self {
            address,
            adapter,
            png,
            calls,
            stop,
            worker: Some(worker),
        }
    }

    fn provider(&self, id: &str) -> Box<dyn AssetGenProvider> {
        let url = format!("http://{}", self.address);
        match self.adapter {
            Adapter::Diffusers => Box::new(DiffusersAdapter::new(DiffusersConfig::http(id, url))),
            Adapter::Onnx => Box::new(OnnxTrtAdapter::new(OnnxTrtConfig::http(id, url))),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.address);
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

fn read_call(stream: &TcpStream) -> io::Result<String> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let call = line
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    let mut length = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
    }
    io::copy(&mut reader.take(length), &mut io::sink())?;
    Ok(call)
}

fn collision() -> (AssetGenRegistry, Endpoint, Endpoint, AssetGenJobId) {
    let a = Endpoint::start(Adapter::Diffusers, NATIVE);
    let b = Endpoint::start(Adapter::Onnx, NATIVE);
    assert_ne!(a.png, b.png);
    let mut reg = AssetGenRegistry::with_offline_default();
    reg.set_fallback_policy(FallbackPolicy::FallbackToFirstHealthy);
    reg.register(a.provider("a"));
    reg.register(b.provider("b"));
    // The first submission falls back from offline to A. The second goes
    // directly to B. Neither adapter may steal the other's native job.
    let first = reg.generate_image(&request("umber")).unwrap();
    assert_eq!(first.provider_id, "a");
    assert_eq!(first.job_id.as_ref(), NATIVE);
    assert_eq!(reg.job_provider(&first.job_id), Some("a"));
    reg.set_active("b").unwrap();
    let second = reg.generate_image(&request("azure")).unwrap();
    assert_eq!(second.provider_id, "b");
    assert_eq!(second.job_id, first.job_id);
    assert_eq!(a.calls(), ["GET /health", "POST /v1/generate_image"]);
    assert_eq!(b.calls(), ["GET /health", "POST /v1/infer"]);
    (reg, a, b, first.job_id)
}

#[test]
fn colliding_native_id_is_not_a_bare_poll_or_cancel_handle() {
    let (reg, a, b, id) = collision();
    let before = (a.calls(), b.calls());
    let status = reg.job_status(&id);
    let cancellation = reg.cancel_job(&id);
    assert_eq!(
        (a.calls(), b.calls()),
        before,
        "ambiguous requests reached a provider"
    );
    assert_eq!(reg.job_provider(&id), None);
    for result in [status, cancellation] {
        let err = result.unwrap_err();
        assert!(err.message.contains("ambiguous") && !err.retryable, "{err}");
        assert!(!err.is_fallback_eligible());
    }
}

#[test]
fn provider_qualified_jobs_return_independent_bytes_and_cancel_independently() {
    let (mut reg, a, b, id) = collision();
    reg.clear_active();
    assert!(reg.job_status_for("offline", &id).is_err());
    assert!(reg.cancel_job_for("offline", &id).is_err());
    let left = reg.job_status_for("a", &id).unwrap();
    let right = reg.job_status_for("b", &id).unwrap();
    assert_eq!(left.provider_id, "a");
    assert_eq!(right.provider_id, "b");
    assert_eq!(left.job_id, id);
    assert_eq!(right.job_id, id);
    assert_eq!(left.artifacts[0].bytes, a.png);
    assert_eq!(right.artifacts[0].bytes, b.png);
    assert_ne!(left.artifacts[0].sha256_hex, right.artifacts[0].sha256_hex);
    assert_eq!(reg.active_provider_id(), None);
    assert_eq!(reg.job_provider(&id), None);
    assert_eq!(&a.calls()[2..], ["GET /v1/jobs/job-42"]);
    assert_eq!(&b.calls()[2..], ["GET /v1/jobs/job-42"]);

    let (reg, a, b, id) = collision();
    let cancelled = reg.cancel_job_for("b", &id).unwrap();
    assert_eq!(cancelled.state, AssetGenJobState::Cancelled);
    assert_eq!(reg.job_status_for("b", &id).unwrap(), cancelled);
    assert_eq!(
        reg.job_status_for("a", &id).unwrap().artifacts[0].bytes,
        a.png
    );
    assert_eq!(&a.calls()[2..], ["GET /v1/jobs/job-42"]);
    assert_eq!(
        &b.calls()[2..],
        ["DELETE /v1/jobs/job-42", "GET /v1/jobs/job-42"]
    );
}

#[test]
fn distinct_inputs_reusing_the_same_provider_and_id_cannot_be_disambiguated() {
    let server = Endpoint::start(Adapter::Diffusers, NATIVE);
    let mut reg = AssetGenRegistry::new();
    reg.register(server.provider("local"));
    reg.set_active("local").unwrap();
    let original = request("one");
    let mut other = original.clone();
    other.seed = Some(8);
    let id = reg.generate_image(&original).unwrap().job_id;
    assert_eq!(reg.generate_image(&other).unwrap().job_id, id);
    let before = server.calls();
    assert!(
        reg.job_status(&id)
            .unwrap_err()
            .message
            .contains("ambiguous")
    );
    assert!(reg.job_status_for("local", &id).is_err());
    assert!(reg.cancel_job_for("local", &id).is_err());
    assert_eq!(server.calls(), before);
}

#[test]
fn unambiguous_native_id_and_deterministic_repeats_survive_selection_changes() {
    for adapter in [Adapter::Diffusers, Adapter::Onnx] {
        let server = Endpoint::start(adapter, NATIVE);
        let mut reg = AssetGenRegistry::with_offline_default();
        reg.register(server.provider("local"));
        reg.set_active("local").unwrap();
        let a = reg.generate_image(&request("same")).unwrap();
        let b = reg.generate_image(&request("same")).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.job_id.as_ref(), NATIVE);
        reg.set_active("offline").unwrap();
        let status = reg.job_status(&a.job_id).unwrap();
        assert_eq!(status.provider_id, "local");
        assert_eq!(status.state, AssetGenJobState::Succeeded);
        assert_eq!(status.artifacts[0].bytes, server.png);
        assert_eq!(reg.job_status(&a.job_id).unwrap(), status);
        assert_eq!(reg.job_provider(&a.job_id), Some("local"));
        assert_eq!(
            &server.calls()[4..],
            ["GET /v1/jobs/job-42", "GET /v1/jobs/job-42"]
        );
    }
}

#[test]
fn reusing_provider_name_does_not_transfer_an_older_job() {
    for unregister in [false, true] {
        let a = Endpoint::start(Adapter::Diffusers, NATIVE);
        let b = Endpoint::start(Adapter::Onnx, NATIVE);
        let mut reg = AssetGenRegistry::new();
        reg.register(a.provider("local"));
        reg.set_active("local").unwrap();
        let id = reg.generate_image(&request("original")).unwrap().job_id;
        if unregister {
            reg.unregister("local").unwrap();
        }
        reg.register(b.provider("local"));
        assert!(reg.job_status(&id).is_err());
        assert!(reg.cancel_job(&id).is_err());
        assert!(b.calls().is_empty(), "new registration received an old job");
        assert_eq!(reg.job_provider(&id), None);
    }
}

#[test]
fn provider_cannot_return_an_unrelated_job_for_a_known_id() {
    for adapter in [Adapter::Diffusers, Adapter::Onnx] {
        let service = Endpoint::start(adapter, "another-job");
        let mut reg = AssetGenRegistry::new();
        reg.register(service.provider("local"));
        reg.set_active("local").unwrap();
        let id = reg.generate_image(&request("known")).unwrap().job_id;
        let status = reg.job_status(&id);
        let cancel = reg.cancel_job(&id);
        assert!(status.is_err(), "{status:?}");
        assert!(cancel.is_err(), "{cancel:?}");
        assert_eq!(reg.job_provider(&id), Some("local"));
    }
}
