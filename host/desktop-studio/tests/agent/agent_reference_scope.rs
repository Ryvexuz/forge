//! Project files cannot authorize reads beyond the agent's output grant.
use crate::scratch;
use agent_api::{JsonValue, parse_json};
use desktop_studio::{
    DesktopStudioApp as App, media_workspace::MediaWorkspaceConfig, studio_shell::StudioId,
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        let dir = scratch::create_dir(std::env::temp_dir(), "agent references");
        fs::create_dir(dir.join("out")).unwrap();
        Self(dir)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_and_query(root: &Path) -> Vec<JsonValue> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .args(["--agent", "--grant", "scene_mutate", "--out"])
        .arg(root.join("out"))
        .env("FORGE_SCRATCH_DIR", root.join("scratch"))
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(br#"{"jsonrpc":"2.0","id":1,"method":"studio.open_project","params":{"path":"sample.bssession"}}
{"jsonrpc":"2.0","id":2,"method":"studio.run_verb","params":{"verb":"media_footage","args":[]}}
"#).unwrap();
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let results: Vec<_> = text.lines().map(|line| parse_json(line).unwrap()).collect();
    assert_eq!(results.len(), 2, "{text}");
    results
}

fn audio_project(root: &Path, wav: &Path, live: bool) {
    fs::write(wav, mediaio::encode_pcm16_wav_bytes(48_000, &[411; 48_000])).unwrap();
    let mut app = App::new_cpu_preview();
    app.select_studio(if live { StudioId::Media } else { StudioId::Dcc });
    app.bind_media_clip(3, wav).unwrap();
    if live {
        app.open_media_workspace_with(MediaWorkspaceConfig {
            width: 128,
            height: 72,
            fps: 24,
            sample_rate: 48_000,
            cache_bytes: 1 << 20,
        })
        .unwrap();
    } else {
        app.select_studio(StudioId::Media);
        assert!(app.media_workspace().is_none());
    }
    app.save_project_as(&root.join("out/sample.bssession"))
        .unwrap();
}

fn outside_audio(live: bool) {
    let dir = Folder::new();
    let wav = dir.0.join("nongranted-track.wav");
    audio_project(&dir.0, &wav, live);
    let project = dir.0.join("out/sample.bssession");
    let saved = fs::read(&project).unwrap();
    // Stale access time on a real audio file, so even an attempted probe
    // is observable on a relatime mount. Trace the child for stat calls.
    #[cfg(target_os = "linux")]
    let accessed = mark_unread(&wav);
    let replies = open_and_query(&dir.0);
    #[cfg(target_os = "linux")]
    assert_eq!(
        fs::metadata(&wav).unwrap().accessed().unwrap(),
        accessed,
        "opened external audio: {replies:?}"
    );
    let error = replies[0]
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(JsonValue::as_str)
        .unwrap_or_else(|| panic!("project referenced audio outside the grant: {replies:?}"));
    assert!(error.contains("outside --out"), "{error}");
    assert!(replies[1].get("result").is_some(), "{replies:?}");
    assert!(!format!("{:?}", replies[1]).contains("nongranted-track.wav"));
    assert_eq!(fs::read(project).unwrap(), saved);
}

#[test]
fn refuses_ungranted_audio_before_restoring_live_media() {
    outside_audio(true);
}
#[test]
fn refuses_ungranted_audio_before_its_deferred_probe() {
    outside_audio(false);
}
#[test]
fn authorized_media_reconstructs_and_can_be_queried() {
    let dir = Folder::new();
    let wav = dir.0.join("out/allowed.wav");
    audio_project(&dir.0, &wav, true);
    let replies = open_and_query(&dir.0);
    assert!(
        replies.iter().all(|r| r.get("result").is_some()),
        "{replies:?}"
    );
    assert!(
        format!("{:?}", replies[1]).contains("allowed.wav"),
        "{replies:?}"
    );
}

use agent_api::{PermissionScope, mcp::json_obj, to_json_canonical};
use desktop_studio::{
    agent_stdio::{AgentGrant, AgentStdioServer},
    asset_gen::{AssetGenProfileStore, PROFILES_STUDIO_DOC_KEY, ProviderProfile},
    dcc_stage::{DccStageSession, DccStageState},
    project_docs::{artifact_index::ArtifactIndex, dcc_stage},
};

fn string(s: &str) -> JsonValue {
    JsonValue::String(s.to_owned())
}

// Exercise the same registry, command budgeting and persistent app as stdio,
// with a chance to change the real filesystem between two individual requests.
struct Agent(AgentStdioServer);
impl Agent {
    fn new(out: Option<PathBuf>) -> Self {
        let mut grant = AgentGrant {
            out_dir: out,
            ..AgentGrant::default()
        };
        grant.scopes.insert(PermissionScope::SceneMutate);
        Self(AgentStdioServer::new(grant, false))
    }

    fn verb(&mut self, name: &str, args: &[&str]) -> Result<JsonValue, String> {
        let params = json_obj(vec![
            ("verb", string(name)),
            (
                "args",
                JsonValue::Array(args.iter().map(|s| string(s)).collect()),
            ),
        ]);
        let request = to_json_canonical(&json_obj(vec![
            ("jsonrpc", string("2.0")),
            ("id", JsonValue::Int(8)),
            ("method", string("studio.run_verb")),
            ("params", params),
        ]))
        .unwrap();
        let reply = parse_json(&self.0.handle_line(&request).unwrap()).unwrap();
        if let Some(result) = reply.get("result") {
            Ok(result.clone())
        } else {
            Err(reply
                .get("error")
                .unwrap()
                .get("message")
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned())
        }
    }

    fn open(&mut self) -> Result<JsonValue, String> {
        self.verb("project_open", &["sample.bssession"])
    }
}

fn write_dcc(out: &Path, state: DccStageState) {
    let mut data = App::new_cpu_preview().capture_project().unwrap();
    data.set_studio_doc(dcc_stage::DOC_KEY, state.to_json_string().unwrap())
        .unwrap();
    fs::write(out.join("sample.bssession"), data.to_text()).unwrap();
}

#[cfg(target_os = "linux")]
fn mark_unread(path: &Path) -> std::time::SystemTime {
    let file = fs::File::open(path).unwrap();
    file.set_times(fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH))
        .unwrap();
    file.metadata().unwrap().accessed().unwrap()
}

#[test]
fn incoming_dcc_references_cannot_replace_the_open_project_or_read_external_files() {
    let dir = Folder::new();
    let out = dir.0.join("out");
    let rig = dir.0.join("ungranted-biped.rigproj");
    fs::write(
        &rig,
        DccStageSession::new()
            .unwrap()
            .rig_project
            .to_canonical_string(),
    )
    .unwrap();
    #[cfg(target_os = "linux")]
    let before = mark_unread(&rig);
    let mut agent = Agent::new(Some(out.clone()));
    agent.verb("project_save_as", &["current"]).unwrap();
    let old = fs::read(out.join("current.bssession")).unwrap();
    let state = agent.verb("query", &["project"]).unwrap();
    let external = Some(rig.to_str().unwrap().to_owned());
    for denied in [
        DccStageState {
            rig_asset_path: external.clone(),
            ..Default::default()
        },
        DccStageState {
            character_asset_path: external.clone(),
            ..Default::default()
        },
        DccStageState {
            usd_stage_path: external,
            ..Default::default()
        },
        DccStageState {
            rig_asset_path: Some("../missing.rigproj".into()),
            ..Default::default()
        },
        DccStageState {
            last_lookdev_output_png: Some("../result.png".into()),
            ..Default::default()
        },
    ] {
        write_dcc(&out, denied);
        let error = agent.open().unwrap_err();
        assert!(error.contains("outside --out"), "{error}");
        assert_eq!(agent.verb("query", &["project"]).unwrap(), state);
    }
    #[cfg(target_os = "linux")]
    assert_eq!(fs::metadata(&rig).unwrap().accessed().unwrap(), before);
    assert_eq!(fs::read(out.join("current.bssession")).unwrap(), old);
    assert!(!dir.0.join("result.png").exists());
}

#[test]
fn dcc_project_relative_rig_uses_the_project_directory_and_can_retry() {
    let dir = Folder::new();
    let out = dir.0.join("out");
    let rig = out.join("local-biped.rigproj");
    write_dcc(
        &out,
        DccStageState {
            rig_asset_path: Some("local-biped.rigproj".into()),
            ..Default::default()
        },
    );
    fs::write(&rig, "truncated").unwrap();
    let mut agent = Agent::new(Some(out));
    let error = agent.open().unwrap_err();
    assert!(
        error.contains("local-biped.rigproj") && error.contains("failed to parse"),
        "{error}"
    );
    fs::write(
        &rig,
        DccStageSession::new()
            .unwrap()
            .rig_project
            .to_canonical_string(),
    )
    .unwrap();
    agent.open().unwrap();
}

#[test]
fn agent_declines_automatic_usd_composition_but_interactive_open_is_unchanged() {
    let dir = Folder::new();
    let out = dir.0.join("out");
    let usd = out.join("scene.usda");
    fs::write(&usd, "#usda 1.0\n\ndef Xform \"World\" {}\n").unwrap();
    write_dcc(
        &out,
        DccStageState {
            usd_stage_path: Some(usd.to_str().unwrap().into()),
            usd_backend_preference: Some(desktop_studio::dcc_stage::UsdBackendKind::PureRust),
            ..Default::default()
        },
    );
    #[cfg(target_os = "linux")]
    let before = mark_unread(&usd);
    let error = Agent::new(Some(out.clone())).open().unwrap_err();
    assert!(
        error.contains("Cannot authorize referenced USD layers"),
        "{error}"
    );
    #[cfg(target_os = "linux")]
    assert_eq!(fs::metadata(&usd).unwrap().accessed().unwrap(), before);
    App::new_cpu_preview()
        .open_project(&out.join("sample.bssession"))
        .unwrap();
}

#[cfg(unix)]
fn redirect_directory(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(windows)]
fn redirect_directory(target: &Path, link: &Path) {
    // Directory junctions are reparse points even though is_symlink() is false.
    let status = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .status()
        .unwrap();
    assert!(status.success());
}

#[cfg(any(unix, windows))]
#[test]
fn rechecks_a_retargeted_footage_directory_before_deferred_probe_and_retry() {
    let dir = Folder::new();
    let out = dir.0.join("out");
    let folder = out.join("source");
    fs::create_dir(&folder).unwrap();
    let path = folder.join("allowed.wav");
    audio_project(&dir.0, &path, false);
    let mut agent = Agent::new(Some(out.clone()));
    agent.open().unwrap();
    let saved = dir.0.join("redirected");
    fs::rename(&folder, &saved).unwrap();
    #[cfg(target_os = "linux")]
    let wav = saved.join("allowed.wav");
    #[cfg(target_os = "linux")]
    let before = mark_unread(&wav);
    redirect_directory(&saved, &folder);
    let error = agent.verb("media_footage", &[]).unwrap_err();
    assert!(error.contains("link"), "{error}");
    #[cfg(target_os = "linux")]
    assert_eq!(fs::metadata(&wav).unwrap().accessed().unwrap(), before);
    fs::rename(&folder, dir.0.join("retired-link")).unwrap();
    fs::rename(&saved, &folder).unwrap();
    let report = agent.verb("media_footage", &[]).unwrap();
    assert!(format!("{report:?}").contains("allowed.wav"), "{report:?}");
}

#[cfg(any(unix, windows))]
#[test]
fn material_library_listing_is_scoped_even_for_a_read_only_request() {
    let dir = Folder::new();
    let out = dir.0.join("out");
    let folder = out.join("library");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("local.bsg"), "local").unwrap();
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(&dir.0);
    fs::write(dir.0.join("outside.bsg"), "private").unwrap();
    let mut unbound = Agent::new(None);
    let error = unbound.verb("graph_group_list", &[]).unwrap_err();
    assert!(error.contains("library"), "{error}");
    let mut agent = Agent::new(Some(out.clone()));
    let initial = agent.verb("graph_group_list", &[]).unwrap();
    assert!(!format!("{initial:?}").contains("outside"));
    agent.verb("graph_library_dir", &["library"]).unwrap();
    let selected = agent.verb("graph_group_list", &[]).unwrap();
    assert!(format!("{selected:?}").contains("local"), "{selected:?}");
    fs::rename(&folder, out.join("previous")).unwrap();
    let external = dir.0.join("private");
    fs::create_dir(&external).unwrap();
    redirect_directory(&external, &folder);
    for verb in ["graph_group_list", "graph_list", "graph_linked_stale"] {
        let error = agent.verb(verb, &[]).unwrap_err();
        assert!(error.contains("link"), "{verb}: {error}");
    }
}

#[cfg(unix)]
#[test]
fn nested_draft_link_is_refused_before_outside_group_parse() {
    let dir = Folder::new();
    let out = dir.0.join("out");
    let tint = out.join("tint.bsg");
    fs::write(&tint, "schema=1\nkind=subgraph\nnodes\n0,image.solid,0,0,width=64;height=64;value=0.25\nedges\nexports\nout_0_out,0.out,out\n").unwrap();
    fs::write(out.join("nested.bsg"), "schema=1\nkind=subgraph\nnodes\n0,asset/tint.bsg,0,0,instance=0\nedges\nexports\nout_0_out,0.out_0_out,out\n").unwrap();
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(&out);
    app.run_script_text("graph_new\ngraph_group_insert nested 20 0")
        .unwrap();
    app.save_project_as(&out.join("sample.bssession")).unwrap();
    let outside = dir.0.join("tint.bsg");
    fs::rename(&tint, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &tint).unwrap();
    #[cfg(target_os = "linux")]
    let before = mark_unread(&outside);
    let mut agent = Agent::new(Some(out));
    let error = agent.open().unwrap_err();
    assert!(
        error.contains("regular file") || error.contains("link"),
        "{error}"
    );
    #[cfg(target_os = "linux")]
    assert_eq!(fs::metadata(&outside).unwrap().accessed().unwrap(), before);
    fs::rename(&tint, dir.0.join("retired-link")).unwrap();
    fs::rename(outside, tint).unwrap();
    agent.open().unwrap();
}

#[cfg(unix)]
#[test]
fn gltf_sidecar_is_authorized_before_even_opening_the_rig() {
    let dir = Folder::new();
    let out = dir.0.join("out");
    let rig = out.join("local.gltf");
    let outside = dir.0.join("external.bin");
    fs::write(&rig, "{}").unwrap();
    fs::write(&outside, [0; 16]).unwrap();
    std::os::unix::fs::symlink(&outside, out.join("local.bin")).unwrap();
    write_dcc(
        &out,
        DccStageState {
            rig_asset_path: Some("local.gltf".into()),
            ..Default::default()
        },
    );
    #[cfg(target_os = "linux")]
    let before = (mark_unread(&rig), mark_unread(&outside));
    let error = Agent::new(Some(out)).open().unwrap_err();
    assert!(
        error.contains("local.bin") && error.contains("link"),
        "{error}"
    );
    #[cfg(target_os = "linux")]
    assert_eq!(
        (
            fs::metadata(&rig).unwrap().accessed().unwrap(),
            fs::metadata(&outside).unwrap().accessed().unwrap()
        ),
        before
    );
}

#[cfg(any(unix, windows))]
#[test]
fn checks_index_paths_before_adoption_and_again_at_save_as_destination() {
    let dir = Folder::new();
    let out = dir.0.join("out");
    let folder = out.join("cache");
    let redirected = dir.0.join("ungranted");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("bake.bin"), b"our bake").unwrap();
    let mut app = App::new_cpu_preview();
    let mut index = ArtifactIndex::new();
    index
        .insert_file(&out, "bake://one", "cache/bake.bin")
        .unwrap();
    app.set_artifact_index(index).unwrap();
    app.save_project_as(&out.join("sample.bssession")).unwrap();
    let original = fs::read(out.join("sample.bssession")).unwrap();
    fs::rename(&folder, &redirected).unwrap();
    redirect_directory(&redirected, &folder);
    #[cfg(target_os = "linux")]
    let before = mark_unread(&redirected.join("bake.bin"));
    let mut agent = Agent::new(Some(out.clone()));
    let error = agent.open().unwrap_err();
    assert!(error.contains("link") && error.contains("cache"), "{error}");
    #[cfg(target_os = "linux")]
    assert_eq!(
        fs::metadata(redirected.join("bake.bin"))
            .unwrap()
            .accessed()
            .unwrap(),
        before
    );
    let destination = out.join("copy");
    fs::create_dir(&destination).unwrap();
    fs::rename(&folder, destination.join("cache")).unwrap();
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("bake.bin"), b"our bake").unwrap();
    agent.open().unwrap();
    let error = agent.verb("project_save_as", &["copy/next"]).unwrap_err();
    assert!(error.contains("link") && error.contains("cache"), "{error}");
    assert!(!destination.join("next.bssession").exists());
    assert_eq!(fs::read(out.join("sample.bssession")).unwrap(), original);
    #[cfg(target_os = "linux")]
    assert_eq!(
        fs::metadata(redirected.join("bake.bin"))
            .unwrap()
            .accessed()
            .unwrap(),
        before
    );
}

#[cfg(any(unix, windows))]
#[test]
fn checks_conventional_artifact_tree_even_with_no_index() {
    let dir = Folder::new();
    let out = dir.0.join("out");
    let tree = out.join("sample_artifacts");
    let outside = dir.0.join("external-artifacts");
    fs::create_dir(&outside).unwrap();
    fs::create_dir(&tree).unwrap();
    App::new_cpu_preview()
        .save_project_as(&out.join("sample.bssession"))
        .unwrap();
    let mut agent = Agent::new(Some(out.clone()));
    agent.open().unwrap();
    redirect_directory(&outside, &tree.join("jobs"));
    for error in [
        agent.verb("project_save", &[]).unwrap_err(),
        Agent::new(Some(out)).open().unwrap_err(),
    ] {
        assert!(error.contains("jobs") && error.contains("link"), "{error}");
    }
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}

fn write_result(path: &Path, saved: &Path, pixel: &[u8]) {
    let artifact = json_obj(vec![
        ("id", string("one")),
        ("kind", string("image_rgba")),
        ("mime_type", string("application/octet-stream")),
        ("filename", string("pixel.rgba")),
        ("width", JsonValue::Int(1)),
        ("height", JsonValue::Int(1)),
        ("saved_path", string(saved.to_str().unwrap())),
        ("sha256_hex", string(&foundation::sha256::sha256_hex(pixel))),
    ]);
    let result = json_obj(vec![
        ("job_id", string("three")),
        ("artifacts", JsonValue::Array(vec![artifact])),
    ]);
    fs::write(path, to_json_canonical(&result).unwrap()).unwrap();
}

#[test]
fn checks_saved_artifact_reference_before_inspection_or_staging() {
    let dir = Folder::new();
    let out = dir.0.join("out");
    let source = out.join("producer");
    let result = out.join("result.json");
    let pixel = [35, 90, 128, 255];
    fs::create_dir(&source).unwrap();
    let mut agent = Agent::new(Some(out.clone()));
    agent.verb("project_save_as", &["sample"]).unwrap();
    let args = ["producer", "result.json", "0", "image_canvas"];
    for outside in [dir.0.join("nongranted-pixel.rgba"), out.join("other.rgba")] {
        fs::write(&outside, pixel).unwrap();
        write_result(&result, &outside, &pixel);
        #[cfg(target_os = "linux")]
        let before = mark_unread(&outside);
        let error = agent.verb("asset_gen_import_saved", &args).unwrap_err();
        assert!(error.contains("outside source root"), "{error}");
        assert!(!out.join("asset_gen").exists());
        #[cfg(target_os = "linux")]
        assert_eq!(fs::metadata(outside).unwrap().accessed().unwrap(), before);
    }
    let inside = source.join("source.rgba");
    fs::write(&inside, pixel).unwrap();
    write_result(&result, &inside, &pixel);
    agent.verb("asset_gen_import_saved", &args).unwrap();
    assert_eq!(
        fs::read(out.join("asset_gen/image_canvas/pixel.rgba")).unwrap(),
        pixel
    );
}

#[test]
fn writable_project_cannot_grant_automatic_provider_contact() {
    let dir = Folder::new();
    let out = dir.0.join("out");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut profile = ProviderProfile::diffusers_http(
        "local-probe",
        "Local probe",
        format!("http://{}", listener.local_addr().unwrap()),
    );
    profile.timeout_ms = Some(1000);
    let profiles = AssetGenProfileStore {
        providers: vec![ProviderProfile::offline(), profile],
        active: Some("local-probe".into()),
        ..AssetGenProfileStore::offline_default()
    };
    let mut data = App::new_cpu_preview().capture_project().unwrap();
    data.set_studio_doc(
        PROFILES_STUDIO_DOC_KEY,
        profiles.to_json_canonical().unwrap(),
    )
    .unwrap();
    fs::write(out.join("sample.bssession"), data.to_text()).unwrap();
    let mut agent = Agent::new(Some(out.clone()));
    agent.open().unwrap();
    let panel = agent.verb("query", &["asset_gen_panel"]).unwrap();
    assert!(format!("{panel:?}").contains("local-probe"), "{panel:?}");
    agent.verb("project_save", &[]).unwrap();
    assert!(
        fs::read_to_string(out.join("sample.bssession"))
            .unwrap()
            .contains("local-probe")
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[cfg(any(unix, windows))]
#[test]
fn linked_slot_diagnostics_do_not_probe_an_ungranted_legacy_target() {
    let dir = Folder::new();
    let out = dir.0.join("out");
    let mut agent = Agent::new(Some(out.clone()));
    agent.verb("project_save_as", &["active"]).unwrap();
    agent.verb("graph_new", &[]).unwrap();
    let missing = agent.verb("graph_slot_insert_linked", &["3"]).unwrap_err();
    assert!(!missing.contains("legacy"), "{missing}");

    let legacy = out.join("material-03.bsgraph");
    let external = dir.0.join("ungranted-legacy");
    fs::create_dir(&external).unwrap();
    redirect_directory(&external, &legacy);
    let redirected = agent.verb("graph_slot_insert_linked", &["3"]).unwrap_err();
    assert_eq!(redirected, missing);
    fs::rename(&legacy, dir.0.join("retired-link")).unwrap();
    fs::write(&legacy, "schema=1\nkind=subgraph\nnodes\nedges\nexports\n").unwrap();
    let regular = agent.verb("graph_slot_insert_linked", &["3"]).unwrap_err();
    assert!(regular.contains("legacy expanding"), "{regular}");

    #[cfg(unix)]
    {
        // A dangling link is distinct from a missing file. Do not inspect
        // the external target to decide whether to offer the legacy slot.
        std::os::unix::fs::symlink(
            dir.0.join("ungranted-linked-group.bsg"),
            out.join("material-03.bsg"),
        )
        .unwrap();
        let error = agent.verb("graph_slot_insert_linked", &["3"]).unwrap_err();
        assert!(error.contains("regular file"), "{error}");
    }
}
