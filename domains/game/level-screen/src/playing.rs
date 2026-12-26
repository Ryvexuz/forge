//! The level as a running game, in the place of the 3D view.
//!
//! The game works on a copy. Whatever it does, the level in the editor stays.
//!
//! While one of its scripts stands still at a breakpoint, the game is in the middle of a step and
//! nobody can have it. The last picture of it stays.

use std::collections::{BTreeSet, VecDeque};
use std::path::Path;
use std::rc::Rc;

use game_editor::session::Session;
use game_runtime::world::{Game, GameOptions, LanguageChoice, STEP, Speaker};
use game_script::debug::{Debugger, Go};
use game_script::{Fault, LogLevel, ReloadReport};
use script_screen::{Halt, Question, Stops};
use studio_ui::egui::{Context, CursorGrab, EventFilter, StrokeKind, ViewportCommand, ViewportId};
use studio_ui::input::window_events;
use studio_ui::{Align2, Id, Palette, Pos2, Rect, Sense, Stroke, TextureId, Ui};
use studio_ui::{accesskit, theme};
use window_input::desktop::DesktopEvent;
use window_input::events::EventKind;
use words::Language;

use crate::messages::Messages;
use crate::stepping::{Done, Engine, Outcome, Work};
use crate::view::whole;

/// What the wheel reports for one notch.
const NOTCH: f32 = 120.0;
const ESCAPE: u32 = 0x1B;

/// A script that says something else now.
struct Newer {
    path: String,
    source: String,
    /// It is a module that nothing required until now. Nobody has to hear of it.
    quiet: bool,
    /// The modules that it requires are there, as far as that is possible.
    ready: bool,
}

pub struct Playing {
    engine: Engine,
    debugger: Rc<Debugger>,
    /// Not there while a script stands still.
    game: Option<Box<Game>>,
    halt: Option<Halt>,
    /// Nobody has seen yet that it stands still.
    halted: bool,
    newer: VecDeque<Newer>,
    /// The one that the game takes over at the moment.
    taking: Option<(String, bool)>,
    /// The language that the game takes over with its next frame.
    language: Option<Language>,
    /// The number of the breakpoints that the game has.
    stops: Option<u64>,
    /// The game has to be told that no key is held any more.
    release: bool,
    /// No time goes by in the next frame, because a script stood still before it.
    skip: bool,
    speaker: Option<Speaker>,
    pub paused: bool,
    /// Take one step although the game is paused.
    pub one_step: bool,
    /// How long the game has run.
    seconds: f64,
    /// When the last frame was.
    last: Option<f64>,
    /// Whether keys go to the game.
    pub focused: bool,
    shift: bool,
    ctrl: bool,
    mouse: Mouse,
}

/// The mouse of a game that wants it for itself.
#[derive(Default)]
struct Mouse {
    /// The window that holds it, and since when.
    held: Option<(Context, ViewportId, f64)>,
    /// The person took it back and has not clicked into the game since.
    freed: bool,
}

impl Mouse {
    fn hold(&mut self, ctx: &Context, now: f64, hold: bool) {
        if hold == self.held.is_some() {
            return;
        }
        if hold {
            let window = ctx.viewport_id();
            ctx.send_viewport_cmd_to(window, ViewportCommand::CursorGrab(CursorGrab::Locked));
            self.held = Some((ctx.clone(), window, now));
        } else {
            self.free();
        }
    }

    fn free(&mut self) {
        if let Some((ctx, window, _)) = self.held.take() {
            ctx.send_viewport_cmd_to(window, ViewportCommand::CursorGrab(CursorGrab::None));
        }
    }
}

impl Drop for Mouse {
    fn drop(&mut self) {
        self.free();
    }
}

impl Playing {
    pub fn start(
        session: &mut Session,
        sound: bool,
        language: Option<&Language>,
        (stops, at_errors): (&Stops, bool),
        messages: &mut Messages,
    ) -> Result<Self, String> {
        let language = language.map(|language| LanguageChoice::just(language.as_str()));
        let debugger = Rc::new(Debugger::default());
        debugger.stop_at_errors(at_errors);
        // As a player's computer runs it: files are read and surfaces built
        // beside the game's steps, which wait for neither.
        let options = Box::new(GameOptions {
            smooth: true,
            language: language.transpose()?.unwrap_or_default(),
            debugger: Some(debugger.clone()),
            ..GameOptions::default()
        });
        let project = Box::new(session.to_play()?);
        let speaker = match sound.then(Speaker::live) {
            Some(Ok(speaker)) => Some(speaker),
            Some(Err(error)) => {
                messages.add(LogLevel::Warning, format!("There is no sound: {error}"));
                None
            }
            None => None,
        };
        let mut playing = Self {
            engine: Engine::new(&debugger)?,
            debugger,
            game: None,
            halt: None,
            halted: false,
            newer: VecDeque::new(),
            taking: None,
            language: None,
            stops: None,
            release: false,
            skip: false,
            speaker,
            paused: false,
            one_step: false,
            seconds: 0.0,
            last: None,
            focused: false,
            shift: false,
            ctrl: false,
            mouse: Mouse::default(),
        };
        playing.set_stops(stops, at_errors);
        let done = playing.engine.run(Work::Start(project, options))?;
        playing.take(done, messages)?;
        Ok(playing)
    }

    // --- Scripts that stand still -------------------------------------------

    /// Where the scripts stop from now on.
    pub fn set_stops(&mut self, stops: &Stops, at_errors: bool) {
        self.debugger.stop_at_errors(at_errors);
        // Scripts that are still to be taken over have other lines than those that stand still.
        let old = self.game.is_none() && !self.newer.is_empty();
        if self.stops == Some(stops.revision()) || old {
            return;
        }
        self.stops = Some(stops.revision());
        self.debugger
            .clear_breakpoints_but(|path| !stops.of(path).is_empty());
        for (path, list) in stops.iter() {
            self.debugger.set_breakpoints(path, list.to_vec());
        }
    }

    pub fn halt(&self) -> Option<&Halt> {
        self.halt.as_ref()
    }

    /// Whether a script stands still since the last call.
    pub fn take_halted(&mut self) -> bool {
        std::mem::take(&mut self.halted) && self.halt.is_some()
    }

    /// Where a script stands still, and who answers questions about it.
    pub fn standing(
        &mut self,
    ) -> (
        Option<&Halt>,
        impl FnMut(Question) -> Result<Vec<script_screen::Shown>, String>,
    ) {
        let engine = &mut self.engine;
        (self.halt.as_ref(), move |question| engine.ask(question))
    }

    /// Lets the script go on that stands still.
    pub fn go(&mut self, go: Go, messages: &mut Messages) -> Result<(), String> {
        if self.halt.take().is_none() {
            return Ok(());
        }
        self.skip = true;
        let done = self.engine.go(go)?;
        self.take(done, messages)
    }

    /// Takes the game back, or notices that a script stands still in it.
    fn take(&mut self, outcome: Outcome, messages: &mut Messages) -> Result<(), String> {
        match outcome {
            Outcome::Halted(halt) => {
                self.halt = Some(halt);
                self.halted = true;
                self.release = true;
                self.focused = false;
                self.mouse.free();
            }
            Outcome::Done(Done::Started(game)) => self.game = Some(game?),
            Outcome::Done(Done::Ran(game, ran)) => {
                self.game = Some(game);
                self.hear(messages);
                ran?;
            }
            Outcome::Done(Done::Reloaded(game, report)) => {
                self.game = Some(game);
                if let Some((path, false)) = self.taking.take() {
                    tell(&path, report, messages);
                }
            }
        }
        Ok(())
    }

    /// What the game printed.
    fn hear(&mut self, messages: &mut Messages) {
        if let Some(game) = &mut self.game {
            for (level, text) in game.world_mut().take_log() {
                messages.add(level, text);
            }
            // They are in the log already.
            game.take_faults();
        }
    }

    /// Shows another language from the next frame on, as if the player had chosen it. That waits
    /// for a script that stands still.
    pub fn set_language(&mut self, language: &Language) {
        self.language = Some(language.clone());
    }

    /// The game, and for how many seconds it has run.
    pub fn game(&self) -> Option<(&Game, f32)> {
        Some((self.game.as_deref()?, self.seconds as f32))
    }

    /// The files of these scripts say something else now.
    pub fn changed(&mut self, root: &Path, changed: &[String]) {
        for path in changed {
            if let Ok(source) = std::fs::read_to_string(root.join(path)) {
                self.newer.retain(|newer| newer.path != *path);
                self.newer.push_back(Newer {
                    path: path.clone(),
                    source,
                    quiet: false,
                    ready: false,
                });
            }
        }
    }

    /// Goes on with the scripts that changed, and tells which objects run them. That waits for one
    /// that stands still.
    pub fn reload(&mut self, root: &Path, messages: &mut Messages) -> Result<(), String> {
        while let Some(game) = self.game.take() {
            let Some(newer) = self.newer.pop_front() else {
                self.game = Some(game);
                break;
            };
            let known = game.has_script(&newer.path);
            if known == newer.quiet {
                self.game = Some(game);
                continue;
            }
            // It may require modules that nothing in the game has required until now.
            let mut asked = BTreeSet::new();
            let mut first = Vec::new();
            let mut wanted = game_script::requires(&newer.path, &newer.source);
            while let Some(path) = wanted.pop().filter(|_| !newer.ready) {
                if !game.has_script(&path)
                    && asked.insert(path.clone())
                    && let Ok(source) = std::fs::read_to_string(root.join(&path))
                {
                    wanted.extend(game_script::requires(&path, &source));
                    first.push(Newer {
                        path,
                        source,
                        quiet: true,
                        ready: true,
                    });
                }
            }
            if !first.is_empty() {
                self.newer.push_front(Newer {
                    ready: true,
                    ..newer
                });
                for module in first {
                    self.newer.push_front(module);
                }
                self.game = Some(game);
                continue;
            }
            self.take_over(game, newer, messages)?;
        }
        Ok(())
    }

    fn take_over(
        &mut self,
        game: Box<Game>,
        newer: Newer,
        messages: &mut Messages,
    ) -> Result<(), String> {
        self.taking = Some((newer.path.clone(), newer.quiet));
        let done = (self.engine).run(Work::Reload(game, newer.path, newer.source))?;
        self.take(done, messages)
    }

    /// Show the picture of the game and let time pass. `false` once the player
    /// quits. An error means that the game cannot go on.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        id: Id,
        picture: Option<TextureId>,
        messages: &mut Messages,
    ) -> Result<bool, String> {
        let rect = ui.available_rect_before_wrap();
        let response = ui.interact(rect, id, Sense::click_and_drag());
        response.widget_info(|| {
            studio_ui::egui::WidgetInfo::labeled(accesskit::Role::Canvas, true, "Game")
        });
        let begins = self.last.is_none();
        if begins || response.is_pointer_button_down_on() {
            response.request_focus();
            self.mouse.freed = false;
        }
        let focused = begins || response.has_focus();
        if focused {
            // Tab, the arrows and Escape are the game's.
            let all = EventFilter {
                tab: true,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: true,
            };
            ui.memory_mut(|memory| memory.set_focus_lock_filter(id, all));
        }
        let over = response.contains_pointer();
        let going = match self.halt {
            Some(_) => true,
            None => self.pass(ui, rect, (focused, over), messages)?,
        };
        self.paint(ui, rect, picture, focused);
        Ok(going)
    }

    /// The keyboard belongs to something else now.
    pub fn lose_keyboard(&mut self) {
        self.mouse.free();
        if std::mem::take(&mut self.focused) {
            // Nobody tells the game that a key was let go from now on.
            if let Some(game) = &mut self.game {
                game.event(&DesktopEvent::KillFocus);
            }
        }
    }

    fn pass(
        &mut self,
        ui: &Ui,
        rect: Rect,
        (focused, over): (bool, bool),
        messages: &mut Messages,
    ) -> Result<bool, String> {
        let scale = ui.pixels_per_point();
        let corner = (rect.min.to_vec2() * scale).round();
        let size = (rect.size() * scale).round();
        let Some(mut game) = self.game.take() else {
            return Ok(true);
        };
        game.set_window(size.x as usize, size.y as usize);
        if let Some(language) = self.language.take()
            && let Err(error) = game.set_language(Some(language.as_str()))
        {
            messages.add(LogLevel::Error, error);
        }
        if std::mem::take(&mut self.release) {
            game.event(&DesktopEvent::KillFocus);
        }
        for event in window_events(ui.ctx()).iter() {
            if let EventKind::Key { code: ESCAPE, .. } = event {
                // The game hears of it, too. If it opens a menu, the mouse comes back with the end
                // of the menu.
                self.mouse.freed |= self.mouse.held.is_some();
            }
            if let EventKind::Text(text) = event
                && focused
            {
                for letter in text.chars() {
                    game.event(&DesktopEvent::Char(letter));
                }
            }
            if let Some(event) = self.translate(event, (corner.x as i32, corner.y as i32), over)
                && (focused || !steers(&event))
            {
                game.event(&event);
            }
        }
        self.game = Some(game);
        if !focused {
            self.lose_keyboard();
        }
        self.focused = focused;

        let now = ui.input(|input| input.time);
        let last = self.last.replace(now);
        let last = last.filter(|_| !std::mem::take(&mut self.skip));
        let passed = last.map_or(0.0, |last| now - last);
        let work = if std::mem::take(&mut self.one_step) {
            self.seconds += STEP;
            Some(None)
        } else if !self.paused {
            self.seconds += passed;
            Some(Some(passed))
        } else {
            None
        };
        if let Some(seconds) = work
            && let Some(game) = self.game.take()
        {
            let done = self.engine.run(match seconds {
                Some(seconds) => Work::Frame(game, seconds),
                None => Work::Step(game),
            })?;
            self.take(done, messages)?;
        }
        if !self.paused {
            ui.ctx().request_repaint();
        }
        let Some(game) = &mut self.game else {
            // A script stands still.
            return Ok(true);
        };
        if let Some(speaker) = &mut self.speaker {
            let view = game.picture().view;
            for problem in speaker.play(game, &view) {
                messages.add(LogLevel::Warning, problem);
            }
        }
        let (wanted, quits) = (game.holds_mouse(), game.wants_to_quit());
        self.hear(messages);
        self.mouse.freed &= wanted;
        let hold = wanted && focused && !self.paused && !self.mouse.freed;
        self.mouse.hold(ui.ctx(), now, hold);
        Ok(!quits)
    }

    /// An event of the window as the game knows it, with places measured from
    /// `corner`. `over` tells whether the pointer is above the game.
    fn translate(
        &mut self,
        event: &EventKind,
        corner: (i32, i32),
        over: bool,
    ) -> Option<DesktopEvent> {
        let (ctrl, shift, t0_us) = (self.ctrl, self.shift, 0);
        let inside = |x: i32, y: i32| (x - corner.0, y - corner.1);
        Some(match *event {
            EventKind::Modifiers(held) => {
                (self.shift, self.ctrl) = (held.shift, held.ctrl);
                return None;
            }
            EventKind::Key { code, down: true } => DesktopEvent::KeyDown {
                vk: code as usize,
                is_repeat: false,
                ctrl,
                shift,
                t0_us,
            },
            EventKind::Key { code, down: false } => DesktopEvent::KeyUp { vk: code as usize },
            EventKind::MouseMove { x, y } => {
                let (x, y) = inside(x, y);
                DesktopEvent::MouseMove {
                    x,
                    y,
                    lbutton: false,
                    rbutton: false,
                    mbutton: false,
                    shift,
                    t0_us,
                }
            }
            EventKind::MouseMotion { dx, dy } => DesktopEvent::MouseMotion { dx, dy },
            EventKind::MouseButton { button, down, x, y } if over || !down => {
                let (x, y) = inside(x, y);
                DesktopEvent::MouseButton {
                    button,
                    down,
                    x,
                    y,
                    shift,
                    t0_us,
                }
            }
            EventKind::Wheel { y, .. } if over => DesktopEvent::MouseWheel {
                delta: (y * NOTCH).round() as i16,
            },
            EventKind::GamepadAxis {
                gamepad,
                axis,
                value,
            } => DesktopEvent::GamepadAxis {
                gamepad,
                axis,
                value,
                normalized: axis.normalize(value),
                t0_us,
            },
            EventKind::GamepadButton {
                gamepad,
                button,
                down,
            } => DesktopEvent::GamepadButton {
                gamepad,
                button,
                down,
                t0_us,
            },
            EventKind::Focus { gained: false } => DesktopEvent::KillFocus,
            _ => return None,
        })
    }

    fn paint(&self, ui: &Ui, rect: Rect, picture: Option<TextureId>, focused: bool) {
        if !ui.is_rect_visible(rect) {
            return;
        }
        let p = Palette::of(ui);
        let painter = ui.painter().with_clip_rect(rect);
        match picture {
            Some(picture) => whole(&painter, picture, rect),
            None => {
                painter.rect_filled(rect, 0.0, p.window);
                let text = "The game runs, but there is no graphics card to show it";
                let at = rect.center();
                painter.text(at, Align2::CENTER_CENTER, text, theme::body(), p.text_weak);
            }
        }
        // So that nobody takes the game for the level.
        let color = if focused { p.success } else { p.text_weak };
        painter.rect_stroke(rect, 0.0, Stroke::new(2.0, color), StrokeKind::Inside);
        let held = self.mouse.held.as_ref();
        let news = held.is_some_and(|(.., since)| self.last.is_some_and(|now| now - since < 4.0));
        let words = if self.halt.is_some() {
            Some("A script stands still")
        } else if self.paused {
            Some("Paused")
        } else {
            news.then_some("Press Esc to get the mouse back")
        };
        if let Some(words) = words {
            let at = Pos2::new(rect.center().x, rect.top() + 12.0);
            let text = painter.layout_no_wrap(words.to_owned(), theme::body(), p.on_selection);
            let place = Align2::CENTER_TOP.anchor_size(at, text.size());
            painter.rect_filled(place.expand2([8.0, 4.0].into()), theme::RADIUS, p.selection);
            painter.galley(place.min, text, p.on_selection);
        }
    }
}

/// Says how the game took over a script.
fn tell(path: &str, report: Result<ReloadReport, Box<Fault>>, messages: &mut Messages) {
    match report {
        Ok(done) => {
            let objects = match done.entities {
                1 => "1 object runs".to_owned(),
                many => format!("{many} objects run"),
            };
            let mut text = format!("{path}: {objects} the new version");
            if !done.dropped_state.is_empty() {
                let lost: Vec<_> = done.dropped_state.into_iter().collect();
                text += &format!(
                    ". Not kept, because it is declared differently now: {}",
                    lost.join(", ")
                );
            }
            messages.add(LogLevel::Info, text);
        }
        Err(fault) => {
            let text = format!("{fault}\nThe game goes on with the version before");
            messages.add(LogLevel::Error, text);
        }
    }
}

/// Whether an event may only come to the game while it is in use.
fn steers(event: &DesktopEvent) -> bool {
    !matches!(
        event,
        DesktopEvent::KeyUp { .. }
            | DesktopEvent::KillFocus
            | DesktopEvent::MouseButton { down: false, .. }
            | DesktopEvent::GamepadButton { down: false, .. }
    )
}
