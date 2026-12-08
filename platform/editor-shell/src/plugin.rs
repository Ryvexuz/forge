//! Shell-side out-of-process plugin host proxy (`PluginHost`), containment, and DLL resolution.

use crate::dock::{PanelId, Rect};
use crate::mode::{ModeRegistry, RegistryError};
use crate::panel::PanelProvider;
use crate::protocol::{
    decode, encode, DrawList, HostCallKind, PanelInputMsg, PanelOutputMsg, ProtocolMsg,
    Registration,
};
use crate::services::{CoreAccess, CoreEditError};
use core::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const CMD_HOST_CALL: u8 = 1;
const CMD_SHUTDOWN: u8 = 2;

const RESP_DESCRIBE_OK: u8 = 10;
const RESP_CALL_OK: u8 = 11;
const RESP_SIDEBAND_SEND: u8 = 12;
const RESP_REFUSED: u8 = 13;
const RESP_ERROR: u8 = 14;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginOutcome {
    Ok,
    Refused { code: String, reason: String },
    Crashed { reason: String },
    Hung { deadline_ms: u64 },
    BadMessage { reason: String },
}

impl PluginOutcome {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Refused { .. } => "refused",
            Self::Crashed { .. } => "crashed",
            Self::Hung { .. } => "hung",
            Self::BadMessage { .. } => "bad_message",
        }
    }
}

impl fmt::Display for PluginOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ok => write!(f, "ok"),
            Self::Refused { code, reason } => write!(f, "refused {code}: {reason}"),
            Self::Crashed { reason } => write!(f, "crashed {reason}"),
            Self::Hung { deadline_ms } => write!(f, "hung after {deadline_ms} ms"),
            Self::BadMessage { reason } => write!(f, "bad_message {reason}"),
        }
    }
}

enum PipeEvent {
    Frame { kind: u8, payload: Vec<u8> },
    Eof,
    IoErr(String),
}

pub struct PluginHost {
    pub name: String,
    pub registration: Option<Registration>,
    pub outcome: PluginOutcome,
    pub rejected_edits: Vec<CoreEditError>,
    pub applied_edits: usize,
    deadline: Duration,
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<PipeEvent>,
    disabled: bool,
}

impl PluginHost {
    /// Spawn `plugin_host <dll_path>` with a required deadline in milliseconds.
    pub fn spawn(
        name: impl Into<String>,
        host_exe: &Path,
        dll_path: &Path,
        deadline_ms: u64,
    ) -> Result<Self, String> {
        let name = name.into();
        if !dll_path.exists() {
            return Err(format!(
                "missing plugin DLL '{}' (build with: cargo build --manifest-path projects/forge/Cargo.toml --offline --locked -p editor-shell --examples)",
                dll_path.display()
            ));
        }
        let mut child = Command::new(host_exe)
            .arg(dll_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("failed to spawn '{}': {e}", host_exe.display()))?;

        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "missing stdout pipe on plugin_host".to_string())?;

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = io::BufReader::new(stdout);
            loop {
                match read_pipe_frame(&mut reader) {
                    Ok(Some((kind, payload))) => {
                        if tx.send(PipeEvent::Frame { kind, payload }).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {
                        let _ = tx.send(PipeEvent::Eof);
                        break;
                    }
                    Err(e) => {
                        let _ = tx.send(PipeEvent::IoErr(e.to_string()));
                        break;
                    }
                }
            }
        });

        let deadline = Duration::from_millis(deadline_ms.max(1));
        let mut host = Self {
            name,
            registration: None,
            outcome: PluginOutcome::Ok,
            rejected_edits: Vec::new(),
            applied_edits: 0,
            deadline,
            child,
            stdin,
            rx,
            disabled: false,
        };

        match host.wait_for_describe() {
            Ok(reg) => {
                host.registration = Some(reg);
            }
            Err(outcome) => {
                host.outcome = outcome;
                host.disabled = true;
                host.kill_and_wait();
            }
        }
        Ok(host)
    }

    pub fn is_healthy(&self) -> bool {
        !self.disabled && matches!(self.outcome, PluginOutcome::Ok)
    }

    pub fn register_into(&mut self, registry: &mut ModeRegistry) -> Result<(), RegistryError> {
        let Some(reg) = self.registration.clone() else {
            return Ok(());
        };
        let msg = ProtocolMsg::Register(reg);
        match registry.register_via_message(&self.name, &msg, None) {
            Ok(()) => Ok(()),
            Err(err) => {
                let code = match &err {
                    RegistryError::IdOwned { .. } => "id_owned".to_string(),
                    _ => "registration_rejected".to_string(),
                };
                self.outcome = PluginOutcome::Refused {
                    code,
                    reason: err.to_string(),
                };
                self.disabled = true;
                self.kill_and_wait();
                Err(err)
            }
        }
    }

    pub fn call_with_core(
        &mut self,
        msg: &ProtocolMsg,
        core: &mut dyn CoreAccess,
    ) -> Result<ProtocolMsg, PluginOutcome> {
        if self.disabled {
            return Err(self.outcome.clone());
        }
        let encoded = match encode(msg) {
            Ok(b) => b,
            Err(e) => {
                let out = PluginOutcome::BadMessage {
                    reason: e.to_string(),
                };
                self.fail(out.clone());
                return Err(out);
            }
        };

        let write_res = if let Some(stdin) = self.stdin.as_mut() {
            write_pipe_frame(stdin, CMD_HOST_CALL, &encoded)
        } else {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdin closed"))
        };
        if let Err(e) = write_res {
            let out = PluginOutcome::Crashed {
                reason: format!("pipe write failed: {e}"),
            };
            self.fail(out.clone());
            return Err(out);
        }

        let start = Instant::now();
        loop {
            let elapsed = start.elapsed();
            if elapsed >= self.deadline {
                let out = PluginOutcome::Hung {
                    deadline_ms: self.deadline.as_millis() as u64,
                };
                self.fail(out.clone());
                return Err(out);
            }
            let remaining = self.deadline - elapsed;
            match self.rx.recv_timeout(remaining) {
                Ok(PipeEvent::Frame { kind, payload }) => match kind {
                    RESP_SIDEBAND_SEND => match decode(&payload) {
                        Ok(ProtocolMsg::Output(PanelOutputMsg::ApplyEdits(edits))) => {
                            match core.apply_checked(&edits) {
                                Ok(_) => self.applied_edits += edits.len(),
                                Err(err) => self.rejected_edits.push(err),
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            let out = PluginOutcome::BadMessage {
                                reason: e.to_string(),
                            };
                            self.fail(out.clone());
                            return Err(out);
                        }
                    },
                    RESP_CALL_OK => match decode(&payload) {
                        Ok(reply) => {
                            if let ProtocolMsg::Output(PanelOutputMsg::ApplyEdits(ref edits)) = reply
                            {
                                match core.apply_checked(edits) {
                                    Ok(_) => self.applied_edits += edits.len(),
                                    Err(err) => self.rejected_edits.push(err),
                                }
                            }
                            return Ok(reply);
                        }
                        Err(e) => {
                            let out = PluginOutcome::BadMessage {
                                reason: e.to_string(),
                            };
                            self.fail(out.clone());
                            return Err(out);
                        }
                    },
                    RESP_REFUSED => {
                        let text = String::from_utf8_lossy(&payload);
                        let (code, reason) = text
                            .split_once(':')
                            .map(|(c, r)| (c.to_string(), r.to_string()))
                            .unwrap_or_else(|| ("refused".to_string(), text.to_string()));
                        let out = PluginOutcome::Refused { code, reason };
                        self.fail(out.clone());
                        return Err(out);
                    }
                    RESP_ERROR => {
                        let text = String::from_utf8_lossy(&payload).to_string();
                        let out = PluginOutcome::Crashed { reason: text };
                        self.fail(out.clone());
                        return Err(out);
                    }
                    other => {
                        let out = PluginOutcome::BadMessage {
                            reason: format!("unknown response frame kind {other}"),
                        };
                        self.fail(out.clone());
                        return Err(out);
                    }
                },
                Ok(PipeEvent::Eof) => {
                    let status_msg = match self.child.try_wait() {
                        Ok(Some(st)) => format!("host exited ({st})"),
                        _ => "host aborted unexpectedly".to_string(),
                    };
                    let out = PluginOutcome::Crashed { reason: status_msg };
                    self.fail(out.clone());
                    return Err(out);
                }
                Ok(PipeEvent::IoErr(err)) => {
                    let out = PluginOutcome::Crashed { reason: err };
                    self.fail(out.clone());
                    return Err(out);
                }
                Err(RecvTimeoutError::Timeout) => {
                    let out = PluginOutcome::Hung {
                        deadline_ms: self.deadline.as_millis() as u64,
                    };
                    self.fail(out.clone());
                    return Err(out);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let out = PluginOutcome::Crashed {
                        reason: "reader channel disconnected".to_string(),
                    };
                    self.fail(out.clone());
                    return Err(out);
                }
            }
        }
    }

    pub fn draw_panel(
        &mut self,
        panel_id: PanelId,
        rect: Rect,
        core: &mut dyn CoreAccess,
    ) -> Result<DrawList, PluginOutcome> {
        let req = ProtocolMsg::HostCall {
            kind: HostCallKind::Draw,
            panel_id: panel_id.0,
            x: rect.x,
            y: rect.y,
            w: rect.w,
            h: rect.h,
            payload: Vec::new(),
        };
        match self.call_with_core(&req, core)? {
            ProtocolMsg::Output(PanelOutputMsg::Draw(list)) => Ok(list),
            ProtocolMsg::Output(PanelOutputMsg::Error(e)) => {
                let out = PluginOutcome::BadMessage { reason: e };
                self.fail(out.clone());
                Err(out)
            }
            _ => {
                let out = PluginOutcome::BadMessage {
                    reason: "expected Draw output from plugin".to_string(),
                };
                self.fail(out.clone());
                Err(out)
            }
        }
    }

    fn wait_for_describe(&mut self) -> Result<Registration, PluginOutcome> {
        match self.rx.recv_timeout(self.deadline) {
            Ok(PipeEvent::Frame { kind, payload }) => match kind {
                RESP_DESCRIBE_OK => match decode(&payload) {
                    Ok(ProtocolMsg::Register(reg)) => Ok(reg),
                    Ok(_) => Err(PluginOutcome::BadMessage {
                        reason: "describe did not return Register message".to_string(),
                    }),
                    Err(e) => Err(PluginOutcome::BadMessage {
                        reason: e.to_string(),
                    }),
                },
                RESP_REFUSED => {
                    let text = String::from_utf8_lossy(&payload);
                    let (code, reason) = text
                        .split_once(':')
                        .map(|(c, r)| (c.to_string(), r.to_string()))
                        .unwrap_or_else(|| ("refused".to_string(), text.to_string()));
                    Err(PluginOutcome::Refused { code, reason })
                }
                RESP_ERROR => Err(PluginOutcome::Crashed {
                    reason: String::from_utf8_lossy(&payload).to_string(),
                }),
                other => Err(PluginOutcome::BadMessage {
                    reason: format!("unexpected describe frame kind {other}"),
                }),
            },
            Ok(PipeEvent::Eof) => Err(PluginOutcome::Crashed {
                reason: "plugin_host exited during startup".to_string(),
            }),
            Ok(PipeEvent::IoErr(e)) => Err(PluginOutcome::Crashed { reason: e }),
            Err(RecvTimeoutError::Timeout) => Err(PluginOutcome::Hung {
                deadline_ms: self.deadline.as_millis() as u64,
            }),
            Err(RecvTimeoutError::Disconnected) => Err(PluginOutcome::Crashed {
                reason: "plugin_host stdout closed".to_string(),
            }),
        }
    }

    fn fail(&mut self, outcome: PluginOutcome) {
        self.outcome = outcome;
        self.disabled = true;
        self.kill_and_wait();
    }

    fn kill_and_wait(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = write_pipe_frame(&mut stdin, CMD_SHUTDOWN, &[]);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// [`PanelProvider`] adapter backed by a shared [`PluginHost`] proxy.
pub struct PluginPanelProxy {
    kind: String,
    host: Arc<Mutex<PluginHost>>,
    cached_draw: DrawList,
}

impl PluginPanelProxy {
    pub fn new(kind: impl Into<String>, host: Arc<Mutex<PluginHost>>) -> Self {
        Self {
            kind: kind.into(),
            host,
            cached_draw: DrawList::default(),
        }
    }
}

struct NoopCore;

impl CoreAccess for NoopCore {
    fn revision(&self) -> u64 {
        0
    }
    fn content_hash(&self) -> u64 {
        0
    }
    fn selected_id(&self) -> Option<u64> {
        None
    }
    fn object_exists(&self, _id: u64) -> bool {
        false
    }
    fn wireframe_edges(&self, _id: u64, _out: &mut Vec<crate::services::WireframeEdge>) {}
    fn properties_for(&self, _id: u64) -> Vec<crate::services::PropertyDescriptor> {
        Vec::new()
    }
    fn outliner_count(&self) -> usize {
        0
    }
    fn outliner_range(&self, _start: usize, _count: usize, _out: &mut Vec<(u64, String)>) {}
    fn log_count(&self) -> usize {
        0
    }
    fn log_range(&self, _start: usize, _count: usize, _out: &mut Vec<String>) {}
    fn apply_checked(&mut self, _edits: &[crate::protocol::CoreEdit]) -> Result<u64, CoreEditError> {
        Err(CoreEditError::EmptyBatch)
    }
    fn validate(&self) -> Result<(), String> {
        Ok(())
    }
    fn copy_call_count(&self) -> u64 {
        0
    }
    fn snapshot_copy_forbidden(&self) -> Vec<u8> {
        Vec::new()
    }
}

impl PanelProvider for PluginPanelProxy {
    fn kind(&self) -> &str {
        &self.kind
    }

    fn on_input(&mut self, panel_id: PanelId, msg: &PanelInputMsg) -> Vec<PanelOutputMsg> {
        let Ok(payload) = encode(&ProtocolMsg::Input(msg.clone())) else {
            return Vec::new();
        };
        let req = ProtocolMsg::HostCall {
            kind: HostCallKind::Input,
            panel_id: panel_id.0,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            payload,
        };
        let Ok(mut guard) = self.host.lock() else {
            return Vec::new();
        };
        let mut noop = NoopCore;
        match guard.call_with_core(&req, &mut noop) {
            Ok(ProtocolMsg::Output(out)) => vec![out],
            _ => Vec::new(),
        }
    }

    fn draw(
        &mut self,
        panel_id: PanelId,
        _core: &dyn CoreAccess,
        rect: Rect,
    ) -> Result<DrawList, String> {
        let mut guard = self
            .host
            .lock()
            .map_err(|_| "plugin host lock poisoned".to_string())?;
        let mut noop = NoopCore;
        match guard.draw_panel(panel_id, rect, &mut noop) {
            Ok(dl) => {
                self.cached_draw = dl.clone();
                Ok(dl)
            }
            Err(outcome) => Err(outcome.to_string()),
        }
    }

    fn state(&self, _panel_id: PanelId) -> Vec<u8> {
        Vec::new()
    }

    fn restore_state(&mut self, _panel_id: PanelId, _bytes: &[u8]) {}
}

fn write_pipe_frame(out: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    out.write_all(&[kind])?;
    out.write_all(&(payload.len() as u32).to_le_bytes())?;
    out.write_all(payload)?;
    out.flush()
}

fn read_pipe_frame(inp: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut hdr = [0u8; 5];
    match inp.read_exact(&mut hdr) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let kind = hdr[0];
    let len = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > 4 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "pipe frame exceeds 4 MiB",
        ));
    }
    let mut payload = vec![0u8; len];
    inp.read_exact(&mut payload)?;
    Ok(Some((kind, payload)))
}

/// Resolve `<name>.dll` strictly using the active build profile (`debug` or `release`),
/// failing closed without ever invoking `cargo build`.
pub fn resolve_plugin_dll(
    name: &str,
    plugin_host_exe: Option<&Path>,
) -> Result<PathBuf, String> {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let filename = if cfg!(windows) {
        format!("{name}.dll")
    } else {
        format!("lib{name}.so")
    };

    let mut candidates = Vec::new();
    if let Ok(cur_exe) = std::env::current_exe() {
        if let Some(exe_dir) = cur_exe.parent() {
            candidates.push(exe_dir.join(&filename));
            candidates.push(exe_dir.join("examples").join(&filename));
            if let Some(parent) = exe_dir.parent() {
                candidates.push(parent.join("examples").join(&filename));
            }
        }
    }
    if let Some(host_exe) = plugin_host_exe {
        if let Some(host_dir) = host_exe.parent() {
            candidates.push(host_dir.join("examples").join(&filename));
        }
    }
    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        candidates.push(
            PathBuf::from(target_dir)
                .join(profile)
                .join("examples")
                .join(&filename),
        );
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for anc in manifest_dir.ancestors() {
        let candidate = anc.join("build").join(profile).join("examples").join(&filename);
        if candidate.exists() {
            return Ok(candidate);
        }
        candidates.push(candidate);
    }

    for c in &candidates {
        if c.exists() {
            return Ok(c.clone());
        }
    }

    let searched: Vec<String> = candidates.iter().map(|p| p.display().to_string()).collect();
    let release_flag = if cfg!(debug_assertions) {
        ""
    } else {
        " --release"
    };
    Err(format!(
        "missing plugin DLL '{filename}' for active profile '{profile}' (searched: {}). Build examples first: cargo build --manifest-path projects/forge/Cargo.toml --offline --locked{release_flag} -p editor-shell --examples",
        searched.join(", ")
    ))
}
