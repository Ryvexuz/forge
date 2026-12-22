//! The compiled `broadsword-studio` binary works from an empty directory outside the
//! repository whose name contains a space, with nothing copied in from the repo: every
//! input is authored here or by the binary itself, and every path it is given is relative
//! to that directory.
//!
//! The child processes do not inherit Cargo's or Broadsword's environment variables (or
//! Cargo's `LD_LIBRARY_PATH`), so they cannot find the source tree through them.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_api::{JsonValue, parse_json, to_json_canonical};
use desktop_studio::agent_stdio::POLICY_DENIED;
use desktop_studio::{GAME_EXE_PACKAGE_NAME, LAUNCHER_SCRIPT_NAME, verify_portable_game_package};

const STUDIO_BIN: &str = env!("CARGO_BIN_EXE_broadsword-studio");

static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

/// Empty directory under the system temp dir, with spaces in its name. Removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after unix epoch")
            .as_nanos();
        let seq = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "forge w14a outside repo {label} {}-{nanos}-{seq}",
            std::process::id()
        ));
        // `create_dir`, not `create_dir_all`: an existing directory must fail the test.
        fs::create_dir(&dir).expect("create scratch dir");
        let scratch = Self(dir);
        assert!(
            listing(&scratch.0).is_empty(),
            "scratch dir must start empty"
        );
        assert!(
            scratch
                .0
                .ancestors()
                .all(|dir| !dir.join("forge.toml").exists()),
            "scratch dir {} is inside a Forge checkout",
            scratch.0.display()
        );
        scratch
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Every file and directory below `root`, as sorted `/`-separated relative paths.
fn listing(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read scratch dir") {
            let path = entry.expect("scratch entry").path();
            let relative = path.strip_prefix(root).expect("entry under root");
            found.push(relative.to_string_lossy().replace('\\', "/"));
            if path.is_dir() {
                stack.push(path);
            }
        }
    }
    found.sort();
    found
}

/// `program` run from `cwd` without the variables that point back into the source tree.
fn outside_command(program: impl AsRef<std::ffi::OsStr>, cwd: &Path) -> Command {
    let mut command = Command::new(program);
    command.current_dir(cwd);
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CARGO") || name.starts_with("BROADSWORD_") {
            command.env_remove(&key);
        }
    }
    command.env_remove("LD_LIBRARY_PATH");
    command
}

fn assert_ok(output: &Output, context: &str) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{context}: status {:?}\nstdout={stdout}\nstderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

fn studio(cwd: &Path, args: &[&str]) -> String {
    let output = outside_command(STUDIO_BIN, cwd)
        .args(args)
        .output()
        .expect("spawn broadsword-studio");
    assert_ok(&output, &format!("broadsword-studio {args:?}"))
}

fn assert_non_empty_file(path: &Path) {
    let meta = fs::metadata(path).unwrap_or_else(|e| panic!("missing {}: {e}", path.display()));
    assert!(
        meta.is_file() && meta.len() > 0,
        "empty or not a file: {}",
        path.display()
    );
}

/// Authors and saves a project with the binary, under a sub-directory and file name that
/// both contain spaces. Returns the path relative to `cwd`. It holds no editable model,
/// which game packaging refuses.
fn author_project(cwd: &Path) -> &'static str {
    const PROJECT: &str = "work files/my project.bssession";
    fs::create_dir(cwd.join("work files")).expect("create work dir");
    fs::write(
        cwd.join("make project.bs"),
        format!(
            "set_biome volcanic\n\
             set_audio_fx warm\n\
             project_save_as \"{PROJECT}\"\n\
             query biome\n\
             query project\n"
        ),
    )
    .expect("write script");
    let stdout = studio(cwd, &["--script", "make project.bs"]);
    assert!(stdout.contains("script_ok"), "{stdout}");
    assert!(stdout.contains("core_copies=0"), "{stdout}");
    assert!(stdout.contains("biome=volcanic"), "{stdout}");
    assert_non_empty_file(&cwd.join(PROJECT));
    PROJECT
}

#[test]
fn smoke_run_starts_cleanly_and_writes_nothing() {
    let scratch = Scratch::new("smoke");
    let stdout = studio(scratch.path(), &["--smoke-frames", "9"]);
    assert!(stdout.contains("ok frames=9 studios=9"), "{stdout}");
    assert!(stdout.contains("core_copies=0"), "{stdout}");
    assert_eq!(listing(scratch.path()), Vec::<String>::new());
}

#[test]
fn script_saves_reloads_and_exports_deliverables() {
    let scratch = Scratch::new("deliverables");
    let root = scratch.path();
    let project = author_project(root);

    // A second process reads the saved project back through a relative path.
    fs::write(
        root.join("check project.bs"),
        "query biome\nquery project\n",
    )
    .expect("write script");
    let stdout = studio(
        root,
        &["--session", project, "--script", "check project.bs"],
    );
    assert!(stdout.contains("biome=volcanic"), "{stdout}");
    assert!(stdout.contains("my project.bssession"), "{stdout}");

    let stdout = studio(
        root,
        &[
            "--session",
            project,
            "--export-deliverables",
            "my deliverables",
        ],
    );
    assert!(stdout.contains("deliverables:"), "{stdout}");
    assert!(stdout.contains("core_copies=0"), "{stdout}");
    let out = root.join("my deliverables");
    for file in [
        "4.3-dcc/hero_character.glb",
        "4.4-image/hero_albedo.png",
        "4.5-cad/filleted_bracket.step",
        "4.5-cad/filleted_bracket.stl",
        "4.5-cad/filleted_bracket.nc",
        "4.6-media/master.edl",
        "4.6-media/reel_master.mp4",
        "4.7-audio/track_01_master.wav",
        "4.10-eda/ctrl_board.gbr",
        "4.10-eda/ctrl_board.drl",
        "4.11-geo/alpine_ridge_map.svg",
        "4.11-geo/geo_terrain.bslevel",
    ] {
        assert_non_empty_file(&out.join(file));
    }
}

/// Builds `broadsword-game` beside `broadsword-studio`, where packaging looks for it.
/// This is test setup, so it runs in the workspace with Cargo's environment intact.
fn build_game_beside_studio() {
    let profile_dir = Path::new(STUDIO_BIN).parent().expect("binary directory");
    let target_dir = profile_dir.parent().expect("target directory");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut build = Command::new(cargo);
    build
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args(["build", "--locked", "--offline"])
        .args(["-p", "game-runtime", "--bin", "broadsword-game"])
        .env("CARGO_TARGET_DIR", target_dir);
    if profile_dir.file_name().is_some_and(|n| n == "release") {
        build.arg("--release");
    }
    let output = build.output().expect("spawn cargo build");
    assert_ok(&output, "cargo build broadsword-game");
}

#[test]
fn portable_game_package_runs_after_being_moved() {
    build_game_beside_studio();
    let scratch = Scratch::new("package");
    let root = scratch.path();
    let project = author_project(root);

    let stdout = studio(
        root,
        &["--session", project, "--package-game", "game package"],
    );
    assert!(stdout.starts_with("broadsword_studio: "), "{stdout}");
    let packaged = root.join("game package");
    verify_portable_game_package(&packaged).expect("package verifies");
    assert_non_empty_file(&packaged.join(GAME_EXE_PACKAGE_NAME));

    let moved = root.join("moved game package");
    fs::rename(&packaged, &moved).expect("move package");
    verify_portable_game_package(&moved).expect("moved package verifies");

    // The launcher is started from outside the package. The Windows launcher forwards no
    // arguments, so there the packaged executable is run headlessly itself.
    let mut game = if cfg!(windows) {
        let mut game = outside_command(moved.join(GAME_EXE_PACKAGE_NAME), root);
        game.arg("--manifest")
            .arg(moved.join("export_manifest.json"));
        game
    } else {
        outside_command(moved.join(LAUNCHER_SCRIPT_NAME), root)
    };
    let output = game
        .args(["--smoke-frames", "8"])
        .output()
        .expect("launch packaged game");
    let stdout = assert_ok(&output, "packaged game");
    assert!(stdout.contains("manifest_verified=true"), "{stdout}");
}

fn text(value: &str) -> JsonValue {
    JsonValue::String(value.into())
}

fn object(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

fn request(id: i64, method: &str, params: JsonValue) -> String {
    to_json_canonical(&object(vec![
        ("jsonrpc", text("2.0")),
        ("id", JsonValue::Int(id)),
        ("method", text(method)),
        ("params", params),
    ]))
    .expect("encode request")
}

fn call(id: i64, tool: &str, arguments: JsonValue) -> String {
    request(
        id,
        "tools/call",
        object(vec![("name", text(tool)), ("arguments", arguments)]),
    )
}

fn handshake() -> [String; 3] {
    [
        request(
            1,
            "initialize",
            object(vec![("protocolVersion", text("2024-11-05"))]),
        ),
        // A notification: it must not be answered.
        to_json_canonical(&object(vec![
            ("jsonrpc", text("2.0")),
            ("method", text("notifications/initialized")),
        ]))
        .expect("encode notification"),
        request(2, "tools/list", object(vec![])),
    ]
}

/// One `--agent --mcp` process fed `lines`, then end of input. Stdout must hold nothing but
/// JSON-RPC 2.0 replies, stderr nothing, and the exit must be clean.
fn agent_session(cwd: &Path, args: &[&str], lines: &[String]) -> BTreeMap<i64, JsonValue> {
    let mut child = outside_command(STUDIO_BIN, cwd)
        .args(["--agent", "--mcp"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn broadsword-studio --agent");
    {
        let mut stdin = child.stdin.take().expect("child stdin");
        for line in lines {
            writeln!(stdin, "{line}").expect("write request");
        }
    }
    let output = child.wait_with_output().expect("agent exit");
    let stdout = assert_ok(&output, "agent session");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "", "agent stderr");
    let mut replies = BTreeMap::new();
    for line in stdout.lines() {
        let reply = parse_json(line).unwrap_or_else(|e| panic!("not JSON ({e}): {line}"));
        assert_eq!(
            reply.get("jsonrpc").and_then(JsonValue::as_str),
            Some("2.0"),
            "{line}"
        );
        let id = reply
            .get("id")
            .and_then(JsonValue::as_i64)
            .unwrap_or_else(|| panic!("reply without id: {line}"));
        assert!(replies.insert(id, reply).is_none(), "duplicate reply {id}");
    }
    replies
}

fn result(replies: &BTreeMap<i64, JsonValue>, id: i64) -> &JsonValue {
    replies[&id]
        .get("result")
        .unwrap_or_else(|| panic!("request {id} failed: {:?}", replies[&id]))
}

fn tool_output(replies: &BTreeMap<i64, JsonValue>, id: i64) -> &JsonValue {
    let result = result(replies, id);
    assert_eq!(
        result.get("isError").and_then(JsonValue::as_bool),
        Some(false),
        "request {id}: {result:?}"
    );
    result.get("structuredContent").expect("structured content")
}

fn assert_handshake(replies: &BTreeMap<i64, JsonValue>) {
    assert_eq!(
        result(replies, 1)
            .get("serverInfo")
            .and_then(|info| info.get("name"))
            .and_then(JsonValue::as_str),
        Some("broadsword-studio")
    );
    let listed = result(replies, 2);
    for tool in [
        "studio.capabilities",
        "studio.run_verb",
        "habit.build_level",
    ] {
        assert!(
            to_json_canonical(listed)
                .expect("encode tools")
                .contains(&format!("\"{tool}\"")),
            "tools/list lacks {tool}"
        );
    }
}

#[test]
fn agent_read_only_session_answers_and_writes_nothing() {
    let scratch = Scratch::new("agent read only");
    let mut lines = handshake().to_vec();
    lines.push(call(3, "studio.capabilities", object(vec![])));
    lines.push(call(
        4,
        "studio.save_project",
        object(vec![("path", text("refused.bssession"))]),
    ));
    let replies = agent_session(scratch.path(), &[], &lines);

    assert_eq!(replies.len(), 4, "{replies:?}");
    assert_handshake(&replies);
    let status = tool_output(&replies, 3);
    assert_eq!(status.get("out_dir"), Some(&JsonValue::Null));
    assert_eq!(
        status.get("commands_used").and_then(JsonValue::as_i64),
        Some(0)
    );
    assert_eq!(
        replies[&4]
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(POLICY_DENIED),
        "{:?}",
        replies[&4]
    );
    assert_eq!(listing(scratch.path()), Vec::<String>::new());
}

#[test]
fn agent_writes_only_under_a_relative_out_dir() {
    const BRIEF: &str = "Create Rain Cove\n\
        Start at -10.5 -10.5\n\
        Place crystal Lagoon at -10.5 -1.5\n\
        Place crystal Pier at -10.5 4.5\n\
        Play forward for 250 ticks";
    let scratch = Scratch::new("agent write");
    let mut lines = handshake().to_vec();
    lines.push(call(
        3,
        "habit.build_level",
        object(vec![("brief", text(BRIEF)), ("name", text("cove"))]),
    ));
    lines.push(call(
        4,
        "habit.playtest_level",
        object(vec![("name", text("cove"))]),
    ));
    lines.push(call(
        5,
        "studio.save_project",
        object(vec![("path", text("agent project.bssession"))]),
    ));
    lines.push(call(
        6,
        "studio.open_project",
        object(vec![("path", text("agent project.bssession"))]),
    ));
    lines.push(call(7, "studio.capabilities", object(vec![])));
    let replies = agent_session(
        scratch.path(),
        &["--grant", "scene_mutate", "--out", "agent out"],
        &lines,
    );

    assert_eq!(replies.len(), 7, "{replies:?}");
    assert_handshake(&replies);
    tool_output(&replies, 3);
    assert_eq!(
        tool_output(&replies, 4)
            .get("completed")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    tool_output(&replies, 5);
    tool_output(&replies, 6);
    assert!(
        tool_output(&replies, 7)
            .get("commands_used")
            .and_then(JsonValue::as_i64)
            .is_some_and(|used| used > 0)
    );

    let out = scratch.path().join("agent out");
    assert_non_empty_file(&out.join("cove/level.bslevel"));
    assert_non_empty_file(&out.join("cove/level.habit"));
    assert_non_empty_file(&out.join("agent project.bssession"));
    let stray: Vec<String> = listing(scratch.path())
        .into_iter()
        .filter(|path| path != "agent out" && !path.starts_with("agent out/"))
        .collect();
    assert_eq!(stray, Vec::<String>::new(), "written outside --out");
}
