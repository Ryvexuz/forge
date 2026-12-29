//! Studio: a start page, and the level editor.
//!
//! [`Studio`] is everything inside the window. It gets the renderer of the
//! interface from outside, so tests run it without a window and without a
//! graphics card.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use game_editor::session::Session;
use level_screen::{LevelScreen, Request, Stage};
use studio_ui::controls::toast::{ToastKind, Toasts};
use studio_ui::egui::ViewportCommand;
use studio_ui::gpu_output::GpuOutput;
use studio_ui::{Context, Ui};

pub mod agents;
pub mod door;
pub mod files;
pub mod headless;
pub mod settings;
mod start;
pub mod template;

use door::{Door, Rest};
use files::{Asker, Files, Question};
use settings::{Settings, Store};
use start::Pick;

/// The renderer of the interface. There is none when Studio runs without a
/// graphics card, and levels show as lines.
pub type Output = Rc<RefCell<GpuOutput>>;

/// After this many failures in a row the picture stays off.
const ATTEMPTS: u32 = 3;
/// A picture that was good for this long makes up for earlier failures.
const STEADY: Duration = Duration::from_secs(10);

pub struct Studio {
    store: Store,
    settings: Settings,
    files: Files,
    toasts: Toasts,
    level: Option<LevelScreen>,
    view: View3d,
    /// The number of the breakpoints that are in the settings.
    stops: u64,
    /// The window goes away once the level is saved or given up.
    quitting: bool,
    title: String,
    /// Where the doors for agents and scripts are. Without it there is none.
    doors: Option<PathBuf>,
    /// Wakes the thread of the window.
    wake: Arc<dyn Fn() + Send + Sync>,
    door: Option<Door>,
    /// The level whose door could not be opened.
    stuck: Option<PathBuf>,
    ctx: Option<Context>,
}

impl Studio {
    /// `ask` opens file dialogs, usually [`files::system_dialogs`].
    pub fn new(mut store: Store, ask: Asker) -> Self {
        let mut toasts = Toasts::default();
        let settings = store.load().unwrap_or_else(|problem| {
            toasts.push(ToastKind::Warning, problem);
            Settings::default()
        });
        Self {
            store,
            settings,
            files: Files::new(ask),
            toasts,
            level: None,
            view: View3d::default(),
            stops: 0,
            quitting: false,
            title: String::new(),
            doors: None,
            wake: Arc::new(|| {}),
            door: None,
            stuck: None,
            ctx: None,
        }
    }

    /// Lets agents and scripts of this user work on the open level, over sockets in this folder.
    /// Usually it is [`door::folder`]. Call [`Self::serve`] between frames then, and at once after
    /// `wake`, which other threads call. A window that is covered shows no frames, so asking for
    /// one would not wake it.
    pub fn share(&mut self, folder: PathBuf, wake: impl Fn() + Send + Sync + 'static) {
        self.doors = Some(folder);
        self.wake = Arc::new(wake);
    }

    /// Does what agents and scripts want, also while the window is hidden.
    pub fn serve(&mut self) {
        let (Some(screen), Some(ctx)) = (&mut self.level, &self.ctx) else {
            self.door = None;
            return;
        };
        if self.settings.alone == screen.shares {
            self.settings.alone = !screen.shares;
            self.stuck = None;
            self.save_settings();
            return self.serve();
        }
        let level = screen.session().path().to_owned();
        let level = level.as_path();
        if !screen.shares || self.door.as_ref().is_some_and(|door| door.level() != level) {
            self.door = None;
            screen.guests = 0;
            screen.end_guest_script();
        }
        if self.door.is_none()
            && screen.shares
            && let Some(folder) = &self.doors
            && self.stuck.as_deref() != Some(level)
        {
            let wake = Arc::clone(&self.wake);
            match Door::open(folder, level, move || wake()) {
                Ok(Some(door)) => self.door = Some(door),
                // Another window has it, or it does not work. Either stays so.
                Ok(None) => self.stuck = Some(level.to_owned()),
                Err(problem) => {
                    self.stuck = Some(level.to_owned());
                    let problem = format!("Agents cannot work in this window: {problem}");
                    self.toasts.push(ToastKind::Warning, problem);
                }
            }
        }
        if let Some(door) = &mut self.door {
            let (new, rest) = door.serve(screen);
            for who in new {
                let words = match who.as_str() {
                    "script" => "A script from outside has worked on this level.",
                    _ => {
                        "An agent works on this level now. You can undo its steps, or turn it off \
                         under Tools."
                    }
                };
                self.toasts.push(ToastKind::Info, words);
            }
            match rest {
                Rest::Nothing => {}
                Rest::Waits => ctx.request_repaint_after(Duration::from_millis(50)),
                Rest::Works => {
                    ctx.request_repaint();
                    // A covered window shows no frames, and the script goes on even so.
                    (self.wake)();
                }
            }
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn level(&self) -> Option<&LevelScreen> {
        self.level.as_ref()
    }

    pub fn level_mut(&mut self) -> Option<&mut LevelScreen> {
        self.level.as_mut()
    }

    /// Show the person that something outside of the interface went wrong.
    pub fn warn(&mut self, problem: impl Into<String>) {
        self.toasts.push(ToastKind::Warning, problem.into());
    }

    /// Open a level, or the first level in a project folder.
    pub fn open(&mut self, path: &Path) {
        let opened = files::level_in(path)
            .and_then(|level| Session::open(&level).map_err(|error| error.to_string()));
        match opened {
            Ok(session) => self.enter(session),
            Err(error) => {
                self.toasts.push(ToastKind::Error, error);
                self.forget_if_gone(path);
            }
        }
    }

    fn enter(&mut self, session: Session) {
        self.leave();
        self.settings.opened(session.path());
        let mut screen = LevelScreen::new(session);
        if let Some(saved) = &self.settings.arrangement
            // From a version with other panels. The usual arrangement stays.
            && screen.arrange(saved).is_err()
        {
            self.settings.arrangement = None;
        }
        let project = screen.session().root().to_str();
        let stops = project.and_then(|project| self.settings.breakpoints.get(project));
        if let Some(stops) = stops.cloned()
            && let Err(problem) = screen.set_breakpoints(&stops)
        {
            let problem = format!("The breakpoints cannot be read: {problem}");
            self.toasts.push(ToastKind::Warning, problem);
        }
        self.stops = screen.breakpoints_revision();
        screen.shares = !self.settings.alone;
        self.stuck = None;
        self.level = Some(screen);
        self.save_settings();
    }

    /// Back to the start page.
    fn leave(&mut self) {
        self.door = None;
        if let Some(screen) = self.level.take() {
            self.settings.arrangement = Some(screen.arrangement());
            self.save_settings();
        }
        self.view.forget();
    }

    fn forget_if_gone(&mut self, path: &Path) {
        if !path.exists() {
            self.settings.forget(path);
            self.save_settings();
        }
    }

    fn save_settings(&mut self) {
        let (ctx, wake) = (self.ctx.clone(), Arc::clone(&self.wake));
        self.store.keep(&self.settings, move || {
            if let Some(ctx) = &ctx {
                ctx.request_repaint();
            }
            wake();
        });
    }

    /// The window has this size in points now.
    pub fn resized(&mut self, size: [u32; 2]) {
        self.settings.window = Some(size);
    }

    /// Remember what is worth it. Call when the window is gone.
    pub fn finish(mut self) -> Result<(), String> {
        if let Some(screen) = &self.level {
            self.settings.arrangement = Some(screen.arrangement());
        }
        self.store.save(&self.settings)
    }

    /// Show Studio in the whole window.
    pub fn show(&mut self, ui: &mut Ui, output: Option<&Output>) {
        let ctx = ui.ctx().clone();
        self.ctx.get_or_insert_with(|| ctx.clone());
        self.closing(&ctx);
        if let Some((question, paths)) = self.files.answer() {
            self.answered(question, paths);
        }
        match &mut self.level {
            Some(screen) => {
                let out = screen.show(ui, self.view.picture());
                self.view.draw(&ctx, output, screen, out.picture);
                if let Some(request) = out.request {
                    self.request(&ctx, request);
                }
            }
            None => {
                if let Some(pick) = start::show(ui, &self.settings) {
                    self.picked(&ctx, pick);
                }
            }
        }
        self.follow_level();
        self.follow_breakpoints();
        if let Some(problem) = self.store.problem() {
            self.toasts.push(ToastKind::Warning, problem);
        }
        self.toasts.show(&ctx);
        self.name_window(&ctx);
        if self.files.waiting() {
            // The dialog is another program and does not wake this one.
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    /// The level can get another place while it is open.
    fn follow_level(&mut self) {
        let Some(path) = self.level.as_ref().map(|level| level.session().path()) else {
            return;
        };
        if self.settings.recent.first().is_none_or(|last| last != path) {
            let path = path.to_owned();
            if let Some(last) = self.settings.recent.first().cloned()
                && !last.exists()
            {
                self.settings.forget(&last);
            }
            self.settings.opened(&path);
            self.save_settings();
        }
    }

    /// They are kept at once, for a game that is looked into may take Studio with it.
    fn follow_breakpoints(&mut self) {
        let Some(screen) = &self.level else {
            return;
        };
        if self.stops != screen.breakpoints_revision() {
            self.stops = screen.breakpoints_revision();
            let project = screen.session().root();
            self.settings.set_breakpoints(project, screen.breakpoints());
            self.save_settings();
        }
    }

    /// Someone wants to close the window.
    fn closing(&mut self, ctx: &Context) {
        if !ctx.input(|input| input.viewport().close_requested()) {
            return;
        }
        if let Some(screen) = &mut self.level
            && !self.quitting
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            screen.leave(Request::Quit);
        }
    }

    fn request(&mut self, ctx: &Context, request: Request) {
        match request {
            Request::Open(path) => self.open(&path),
            Request::Choose => self.files.ask(ctx, Question::OpenLevel, self.folder()),
            Request::Files => {
                // Not in the project, where they are already.
                self.files.ask(ctx, Question::BringIn, None);
            }
            Request::HeightsFrom => self.files.ask(ctx, Question::HeightsFrom, self.folder()),
            Request::HeightsTo => self.files.ask(ctx, Question::HeightsTo, self.folder()),
            // Not into the project, where it would be a part of the next one.
            Request::ExportTo => self.files.ask(ctx, Question::ExportTo, self.folder()),
            Request::Close => self.leave(),
            Request::Quit => {
                self.leave();
                self.quitting = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    fn picked(&mut self, ctx: &Context, pick: Pick) {
        match pick {
            Pick::Open(path) => self.open(&path),
            Pick::Browse => self.files.ask(ctx, Question::OpenLevel, self.folder()),
            Pick::New(template) => {
                let question = Question::NewProject(template);
                self.files.ask(ctx, question, self.folder());
            }
            Pick::Forget(path) => {
                self.settings.forget(&path);
                self.save_settings();
            }
        }
    }

    /// Where dialogs begin: next to what was open last.
    fn folder(&self) -> Option<PathBuf> {
        let last = self.settings.recent.first()?;
        let project = template::project_of(last);
        project.parent().filter(|p| p.is_dir()).map(Path::to_owned)
    }

    fn answered(&mut self, question: Question, paths: Vec<PathBuf>) {
        if question == Question::BringIn {
            if let Some(screen) = &mut self.level {
                screen.bring_in(paths);
            }
            return;
        }
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        match question {
            Question::BringIn => {}
            Question::HeightsFrom => {
                if let Some(screen) = &mut self.level {
                    screen.heights_from(&path);
                }
            }
            Question::HeightsTo => {
                if let Some(screen) = &mut self.level {
                    screen.heights_to(path);
                }
            }
            Question::ExportTo => {
                if let Some(screen) = &mut self.level {
                    screen.export_to(path);
                }
            }
            Question::OpenLevel => match &mut self.level {
                // It may have changes to save first.
                Some(screen) => screen.leave(Request::Open(path)),
                None => self.open(&path),
            },
            Question::NewProject(template) => match template.make(&path) {
                Ok(level) => self.open(&level),
                Err(error) => self.toasts.push(ToastKind::Error, error),
            },
        }
    }

    fn name_window(&mut self, ctx: &Context) {
        let title = match &self.level {
            Some(screen) => {
                let editor = &screen.session().editor;
                let mark = if editor.is_dirty() { "• " } else { "" };
                format!("{mark}{} – Studio", editor.level().name)
            }
            None => "Studio".to_owned(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }
}

/// The renderer for the 3D view. It is made when the first level opens and
/// kept for the next ones.
#[derive(Default)]
struct View3d {
    stage: Option<Stage>,
    failures: u32,
    since: Option<Instant>,
}

impl View3d {
    fn picture(&self) -> Option<studio_ui::TextureId> {
        self.stage.as_ref()?.picture()
    }

    /// The next picture is of another level.
    fn forget(&mut self) {
        if let Some(stage) = &mut self.stage {
            stage.forget();
        }
        self.failures = 0;
    }

    fn draw(
        &mut self,
        ctx: &Context,
        output: Option<&Output>,
        screen: &mut LevelScreen,
        size: [u32; 2],
    ) {
        let Some(output) = output.filter(|_| self.failures < ATTEMPTS) else {
            return;
        };
        let mut output = output.borrow_mut();
        if output.context().lost().is_some() {
            // The interface gets a new device, and the picture comes with it.
            ctx.request_repaint();
            return;
        }
        if let Err(error) = self.try_draw(ctx, &mut output, screen, size) {
            if let Some(mut stage) = self.stage.take() {
                stage.close(&mut output);
            }
            if self.since.take().is_some_and(|at| at.elapsed() > STEADY) {
                self.failures = 0;
            }
            self.failures += 1;
            screen.warn(if self.failures < ATTEMPTS {
                format!("The 3D view starts again: {error}")
            } else {
                format!("The 3D view shows lines only: {error}")
            });
            ctx.request_repaint();
        }
    }

    fn try_draw(
        &mut self,
        ctx: &Context,
        output: &mut GpuOutput,
        screen: &mut LevelScreen,
        size: [u32; 2],
    ) -> Result<(), String> {
        let stage = match &mut self.stage {
            Some(stage) => stage,
            none => {
                self.since = Some(Instant::now());
                none.insert(Stage::new(output)?)
            }
        };
        if stage.draw(output, screen, size)? {
            ctx.request_repaint();
        } else if let Some(after) = stage.looks_again() {
            ctx.request_repaint_after(after);
        }
        for problem in stage.take_problems() {
            screen.warn(problem);
        }
        Ok(())
    }
}
