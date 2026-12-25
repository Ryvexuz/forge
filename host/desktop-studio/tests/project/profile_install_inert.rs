//! Portable provider settings must not run programs or connect to services on read.
//! Exercise real adapters against a child process and an ephemeral loopback server.

use crate::scratch;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use agent_api::asset_gen::{AssetGenHealthState, AssetGenJobState, FallbackPolicy};
use desktop_studio::DesktopStudioApp;
use desktop_studio::asset_gen::{
    AssetGenProfileStore, AssetGenStudioController, PROFILES_STUDIO_DOC_KEY, ProviderProfile,
};
use desktop_studio::document_undo::{DocumentKind, SimEdit};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "profile-install",
        ))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Loopback {
    addr: SocketAddr,
    calls: Receiver<String>,
    worker: Option<JoinHandle<()>>,
}

impl Loopback {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (send, calls) = mpsc::channel();
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let deadline = Some(Duration::from_secs(5));
                stream.set_read_timeout(deadline).unwrap();
                stream.set_write_timeout(deadline).unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break; // shutdown connection
                }
                let mut fields = line.split_whitespace();
                let method = fields.next().unwrap();
                let path = fields.next().unwrap();
                // Count before replying. All adapter calls here are synchronous.
                send.send(format!("{method} {path}")).unwrap();
                let mut len = 0;
                for line in reader.by_ref().lines() {
                    let line = line.unwrap();
                    if line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        len = value.trim().parse::<u64>().unwrap();
                    }
                }
                let bytes = std::io::copy(&mut reader.take(len), &mut std::io::sink()).unwrap();
                assert_eq!(bytes, len);
                let body = match (method, path) {
                    ("GET", "/health") => r#"{"status":"healthy"}"#,
                    ("POST", "/v1/generate_image") => r#"{"job_id":"live","status":"queued"}"#,
                    ("GET", "/v1/jobs/live") => r#"{"job_id":"live","status":"running"}"#,
                    ("POST", "/v1/jobs/live/cancel") => r#"{"job_id":"live","status":"cancelled"}"#,
                    _ => panic!("unexpected provider request {method} {path}"),
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        Self {
            addr,
            calls,
            worker: Some(worker),
        }
    }

    fn profile(&self) -> ProviderProfile {
        ProviderProfile::diffusers_http("web", "Loopback", format!("http://{}", self.addr))
    }

    fn calls(&self) -> Vec<String> {
        self.calls.try_iter().collect()
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        if let Some(worker) = self.worker.take() {
            let result = worker.join();
            if !thread::panicking() {
                result.expect("loopback worker failed");
            }
        }
    }
}

fn process_profile(dir: &Path) -> ProviderProfile {
    // The worker records each invocation in its own working directory.
    let (exe, args) = if cfg!(windows) {
        fs::write(
            dir.join("probe.cmd"),
            "@echo off\r\nset /p request=\r\necho probe>>calls.txt\r\necho {\"status\":\"healthy\"}\r\n",
        ).unwrap();
        (
            "cmd.exe",
            vec!["/d".into(), "/c".into(), "probe.cmd".into()],
        )
    } else {
        (
            "/bin/sh",
            vec![
                "-c".into(),
                r#"IFS= read -r request; echo probe >> calls.txt; echo '{"status":"healthy"}'"#
                    .into(),
            ],
        )
    };
    ProviderProfile::onnx_trt_cli("cli", "Local", exe, args, Some(dir.to_owned()))
}

#[test]
fn install_open_select_query_undo_and_reload_do_not_probe_any_provider() {
    let tmp = Scratch::new();
    let service = Loopback::start();
    let profiles = AssetGenProfileStore {
        providers: vec![
            process_profile(&tmp.0),
            ProviderProfile::offline(),
            service.profile(),
        ],
        ..AssetGenProfileStore::offline_default()
    };
    let file = profiles.save_to_project_dir(&tmp.0).unwrap();
    let project = tmp.0.join("example.bssession");
    {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.run_script_text(&format!(
            "asset_gen_config \"{file}\"\nasset_gen_profiles_save \"{file}\"\nasset_gen_profiles_load \"{file}\"",
            file = file.display()
        )).unwrap();
        assert_eq!(app.asset_gen_profiles(), &profiles);
        app.save_project_as(&project).unwrap();
    }
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.open_project(&project).unwrap();
    assert_eq!(
        app.asset_gen().registry().active_provider_id(),
        Some("offline")
    );
    app.run_script_text(
        "asset_gen_provider cli\nquery asset_gen_panel\nasset_gen_provider web\n\
                         query asset_gen\nquery asset_gen_panel",
    )
    .unwrap();
    assert_eq!(app.asset_gen().snapshot().active_provider_badge.id, "web");
    assert!(
        app.sim_apply_undoable_edit(SimEdit::ToggleSupportedStrip)
            .unwrap()
    );
    assert!(app.undo_document(DocumentKind::Sim).unwrap());
    app.save_project().unwrap();
    app.load_session_from_path(&project).unwrap();
    let snapshot = app.asset_gen().snapshot();
    assert_eq!(snapshot.active_provider_badge.id, "web");
    let marker = tmp.0.join("calls.txt");
    assert_eq!(service.calls(), Vec::<String>::new());
    assert!(!marker.exists(), "implicit provider process started");
    assert!(app.asset_gen().health_cache().is_empty());
    assert!(
        snapshot
            .active_provider_badge
            .health_message
            .contains("not checked")
    );

    // Positive controls: an explicit probe must hit both real transports once.
    let health = app.asset_gen_mut().refresh_health();
    for id in ["web", "cli"] {
        let record = health.iter().find(|h| h.provider_id == id).unwrap();
        assert_eq!(record.state, AssetGenHealthState::Healthy, "{record:?}");
    }
    app.run_script_text("asset_gen_provider cli\nquery asset_gen_panel")
        .unwrap();
    assert_eq!(
        app.asset_gen()
            .snapshot()
            .active_provider_badge
            .health_state,
        AssetGenHealthState::Healthy
    );
    assert_eq!(service.calls(), ["GET /health"]);
    assert_eq!(fs::read_to_string(marker).unwrap().lines().count(), 1);
}

#[test]
fn trusted_registration_probes_only_the_supplied_provider() {
    let tmp = Scratch::new();
    let portable = Loopback::start();
    let trusted = Loopback::start();
    let profiles = AssetGenProfileStore {
        providers: vec![process_profile(&tmp.0), portable.profile()],
        active: Some("web".to_owned()),
        ..AssetGenProfileStore::offline_default()
    };
    let mut controller = AssetGenStudioController::new();
    profiles.apply_to_controller(&mut controller).unwrap();
    let mut host = trusted.profile();
    host.id = "host".to_owned();
    assert!(
        controller
            .register_provider(host.build_provider().unwrap())
            .is_none()
    );
    assert_eq!(trusted.calls(), ["GET /health"]);
    assert!(portable.calls().is_empty());
    let marker = tmp.0.join("calls.txt");
    assert!(!marker.exists());
    assert_eq!(controller.health_cache().len(), 1);
    assert_eq!(controller.health_cache()[0].provider_id, "host");
    assert_eq!(
        controller.health_cache()[0].state,
        AssetGenHealthState::Healthy
    );

    // Adding another provider keeps cached entries. Re-registering the same ID
    // updates one entry instead of adding a duplicate or refreshing its peers.
    let local = ProviderProfile::mock("builtin", "Local");
    assert!(
        controller
            .register_provider(local.build_provider().unwrap())
            .is_none()
    );
    assert!(trusted.calls().is_empty());
    assert!(
        controller
            .register_provider(host.build_provider().unwrap())
            .is_some()
    );
    assert_eq!(trusted.calls(), ["GET /health"]);
    assert_eq!(
        controller
            .health_cache()
            .iter()
            .map(|h| h.provider_id.as_str())
            .collect::<Vec<_>>(),
        ["builtin", "host"]
    );
    assert!(portable.calls().is_empty());
    assert!(!marker.exists());

    // The trusted constructor explicitly authorizes the entire supplied registry.
    let trusted_registry = profiles.build_controller_registry().unwrap();
    let controller = AssetGenStudioController::with_registry(trusted_registry);
    assert_eq!(controller.health_cache().len(), 2);
    assert!(
        controller
            .health_cache()
            .iter()
            .all(|h| h.state == AssetGenHealthState::Healthy)
    );
    assert_eq!(portable.calls(), ["GET /health"]);
    assert_eq!(fs::read_to_string(marker).unwrap().lines().count(), 1);
}

#[test]
fn saving_unicode_worker_paths_preserves_transport_and_arguments() {
    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    // Byte seven (the length of "http://") falls inside both first non-ASCII
    // characters. These are worker paths, not HTTP endpoints.
    let profiles = AssetGenProfileStore {
        providers: vec![
            ProviderProfile::onnx_trt_cli(
                "cli",
                "Inference",
                "tools/模型",
                vec!["--cpu".into()],
                Some(tmp.0.clone()),
            ),
            ProviderProfile::diffusers_subprocess(
                "image",
                "Image",
                "tools/画像",
                vec!["--local".into()],
            ),
            ProviderProfile::offline(),
        ],
        ..AssetGenProfileStore::offline_default()
    };
    app.apply_asset_gen_profiles(profiles.clone()).unwrap();
    let sidecar = tmp.0.join("unicode.json");
    app.run_script_text(&format!(
        "asset_gen_profiles_save \"{}\"",
        sidecar.display()
    ))
    .unwrap();
    assert_eq!(
        AssetGenProfileStore::load_from_path(&sidecar).unwrap(),
        profiles
    );
    assert_eq!(app.asset_gen_profiles(), &profiles);
    assert_eq!(
        app.project_doc(PROFILES_STUDIO_DOC_KEY).unwrap(),
        profiles.to_json_canonical().unwrap()
    );
    assert!(app.asset_gen().health_cache().is_empty());
}

#[test]
fn implicit_offline_selection_survives_reload_without_probing_unselected_providers() {
    let service = Loopback::start();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.apply_asset_gen_profiles(AssetGenProfileStore {
        active: Some("web".to_owned()),
        providers: vec![service.profile()],
        ..AssetGenProfileStore::offline_default()
    })
    .unwrap();
    app.run_script_text("asset_gen_provider offline\nquery asset_gen_panel")
        .unwrap();
    let session = app.capture_session();
    app.apply_session(&session).unwrap();
    assert!(app.asset_gen_profiles().active.is_none());
    assert_eq!(
        app.asset_gen().registry().active_provider_id(),
        Some("offline")
    );
    let badge = app.asset_gen().snapshot().active_provider_badge;
    assert_eq!(badge.id, "offline");
    assert_eq!(badge.health_state, AssetGenHealthState::Offline);
    app.run_script_text("asset_gen_generate 32 32 8 offline test")
        .unwrap_err();
    let job = &app.asset_gen().jobs()[0];
    assert_eq!(job.provider_id, "offline");
    assert_eq!(job.state, AssetGenJobState::Failed);
    assert_eq!(
        job.error.as_ref().unwrap().kind,
        agent_api::asset_gen::AssetGenErrorKind::Offline
    );
    assert!(service.calls().is_empty());
}

fn fill_document_slots(app: &mut DesktopStudioApp) {
    // Fill all 64 document slots, leaving no space for reinstating the profile.
    app.remove_project_doc(PROFILES_STUDIO_DOC_KEY).unwrap();
    for n in 0..64 {
        app.set_project_doc(&format!("other{n}"), "kept".into())
            .unwrap();
    }
}

#[test]
fn explicit_fallback_job_remains_routable_after_profile_save() {
    let tmp = Scratch::new();
    let service = Loopback::start();
    let profiles = AssetGenProfileStore {
        providers: vec![ProviderProfile::offline(), service.profile()],
        fallback: FallbackPolicy::FallbackToFirstHealthy,
        ..AssetGenProfileStore::offline_default()
    };
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.apply_asset_gen_profiles(profiles.clone()).unwrap();
    app.run_script_text("asset_gen_generate 32 32 11 test image")
        .unwrap();
    let job = &app.asset_gen().jobs()[0];
    assert_eq!(job.provider_id, "web");
    assert_eq!(job.state, AssetGenJobState::Queued);
    let id = job.job_id.clone();
    let sidecar = tmp.0.join("job profiles.json");
    app.run_script_text(&format!(
        "asset_gen_profiles_save \"{}\"",
        sidecar.display()
    ))
    .unwrap();
    assert_eq!(
        AssetGenProfileStore::load_from_path(&sidecar).unwrap(),
        profiles
    );
    assert_eq!(
        app.project_doc(PROFILES_STUDIO_DOC_KEY).unwrap(),
        profiles.to_json_canonical().unwrap()
    );
    assert_eq!(app.asset_gen().registry().job_provider(&id), Some("web"));
    // A rejected save must also leave the running job and previous sidecar intact.
    let original = fs::read(&sidecar).unwrap();
    app.asset_gen_mut().select_provider("web").unwrap();
    fill_document_slots(&mut app);
    let err = app
        .run_script_text(&format!(
            "asset_gen_profiles_save \"{}\"",
            sidecar.display()
        ))
        .unwrap_err();
    assert!(err.contains("project size limit"), "{err}");
    assert_eq!(fs::read(&sidecar).unwrap(), original);
    assert!(app.project_doc(PROFILES_STUDIO_DOC_KEY).is_none());
    assert_eq!(app.asset_gen_profiles(), &profiles);
    assert_eq!(app.asset_gen().registry().job_provider(&id), Some("web"));
    app.run_script_text("asset_gen_poll").unwrap();
    assert_eq!(app.asset_gen().jobs()[0].state, AssetGenJobState::Running);
    let cancelled = app.asset_gen_mut().cancel_job(&id).unwrap();
    assert_eq!(cancelled.state, AssetGenJobState::Cancelled);
    assert_eq!(
        service.calls(),
        [
            "GET /health",
            "POST /v1/generate_image",
            "GET /v1/jobs/live",
            "POST /v1/jobs/live/cancel"
        ]
    );
}

fn local_profiles() -> AssetGenProfileStore {
    AssetGenProfileStore {
        active: Some("local".to_owned()),
        providers: vec![
            ProviderProfile::mock("local", "Local"),
            ProviderProfile::offline(),
        ],
        ..AssetGenProfileStore::offline_default()
    }
}

#[test]
fn failed_profile_output_or_selection_preserves_file_document_and_live_state() {
    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let profiles = local_profiles();
    app.apply_asset_gen_profiles(profiles.clone()).unwrap();
    let original_doc = app.project_doc(PROFILES_STUDIO_DOC_KEY);
    app.asset_gen_mut().select_provider("offline").unwrap();
    app.run_script_text(&format!("asset_gen_profiles_save \"{}\"", tmp.0.display()))
        .unwrap_err();
    assert_eq!(app.project_doc(PROFILES_STUDIO_DOC_KEY), original_doc);
    assert_eq!(app.asset_gen_profiles(), &profiles);
    assert_eq!(
        app.asset_gen().registry().active_provider_id(),
        Some("offline")
    );

    fill_document_slots(&mut app);
    let err = app.run_script_text("asset_gen_provider local").unwrap_err();
    assert!(err.contains("project size limit"), "{err}");
    assert!(app.project_doc(PROFILES_STUDIO_DOC_KEY).is_none());
    assert_eq!(app.asset_gen_profiles(), &profiles);
    assert_eq!(
        app.asset_gen().registry().active_provider_id(),
        Some("offline")
    );
}

#[test]
fn only_successful_install_invalidates_job_routes_and_staged_imports() {
    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.apply_asset_gen_profiles(local_profiles()).unwrap();
    let project = tmp.0.join("import.bssession");
    app.save_project_as(&project).unwrap();
    app.load_session_from_path(&project).unwrap();
    app.run_script_text(
        "asset_gen_generate 32 32 22 private draft\nasset_gen_import last 0 material_texture",
    )
    .unwrap();
    let job = app.asset_gen().jobs()[0].job_id.clone();
    assert_eq!(app.asset_gen().jobs()[0].state, AssetGenJobState::Succeeded);
    assert_eq!(app.asset_gen().imported_assets().len(), 1);
    assert_eq!(
        foundation::path::canonicalize(app.asset_gen().staging_dir().unwrap()).unwrap(),
        foundation::path::canonicalize(tmp.0.join("asset_gen")).unwrap()
    );

    let mut bad = app.capture_session();
    bad.set_studio_doc(PROFILES_STUDIO_DOC_KEY, "bad".to_owned())
        .unwrap();
    assert!(app.apply_session(&bad).is_err());
    assert_eq!(app.asset_gen().registry().job_provider(&job), Some("local"));
    assert_eq!(app.asset_gen().jobs().len(), 1);
    assert_eq!(app.asset_gen().imported_assets().len(), 1);

    app.load_session_from_path(&project).unwrap();
    assert!(app.asset_gen().registry().job_provider(&job).is_none());
    assert!(app.asset_gen().jobs().is_empty());
    assert!(app.asset_gen().imported_assets().is_empty());
    assert!(app.asset_gen().staging_dir().is_none());
    assert!(app.asset_gen().draft().prompt.is_empty());
    assert!(app.asset_gen().last_notice().is_none());
    assert!(
        app.run_script_text("asset_gen_apply_material last")
            .is_err()
    );
    assert!(
        app.run_script_text("asset_gen_import last 0 material_texture")
            .is_err()
    );

    // Explicit configuration replacement in the same project keeps the form only.
    app.run_script_text(
        "asset_gen_generate 32 32 23 same project\nasset_gen_import last 0 material_texture",
    )
    .unwrap();
    assert_eq!(app.asset_gen().imported_assets().len(), 1);
    app.apply_asset_gen_profiles(local_profiles()).unwrap();
    assert_eq!(app.asset_gen().draft().prompt, "same project");
    assert!(app.asset_gen().jobs().is_empty());
    assert!(app.asset_gen().imported_assets().is_empty());
    assert!(app.asset_gen().staging_dir().is_none());
}
