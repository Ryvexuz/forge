//! The one rust-analyzer LSP driver: staged single-library operations and
//! workspace renames share its process containment and its time, memory and
//! output limits ([`EditorConfig`]'s message, header, JSON depth and stderr
//! caps).

use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use code_editor::{
    ChildSupervisor, EditorConfig, JsonValue as J, LspEvent, LspSession, PositionEncoding,
};

/// Whole session, from spawn to the last answer.
const SESSION_LIMIT: Duration = Duration::from_secs(45);
const INITIALIZE_LIMIT: Duration = Duration::from_secs(15);
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);
/// How often a wait checks for cancellation.
const POLL: Duration = Duration::from_millis(50);

type Result<T> = std::result::Result<T, String>;

pub(crate) fn object<const N: usize>(items: [(&str, J); N]) -> J {
    J::Object(items.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

pub(crate) fn string(s: &str) -> J {
    J::String(s.into())
}

pub(crate) fn uri(path: &Path) -> Result<String> {
    let s = path.to_str().ok_or("non UTF-8 source path")?;
    let s = s.strip_prefix(r"\\?\").unwrap_or(s).replace('\\', "/");
    let mut encoded = String::from("file://");
    if !s.starts_with('/') {
        encoded.push('/');
    }
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(encoded)
}

/// A `rust-analyzer`-style command in `dir` with a minimal, offline
/// environment. `toolchain` selects a rustup toolchain; `None` leaves the
/// choice to the caller's `RUSTUP_TOOLCHAIN` or the directory's override.
/// Rustup is never allowed to install anything.
pub(crate) fn tool_command(program: &str, toolchain: Option<&str>, dir: &Path) -> Command {
    let mut cmd = match toolchain {
        Some(toolchain) if crate::rust_toolchain::rustup_available() => {
            let mut cmd = Command::new("rustup");
            cmd.args(["run", toolchain, program]);
            cmd
        }
        _ => crate::rust_toolchain::rust_tool_command(program, None),
    };
    cmd.env_clear().current_dir(dir);
    for name in [
        "PATH",
        "PATHEXT",
        "SYSTEMROOT",
        "SYSTEMDRIVE",
        "WINDIR",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        "USERPROFILE",
        "HOME",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "CARGO_TARGET_DIR",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        if let Some(v) = std::env::var_os(name) {
            cmd.env(name, v);
        }
    }
    cmd.env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_BUILD_JOBS", "1")
        .env("RUSTUP_AUTO_INSTALL", "0");
    match toolchain {
        Some(toolchain) => {
            cmd.env("RUSTUP_TOOLCHAIN", toolchain);
        }
        None => {
            if let Some(v) = std::env::var_os("RUSTUP_TOOLCHAIN") {
                cmd.env("RUSTUP_TOOLCHAIN", v);
            }
        }
    }
    cmd
}

/// An initialized, fully loaded analyzer for one project root. Dropping it
/// kills the process tree.
pub(crate) struct Analyzer<'a> {
    child: ChildSupervisor,
    session: LspSession,
    deadline: Instant,
    next: i64,
    /// What the analyzer said was wrong with a project it still loaded.
    pub(crate) warning: Option<String>,
    stop: &'a dyn Fn() -> Option<String>,
}

impl<'a> Analyzer<'a> {
    /// Spawns `command` on the Cargo project at `root` and waits until it has
    /// finished loading. Build scripts and proc macros stay disabled.
    /// `accept_warnings` also accepts a project loaded with health `warning`;
    /// only use it when the caller verifies every answer it depends on.
    /// Every wait gives up, with its reason, once `stop` returns one. The
    /// process tree is killed when this value is dropped, on success or not.
    pub(crate) fn start(
        command: Command,
        root: &Path,
        accept_warnings: bool,
        stop: &'a dyn Fn() -> Option<String>,
    ) -> Result<Self> {
        let deadline = Instant::now() + SESSION_LIMIT;
        let manifest: PathBuf = root.join("Cargo.toml");
        let manifest = manifest.to_str().ok_or("non UTF-8 source path")?;
        let root_uri = uri(root)?;
        let mut session = LspSession::new();
        let (init, mut request) = session.begin_initialize(Some(&root_uri));
        if let J::Object(map) = &mut request
            && let Some(J::Object(params)) = map.get_mut("params")
        {
            params.insert(
                "capabilities".into(),
                object([
                    (
                        "experimental",
                        object([("serverStatusNotification", J::Bool(true))]),
                    ),
                    (
                        "general",
                        object([("positionEncodings", J::Array(vec![string("utf-16")]))]),
                    ),
                    ("textDocument", object([("diagnostic", object([]))])),
                ]),
            );
            params.insert(
                "initializationOptions".into(),
                object([
                    ("checkOnSave", J::Bool(false)),
                    ("references", object([("excludeTests", J::Bool(false))])),
                    (
                        "cargo",
                        object([
                            ("allTargets", J::Bool(true)),
                            ("buildScripts", object([("enable", J::Bool(false))])),
                            ("extraArgs", J::Array(vec![string("--offline")])),
                        ]),
                    ),
                    ("procMacro", object([("enable", J::Bool(false))])),
                    // Priming caches for a whole workspace only delays the
                    // few files a rename reads.
                    ("cachePriming", object([("enable", J::Bool(false))])),
                    // Renames depend on the `inactive_code` diagnostic.
                    (
                        "diagnostics",
                        object([
                            ("enable", J::Bool(true)),
                            ("disabled", J::Array(Vec::new())),
                        ]),
                    ),
                    (
                        "linkedProjects",
                        J::Array(vec![string(
                            manifest.strip_prefix(r"\\?\").unwrap_or(manifest),
                        )]),
                    ),
                ]),
            );
        }
        let mut child =
            ChildSupervisor::spawn(command, &EditorConfig::default()).map_err(|e| e.to_string())?;
        child.send_message(&request).map_err(|e| e.to_string())?;
        let mut analyzer = Self {
            child,
            session,
            deadline,
            next: 100,
            warning: None,
            stop,
        };
        analyzer.initialized(init)?;
        analyzer.wait_until_loaded(accept_warnings)?;
        Ok(analyzer)
    }

    /// The next message before `until`, unless told to stop.
    fn receive(&mut self, until: Instant, on_timeout: &str) -> Result<J> {
        loop {
            if let Some(why) = (self.stop)() {
                return Err(why);
            }
            let wait = until.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return Err(on_timeout.into());
            }
            let message = self
                .child
                .poll_message(wait.min(POLL))
                .map_err(|e| e.to_string())?;
            if let Some(message) = message {
                return Ok(message);
            }
        }
    }

    fn initialized(&mut self, id: i64) -> Result<()> {
        let until = self.deadline.min(Instant::now() + INITIALIZE_LIMIT);
        loop {
            let message = self.receive(until, "analyzer initialize timeout")?;
            match self
                .session
                .handle_message(&message)
                .map_err(|e| e.to_string())?
            {
                LspEvent::Response { id: got, .. } if got == id => break,
                LspEvent::Response { .. } => return Err("unexpected analyzer response".into()),
                _ => {}
            }
        }
        if self.session.encoding() != PositionEncoding::Utf16 {
            return Err("expected UTF-16 positions".into());
        }
        let note = self.session.initialized_notification();
        self.child.send_message(&note).map_err(|e| e.to_string())
    }

    // A definition can resolve before macro and test references are loaded.
    fn wait_until_loaded(&mut self, accept_warnings: bool) -> Result<()> {
        loop {
            let msg = self.receive(self.deadline, "workspace not ready")?;
            if msg.get("id").is_some() {
                return Err("unexpected analyzer request".into());
            }
            if msg.get("method").and_then(J::as_str) == Some("experimental/serverStatus") {
                let status = msg.get("params").ok_or("missing server status")?;
                if status.get("quiescent").and_then(J::as_bool) == Some(true) {
                    let health = status.get("health").and_then(J::as_str);
                    let detail = status.get("message").and_then(J::as_str).unwrap_or("");
                    if health == Some("ok") {
                        return Ok(());
                    }
                    if accept_warnings && health == Some("warning") {
                        self.warning = Some(detail.trim().to_string()).filter(|d| !d.is_empty());
                        return Ok(());
                    }
                    return Err(format!("analyzer project loading failed {detail}")
                        .trim_end()
                        .to_string());
                }
            }
        }
    }

    pub(crate) fn remaining(&self, on_timeout: &str) -> Result<Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(on_timeout.into());
        }
        Ok(remaining)
    }

    /// Replaces the analyzer's view of `path` with `text`.
    pub(crate) fn open(&mut self, path: &Path, text: &str) -> Result<()> {
        let message = self
            .session
            .did_open(&uri(path)?, "rust", 1, text)
            .map_err(|e| e.to_string())?;
        self.child.send_message(&message).map_err(|e| e.to_string())
    }

    /// One request. The outer error means the analyzer can no longer be used;
    /// the inner one is its own refusal of this request.
    pub(crate) fn try_request(
        &mut self,
        method: &str,
        params: J,
    ) -> Result<std::result::Result<J, String>> {
        self.next += 1;
        let id = self.next;
        self.child
            .send_message(&object([
                ("id", J::Integer(id)),
                ("jsonrpc", string("2.0")),
                ("method", string(method)),
                ("params", params),
            ]))
            .map_err(|e| e.to_string())?;
        loop {
            let message = self.receive(self.deadline, "analyzer response timeout")?;
            if message.get("method").is_some() && message.get("id").is_none() {
                continue;
            }
            if message.get("id").and_then(J::as_i64) != Some(id) || message.get("method").is_some()
            {
                return Err("unexpected analyzer response".into());
            }
            if let Some(error) = message.get("error") {
                let text = error.get("message").and_then(J::as_str);
                return Ok(Err(
                    text.map_or_else(|| format!("{error:?}"), str::to_string)
                ));
            }
            return message
                .get("result")
                .cloned()
                .map(Ok)
                .ok_or_else(|| "missing analyzer result".into());
        }
    }

    pub(crate) fn request(&mut self, method: &str, params: J) -> Result<J> {
        self.try_request(method, params)?
            .map_err(|e| format!("analyzer error during {method}: {e}"))
    }

    pub(crate) fn shutdown(mut self) -> Result<()> {
        self.child
            .shutdown_and_wait(&mut self.session, SHUTDOWN_LIMIT)
            .map_err(|e| e.to_string())
    }
}
