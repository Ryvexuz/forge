//! Blocking, worker-owned LLDB sessions for one explicitly selected, trusted local Rust build.

use crate::{
    DapStackFrame, DapStoppedBody, DapVariable, LldbDapClient, LldbDapError as Error, LldbDapEvent,
    lldb_dap_executable, resolve_lldb_dap_dir,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugStop {
    pub reason: String,
    pub thread_id: u64,
    /// Innermost frame first.
    pub frames: Vec<DapStackFrame>,
    /// Top frame only. No recursive evaluation.
    pub locals: Vec<DapVariable>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugState {
    Stopped(DebugStop),
    Exited(i64),
    Closed,
}

/// Single-source debugging with an exact breakpoint and an observed-stop profile.
/// Run on a worker. The target executes with the user's privileges. Only select a
/// trusted local binary that does not launch descendants. This is not a sandbox.
pub struct RustDebugSession {
    client: Option<LldbDapClient>,
    source: Source,
    state: DebugState,
    profile: BTreeMap<Vec<String>, u64>,
}

fn invalid(message: &str) -> Error {
    Error::Protocol(message.to_owned())
}

fn local_file(path: &Path) -> Result<PathBuf, Error> {
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next() {
        use std::path::Prefix;
        if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
            return Err(invalid("select a local drive path"));
        }
    }
    let canonical = path.canonicalize()?;
    let name = canonical
        .to_str()
        .ok_or_else(|| invalid("expected UTF-8 path"))?;
    #[cfg(windows)]
    let name = name.strip_prefix(r"\\?\").unwrap_or(name);
    #[cfg(windows)]
    if name.as_bytes().get(1) != Some(&b':') {
        return Err(invalid("expected a local drive path"));
    }
    if !canonical.is_file() {
        return Err(invalid("expected a regular file"));
    }
    Ok(PathBuf::from(name))
}

struct Source {
    path: PathBuf,
    modified: SystemTime,
    contents: Vec<u8>,
}

impl Source {
    fn read(path: PathBuf) -> Result<Self, Error> {
        let file = fs::File::open(&path)?;
        let modified = file.metadata()?.modified()?;
        let mut contents = Vec::new();
        const LIMIT: usize = 4 * 1024 * 1024;
        file.take(LIMIT as u64 + 1).read_to_end(&mut contents)?;
        if contents.len() > LIMIT {
            return Err(invalid("source exceeds 4 MiB"));
        }
        Ok(Self {
            path,
            modified,
            contents,
        })
    }

    fn check(&self) -> Result<(), Error> {
        let now = Self::read(self.path.clone())?;
        if self.modified != now.modified || self.contents != now.contents {
            return Err(invalid(
                "source changed during debugging, rebuild and restart",
            ));
        }
        Ok(())
    }

    fn matches(&self, path: Option<&str>) -> bool {
        path.and_then(|p| local_file(Path::new(p)).ok()).as_ref() == Some(&self.path)
    }
}

fn adapter() -> Result<LldbDapClient, Error> {
    let exe = lldb_dap_executable(&resolve_lldb_dap_dir()?);
    if !exe.is_file() {
        return Err(Error::ExecutableNotFound(exe));
    }
    let base = foundation::native::resolve_scratch_dir(Some(Path::new(env!("CARGO_MANIFEST_DIR"))));
    fs::create_dir_all(&base)?;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = loop {
        let path = base.join(format!(
            "rust-debug-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::create_dir(&path) {
            Ok(()) => break path,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let mut command = Command::new(&exe);
    command.env_clear().current_dir(&dir);
    for key in [
        "SystemRoot",
        "WINDIR",
        "SYSTEMDRIVE",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        command.env(key, &dir);
    }
    let mut search = vec![exe.parent().expect("adapter bin").to_owned()];
    if let Some(root) = std::env::var_os("SystemRoot") {
        search.push(PathBuf::from(root).join("System32"));
    }
    command.env(
        "PATH",
        std::env::join_paths(search).map_err(|_| invalid("bad adapter path"))?,
    );
    LldbDapClient::spawn_configured(command, true)
}

impl RustDebugSession {
    /// Launches with no arguments, a fresh scratch working directory and an allowlisted
    /// environment. Requires debug symbols (adjacent PDB on Windows MSVC), a UTF-8
    /// path and up to 4 MiB of source. Freshness uses timestamps, not build provenance.
    /// Timeout applies per DAP wait (maximum 60s). Inferior output is drained and discarded.
    pub fn launch(
        program: &Path,
        source: &Path,
        line: u64,
        timeout: Duration,
    ) -> Result<Self, Error> {
        if line == 0
            || line > u32::MAX as u64
            || timeout.is_zero()
            || timeout > Duration::from_secs(60)
        {
            return Err(invalid(
                "expected a positive u32 line and timeout up to 60s",
            ));
        }
        let program = local_file(program)?;
        let path = local_file(source)?;
        if path.extension().is_none_or(|s| s != "rs") {
            return Err(invalid("expected Rust source"));
        }
        #[cfg(windows)]
        if program
            .extension()
            .is_none_or(|s| !s.eq_ignore_ascii_case("exe"))
        {
            return Err(invalid("expected a Windows executable"));
        }
        #[cfg(unix)]
        {
            let mut magic = [0; 4];
            fs::File::open(&program)?.read_exact(&mut magic)?;
            if &magic != b"\x7fELF" && magic != [0xcf, 0xfa, 0xed, 0xfe] {
                return Err(invalid("expected a native executable"));
            }
        }
        let source = Source::read(path)?;
        let built = program.metadata()?.modified()?;
        #[cfg(all(windows, target_env = "msvc"))]
        let built = built.min(
            local_file(&program.with_extension("pdb"))?
                .metadata()?
                .modified()?,
        );
        if source.modified > built {
            return Err(invalid(
                "source is newer than the debug build, rebuild first",
            ));
        }
        let mut client = adapter()?;
        client.set_timeout(timeout);
        let mut session = Self {
            client: Some(client),
            source,
            state: DebugState::Closed,
            profile: BTreeMap::new(),
        };
        let client = session.client.as_mut().expect("new adapter");
        if !client.initialize()?.supports_configuration_done {
            return Err(invalid("adapter lacks configurationDone"));
        }
        client.launch(&program, false)?;
        let points = client.set_breakpoints(&session.source.path, &[line as u32])?;
        let [bp] = points.as_slice() else {
            return Err(invalid("expected one breakpoint"));
        };
        if !bp.verified
            || bp.line != Some(line)
            || !session.source.matches(bp.source_path.as_deref())
        {
            return Err(invalid("unverified or relocated breakpoint"));
        }
        client.configuration_done()?;
        let hit = client.wait_for_stopped(timeout)?;
        if hit.reason != "breakpoint"
            || (!hit.hit_breakpoint_ids.is_empty()
                && !bp.id.is_some_and(|id| hit.hit_breakpoint_ids.contains(&id)))
        {
            return Err(invalid("unexpected initial stop"));
        }
        session.observe(hit, Some(line))?;
        Ok(session)
    }

    pub fn state(&self) -> &DebugState {
        &self.state
    }

    /// Root-to-leaf stack names, weighted by observed stops only. No CPU time estimate.
    pub fn stop_profile(&self) -> &BTreeMap<Vec<String>, u64> {
        &self.profile
    }

    fn observe(&mut self, hit: DapStoppedBody, line: Option<u64>) -> Result<(), Error> {
        let client = self.client.as_mut().expect("live adapter");
        let thread_id = hit
            .thread_id
            .ok_or_else(|| invalid("missing stopped thread"))?;
        let frames = client.stack_trace(thread_id)?;
        let top = frames.first().ok_or_else(|| invalid("empty stack"))?;
        if top.line == 0
            || line.is_some_and(|n| n != top.line)
            || !self
                .source
                .matches(top.source.as_ref().and_then(|s| s.path.as_deref()))
        {
            return Err(invalid("stop outside selected source or breakpoint line"));
        }
        if frames.len() > 256 || frames.iter().map(|f| f.name.len()).sum::<usize>() > 16384 {
            return Err(invalid("stack exceeds 256 frames or 16 KiB of names"));
        }
        let scope = client
            .scopes(top.id)?
            .into_iter()
            .find(|s| s.presentation_hint.as_deref() == Some("locals") || s.name == "Locals")
            .ok_or_else(|| invalid("missing locals scope"))?;
        let locals = client.variables(scope.variables_reference)?;
        self.source.check()?;
        let key: Vec<_> = frames.iter().rev().map(|f| f.name.clone()).collect();
        if self.profile.len() >= 256 && !self.profile.contains_key(&key) {
            return Err(invalid("profile exceeds 256 distinct stacks"));
        }
        *self.profile.entry(key).or_default() += 1;
        self.state = DebugState::Stopped(DebugStop {
            reason: hit.reason,
            thread_id,
            frames,
            locals,
        });
        Ok(())
    }

    pub fn step_over(&mut self) -> Result<&DebugState, Error> {
        self.advance(true)
    }

    pub fn resume(&mut self) -> Result<&DebugState, Error> {
        self.advance(false)
    }

    fn advance(&mut self, step: bool) -> Result<&DebugState, Error> {
        let DebugState::Stopped(stop) = &self.state else {
            return Err(invalid("target is not stopped"));
        };
        let thread_id = stop.thread_id;
        let result = self.run(thread_id, step);
        if result.is_err() {
            let _ = self.close();
        }
        result?;
        Ok(&self.state)
    }

    fn run(&mut self, thread_id: u64, step: bool) -> Result<(), Error> {
        self.source.check()?;
        let client = self.client.as_mut().expect("live adapter");
        if step {
            client.step_over(thread_id)?;
        } else {
            client.continue_execution(thread_id)?;
        }
        let timeout = client.timeout();
        match client.wait_for_event(&["stopped", "exited", "terminated"], timeout)? {
            LldbDapEvent::Stopped(hit) => self.observe(hit, None),
            LldbDapEvent::Exited(exit) => {
                client.wait_for_event(&["terminated"], timeout)?;
                self.close()?;
                self.state = DebugState::Exited(exit.exit_code);
                Ok(())
            }
            _ => Err(invalid("target terminated without an exit code")),
        }
    }

    /// Idempotent. A failed active operation closes the session. Launch anew to recover.
    pub fn close(&mut self) -> Result<(), Error> {
        self.state = DebugState::Closed;
        if let Some(mut client) = self.client.take() {
            client.set_timeout(Duration::from_millis(500));
            client.disconnect(true)?;
        }
        Ok(())
    }
}

impl Drop for RustDebugSession {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
