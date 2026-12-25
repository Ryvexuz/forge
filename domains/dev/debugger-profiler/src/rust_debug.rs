//! Blocking, worker-owned LLDB sessions for one explicitly selected, trusted local Rust build.

use crate::dap_path::dap_path;
use crate::{
    DAP_MAX_ARGUMENT_BYTES, DapEvaluateResult, DapFunctionBreakpoint, DapInitializeCapabilities,
    DapScope, DapSetVariableResult, DapSourceBreakpoint, DapStackFrame, DapStoppedBody,
    DapVariable, LldbDapClient, LldbDapError as Error, LldbDapEvent, StackProfiler,
    lldb_dap_executable, resolve_lldb_dap_dir,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
#[cfg(windows)]
use std::path::{Component, Prefix};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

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

/// Debugging of selected Rust sources with exact breakpoints and an observed-stop profile.
/// Run on a worker. The target executes with the user's privileges. Only select a
/// trusted local binary that does not launch descendants. This is not a sandbox.
pub struct RustDebugSession {
    client: Option<LldbDapClient>,
    scratch_dir: Option<PathBuf>,
    sources: Vec<Source>,
    breakpoints: Vec<Breakpoint>,
    function_breakpoints: Vec<FunctionBreakpoint>,
    supports_set_variable: bool,
    state: DebugState,
    profile: BTreeMap<Vec<String>, u64>,
}

/// A verified breakpoint: index into `sources`, exact line and adapter id.
struct Breakpoint {
    source: usize,
    line: u64,
    id: Option<u64>,
}

/// A verified function breakpoint: adapter id.
struct FunctionBreakpoint {
    id: Option<u64>,
}

enum BreakpointSpec<'a> {
    Lines(&'a [u64]),
    Source(&'a [DapSourceBreakpoint]),
}

#[derive(Clone, Copy)]
enum Motion {
    Over,
    In,
    Out,
    Continue,
}

const MAX_SOURCES: usize = 16;
const MAX_LINES_PER_SOURCE: usize = 64;
const MAX_FUNCTION_BREAKPOINTS: usize = 64;
const MAX_EXPRESSION: usize = 1024;
/// Distinct sampled stacks kept per `sample_profile`; later new stacks fold into one bucket.
const MAX_SAMPLED_STACKS: usize = 4096;
const SAMPLE_OVERFLOW: &str = "[other stacks]";

fn invalid(message: &str) -> Error {
    Error::Protocol(message.to_owned())
}

fn local_file(path: &Path) -> Result<PathBuf, Error> {
    #[cfg(windows)]
    if let Some(Component::Prefix(prefix)) = path.components().next()
        && !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    {
        return Err(invalid("select a local drive path"));
    }
    let canonical = path.canonicalize()?;
    let name = canonical
        .to_str()
        .ok_or_else(|| invalid("expected UTF-8 path"))?;
    #[cfg(windows)]
    if !matches!(
        canonical.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    ) {
        return Err(invalid("expected a local drive path"));
    }
    if !canonical.is_file() {
        return Err(invalid("expected a regular file"));
    }
    Ok(PathBuf::from(dap_path(name)))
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

fn validate_argument(field: &str, value: &str) -> Result<(), Error> {
    if value.is_empty() {
        return Err(invalid(&format!("{field} must not be empty")));
    }
    if value.contains('\0') {
        return Err(invalid(&format!("{field} must not contain NUL")));
    }
    if value.len() > DAP_MAX_ARGUMENT_BYTES {
        return Err(invalid(&format!(
            "{field} exceeds {DAP_MAX_ARGUMENT_BYTES} bytes"
        )));
    }
    Ok(())
}

fn find_locals_scope(scopes: Vec<DapScope>) -> Option<DapScope> {
    scopes
        .into_iter()
        .find(|s| s.presentation_hint.as_deref() == Some("locals") || s.name == "Locals")
}

fn validate_capabilities(
    caps: &DapInitializeCapabilities,
    source_breakpoints: &[(&Path, BreakpointSpec<'_>)],
    function_breakpoints: &[DapFunctionBreakpoint],
) -> Result<(), Error> {
    if !caps.supports_configuration_done {
        return Err(invalid("adapter lacks configurationDone"));
    }
    let needs_conditional = source_breakpoints.iter().any(|(_, spec)| match spec {
        BreakpointSpec::Lines(_) => false,
        BreakpointSpec::Source(bps) => bps.iter().any(|bp| bp.condition.is_some()),
    }) || function_breakpoints.iter().any(|bp| bp.condition.is_some());
    if needs_conditional && !caps.supports_conditional_breakpoints() {
        return Err(invalid("adapter lacks conditional breakpoints"));
    }
    let needs_hit_condition = source_breakpoints.iter().any(|(_, spec)| match spec {
        BreakpointSpec::Lines(_) => false,
        BreakpointSpec::Source(bps) => bps.iter().any(|bp| bp.hit_condition.is_some()),
    }) || function_breakpoints
        .iter()
        .any(|bp| bp.hit_condition.is_some());
    if needs_hit_condition && !caps.supports_hit_conditional_breakpoints() {
        return Err(invalid("adapter lacks hit-conditional breakpoints"));
    }
    let needs_log_points = source_breakpoints.iter().any(|(_, spec)| match spec {
        BreakpointSpec::Lines(_) => false,
        BreakpointSpec::Source(bps) => bps.iter().any(|bp| bp.log_message.is_some()),
    });
    if needs_log_points && !caps.supports_log_points() {
        return Err(invalid("adapter lacks logpoints"));
    }
    if !function_breakpoints.is_empty() && !caps.supports_function_breakpoints() {
        return Err(invalid("adapter lacks function breakpoints"));
    }
    Ok(())
}

struct ScratchDirGuard {
    path: Option<PathBuf>,
}

impl ScratchDirGuard {
    fn create() -> Result<Self, Error> {
        let base =
            foundation::native::resolve_scratch_dir(Some(Path::new(env!("CARGO_MANIFEST_DIR"))));
        fs::create_dir_all(&base)?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = loop {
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
        Ok(Self { path: Some(path) })
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("scratch dir active")
    }

    fn disarm(mut self) -> PathBuf {
        self.path.take().expect("scratch dir active")
    }
}

impl Drop for ScratchDirGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.path.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn adapter() -> Result<(LldbDapClient, PathBuf), Error> {
    let exe = lldb_dap_executable(&resolve_lldb_dap_dir()?);
    adapter_for(&exe)
}

fn adapter_for(exe: &Path) -> Result<(LldbDapClient, PathBuf), Error> {
    if !exe.is_file() {
        return Err(Error::ExecutableNotFound(exe.to_path_buf()));
    }
    let guard = ScratchDirGuard::create()?;
    let dir = guard.path();
    let mut command = Command::new(exe);
    command.env_clear().current_dir(dir);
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
        command.env(key, dir);
    }
    let mut search = vec![exe.parent().expect("adapter bin").to_owned()];
    if let Some(root) = std::env::var_os("SystemRoot") {
        search.push(PathBuf::from(root).join("System32"));
    }
    command.env(
        "PATH",
        std::env::join_paths(search).map_err(|_| invalid("bad adapter path"))?,
    );
    let client = LldbDapClient::spawn_configured(command, true)?;
    Ok((client, guard.disarm()))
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
        Self::launch_with_breakpoints(program, &[(source, &[line])], timeout)
    }

    /// Like [`Self::launch`], with exact breakpoints in up to 16 distinct Rust sources
    /// (1 to 64 distinct lines each). Every breakpoint must verify at its exact line in
    /// its own canonical source, and every source must be older than the build. Later
    /// stops are accepted in any selected source. The first stop must be one of these
    /// breakpoints.
    pub fn launch_with_breakpoints(
        program: &Path,
        breakpoints: &[(&Path, &[u64])],
        timeout: Duration,
    ) -> Result<Self, Error> {
        if breakpoints
            .iter()
            .flat_map(|(_, lines)| lines.iter())
            .any(|&line| line == 0 || line > u32::MAX as u64)
            || timeout.is_zero()
            || timeout > Duration::from_secs(60)
        {
            return Err(invalid(
                "expected a positive u32 line and timeout up to 60s",
            ));
        }
        if breakpoints.is_empty()
            || breakpoints.len() > MAX_SOURCES
            || breakpoints
                .iter()
                .any(|(_, lines)| lines.is_empty() || lines.len() > MAX_LINES_PER_SOURCE)
        {
            return Err(invalid(
                "expected 1 to 16 sources with 1 to 64 breakpoint lines each",
            ));
        }
        let specs: Vec<(&Path, BreakpointSpec<'_>)> = breakpoints
            .iter()
            .map(|&(path, lines)| (path, BreakpointSpec::Lines(lines)))
            .collect();
        Self::launch_session(program, &specs, &[], None, timeout)
    }

    /// Like [`Self::launch_with_breakpoints`], accepting [`DapSourceBreakpoint`] entries
    /// (with optional column, condition, hit condition and logpoint message) and
    /// [`DapFunctionBreakpoint`] entries.
    ///
    /// Fails closed before launching the target if the adapter's
    /// [`DapInitializeCapabilities`] do not advertise every requested feature
    /// (`supportsConditionalBreakpoints`, `supportsHitConditionalBreakpoints`,
    /// `supportsLogPoints`, `supportsFunctionBreakpoints`).
    pub fn launch_with_source_and_function_breakpoints(
        program: &Path,
        source_breakpoints: &[(&Path, &[DapSourceBreakpoint])],
        function_breakpoints: &[DapFunctionBreakpoint],
        timeout: Duration,
    ) -> Result<Self, Error> {
        let specs: Vec<(&Path, BreakpointSpec<'_>)> = source_breakpoints
            .iter()
            .map(|&(path, bps)| (path, BreakpointSpec::Source(bps)))
            .collect();
        Self::launch_session(program, &specs, function_breakpoints, None, timeout)
    }

    /// Like [`Self::launch_with_source_and_function_breakpoints`], spawning `adapter_exe`
    /// instead of resolving `lldb-dap` through [`resolve_lldb_dap_dir`].
    ///
    /// The adapter runs with an allowlisted environment, `current_dir` set to a fresh
    /// scratch directory, and `PATH` containing only `adapter_exe`'s parent directory
    /// (plus `%SystemRoot%\System32` on Windows).
    pub fn launch_with_source_and_function_breakpoints_with_adapter(
        program: &Path,
        source_breakpoints: &[(&Path, &[DapSourceBreakpoint])],
        function_breakpoints: &[DapFunctionBreakpoint],
        adapter_exe: &Path,
        timeout: Duration,
    ) -> Result<Self, Error> {
        let specs: Vec<(&Path, BreakpointSpec<'_>)> = source_breakpoints
            .iter()
            .map(|&(path, bps)| (path, BreakpointSpec::Source(bps)))
            .collect();
        Self::launch_session(
            program,
            &specs,
            function_breakpoints,
            Some(adapter_exe),
            timeout,
        )
    }

    fn launch_session(
        program: &Path,
        source_breakpoints: &[(&Path, BreakpointSpec<'_>)],
        function_breakpoints: &[DapFunctionBreakpoint],
        adapter_exe: Option<&Path>,
        timeout: Duration,
    ) -> Result<Self, Error> {
        if timeout.is_zero() || timeout > Duration::from_secs(60) {
            return Err(invalid("expected a positive timeout up to 60s"));
        }
        if source_breakpoints.len() > MAX_SOURCES
            || (source_breakpoints.is_empty() && function_breakpoints.is_empty())
            || source_breakpoints.iter().any(|(_, spec)| match spec {
                BreakpointSpec::Lines(lines) => {
                    lines.is_empty() || lines.len() > MAX_LINES_PER_SOURCE
                }
                BreakpointSpec::Source(bps) => {
                    bps.len() > MAX_LINES_PER_SOURCE
                        || (bps.is_empty() && function_breakpoints.is_empty())
                }
            })
        {
            return Err(invalid(
                "expected up to 16 sources with up to 64 breakpoints each, and at least one source or function breakpoint",
            ));
        }
        if function_breakpoints.len() > MAX_FUNCTION_BREAKPOINTS {
            return Err(invalid("expected at most 64 function breakpoints"));
        }
        for (_, spec) in source_breakpoints {
            if let BreakpointSpec::Source(bps) = spec {
                for bp in *bps {
                    if bp.line == 0 {
                        return Err(invalid("source breakpoint line must be non-zero"));
                    }
                    if bp.column == Some(0) {
                        return Err(invalid("source breakpoint column must be non-zero"));
                    }
                }
            }
        }
        for bp in function_breakpoints {
            validate_argument("function breakpoint name", &bp.name)?;
        }

        let program = local_file(program)?;
        let mut selected: Vec<(PathBuf, &BreakpointSpec<'_>)> =
            Vec::with_capacity(source_breakpoints.len());
        for (source, spec) in source_breakpoints {
            let path = local_file(source)?;
            if path.extension().is_none_or(|s| s != "rs") {
                return Err(invalid("expected Rust source"));
            }
            if selected.iter().any(|(p, _)| *p == path) {
                return Err(invalid("duplicate source"));
            }
            match spec {
                BreakpointSpec::Lines(lines) => {
                    if lines.iter().collect::<BTreeSet<_>>().len() != lines.len() {
                        return Err(invalid("duplicate breakpoint line"));
                    }
                }
                BreakpointSpec::Source(bps) => {
                    if bps
                        .iter()
                        .map(|bp| (bp.line, bp.column))
                        .collect::<BTreeSet<_>>()
                        .len()
                        != bps.len()
                    {
                        return Err(invalid("duplicate breakpoint line"));
                    }
                }
            }
            selected.push((path, spec));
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
        let sources = selected
            .iter()
            .map(|(path, _)| Source::read(path.clone()))
            .collect::<Result<Vec<_>, _>>()?;
        let built = program.metadata()?.modified()?;
        #[cfg(all(windows, target_env = "msvc"))]
        let built = built.min(
            local_file(&program.with_extension("pdb"))?
                .metadata()?
                .modified()?,
        );
        if sources.iter().any(|source| source.modified > built) {
            return Err(invalid(
                "source is newer than the debug build, rebuild first",
            ));
        }
        let (mut client, scratch_dir) = match adapter_exe {
            Some(exe) => adapter_for(exe)?,
            None => adapter()?,
        };
        client.set_timeout(timeout);
        let mut session = Self {
            client: Some(client),
            scratch_dir: Some(scratch_dir),
            sources,
            breakpoints: Vec::new(),
            function_breakpoints: Vec::new(),
            supports_set_variable: false,
            state: DebugState::Closed,
            profile: BTreeMap::new(),
        };
        let caps = session.client.as_mut().expect("new adapter").initialize()?;
        validate_capabilities(&caps, source_breakpoints, function_breakpoints)?;
        session.supports_set_variable = caps.supports_set_variable();
        let client = session.client.as_mut().expect("new adapter");
        client.launch(&program, false)?;
        for (index, (source, (_, spec))) in session.sources.iter().zip(&selected).enumerate() {
            match *spec {
                BreakpointSpec::Lines(lines) => {
                    let wanted: Vec<u32> = lines.iter().map(|&line| line as u32).collect();
                    let points = client.set_breakpoints(&source.path, &wanted)?;
                    if points.len() != lines.len() {
                        return Err(invalid(
                            if source_breakpoints.len() == 1 && lines.len() == 1 {
                                "expected one breakpoint"
                            } else {
                                "expected one breakpoint per line"
                            },
                        ));
                    }
                    for (bp, &line) in points.iter().zip(lines.iter()) {
                        if !bp.verified
                            || bp.line != Some(line)
                            || !source.matches(bp.source_path.as_deref())
                        {
                            return Err(invalid("unverified or relocated breakpoint"));
                        }
                        session.breakpoints.push(Breakpoint {
                            source: index,
                            line,
                            id: bp.id,
                        });
                    }
                }
                BreakpointSpec::Source(bps) => {
                    if bps.is_empty() {
                        continue;
                    }
                    let points = client.set_source_breakpoints(&source.path, bps)?;
                    if points.len() != bps.len() {
                        return Err(invalid(
                            if source_breakpoints.len() == 1 && bps.len() == 1 {
                                "expected one breakpoint"
                            } else {
                                "expected one breakpoint per line"
                            },
                        ));
                    }
                    for (bp, wanted) in points.iter().zip(bps.iter()) {
                        let line = u64::from(wanted.line);
                        if !bp.verified
                            || bp.line != Some(line)
                            || !source.matches(bp.source_path.as_deref())
                        {
                            return Err(invalid("unverified or relocated breakpoint"));
                        }
                        session.breakpoints.push(Breakpoint {
                            source: index,
                            line,
                            id: bp.id,
                        });
                    }
                }
            }
        }
        if !function_breakpoints.is_empty() {
            let points = client.set_function_breakpoints(function_breakpoints)?;
            if points.len() != function_breakpoints.len() {
                return Err(invalid("expected one breakpoint per function"));
            }
            for bp in &points {
                if !bp.verified {
                    return Err(invalid("unverified function breakpoint"));
                }
                session
                    .function_breakpoints
                    .push(FunctionBreakpoint { id: bp.id });
            }
        }
        client.configuration_done()?;
        let hit = client.wait_for_stopped(timeout)?;
        let matched_source_bp = session
            .breakpoints
            .iter()
            .any(|bp| bp.id.is_some_and(|id| hit.hit_breakpoint_ids.contains(&id)));
        let matched_fn_bp = session
            .function_breakpoints
            .iter()
            .any(|bp| bp.id.is_some_and(|id| hit.hit_breakpoint_ids.contains(&id)));
        if hit.reason != "breakpoint"
            || (!hit.hit_breakpoint_ids.is_empty() && !matched_source_bp && !matched_fn_bp)
        {
            return Err(invalid("unexpected initial stop"));
        }
        session.observe(hit, true)?;
        Ok(session)
    }

    /// Scratch working directory allocated for the active adapter, if still present.
    pub fn scratch_dir(&self) -> Option<&Path> {
        self.scratch_dir.as_deref()
    }

    /// Canonical paths of the selected sources, in launch order.
    pub fn sources(&self) -> Vec<&Path> {
        self.sources.iter().map(|s| s.path.as_path()).collect()
    }

    /// Verified breakpoints as (canonical source, line), in launch order.
    pub fn breakpoints(&self) -> Vec<(&Path, u64)> {
        self.breakpoints
            .iter()
            .map(|bp| (self.sources[bp.source].path.as_path(), bp.line))
            .collect()
    }

    pub fn state(&self) -> &DebugState {
        &self.state
    }

    /// Root-to-leaf stack names, weighted by observed stops only. No CPU time estimate.
    pub fn stop_profile(&self) -> &BTreeMap<Vec<String>, u64> {
        &self.profile
    }

    fn source_index(&self, path: Option<&str>) -> Option<usize> {
        let path = local_file(Path::new(path?)).ok()?;
        self.sources.iter().position(|s| s.path == path)
    }

    fn check_sources(&self) -> Result<(), Error> {
        self.sources.iter().try_for_each(Source::check)
    }

    /// Records a stop. With `at_breakpoint`, the top frame must sit on one of the selected
    /// breakpoint lines. Otherwise it must sit on a line in any selected source, except
    /// that a `pause` stop (from [`Self::sample_profile`]) may be anywhere, including
    /// frames without source or locals.
    fn observe(&mut self, hit: DapStoppedBody, at_breakpoint: bool) -> Result<(), Error> {
        let thread_id = hit
            .thread_id
            .ok_or_else(|| invalid("missing stopped thread"))?;
        let paused = hit.reason == "pause";
        let frames = self
            .client
            .as_mut()
            .expect("live adapter")
            .stack_trace(thread_id)?;
        let top = frames.first().ok_or_else(|| invalid("empty stack"))?;
        let hit_fn_bp = self
            .function_breakpoints
            .iter()
            .any(|bp| bp.id.is_some_and(|id| hit.hit_breakpoint_ids.contains(&id)));
        let index = self.source_index(top.source.as_ref().and_then(|s| s.path.as_deref()));
        let outside = match index {
            _ if paused && !at_breakpoint => false,
            None if self.sources.is_empty() && !self.function_breakpoints.is_empty() => false,
            None if at_breakpoint && hit_fn_bp => false,
            None => true,
            Some(_) if top.line == 0 => true,
            Some(index) => {
                at_breakpoint
                    && !hit_fn_bp
                    && !self
                        .breakpoints
                        .iter()
                        .any(|bp| bp.source == index && bp.line == top.line)
            }
        };
        if outside {
            return Err(invalid(&format!(
                "stop outside selected source or breakpoint line ({} {})",
                hit.reason,
                hit.description.as_deref().unwrap_or_default()
            )));
        }
        if frames.len() > 256 || frames.iter().map(|f| f.name.len()).sum::<usize>() > 16384 {
            return Err(invalid("stack exceeds 256 frames or 16 KiB of names"));
        }
        let client = self.client.as_mut().expect("live adapter");
        let scope = find_locals_scope(client.scopes(top.id)?);
        let locals = match scope {
            Some(scope) => client.variables(scope.variables_reference)?,
            None if paused => Vec::new(),
            None => return Err(invalid("missing locals scope")),
        };
        self.check_sources()?;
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
        self.advance(Motion::Over)
    }

    /// Steps into the call on the current line, or over the line when it has no call.
    pub fn step_in(&mut self) -> Result<&DebugState, Error> {
        self.advance(Motion::In)
    }

    /// Runs until the current function returns to its caller. The caller must be in a
    /// selected source.
    pub fn step_out(&mut self) -> Result<&DebugState, Error> {
        self.advance(Motion::Out)
    }

    pub fn resume(&mut self) -> Result<&DebugState, Error> {
        self.advance(Motion::Continue)
    }

    /// Evaluates a single-line expression (at most 1 KiB) in the top frame of the current
    /// stop, using the DAP `watch` context. LLDB evaluates it with its own expression
    /// engine, which can call functions and write memory in the target. An adapter error
    /// (for example an unknown name) is returned and the session stays stopped. Any other
    /// failure closes the session.
    pub fn evaluate(&mut self, expression: &str) -> Result<DapEvaluateResult, Error> {
        let DebugState::Stopped(stop) = &self.state else {
            return Err(invalid("target is not stopped"));
        };
        if expression.trim().is_empty()
            || expression.len() > MAX_EXPRESSION
            || expression.chars().any(char::is_control)
        {
            return Err(invalid(
                "expected a non-empty single-line expression up to 1024 bytes",
            ));
        }
        let frame_id = stop.frames.first().map(|f| f.id);
        let client = self.client.as_mut().expect("live adapter");
        let result = client.evaluate(expression, frame_id, "watch");
        if let Err(e) = &result
            && !matches!(e, Error::AdapterError { .. })
        {
            let _ = self.close();
        }
        result
    }

    /// Assigns `value` to variable `name` in the top frame's `Locals` scope (DAP
    /// `setVariable`). Fails closed if the adapter did not advertise `supportsSetVariable`.
    /// An adapter error (for example a missing variable or rejected value) is returned and
    /// the session stays stopped. Any other adapter failure closes the session.
    pub fn set_variable(&mut self, name: &str, value: &str) -> Result<DapSetVariableResult, Error> {
        let DebugState::Stopped(stop) = &self.state else {
            return Err(invalid("target is not stopped"));
        };
        if !self.supports_set_variable {
            return Err(invalid("adapter lacks setVariable"));
        }
        validate_argument("variable name", name)?;
        validate_argument("variable value", value)?;
        let top_frame_id = stop
            .frames
            .first()
            .ok_or_else(|| invalid("empty stack"))?
            .id;
        let scopes_result = self
            .client
            .as_mut()
            .expect("live adapter")
            .scopes(top_frame_id);
        let scopes = match scopes_result {
            Ok(scopes) => scopes,
            Err(e) => {
                if !matches!(e, Error::AdapterError { .. }) {
                    let _ = self.close();
                }
                return Err(e);
            }
        };
        let Some(scope) = find_locals_scope(scopes).filter(|s| s.variables_reference != 0) else {
            return Err(invalid("missing locals scope"));
        };
        let result = self.client.as_mut().expect("live adapter").set_variable(
            scope.variables_reference,
            name,
            value,
        );
        match &result {
            Ok(updated) => {
                if let DebugState::Stopped(stop) = &mut self.state
                    && let Some(local) = stop.locals.iter_mut().find(|v| v.name == name)
                {
                    local.value = updated.value.clone();
                    if updated.var_type.is_some() {
                        local.var_type = updated.var_type.clone();
                    }
                    local.variables_reference = updated.variables_reference;
                }
            }
            Err(e) if !matches!(e, Error::AdapterError { .. }) => {
                let _ = self.close();
            }
            Err(_) => {}
        }
        result
    }

    /// Samples the target's call stack on a timer. From a stop, the target continues and
    /// is paused every `interval` (at least 1ms, up to `duration`, which is at most 60s).
    /// Each pause records the stopped thread's root-to-leaf frame names, weighted by the
    /// wall-clock microseconds since the previous sample (or since sampling began), then
    /// continues. Sampling ends when `duration` elapses, leaving the session stopped with
    /// reason `pause` wherever the target was; when the target stops by itself (for example
    /// at a breakpoint), which is observed as for [`Self::resume`]; or when it exits.
    ///
    /// A `pause` stop may lie outside the selected sources, in frames without line
    /// information or locals; its `locals` are empty when there is no locals scope.
    /// Frame names have `;` replaced by `,` for the folded format. At most 256 innermost
    /// frames are kept per sample and at most 4096 distinct stacks; later new stacks are
    /// counted under `[other stacks]`. Overhead of pausing is part of each weight, and the
    /// pause round trip through LLDB (about 100ms with lldb-dap 23.1.7 on Linux) bounds the
    /// effective sampling rate whatever `interval` asks for. LLDB can report its own halt
    /// as a `signal SIGSTOP` exception; after our pause request that stop counts as `pause`.
    pub fn sample_profile(
        &mut self,
        duration: Duration,
        interval: Duration,
    ) -> Result<StackProfiler, Error> {
        if interval < Duration::from_millis(1)
            || interval > duration
            || duration > Duration::from_secs(60)
        {
            return Err(invalid(
                "expected an interval of at least 1ms, up to a duration of at most 60s",
            ));
        }
        let DebugState::Stopped(stop) = &self.state else {
            return Err(invalid("target is not stopped"));
        };
        let thread_id = stop.thread_id;
        let mut profiler = StackProfiler::new();
        let result = self.sample(thread_id, duration, interval, &mut profiler);
        if result.is_err() {
            let _ = self.close();
        }
        result?;
        Ok(profiler)
    }

    fn sample(
        &mut self,
        mut thread_id: u64,
        duration: Duration,
        interval: Duration,
        profiler: &mut StackProfiler,
    ) -> Result<(), Error> {
        const EVENTS: [&str; 3] = ["stopped", "exited", "terminated"];
        self.check_sources()?;
        let client = self.client.as_mut().expect("live adapter");
        let timeout = client.timeout();
        let mut stacks = BTreeSet::new();
        client.continue_execution(thread_id)?;
        let start = Instant::now();
        let end = start + duration;
        let mut previous = start;
        let mut wake = (start + interval).min(end);
        loop {
            let (event, requested) = match client
                .wait_for_event(&EVENTS, wake.saturating_duration_since(Instant::now()))
            {
                Ok(event) => (event, false),
                Err(Error::Timeout { .. }) => {
                    match client.pause(thread_id) {
                        // The target may have stopped or exited on its own meanwhile.
                        Ok(()) | Err(Error::AdapterError { .. }) => {}
                        Err(e) => return Err(e),
                    }
                    (client.wait_for_event(&EVENTS, timeout)?, true)
                }
                Err(e) => return Err(e),
            };
            let hit = match event {
                // LLDB halts with SIGSTOP and, when the halt races the resume, reports it as a
                // signal stop. Answering our own pause request, that is the pause.
                LldbDapEvent::Stopped(mut hit)
                    if requested
                        && hit.reason == "exception"
                        && hit.description.as_deref() == Some("signal SIGSTOP") =>
                {
                    hit.reason = "pause".to_owned();
                    hit
                }
                // Windows has no such signal. LLDB breaks in on a thread of its own and
                // reports the breakpoint exception there. The sampled thread stays ours.
                LldbDapEvent::Stopped(mut hit)
                    if cfg!(windows)
                        && requested
                        && hit.reason == "exception"
                        && hit
                            .description
                            .as_deref()
                            .is_some_and(|text| text.contains("0x80000003")) =>
                {
                    hit.reason = "pause".to_owned();
                    hit.thread_id = Some(thread_id);
                    hit
                }
                LldbDapEvent::Stopped(hit) => hit,
                LldbDapEvent::Exited(exit) => {
                    client.wait_for_event(&["terminated"], timeout)?;
                    self.close()?;
                    self.state = DebugState::Exited(exit.exit_code);
                    return Ok(());
                }
                _ => return Err(invalid("target terminated without an exit code")),
            };
            if hit.reason != "pause" {
                return self.observe(hit, false);
            }
            thread_id = hit
                .thread_id
                .ok_or_else(|| invalid("missing stopped thread"))?;
            let frames = client.stack_trace(thread_id)?;
            let now = Instant::now();
            let weight = now.duration_since(previous).as_micros().max(1);
            previous = now;
            let mut key: Vec<String> = frames
                .iter()
                .take(256)
                .rev()
                .map(|f| f.name.replace(';', ","))
                .collect();
            if !stacks.contains(&key) {
                if stacks.len() >= MAX_SAMPLED_STACKS {
                    key = vec![SAMPLE_OVERFLOW.to_owned()];
                } else {
                    stacks.insert(key.clone());
                }
            }
            let names: Vec<&str> = key.iter().map(String::as_str).collect();
            profiler.record_sample(&names, u64::try_from(weight).unwrap_or(u64::MAX));
            if now >= end {
                return self.observe(hit, false);
            }
            client.continue_execution(thread_id)?;
            wake = (Instant::now() + interval).min(end);
        }
    }

    fn advance(&mut self, motion: Motion) -> Result<&DebugState, Error> {
        let DebugState::Stopped(stop) = &self.state else {
            return Err(invalid("target is not stopped"));
        };
        let thread_id = stop.thread_id;
        let result = self.run(thread_id, motion);
        if result.is_err() {
            let _ = self.close();
        }
        result?;
        Ok(&self.state)
    }

    fn run(&mut self, thread_id: u64, motion: Motion) -> Result<(), Error> {
        self.check_sources()?;
        let client = self.client.as_mut().expect("live adapter");
        match motion {
            Motion::Over => client.step_over(thread_id)?,
            Motion::In => client.step_in(thread_id)?,
            Motion::Out => client.step_out(thread_id)?,
            Motion::Continue => {
                client.continue_execution(thread_id)?;
            }
        }
        let timeout = client.timeout();
        match client.wait_for_event(&["stopped", "exited", "terminated"], timeout)? {
            LldbDapEvent::Stopped(hit) => self.observe(hit, false),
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
        let disconnect_result = if let Some(mut client) = self.client.take() {
            client.set_timeout(Duration::from_millis(500));
            let res = client.disconnect(true);
            drop(client);
            res
        } else {
            Ok(())
        };
        if let Some(dir) = self.scratch_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
        disconnect_result
    }
}

impl Drop for RustDebugSession {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
