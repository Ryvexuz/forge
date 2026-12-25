//! Opt-in local Rust debugging. No target or session lives in the document or script engine.
use foundation::path::Canonical as _;
use crate::{
    DesktopStudioApp,
    modes_ui::{UiRect, draw_button},
    studio_shell::{DevWorkspaceState, StudioId},
    viewport::{StudioFramebuffer, rgb},
};
use debugger_profiler::{DebugState, RustDebugSession};
use foundation::sha256::sha256_reader;
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime},
};

pub const BREAK_RUN: UiRect = UiRect::new(40, 164, 134, 32);
pub const STEP: UiRect = UiRect::new(184, 164, 108, 32);
pub const CONTINUE: UiRect = UiRect::new(302, 164, 108, 32);
pub const STEP_IN: UiRect = UiRect::new(752, 164, 92, 32);
pub const STEP_OUT: UiRect = UiRect::new(852, 164, 92, 32);
pub const STOP: UiRect = UiRect::new(420, 164, 92, 32);
pub const LEAVE: UiRect = UiRect::new(1100, 110, 134, 32);
const UP: UiRect = UiRect::new(546, 164, 68, 32);
const DOWN: UiRect = UiRect::new(624, 164, 68, 32);
const CODE: UiRect = UiRect::new(40, 246, 692, 360);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Pin {
    path: PathBuf,
    modified: SystemTime,
    hash: String,
}

fn local(path: &Path) -> Result<PathBuf, String> {
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next() {
        use std::path::Prefix;
        if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
            return Err("Choose a local drive path".into());
        }
    }
    let path = path.canonical().map_err(|e| e.to_string())?;
    if !path.is_file() || path.to_str().is_none() {
        return Err("Expected a regular file with UTF-8 path".into());
    }
    Ok(path)
}

impl Pin {
    fn read(path: PathBuf, limit: u64) -> Result<(Self, File), String> {
        let mut options = File::options();
        options.read(true);
        // Hold the verified files against replacement for the duration of launch on Windows.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1);
        }
        let mut file = options.open(&path).map_err(|e| e.to_string())?;
        let modified = file
            .metadata()
            .and_then(|m| m.modified())
            .map_err(|e| e.to_string())?;
        let (len, hash) =
            sha256_reader(&mut (&mut file).take(limit + 1)).map_err(|e| e.to_string())?;
        if len == 0 || len > limit {
            return Err(format!("Debug input must contain 1 to {limit} bytes"));
        }
        Ok((
            Self {
                path,
                modified,
                hash,
            },
            file,
        ))
    }
}

const MAX_BUILD: u64 = 512 * 1024 * 1024;
const MAX_SOURCE: u64 = 4 * 1024 * 1024;

#[derive(Clone)]
struct Selection {
    program: Pin,
    source: Pin,
    #[cfg(all(windows, target_env = "msvc"))]
    symbols: Pin,
}

impl Selection {
    fn open(program: &Path, source: &Path) -> Result<(Self, String), String> {
        let program = local(program)?;
        let source = local(source)?;
        if source.extension().is_none_or(|e| e != "rs") {
            return Err("Select a saved .rs file".into());
        }
        #[cfg(windows)]
        if program
            .extension()
            .is_none_or(|e| !e.eq_ignore_ascii_case("exe"))
        {
            return Err("Select a trusted local .exe".into());
        }
        let (program, _image) = Pin::read(program, MAX_BUILD)?;
        #[cfg(all(windows, target_env = "msvc"))]
        let (symbols, _symbols) =
            Pin::read(local(&program.path.with_extension("pdb"))?, MAX_BUILD)?;
        let (source, mut file) = Pin::read(source, MAX_SOURCE)?;
        let build = program.modified;
        #[cfg(all(windows, target_env = "msvc"))]
        let build = build.min(symbols.modified);
        if source.modified > build {
            return Err("Rebuild first. Source is newer than the debug build.".into());
        }
        use std::io::Seek;
        file.rewind().map_err(|e| e.to_string())?;
        let mut text = String::new();
        file.take(MAX_SOURCE + 1)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        if text.lines().count() > DevWorkspaceState::MAX_SOURCE_LINES
            || foundation::sha256::sha256_hex(text.as_bytes()) != source.hash
        {
            return Err(format!(
                "Source changed or exceeds {} lines",
                DevWorkspaceState::MAX_SOURCE_LINES
            ));
        }
        Ok((
            Self {
                program,
                source,
                #[cfg(all(windows, target_env = "msvc"))]
                symbols,
            },
            text,
        ))
    }

    fn launch(
        &self,
        line: u64,
        cancelled: &AtomicBool,
    ) -> Result<Option<RustDebugSession>, String> {
        let verify = |expected: &Pin, max| {
            let (now, lock) = Pin::read(expected.path.clone(), max)?;
            if now != *expected {
                return Err("Debug input changed. Leave and select the rebuilt files.".to_string());
            }
            Ok(lock)
        };
        let _image = verify(&self.program, MAX_BUILD)?;
        let _source = verify(&self.source, MAX_SOURCE)?;
        #[cfg(all(windows, target_env = "msvc"))]
        let _symbols = verify(&self.symbols, MAX_BUILD)?;
        if cancelled.load(Ordering::Acquire) {
            return Ok(None);
        }
        RustDebugSession::launch(
            &self.program.path,
            &self.source.path,
            line,
            Duration::from_secs(5),
        )
        .map(Some)
        .map_err(|e| e.to_string())
    }
}

/// Read-only UI state. All weights are observed stop counts.
#[derive(Default)]
pub struct DebugView {
    pub busy: bool,
    pub status: String,
    pub stopped_line: Option<u64>,
    pub exit_code: Option<i64>,
    pub locals: Vec<(String, String)>,
    pub history: Vec<String>,
    pub stops: u64,
    pub stacks: usize,
}

type Job = JoinHandle<Result<Option<RustDebugSession>, String>>;

pub(crate) struct DebugPanel {
    files: Selection,
    original: String,
    previous: DevWorkspaceState,
    view: DebugView,
    session: Option<RustDebugSession>,
    worker: Option<Job>,
    cancel_launch: Arc<AtomicBool>,
    stopping: bool,
}

impl Drop for DebugPanel {
    fn drop(&mut self) {
        self.cancel_launch.store(true, Ordering::Release);
        // Never detach a launch when the app closes mid-request.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl DesktopStudioApp {
    /// Prepare a trusted local debug build. No process starts until Break + Run is clicked.
    pub fn prepare_rust_debug(&mut self, program: &Path, source: &Path) -> Result<(), String> {
        if self.debug.is_some() {
            return Err("Leave the current debug panel first".into());
        }
        let (files, original) = Selection::open(program, source)?;
        if self
            .workspace
            .interactive
            .dev
            .has_debug_draft(&files.source.path)
        {
            return Err("Save the source draft and rebuild first".into());
        }
        let preview = DevWorkspaceState::debug_preview(&files.source.path, &original);
        self.select_studio(StudioId::DevSelfHost);
        // Leaving a debugger must never resume a pending source write.
        self.workspace.interactive.dev.code.rename = None;
        let previous = std::mem::replace(&mut self.workspace.interactive.dev, preview);
        self.debug = Some(Box::new(DebugPanel {
            files,
            original,
            previous,
            session: None,
            worker: None,
            cancel_launch: Arc::default(),
            stopping: false,
            view: DebugView {
                status: "Ready. Select an executable line and click Break + Run.".into(),
                ..Default::default()
            },
        }));
        Ok(())
    }

    pub fn debug_view(&self) -> Option<&DebugView> {
        self.debug.as_ref().map(|p| &p.view)
    }

    /// The preview only owns the view. Saves, recovery and unsaved-source
    /// checks all refer to the editor that will return on Leave.
    pub(crate) fn project_dev_workspace(&self) -> &DevWorkspaceState {
        self.debug
            .as_ref()
            .map_or(&self.workspace.interactive.dev, |panel| &panel.previous)
    }

    /// Called only after successful project validation. Retire the previous
    /// editor and its debugger before a later Leave or poll can restore it.
    pub(crate) fn replace_project_dev_workspace(&mut self, state: DevWorkspaceState) {
        self.debug = None;
        self.workspace.interactive.dev = state;
    }

    fn leave_debug(&mut self) {
        if let Some(mut panel) = self.debug.take() {
            self.workspace.interactive.dev = std::mem::take(&mut panel.previous);
        }
    }

    pub(super) fn click_debug_panel(&mut self, x: i32, y: i32) {
        if LEAVE.contains(x, y) {
            self.leave_debug();
            return;
        }
        if let Some(panel) = self.debug.as_mut() {
            panel.click(x, y, &mut self.workspace.interactive.dev);
        }
    }

    pub(super) fn poll_debug_panel(&mut self) {
        if self.active_studio != StudioId::DevSelfHost {
            self.leave_debug();
            return;
        }
        if let Some(panel) = self.debug.as_mut() {
            panel.poll(&mut self.workspace.interactive.dev);
        }
    }
}

impl DebugPanel {
    fn matches(&self, dev: &DevWorkspaceState) -> bool {
        !dev.dirty
            && !dev.editing
            && !dev.show_output
            && !dev.can_edit()
            && dev.selected_file_idx == 0
            && dev.files.len() == 1
            && Path::new(&dev.files[0]) == self.files.source.path
            && dev.cursor_line < dev.edit_lines.len()
            && dev
                .edit_lines
                .iter()
                .map(String::as_str)
                .eq(self.original.lines())
    }

    fn click(&mut self, x: i32, y: i32, dev: &mut DevWorkspaceState) {
        if STOP.contains(x, y) && (self.worker.is_some() || self.session.is_some()) {
            self.cancel_launch.store(true, Ordering::Release);
            self.stopping = true;
            self.view.status = "Stopping after the current adapter wait".into();
            if self.worker.is_none() {
                let mut live = self.session.take();
                self.start(move || {
                    if let Some(session) = &mut live {
                        session.close().map_err(|e| e.to_string())?;
                    }
                    Ok(None)
                });
            }
            return;
        }
        if self.worker.is_some() {
            return;
        }
        if UP.contains(x, y) || DOWN.contains(x, y) {
            dev.move_cursor(if UP.contains(x, y) { -1 } else { 1 });
            return;
        }
        if CODE.contains(x, y) {
            let index = dev.cursor_line.saturating_sub(9) + ((y - CODE.y) / 18) as usize;
            if index < dev.edit_lines.len() {
                dev.move_cursor(index as isize - dev.cursor_line as isize);
            }
            return;
        }
        if !self.matches(dev) {
            self.fail("Source selection or buffer changed. Leave and reopen.".into());
            return;
        }
        if BREAK_RUN.contains(x, y) && self.session.is_none() {
            let files = self.files.clone();
            let line = (dev.cursor_line + 1) as u64;
            self.view = DebugView {
                status: format!("Verifying the build and running to line {line}"),
                ..Default::default()
            };
            self.cancel_launch.store(false, Ordering::Release);
            let cancel = self.cancel_launch.clone();
            self.start(move || files.launch(line, &cancel));
        } else if (STEP.contains(x, y)
            || CONTINUE.contains(x, y)
            || STEP_IN.contains(x, y)
            || STEP_OUT.contains(x, y))
            && let Some(mut live) = self.session.take()
        {
            let (step, step_in, step_out) = (
                STEP.contains(x, y),
                STEP_IN.contains(x, y),
                STEP_OUT.contains(x, y),
            );
            self.view.status = if step {
                "Stepping"
            } else if step_in {
                "Stepping in"
            } else if step_out {
                "Stepping out"
            } else {
                "Continuing"
            }
            .into();
            self.start(move || {
                if step {
                    live.step_over()
                } else if step_in {
                    live.step_in()
                } else if step_out {
                    live.step_out()
                } else {
                    live.resume()
                }
                .map_err(|e| e.to_string())?;
                Ok(Some(live))
            });
        }
    }

    fn start(
        &mut self,
        action: impl FnOnce() -> Result<Option<RustDebugSession>, String> + Send + 'static,
    ) {
        self.view.busy = true;
        self.view.stopped_line = None;
        self.view.locals.clear();
        match thread::Builder::new()
            .name("studio-rust-debug".into())
            .spawn(action)
        {
            Ok(job) => self.worker = Some(job),
            Err(e) => self.fail(e.to_string()),
        }
    }

    fn fail(&mut self, error: String) {
        self.session = None;
        self.stopping = false;
        self.view.busy = false;
        self.view.stopped_line = None;
        self.view.locals.clear();
        self.view.status = format!("Error. {error}");
    }

    fn poll(&mut self, dev: &mut DevWorkspaceState) {
        if !self.worker.as_ref().is_some_and(|job| job.is_finished()) {
            return;
        }
        let result = self
            .worker
            .take()
            .expect("finished worker")
            .join()
            .unwrap_or_else(|_| Err("Debugger worker failed".into()));
        self.view.busy = false;
        let mut live = match result {
            Err(e) => {
                self.fail(e);
                return;
            }
            Ok(session) => session,
        };
        if self.stopping {
            self.stopping = false;
            if let Some(active) = &mut live
                && let Err(e) = active.close()
            {
                self.fail(e.to_string());
                return;
            }
            self.view.status = "Stopped. Select a line to restart.".into();
            return;
        }
        let Some(session) = live else {
            return;
        };
        if !self.matches(dev) {
            self.fail("Source selection or buffer changed. Leave and reopen.".into());
            return;
        }
        self.view.stops = session.stop_profile().values().sum();
        self.view.stacks = session.stop_profile().len();
        match session.state() {
            DebugState::Stopped(stop) => {
                let frame = &stop.frames[0];
                dev.move_cursor((frame.line - 1) as isize - dev.cursor_line as isize);
                self.view.stopped_line = Some(frame.line);
                self.view.status =
                    format!("{} at line {} in {}", stop.reason, frame.line, frame.name);
                if self.view.history.len() == 32 {
                    self.view.history.remove(0);
                }
                self.view.history.push(self.view.status.clone());
                self.view.locals = stop
                    .locals
                    .iter()
                    .map(|v| (v.name.clone(), v.value.clone()))
                    .collect();
                self.session = Some(session);
            }
            DebugState::Exited(code) => {
                self.view.exit_code = Some(*code);
                self.view.status = format!("Program exited with code {code}");
            }
            DebugState::Closed => self.view.status = "Closed".into(),
        }
    }
}

// Clip by rendered pixel width because Studio's bitmap font is not fixed width.
fn label(fb: &mut StudioFramebuffer, x: i32, y: i32, w: i32, text: &str, color: u32) {
    let mut out: String = text
        .chars()
        .take(220)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if fb.measure_text_w(&out, 1) > w {
        while fb.measure_text_w(&out, 1) > w - 18 {
            out.pop();
        }
        out.push_str("...");
    }
    fb.draw_text(x, y, 1, &out, color);
}

impl DebugPanel {
    pub(super) fn render(&self, fb: &mut StudioFramebuffer, dev: &DevWorkspaceState) {
        let ink = rgb(234, 240, 246);
        let subdued = rgb(153, 174, 198);
        let blue = rgb(108, 196, 255);
        let amber = rgb(252, 192, 94);
        let mint = rgb(89, 217, 175);
        let card = rgb(24, 32, 45);
        let v = &self.view;
        fb.fill_rect(12, 62, 1256, 605, rgb(15, 20, 30));
        fb.fill_rounded_rect(32, 68, 1208, 28, 6, card);
        fb.draw_text(44, 78, 1, "DEV STUDIO    /    LOCAL RUST SESSION", mint);
        fb.draw_text(
            915,
            78,
            1,
            "BREAKPOINTS    /    LOCALS    /    STOP HISTORY",
            subdued,
        );
        fb.fill_rect(18, 678, 832, 26, card);
        fb.draw_text(32, 688, 1, "Click source to move the cursor    /    Leave Debug restores the editor and drafts    /    [Esc] Exit", subdued);
        fb.draw_text(40, 113, 2, "RUST DEBUG", ink);
        fb.draw_text(40, 139, 1, "LLDB   /   READ ONLY", mint);
        label(
            fb,
            245,
            114,
            835,
            &file_label("Program", &self.files.program.path),
            ink,
        );
        label(
            fb,
            245,
            137,
            835,
            &file_label("Source", &self.files.source.path),
            subdued,
        );
        for (rect, title, color, on) in [
            (
                BREAK_RUN,
                "BREAK + RUN",
                mint,
                !v.busy && self.session.is_none(),
            ),
            (STEP, "STEP OVER", blue, !v.busy && self.session.is_some()),
            (
                CONTINUE,
                "CONTINUE",
                blue,
                !v.busy && self.session.is_some(),
            ),
            (STOP, "STOP", amber, self.session.is_some() || v.busy),
            (STEP_IN, "STEP IN", blue, !v.busy && self.session.is_some()),
            (
                STEP_OUT,
                "STEP OUT",
                blue,
                !v.busy && self.session.is_some(),
            ),
            (UP, "UP", blue, false),
            (DOWN, "DOWN", blue, false),
            (LEAVE, "LEAVE DEBUG", subdued, false),
        ] {
            draw_button(fb, rect, title, color, on);
        }
        // Two short lines each beside STEP IN / STEP OUT (GAP-11).
        for (i, (text, color)) in [
            ("Trusted local build only,", amber),
            ("no child processes.", amber),
            ("Runs with your privileges.", subdued),
            ("Output is discarded.", subdued),
        ]
        .into_iter()
        .enumerate()
        {
            label(fb, 954, 160 + 10 * i as i32, 286, text, color);
        }
        fb.fill_rounded_rect(32, 211, 704, 407, 8, card);
        fb.fill_rounded_rect(750, 211, 490, 205, 8, card);
        fb.fill_rounded_rect(750, 427, 490, 191, 8, card);
        let first = dev.cursor_line.saturating_sub(9);
        fb.draw_text(
            52,
            224,
            1,
            &format!(
                "SOURCE    LINE {} OF {}    /    CLICK A LINE TO SELECT",
                dev.cursor_line + 1,
                dev.edit_lines.len()
            ),
            blue,
        );
        for (i, line) in dev.edit_lines.iter().enumerate().skip(first).take(20) {
            let y = CODE.y + 18 * (i - first) as i32;
            let current = i == dev.cursor_line;
            if current {
                fb.fill_rounded_rect(CODE.x, y, CODE.w, 18, 3, rgb(40, 60, 78));
            }
            if v.stopped_line == Some(i as u64 + 1) {
                fb.fill_rect(CODE.x, y, 4, 18, amber);
            }
            fb.draw_text(
                52,
                y + 5,
                1,
                &format!("{:>5}", i + 1),
                if current { mint } else { subdued },
            );
            label(
                fb,
                105,
                y + 5,
                611,
                line,
                if current { ink } else { subdued },
            );
        }
        fb.draw_text(
            768,
            224,
            1,
            &format!(
                "LOCALS    {} SHOWN OF {}",
                v.locals.len().min(9),
                v.locals.len()
            ),
            blue,
        );
        if v.locals.is_empty() {
            fb.draw_text(768, 255, 1, "Local values appear at a stop.", subdued);
        }
        for (i, (name, value)) in v.locals.iter().take(9).enumerate() {
            let y = 250 + i as i32 * 18;
            label(fb, 768, y, 165, name, subdued);
            label(fb, 944, y, 275, value, ink);
        }
        fb.draw_text(768, 442, 1, "STACK PROFILE", blue);
        fb.draw_text(
            768,
            466,
            1,
            &format!(
                "Observed stops   {}    /    Distinct stacks   {}",
                v.stops, v.stacks
            ),
            mint,
        );
        fb.draw_text(768, 493, 1, "RECENT STOPS    /    NEWEST FIRST", blue);
        for (i, event) in v.history.iter().rev().take(5).enumerate() {
            label(fb, 768, 515 + 18 * i as i32, 451, event, ink);
        }
        label(
            fb,
            40,
            638,
            1190,
            &v.status,
            if v.status.starts_with("Error") {
                amber
            } else {
                ink
            },
        );
    }
}

fn file_label(role: &str, file: &Path) -> String {
    let name = file.file_name().expect("selected file").to_string_lossy();
    let parent = file.parent().expect("selected file").to_string_lossy();
    let parent = parent.strip_prefix(r"\\?\").unwrap_or(&parent);
    format!("{role}    {name}    /    {parent}")
}
