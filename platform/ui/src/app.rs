//! Runs an interface in real windows.
//!
//! A [`Runner`] opens the main window, brings its events to egui, and draws
//! through a [`Screens`]. Further windows work the way egui describes them:
//! call `show_viewport_immediate` or `show_viewport_deferred` on the context
//! while the interface runs, and stop calling it to close the window. Every
//! window has its own input, text entry, pointer shape and screen reader
//! connection.
//!
//! ```no_run
//! use studio_ui::app::{Options, Runner};
//! use studio_ui::software_screens::SoftwareScreens;
//!
//! let screens = SoftwareScreens::default();
//! let mut runner = Runner::new("Studio", Options::default(), screens)?;
//! runner.run(|ui| {
//!     ui.label("Hello");
//! })?;
//! # Ok::<(), String>(())
//! ```

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{
    Context, CursorGrab, DeferredViewportUiCallback, Event, FullOutput, ImmediateViewport,
    OutputCommand, Pos2, RawInput, Rect, Ui, ViewportBuilder, ViewportClass, ViewportCommand,
    ViewportEvent, ViewportId, ViewportInfo, vec2,
};
use window_input::events::EventKind;
use window_input::ui_window::{UiWindow, UiWindowOptions, Waker};

use crate::access::{ScreenReader, WindowPlace};
use crate::input::{InputTranslator, apply_output};
use crate::output::Tessellated;
use crate::theme::Theme;

/// Draws frames into windows. All windows share the textures, so frames have
/// to be drawn in the order they come.
pub trait Screens {
    /// A window was opened. It is not visible yet.
    fn open(&mut self, _: ViewportId, _: &UiWindow) -> Result<(), String> {
        Ok(())
    }

    /// Draws a frame and shows it. The first frame of a window comes before the
    /// window is visible. `false` means the window had nowhere to draw to; the
    /// runner tries again soon.
    fn show(
        &mut self,
        id: ViewportId,
        window: &UiWindow,
        size: [u32; 2],
        frame: Tessellated,
    ) -> Result<bool, String>;

    /// Takes over a frame's textures. The window has no size at the moment.
    fn skip(&mut self, frame: Tessellated);

    /// A window is about to go away. Nothing may use it after this.
    fn close(&mut self, id: ViewportId);

    /// Why nothing can be drawn any more, such as a graphics card that was
    /// reset. The runner then calls [`Self::restart`].
    fn lost(&self) -> Option<String> {
        None
    }

    /// Starts again after a loss, for all windows that are open. The runner
    /// tries again later if it fails. The interface itself is not affected.
    fn restart(&mut self, _: &[(ViewportId, &UiWindow)]) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub window: UiWindowOptions,
    pub theme: Theme,
    /// Connects to the screen reader. Turned off in tests.
    pub screen_reader: bool,
    /// Never draws more often than this, whatever asks for it.
    pub most_frames_per_second: f64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            window: UiWindowOptions::default(),
            theme: Theme::Dark,
            screen_reader: true,
            most_frames_per_second: 120.0,
        }
    }
}

const FRAME: Duration = Duration::from_millis(16);

/// When each window wants its next frame. egui sets it from any thread.
#[derive(Default)]
struct Alarms(Mutex<HashMap<ViewportId, Instant>>);

impl Alarms {
    fn set(&self, id: ViewportId, at: Instant) {
        if let Ok(mut alarms) = self.0.lock() {
            let alarm = alarms.entry(id).or_insert(at);
            *alarm = at.min(*alarm);
        }
    }

    fn clear(&self, id: ViewportId) {
        if let Ok(mut alarms) = self.0.lock() {
            alarms.remove(&id);
        }
    }

    fn get(&self, id: ViewportId) -> Option<Instant> {
        self.0.lock().ok()?.get(&id).copied()
    }
}

/// How often to try to get drawing back, with a longer pause each time: a
/// graphics driver can take seconds to be ready again.
const ATTEMPTS: u32 = 7;
const FIRST_PAUSE: Duration = Duration::from_millis(125);
/// A loss this soon after the last one counts as the same trouble.
const SAME_TROUBLE: Duration = Duration::from_secs(10);

/// Getting drawing back after a loss.
#[derive(Default)]
struct Recovery {
    attempts: u32,
    last: Option<Instant>,
    next: Option<Instant>,
}

struct OpenWindow {
    window: UiWindow,
    input: InputTranslator,
    reader: Option<ScreenReader>,
    parent: ViewportId,
    builder: ViewportBuilder,
    /// Runs a deferred window. Immediate ones run with their parent.
    callback: Option<Arc<DeferredViewportUiCallback>>,
    closing: bool,
    shown: bool,
    visible: bool,
}

struct Shared<S> {
    // Before the windows, which it draws into: fields go away in this order.
    screens: S,
    windows: HashMap<ViewportId, OpenWindow>,
    options: Options,
    alarms: Arc<Alarms>,
    start: Instant,
    /// Commands for the application, such as links to open.
    commands: Vec<OutputCommand>,
    problems: Vec<String>,
    /// A failure inside an immediate window, reported by the next step.
    failed: Option<String>,
    recovery: Recovery,
}

/// Runs an interface in one or more windows. Create and use it on the main
/// thread.
pub struct Runner<S> {
    ctx: Context,
    shared: Rc<RefCell<Shared<S>>>,
    alarms: Arc<Alarms>,
    last_frame: Option<Instant>,
}

impl<S: Screens + 'static> Runner<S> {
    pub fn new(title: &str, options: Options, screens: S) -> Result<Self, String> {
        let ctx = Context::default();
        crate::install(&ctx, options.theme);
        ctx.set_embed_viewports(false);

        let alarms = Arc::new(Alarms::default());
        let mut shared = Shared {
            windows: HashMap::new(),
            screens,
            options,
            alarms: alarms.clone(),
            start: Instant::now(),
            commands: Vec::new(),
            problems: Vec::new(),
            failed: None,
            recovery: Recovery::default(),
        };
        let builder = ViewportBuilder::default().with_title(title);
        shared.open(ViewportId::ROOT, ViewportId::ROOT, builder, options.window)?;
        let waker = shared.windows[&ViewportId::ROOT].window.waker();
        wake_on_repaint(&ctx, alarms.clone(), waker);

        let shared = Rc::new(RefCell::new(shared));
        let weak = Rc::downgrade(&shared);
        Context::set_immediate_viewport_renderer(move |ctx, viewport| {
            match weak.upgrade() {
                Some(shared) => show_immediate(ctx, &shared, viewport),
                // The runner is gone, but egui needs the callback to run.
                None => run_unseen(ctx, viewport),
            }
        });
        Ok(Self {
            ctx,
            shared,
            alarms,
            last_frame: None,
        })
    }

    pub fn context(&self) -> &Context {
        &self.ctx
    }

    /// The windows that are open now.
    pub fn windows(&self) -> Vec<ViewportId> {
        self.shared.borrow().windows.keys().copied().collect()
    }

    /// Gives access to a window, for example to move it.
    pub fn with_window<R>(
        &self,
        id: ViewportId,
        use_it: impl FnOnce(&mut UiWindow) -> R,
    ) -> Option<R> {
        let mut shared = self.shared.borrow_mut();
        shared
            .windows
            .get_mut(&id)
            .map(|open| use_it(&mut open.window))
    }

    pub fn with_screens<R>(&self, use_it: impl FnOnce(&mut S) -> R) -> R {
        use_it(&mut self.shared.borrow_mut().screens)
    }

    /// Adds an event as if it came from the window, to play back a recording.
    pub fn play(&mut self, id: ViewportId, event: &EventKind) {
        if let Some(open) = self.shared.borrow_mut().windows.get_mut(&id) {
            open.input.event(event, &mut open.window);
        }
    }

    /// What the application should do, such as open a link.
    pub fn take_commands(&mut self) -> Vec<OutputCommand> {
        std::mem::take(&mut self.shared.borrow_mut().commands)
    }

    /// What went wrong without stopping the application, such as a copy while
    /// another program held the clipboard. Show it to the person.
    pub fn take_problems(&mut self) -> Vec<String> {
        std::mem::take(&mut self.shared.borrow_mut().problems)
    }

    /// Shows the interface until the main window is closed. It sleeps while
    /// nothing changes.
    pub fn run(&mut self, mut app: impl FnMut(&mut Ui)) -> Result<(), String> {
        while self.step(&mut app)? {
            self.sleep();
        }
        Ok(())
    }

    /// Takes the events that arrived and draws the windows that need it.
    /// Returns `false` once the main window is closed.
    pub fn step(&mut self, app: &mut dyn FnMut(&mut Ui)) -> Result<bool, String> {
        let due = {
            let mut shared = self.shared.borrow_mut();
            // Events are kept while there is nothing to draw with.
            let due = shared.take_events();
            if !shared.recover()? {
                return Ok(true);
            }
            due
        };
        if due.is_empty() {
            return Ok(true);
        }
        self.last_frame = Some(Instant::now());
        let mut going_on = true;
        // The main window first: it may close or change the others.
        if due.contains(&ViewportId::ROOT) {
            going_on = self.frame(ViewportId::ROOT, &mut |ui| app(ui))?;
        }
        for id in due {
            let callback = {
                let shared = self.shared.borrow();
                shared.windows.get(&id).and_then(|w| w.callback.clone())
            };
            if let Some(callback) = callback {
                self.frame(id, &mut |ui| callback(ui))?;
            }
        }
        match self.shared.borrow_mut().failed.take() {
            Some(error) => Err(error),
            None => Ok(going_on),
        }
    }

    fn frame(&self, id: ViewportId, app: &mut dyn FnMut(&mut Ui)) -> Result<bool, String> {
        let Some(raw) = self.shared.borrow_mut().begin(&self.ctx, id) else {
            return Ok(true);
        };
        // Not borrowed here: immediate windows draw while this runs.
        let output = self.ctx.run_ui(raw, |ui| app(ui));
        self.shared.borrow_mut().finish(&self.ctx, id, output)
    }

    /// Waits for the next event or for the time a window asked for.
    pub fn sleep(&self) {
        let shared = self.shared.borrow();
        let Some(main) = shared.windows.get(&ViewportId::ROOT) else {
            return;
        };
        let now = Instant::now();
        // Not sooner than the frame rate allows, even when events keep coming.
        let pause = Duration::from_secs_f64(1.0 / shared.options.most_frames_per_second);
        if let Some(last) = self.last_frame
            && let Some(left) = (last + pause).checked_duration_since(now)
        {
            std::thread::sleep(left);
        }
        if let Some(next) = shared.recovery.next {
            main.window.wait(next.saturating_duration_since(now));
            return;
        }
        let next = shared
            .windows
            .iter()
            .filter(|(_, open)| !open.window.is_minimised())
            .filter_map(|(&id, _)| self.alarms.get(id))
            .min();
        let timeout = next.map_or(Duration::from_secs(1), |next| {
            next.saturating_duration_since(Instant::now())
                .min(Duration::from_secs(1))
        });
        if !timeout.is_zero() {
            main.window.wait(timeout);
        }
    }
}

fn wake_on_repaint(ctx: &Context, alarms: Arc<Alarms>, waker: Waker) {
    ctx.set_request_repaint_callback(move |info| {
        if let Some(at) = Instant::now().checked_add(info.delay) {
            alarms.set(info.viewport_id, at);
            waker.wake();
        }
    });
}

impl<S: Screens> Shared<S> {
    fn open(
        &mut self,
        id: ViewportId,
        parent: ViewportId,
        builder: ViewportBuilder,
        options: UiWindowOptions,
    ) -> Result<(), String> {
        let title = builder.title.clone().unwrap_or_default();
        // Hidden until the first picture is there. The screen reader needs
        // that, too.
        let hidden = UiWindowOptions {
            visible: false,
            ..options
        };
        let window = UiWindow::open(&title, hidden)?;
        self.screens.open(id, &window)?;
        let reader = self
            .options
            .screen_reader
            .then(|| ScreenReader::new(&window));
        let input = InputTranslator::new(window.size(), window.scale()).for_viewport(id);
        self.windows.insert(
            id,
            OpenWindow {
                window,
                input,
                reader,
                parent,
                builder,
                callback: None,
                closing: false,
                shown: false,
                visible: options.visible,
            },
        );
        self.alarms.set(id, Instant::now());
        Ok(())
    }

    /// Reads all windows and lists those that need a frame. An immediate window
    /// counts for the one that shows it.
    fn take_events(&mut self) -> Vec<ViewportId> {
        let now = Instant::now();
        let mut due = HashSet::new();
        for (&id, open) in &mut self.windows {
            for event in open.window.pump() {
                open.input.event(&event.kind, &mut open.window);
            }
            let asked = open.reader.as_ref().is_some_and(ScreenReader::has_requests)
                || open.reader.as_ref().is_some_and(|reader| {
                    // It has just begun to listen and waits for the first tree.
                    reader.is_active() && !open.input.reader_was_active
                });
            let alarm = self.alarms.get(id).is_some_and(|at| at <= now);
            let hidden = open.shown && open.window.is_minimised();
            if (open.input.has_news() || asked || alarm) && !hidden {
                due.insert(id);
            }
        }
        let mut list: Vec<ViewportId> = due
            .into_iter()
            .map(|mut id| {
                while let Some(open) = self.windows.get(&id)
                    && id != ViewportId::ROOT
                    && open.callback.is_none()
                {
                    id = open.parent;
                }
                id
            })
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        list.sort_by_key(|id| id.0.value());
        list
    }

    /// Starts drawing again after a loss. Returns `false` while there is
    /// nothing to draw with, and an error once it gives up.
    fn recover(&mut self) -> Result<bool, String> {
        let Some(reason) = self.screens.lost() else {
            return Ok(true);
        };
        let now = Instant::now();
        let recovery = &mut self.recovery;
        if recovery.next.is_some_and(|next| now < next) {
            return Ok(false);
        }
        if recovery
            .last
            .is_none_or(|last| now.duration_since(last) > SAME_TROUBLE)
        {
            recovery.attempts = 0;
        }
        if recovery.attempts == ATTEMPTS {
            return Err(format!("the graphics card stopped working: {reason}"));
        }
        let mut windows: Vec<_> = self
            .windows
            .iter()
            .map(|(&id, open)| (id, &open.window))
            .collect();
        windows.sort_by_key(|(id, _)| (*id != ViewportId::ROOT, id.0.value()));
        let result = self.screens.restart(&windows);
        let recovery = &mut self.recovery;
        recovery.attempts += 1;
        let pause = FIRST_PAUSE * 2u32.pow(recovery.attempts - 1);
        // A restart can take long itself.
        let now = Instant::now();
        recovery.last = Some(now);
        recovery.next = result.is_err().then(|| now + pause);
        if recovery.next.is_some() {
            return Ok(false);
        }
        self.problems.push(format!(
            "The graphics card was reset and drawing started again ({reason})."
        ));
        for &id in self.windows.keys() {
            self.alarms.set(id, now);
        }
        Ok(true)
    }

    /// What egui knows about every window.
    fn info(&self) -> egui::ViewportIdMap<ViewportInfo> {
        self.windows
            .iter()
            .map(|(&id, open)| {
                let scale = open.input.scale();
                let area = open.window.position().map(|(x, y)| {
                    let (width, height) = open.input.size();
                    Rect::from_min_size(
                        Pos2::new(x as f32, y as f32) / scale,
                        vec2(width as f32, height as f32) / scale,
                    )
                });
                let info = ViewportInfo {
                    parent: (id != ViewportId::ROOT).then_some(open.parent),
                    title: open.builder.title.clone(),
                    native_pixels_per_point: Some(scale),
                    inner_rect: area,
                    focused: Some(open.window.has_focus()),
                    minimized: Some(open.window.is_minimised()),
                    ..ViewportInfo::default()
                };
                (id, info)
            })
            .collect()
    }

    fn begin(&mut self, ctx: &Context, id: ViewportId) -> Option<RawInput> {
        let time = self.start.elapsed().as_secs_f64();
        let mut viewports = self.info();
        self.alarms.clear(id);
        let listening = self
            .windows
            .values()
            .any(|open| open.reader.as_ref().is_some_and(ScreenReader::is_active));
        if listening {
            ctx.enable_accesskit();
        } else {
            ctx.disable_accesskit();
        }
        let open = self.windows.get_mut(&id)?;
        let mut raw = open.input.take(ctx, time);
        if let Some(reader) = &mut open.reader {
            open.input.reader_was_active = reader.is_active();
            let requests = reader.take_requests();
            raw.events
                .extend(requests.into_iter().map(Event::AccessKitActionRequest));
        }
        open.closing = open.input.take_close_request();
        if open.closing
            && let Some(info) = viewports.get_mut(&id)
        {
            info.events.push(ViewportEvent::Close);
            // Its parent has to stop showing it.
            self.alarms.set(open.parent, Instant::now());
        }
        raw.viewports = viewports;
        Some(raw)
    }

    /// Shows a finished frame and does what it asked for. Returns `false` when
    /// the window is to be closed.
    fn finish(
        &mut self,
        ctx: &Context,
        id: ViewportId,
        mut output: FullOutput,
    ) -> Result<bool, String> {
        let frame = Tessellated::from_output(ctx, &mut output);
        let Some(open) = self.windows.get_mut(&id) else {
            frame.discard();
            return Ok(true);
        };
        let (width, height) = open.input.size();
        let mut again = false;
        if width == 0 || height == 0 {
            self.screens.skip(frame);
        } else {
            again = !self
                .screens
                .show(id, &open.window, [width, height], frame)?;
        }
        if !open.shown {
            open.shown = true;
            if open.visible {
                open.window.show();
                // Some systems drop what was drawn before a window showed.
                again = true;
            }
        }
        if again {
            self.alarms.set(id, Instant::now() + FRAME);
        }
        let inside = !open.input.pointer_outside();
        let scale = open.input.pixels_per_point();
        let platform = &mut output.platform_output;
        let applied = apply_output(&mut open.window, scale, platform, inside);
        self.commands.extend(applied.commands);
        self.problems.extend(applied.problems);
        if let Some(reader) = &mut open.reader {
            reader.set_place(WindowPlace {
                position: open.window.position(),
                size: open.window.size(),
                focused: open.window.has_focus(),
            });
            if let Some(mut tree) = platform.accesskit_update.take()
                && reader.is_active()
            {
                // egui does not know what the window is called.
                let root = tree.tree.as_ref().map(|tree| tree.root);
                if let Some(title) = &open.builder.title
                    && let Some((_, node)) = tree.nodes.iter_mut().find(|(id, _)| Some(*id) == root)
                {
                    node.set_label(title.as_str());
                }
                reader.update(tree);
            }
        }

        let wanted: HashSet<ViewportId> = output.viewport_output.keys().copied().collect();
        for (id, viewport) in output.viewport_output {
            // An immediate window opens when its contents run.
            if viewport.class == ViewportClass::Deferred && !self.windows.contains_key(&id) {
                let options = window_options(&viewport.builder);
                self.open(id, viewport.parent, viewport.builder.clone(), options)?;
            }
            if let Some(open) = self.windows.get_mut(&id) {
                let mut commands = Vec::new();
                if id != ViewportId::ROOT {
                    open.callback = viewport.viewport_ui_cb;
                    open.parent = viewport.parent;
                    commands = open.builder.patch(viewport.builder).0;
                }
                for command in commands.into_iter().chain(viewport.commands) {
                    open.command(command);
                }
            }
        }
        let gone: Vec<ViewportId> = self
            .windows
            .keys()
            .copied()
            .filter(|id| *id != ViewportId::ROOT && !wanted.contains(id))
            .collect();
        for id in gone {
            self.screens.close(id);
            self.windows.remove(&id);
            self.alarms.clear(id);
        }
        Ok(self.windows.get(&id).is_none_or(|open| !open.closing))
    }
}

impl OpenWindow {
    fn command(&mut self, command: ViewportCommand) {
        match command {
            ViewportCommand::Title(title) => {
                self.window.set_title(&title);
                self.builder.title = Some(title);
            }
            ViewportCommand::InnerSize(size) => {
                self.window
                    .set_size((size.x.round() as u32, size.y.round() as u32));
            }
            ViewportCommand::OuterPosition(pos) => {
                let pos = pos * self.window.scale();
                self.window.set_position(pos.x as i32, pos.y as i32);
            }
            ViewportCommand::Focus => self.window.focus(),
            ViewportCommand::Visible(true) => {
                self.visible = true;
                self.window.show();
            }
            // Asked about in the next frame, like a click on the title bar.
            ViewportCommand::CursorGrab(grab) => {
                self.window.hold_mouse(grab == CursorGrab::Locked);
            }
            ViewportCommand::Close => self.input.request_close(),
            ViewportCommand::CancelClose => self.closing = false,
            // The rest is for title bars drawn by the application, full screen
            // and always-on-top windows, which `UiWindow` does not have.
            _ => {}
        }
    }
}

fn window_options(builder: &ViewportBuilder) -> UiWindowOptions {
    let standard = UiWindowOptions::default();
    let whole = |size: egui::Vec2| (size.x.round() as u32, size.y.round() as u32);
    let size = builder.inner_size.map_or((640, 480), whole);
    // Small windows are fine when the application asks for one.
    let small = (
        size.0.min(standard.min_size.0),
        size.1.min(standard.min_size.1),
    );
    UiWindowOptions {
        size,
        min_size: builder.min_inner_size.map_or(small, whole),
        position: builder
            .position
            .map(|pos| (pos.x.round() as i32, pos.y.round() as i32)),
        visible: builder.visible.unwrap_or(true),
    }
}

fn show_immediate<S: Screens>(
    ctx: &Context,
    shared: &Rc<RefCell<Shared<S>>>,
    mut viewport: ImmediateViewport<'_>,
) {
    let id = viewport.ids.this;
    let raw = {
        let mut shared = shared.borrow_mut();
        if !shared.windows.contains_key(&id) {
            let options = window_options(&viewport.builder);
            let builder = viewport.builder.clone();
            if let Err(error) = shared.open(id, viewport.ids.parent, builder, options) {
                shared.failed = Some(error);
            }
        }
        shared.begin(ctx, id)
    };
    let Some(raw) = raw else {
        run_unseen(ctx, viewport);
        return;
    };
    let output = ctx.run_ui(raw, |ui| (viewport.viewport_ui_cb)(ui));
    let mut shared = shared.borrow_mut();
    if let Err(error) = shared.finish(ctx, id, output) {
        shared.failed = Some(error);
    }
}

/// Runs the contents without a window. The application waits for its result.
fn run_unseen(ctx: &Context, mut viewport: ImmediateViewport<'_>) {
    let raw = RawInput {
        viewport_id: viewport.ids.this,
        ..RawInput::default()
    };
    ctx.run_ui(raw, |ui| (viewport.viewport_ui_cb)(ui))
        .drop_without_applying_deltas();
}
