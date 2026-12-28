//! Agents and scripts that work on the level of an open window, from outside of it.
//!
//! What they do goes through the same table as what the person does, so there is one level, and
//! each command of theirs is a step that the person can undo. What is chosen, where the camera
//! stands and which panels are open stays with the person.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use foundation::base64_codec::{self, Alphabet, Padding};
use foundation::json::{JsonValue, parse_json, to_json_compact};
use game_editor::commands::{Desk as _, Step};
use live_link::land::Land;
use live_link::level_document::LevelDocument;
use reflect::command::{CommandDesc, Effect, Loose, Refusal};

use crate::LevelScreen;
use crate::beside::Beside;
use crate::working::Owner;

/// Unsaved changes of large ground, as they were told last.
pub(crate) type Told = Option<(Land, String)>;

/// One of them.
#[derive(Debug, Default)]
pub struct Guest {
    /// What it has chosen for itself.
    pub chosen: Vec<u64>,
    /// Steps that are its own, so that it can take them back.
    steps: BTreeSet<u64>,
    undone: Vec<u64>,
    /// The same for files with a panel of their own.
    file_steps: BTreeSet<u64>,
    undone_in_files: BTreeSet<u64>,
    readings: u64,
    changed: bool,
}

/// What a guest may do although it changes what is shown: it is as before when the guest is done.
const LENT: [&str; 4] = ["view.look", "view.frame", "view.stand", "file.look_for_new"];
/// Only the person decides about these.
const OWN: [&str; 4] = [
    "level.save_as",
    "level.reload",
    "file.undo",
    "script.record",
];

impl Guest {
    /// Whether it has done something that the person may want to know of.
    pub fn has_changed(&self) -> bool {
        self.changed
    }
}

const NOT_YOURS: &str = "that step was made by the person at the window, who alone can take it back \
                         or do it again";

/// Whether a call of `panel.run` goes back or forth, if it does.
fn way(inputs: &Loose) -> Option<bool> {
    match inputs.get("command").and_then(Loose::text)? {
        "undo" => Some(true),
        "redo" => Some(false),
        _ => None,
    }
}

fn not_now(why: impl Into<String>) -> Refusal {
    Refusal::NotNow(why.into())
}

impl LevelScreen {
    /// Whether the person or a script is in the middle of something, such as a drag.
    pub fn is_busy(&self) -> bool {
        let editor = &self.session.editor;
        editor.dragging() || editor.stroking() || editor.grouping()
    }

    pub(crate) fn guest_may(&self, command: &CommandDesc) -> Result<(), Refusal> {
        if !self.guest {
            return Ok(());
        }
        let name = command.name.as_str();
        let own = match command.effect {
            Effect::Asks => true,
            Effect::Shows => !LENT.contains(&name) && !name.starts_with("object.choose"),
            _ => OWN.contains(&name),
        };
        match own {
            true => Err(not_now(format!(
                "the level is open in a window, and `{name}` is up to the person there"
            ))),
            false => Ok(()),
        }
    }

    /// Runs a command for a guest. `who` is in the name of the step.
    pub fn run_for_guest(
        &mut self,
        guest: &mut Guest,
        name: &str,
        inputs: &Loose,
        who: &str,
    ) -> Result<Loose, Refusal> {
        self.free_for_guest()?;
        let desc = Self::table().get(name)?.desc();
        let label = format!("{} ({who})", desc.title);
        self.lend(guest, |screen, guest| {
            let done = match desc.name.as_str() {
                "level.undo" | "level.redo" => screen.steps_of_guest(guest, desc, inputs),
                "panel.run" if way(inputs).is_some() => screen.file_step_of_guest(guest, inputs),
                _ => {
                    let before = screen.session.editor.last_step();
                    let done = screen.run_command(name, inputs, Step::once(&label));
                    if desc.effect == Effect::Changes {
                        screen.steps_since(before, guest);
                    }
                    done
                }
            };
            guest.changed |= done.is_ok() && matches!(desc.effect, Effect::Changes | Effect::Files);
            done
        })
    }

    /// Begins `script.run` for a guest. Go on with [`Self::go_on_for_guest`].
    pub fn start_for_guest(
        &mut self,
        guest: &mut Guest,
        inputs: &Loose,
        who: &str,
    ) -> Result<(), Refusal> {
        self.free_for_guest()?;
        let label = format!("Run Script ({who})");
        self.lend(guest, |screen, _| {
            screen.start_script(inputs, &label, Owner::Guest(who.to_owned()))
        })
    }

    /// Goes on with the script of a guest until that time. Gives what it answers when it is over.
    pub fn go_on_for_guest(
        &mut self,
        guest: &mut Guest,
        until: Instant,
    ) -> Option<Result<Loose, Refusal>> {
        self.lend(guest, |screen, guest| {
            let (before, done) = screen.go_on_with_script(until)?;
            screen.steps_since(before, guest);
            guest.changed |= done.is_ok();
            Some(done)
        })
    }

    fn free_for_guest(&self) -> Result<(), Refusal> {
        match self.is_busy() {
            false => Ok(()),
            true if self.working().is_some() => Err(not_now("a script works on the level now")),
            true => Err(not_now(
                "the person at the window is in the middle of a step",
            )),
        }
    }

    /// Notes the steps that something has made for a guest.
    fn steps_since(&mut self, before: u64, guest: &mut Guest) {
        let last = self.session.editor.last_step();
        if last != before {
            guest.steps.insert(last);
        }
        guest.file_steps.extend(self.beside.made_steps.drain(..));
    }

    /// Does something for a guest with what it has chosen. What the person has chosen, and where
    /// their camera is, stays as it is.
    fn lend<R>(&mut self, guest: &mut Guest, work: impl FnOnce(&mut Self, &mut Guest) -> R) -> R {
        if guest.readings != self.readings {
            guest.steps.clear();
            guest.undone.clear();
            guest.readings = self.readings;
        }
        let chosen = self.session.editor.selection().clone();
        let (camera, framed) = (self.viewport.camera, self.framed);
        (self.session.editor).select(guest.chosen.iter().copied());
        // Nobody can tell the guest to try again when a model is read.
        self.session.set_patient(true);
        self.guest = true;
        let done = work(self, guest);
        self.guest = false;
        self.session.set_patient(false);
        let editor = &mut self.session.editor;
        guest.chosen = editor.selection().iter().copied().collect();
        editor.select(chosen);
        (self.viewport.camera, self.framed) = (camera, framed);
        self.ctx.request_repaint();
        done
    }

    /// The same for a file with a panel of its own.
    fn file_step_of_guest(&mut self, guest: &mut Guest, inputs: &Loose) -> Result<Loose, Refusal> {
        let path = inputs.get("path").and_then(Loose::text).unwrap_or_default();
        let path = self.file_at(path).unwrap_or_default();
        let back = way(inputs) == Some(true);
        let contents = self.beside.get_mut(&path).map(|editor| editor.contents());
        let step = contents.and_then(|contents| match back {
            true => contents.last_step(),
            false => contents.undone_step(),
        });
        let own = match back {
            true => &guest.file_steps,
            false => &guest.undone_in_files,
        };
        // If there is nothing to undo, the command does nothing, as in the panel.
        if step.is_some_and(|step| !own.contains(&step)) {
            return Err(not_now(NOT_YOURS));
        }
        let done = self.run_command("panel.run", inputs, Step::default())?;
        if let Some(step) = step {
            match back {
                true => _ = guest.undone_in_files.insert(step),
                false => _ = guest.undone_in_files.remove(&step),
            }
        }
        Ok(done)
    }

    /// Goes back or forth, as far as the steps are those of the guest.
    fn steps_of_guest(
        &mut self,
        guest: &mut Guest,
        desc: &CommandDesc,
        inputs: &Loose,
    ) -> Result<Loose, Refusal> {
        let back = desc.name == "level.undo";
        let count = inputs.get("steps").and_then(Loose::number).unwrap_or(1.0);
        // With one step at a time, all that is wrong with the inputs is said by the command.
        let mut one = inputs.clone();
        if let Loose::Map(map) = &mut one
            && count > 1.0
            && count <= 1000.0
        {
            map.insert("steps".into(), 1.0.into());
        }
        let mut went = Vec::new();
        for _ in 0..(count.clamp(1.0, 1000.0) as u32) {
            let editor = &self.session.editor;
            let step = match back {
                true => Some(editor.last_step()).filter(|step| guest.steps.contains(step)),
                false => (guest.undone.last().copied())
                    .filter(|step| editor.undone_step() == Some(*step)),
            };
            let label = match back {
                true => editor.undo_label(),
                false => editor.redo_label(),
            };
            if step.is_none() && label.is_some() {
                if went.is_empty() {
                    return Err(not_now(NOT_YOURS));
                }
                break;
            }
            let done = match self.run_command(&desc.name, &one, Step::default()) {
                Ok(done) => done,
                Err(_) if !went.is_empty() => break,
                Err(problem) => return Err(problem),
            };
            went.extend(
                done.get("steps")
                    .and_then(Loose::list)
                    .unwrap_or_default()
                    .to_vec(),
            );
            match step {
                Some(step) if back => guest.undone.push(step),
                _ => _ = guest.undone.pop(),
            }
        }
        Ok([("steps", Loose::List(went))].into())
    }

    /// The level and all other files as they are here, saved or not, for [`Self::follow`].
    pub fn state(&mut self) -> Result<String, String> {
        let level = self.session.editor.level().to_text();
        let level = level.map_err(|e| e.to_string())?;
        let mut files = BTreeMap::new();
        for path in self.unsaved() {
            files.insert(path.clone(), self.content(&path)?);
        }
        let mut all = BTreeMap::from([
            ("level".to_owned(), JsonValue::String(level)),
            ("files".to_owned(), JsonValue::Object(files)),
        ]);
        if let Some(ground) = self.tell_ground()? {
            all.insert("ground".to_owned(), JsonValue::String(ground));
        }
        to_json_compact(&JsonValue::Object(all)).map_err(|e| e.to_string())
    }

    fn tell_ground(&mut self) -> Result<Option<String>, String> {
        let terrain = self.session.editor.level().terrain.as_ref();
        let Some(land) = terrain.and_then(|terrain| terrain.land.clone()) else {
            return Ok(None);
        };
        if let Some((known, told)) = &self.told_ground
            && *known == land
        {
            return Ok(Some(told.clone()));
        }
        let Some(told) = self.session.tell_ground().transpose()? else {
            return Ok(None);
        };
        let told = base64_codec::encode(&told, Alphabet::Standard, true);
        self.told_ground = Some((land, told.clone()));
        Ok(Some(told))
    }

    /// Shows what [`Self::state`] gave in another window. All that was not saved here is gone.
    pub fn follow(&mut self, state: &str) -> Result<(), String> {
        let state = parse_json(state).map_err(|e| e.to_string())?;
        let level = state.get("level").and_then(JsonValue::as_str);
        let level = LevelDocument::from_text(level.ok_or("there is no level")?);
        let level = level.map_err(|e| e.to_string())?;
        let chosen = self.session.editor.selection().clone();
        let ground = state.get("ground").and_then(JsonValue::as_str);
        let decode = |text| base64_codec::decode(text, Alphabet::Standard, Padding::Required);
        let ground = ground.map(decode).transpose().map_err(|e| e.to_string())?;
        let done = self.session.go_on_with(level, ground.as_deref());
        done.map_err(|e| e.to_string())?;
        self.session.editor.select(chosen);
        self.forget_files();
        let files = state.get("files").and_then(JsonValue::as_object);
        self.begins();
        let mut done = Ok(());
        for (path, values) in files.into_iter().flatten() {
            done = done.and_then(|()| self.set_content(path, "Follow", values));
        }
        self.ends(done.is_err());
        done
    }

    /// Goes back to what the files say.
    pub fn read_again(&mut self) -> Result<(), String> {
        self.forget_files();
        let done = self.run_command("level.reload", &Loose::None, Step::default());
        done.map(|_| ()).map_err(|e| e.to_string())
    }

    fn forget_files(&mut self) {
        self.beside = Beside::default();
        self.reloaded();
    }
}
