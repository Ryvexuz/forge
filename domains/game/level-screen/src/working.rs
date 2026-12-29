//! A script that works on the level while the window goes on.
//!
//! It gets a few milliseconds of every frame. Meanwhile the person can look around, but not change
//! anything, because all that the script does is one step. They can stop it, and then it has done
//! nothing.

use std::time::{Duration, Instant};

use game_editor::commands::Script;
use reflect::command::{CommandDesc, Effect, Loose, Refusal};
use studio_ui::controls::button::Button;
use studio_ui::{Frame, Margin, Palette, Panel, RichText, Ui};

use crate::LevelScreen;

/// What a script gets of each frame.
pub const SLICE: Duration = Duration::from_millis(8);
/// One that is over sooner is not worth a word.
const SHOWS: Duration = Duration::from_millis(400);

/// Who asked for it.
pub(crate) enum Owner {
    /// The person at the window, with the path of the script.
    Person(String),
    /// Somebody outside: `agent` or `script`.
    Guest(String),
}

pub(crate) struct Working {
    script: Script,
    owner: Owner,
    /// The last step before it.
    before: u64,
    since: Instant,
}

impl LevelScreen {
    /// For how long a script has been working on the level, and how many commands it has called.
    pub fn working(&self) -> Option<(Duration, u64)> {
        let working = self.working.as_ref()?;
        Some((working.since.elapsed(), working.script.commands()))
    }

    /// Lets the script end that works on the level, as if it had never been.
    pub fn stop_script(&mut self) {
        if let Some(working) = &mut self.working {
            working.script.stop();
            self.ctx.request_repaint();
        }
    }

    /// Ends the script of somebody outside at once, because they cannot be answered any more.
    pub fn end_guest_script(&mut self) {
        if let Some(Working {
            owner: Owner::Guest(_),
            script,
            ..
        }) = &mut self.working
        {
            script.stop();
            let chosen = self.session.editor.selection().clone();
            let _ = self.go_on_with_script(Instant::now());
            self.session.editor.select(chosen);
        }
    }

    pub(crate) fn start_script(
        &mut self,
        inputs: &Loose,
        label: &str,
        owner: Owner,
    ) -> Result<(), Refusal> {
        let before = self.session.editor.last_step();
        let script = Script::start(self, inputs, label)?;
        self.working = Some(Working {
            script,
            owner,
            before,
            since: Instant::now(),
        });
        Ok(())
    }

    /// Goes on with it. When it is over, gives the last step before it and how it went.
    pub(crate) fn go_on_with_script(
        &mut self,
        until: Instant,
    ) -> Option<(u64, Result<Loose, Refusal>)> {
        // Commands are refused while there is one, but not its own.
        let mut working = self.working.take()?;
        self.ctx.request_repaint();
        match working.script.go_on(self, until) {
            Some(done) => Some((working.before, done)),
            None => {
                self.working = Some(working);
                None
            }
        }
    }

    /// The same for a script of the person.
    pub(crate) fn go_on_with_own_script(&mut self) {
        let Some(Working {
            owner: Owner::Person(path),
            ..
        }) = &self.working
        else {
            return;
        };
        let path = path.clone();
        if let Some((_, done)) = self.go_on_with_script(Instant::now() + SLICE) {
            self.tool_is_over(&path, done);
        }
    }

    /// Whether a command has to wait for the script.
    pub(crate) fn waits_for_script(&self, command: &CommandDesc) -> Result<(), Refusal> {
        let changes = matches!(command.effect, Effect::Changes | Effect::Files);
        match self.working.is_some() && (changes || command.name == "play.run") {
            true => Err(Refusal::NotNow(
                "a script works on the level now; it can be stopped above the view".to_owned(),
            )),
            false => Ok(()),
        }
    }

    /// Says that a script works, with a button to stop it.
    pub(crate) fn script_bar(&mut self, ui: &mut Ui) {
        let Some(working) = self.working.as_ref() else {
            return;
        };
        let time = working.since.elapsed();
        if time < SHOWS {
            return;
        }
        let who = match &working.owner {
            Owner::Person(path) => format!("{path} works on the level"),
            Owner::Guest(who) if who == "agent" => "An agent works on the level".to_owned(),
            Owner::Guest(_) => "A script from outside works on the level".to_owned(),
        };
        let text = format!(
            "{who}: {} commands in {} s. Until it is done, you can only look.",
            working.script.commands(),
            time.as_secs()
        );
        let p = Palette::of(ui);
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(8, 4));
        let mut stops = false;
        Panel::top("level script").frame(bar).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(text).color(p.warning));
                stops = ui.add(Button::new("Stop Script")).clicked();
            });
        });
        if stops {
            self.stop_script();
        }
    }
}
