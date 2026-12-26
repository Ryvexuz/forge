//! The level as a running game, in the place of the 3D view.
//!
//! The game works on a copy. Whatever it does, the level in the editor stays.

use std::path::Path;

use game_editor::session::Session;
use game_runtime::world::{Game, GameOptions, LanguageChoice, STEP, Speaker};
use game_script::LogLevel;
use studio_ui::egui::{Context, CursorGrab, EventFilter, StrokeKind, ViewportCommand, ViewportId};
use studio_ui::input::window_events;
use studio_ui::{Align2, Id, Palette, Pos2, Rect, Sense, Stroke, TextureId, Ui};
use studio_ui::{accesskit, theme};
use window_input::desktop::DesktopEvent;
use window_input::events::EventKind;
use words::Language;

use crate::messages::Messages;
use crate::view::whole;

/// What the wheel reports for one notch.
const NOTCH: f32 = 120.0;
const ESCAPE: u32 = 0x1B;

pub struct Playing {
    game: Game,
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
        messages: &mut Messages,
    ) -> Result<Self, String> {
        let language = language.map(|language| LanguageChoice::just(language.as_str()));
        // As a player's computer runs it: files are read and surfaces built
        // beside the game's steps, which wait for neither.
        let game = session.play(GameOptions {
            smooth: true,
            language: language.transpose()?.unwrap_or_default(),
            ..GameOptions::default()
        })?;
        let speaker = match sound.then(Speaker::live) {
            Some(Ok(speaker)) => Some(speaker),
            Some(Err(error)) => {
                messages.add(LogLevel::Warning, format!("There is no sound: {error}"));
                None
            }
            None => None,
        };
        Ok(Self {
            game,
            speaker,
            paused: false,
            one_step: false,
            seconds: 0.0,
            last: None,
            focused: false,
            shift: false,
            ctrl: false,
            mouse: Mouse::default(),
        })
    }

    /// The game, and for how many seconds it has run.
    pub fn game(&self) -> (&Game, f32) {
        (&self.game, self.seconds as f32)
    }

    /// Shows another language from now on, as if the player had chosen it.
    pub fn set_language(&mut self, language: &Language) -> Result<(), String> {
        self.game.set_language(Some(language.as_str()))
    }

    /// Goes on with what the files of these scripts say now, and tells which objects run it.
    pub fn reload(&mut self, root: &Path, changed: &[String], messages: &mut Messages) {
        let read = |path: &str| std::fs::read_to_string(root.join(path)).ok();
        for path in changed {
            let Some(source) = read(path).filter(|_| self.game.has_script(path)) else {
                continue;
            };
            // It may require modules that nothing in the game has required until now.
            let mut wanted = game_script::requires(path, &source);
            while let Some(module) = wanted.pop() {
                if !self.game.has_script(&module)
                    && let Some(source) = read(&module)
                    && self.game.reload_script(&module, &source).is_ok()
                {
                    wanted.extend(game_script::requires(&module, &source));
                }
            }
            match self.game.reload_script(path, &source) {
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
        let going = self.pass(ui, rect, (focused, over), messages)?;
        self.paint(ui, rect, picture, focused);
        Ok(going)
    }

    /// The keyboard belongs to something else now.
    pub fn lose_keyboard(&mut self) {
        self.mouse.free();
        if std::mem::take(&mut self.focused) {
            // Nobody tells the game that a key was let go from now on.
            self.game.event(&DesktopEvent::KillFocus);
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
        self.game.set_window(size.x as usize, size.y as usize);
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
                    self.game.event(&DesktopEvent::Char(letter));
                }
            }
            if let Some(event) = self.translate(event, (corner.x as i32, corner.y as i32), over)
                && (focused || !steers(&event))
            {
                self.game.event(&event);
            }
        }
        if !focused {
            self.lose_keyboard();
        }
        self.focused = focused;

        let now = ui.input(|input| input.time);
        let passed = self.last.replace(now).map_or(0.0, |last| now - last);
        if std::mem::take(&mut self.one_step) {
            self.game.step()?;
            self.seconds += STEP;
        } else if !self.paused {
            self.game.frame(passed)?;
            self.seconds += passed;
        }
        if !self.paused {
            ui.ctx().request_repaint();
        }
        if let Some(speaker) = &mut self.speaker {
            let view = self.game.picture().view;
            for problem in speaker.play(&mut self.game, &view) {
                messages.add(LogLevel::Warning, problem);
            }
        }
        for (level, text) in self.game.world_mut().take_log() {
            messages.add(level, text);
        }
        // They are in the log already.
        self.game.take_faults();
        let wanted = self.game.holds_mouse();
        self.mouse.freed &= wanted;
        let hold = wanted && focused && !self.paused && !self.mouse.freed;
        self.mouse.hold(ui.ctx(), now, hold);
        Ok(!self.game.wants_to_quit())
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
        let words = if self.paused {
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
