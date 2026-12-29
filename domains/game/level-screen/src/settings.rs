//! The settings of a game that lie beside its levels, as files that are open in an editor: which
//! controls drive which action, and how a server treats its players.
//!
//! A game does without either of them, so one that is not there yet is empty, and saving makes it.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::path::Path;

use foundation::flat_toml::{self, FlatTomlOptions, FlatTomlSection, FlatTomlValue};
use foundation::json::JsonValue;
use game_editor::session::Session;
use game_runtime::world::{INPUT_FILE, InputMap, NETWORK_FILE, NetSettings};
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::{PropertyGrid, Rows};
use studio_ui::document::{Contents, Document, Format};
use studio_ui::{CommandSet, Frame, Margin, Palette, RichText, ScrollArea, Ui};

/// A kind of settings that has rows of properties.
pub trait Form: Format<Error = String> + Sized {
    /// Over the rows.
    const TITLE: &'static str;

    fn rows(rows: &mut Rows<'_, '_>, document: &mut Document<Self>);
}

/// The settings files of a game beside `session`'s level: controls, then network.
pub fn paths(session: &Session) -> [String; 2] {
    let folder = session.path().parent();
    let folder = folder.and_then(|folder| folder.strip_prefix(session.root()).ok());
    let folder = folder.map(|folder| folder.to_string_lossy().replace('\\', "/"));
    let folder = folder.filter(|folder| !folder.is_empty());
    [INPUT_FILE, NETWORK_FILE].map(|name| match &folder {
        Some(folder) => format!("{folder}/{name}"),
        None => name.to_owned(),
    })
}

/// Settings that are open.
pub struct SettingsScreen<F: Form> {
    document: Document<F>,
    commands: CommandSet,
}

impl<F: Form> SettingsScreen<F> {
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        Ok(Self {
            document: Document::open(root, path)?,
            commands: CommandSet::new([]),
        })
    }

    pub fn is_dirty(&self) -> bool {
        self.document.is_dirty()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.document.undo_label()
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.document.redo_label()
    }

    pub fn save(&mut self) -> Result<(), String> {
        self.document.save()
    }

    pub fn refresh(&mut self) {
        self.document.look_again();
    }

    pub fn contents(&mut self) -> &mut dyn Contents
    where
        F: 'static,
    {
        &mut self.document
    }

    pub fn commands(&self) -> &CommandSet {
        &self.commands
    }

    pub fn takes(&self, command: &str) -> bool {
        matches!(command, "undo" | "redo" | "save")
    }

    pub fn command(&mut self, id: &str) {
        match id {
            "undo" => self.document.undo(),
            "redo" => self.document.redo(),
            _ => {}
        }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        self.document.watch(&ui.ctx().clone());
        self.document.banner(ui);
        if let Some(problem) = &self.document.problem {
            let p = Palette::of(ui);
            let bar = Frame::new()
                .fill(p.bar)
                .inner_margin(Margin::symmetric(8, 4));
            bar.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(problem).color(p.error));
            });
        }
        ScrollArea::vertical().show(ui, |ui| {
            PropertyGrid::new(F::TITLE).show(ui, |rows| F::rows(rows, &mut self.document));
        });
    }
}

/// A file that need not be there.
fn load(file: &Path) -> Result<String, String> {
    match std::fs::read_to_string(file) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        read => read.map_err(|e| format!("{}: {e}", file.display())),
    }
}

/// A name as such files have it. Anything else could end the line and begin another setting.
fn named(name: &str) -> Result<&str, String> {
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    match !name.is_empty() && name.chars().all(plain) {
        true => Ok(name),
        false => Err(format!(
            "`{name}`: names have small letters, digits and `_`"
        )),
    }
}

fn section(text: &str, name: Option<&str>) -> Result<FlatTomlSection, String> {
    let file = flat_toml::parse(text, &FlatTomlOptions::default()).map_err(|e| e.to_string())?;
    let Some(name) = name else {
        return Ok(file.root);
    };
    let mut sections = file.sections;
    let section = sections.remove(name);
    section.ok_or_else(|| format!("the section `[{name}]` is missing"))
}

// --- Controls --------------------------------------------------------------

/// The actions that a game names, with their controls. Others keep theirs.
pub struct InputFormat;

type Actions = BTreeMap<String, Vec<String>>;

const SECTION: &str = "actions";

fn actions_of(text: &str) -> Result<Actions, String> {
    let entries = section(text, Some(SECTION))?.entries.into_iter();
    let actions = entries.map(|(action, entry)| {
        let controls = entry.value.as_array().unwrap_or_default().iter();
        let controls = controls.filter_map(FlatTomlValue::as_str);
        (action, controls.map(str::to_owned).collect())
    });
    Ok(actions.collect())
}

/// What a person types for a list.
fn controls_in(text: &str) -> Vec<String> {
    let controls = text.split([',', ' ']).filter(|control| !control.is_empty());
    controls.map(str::to_owned).collect()
}

impl Format for InputFormat {
    type Content = Actions;
    type Error = String;

    fn read(text: &str) -> Result<Actions, String> {
        if text.trim().is_empty() {
            return Ok(Actions::new());
        }
        // The game reads it in the same way, with all checks.
        InputMap::default().apply(text)?;
        actions_of(text)
    }

    fn write(actions: &Actions) -> Result<String, String> {
        let mut out = "# Which controls drive which action. A minus sign turns a control around.\n\
                       # Actions that are not here have their usual controls.\n[actions]\n"
            .to_owned();
        for (action, controls) in actions {
            let mut quoted = Vec::new();
            for control in controls {
                // No control has a name with other signs.
                let plain =
                    |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-' | ' ');
                if !control.chars().all(plain) {
                    return Err(format!("`{action}`: there is no control `{control}`"));
                }
                quoted.push(format!("\"{control}\""));
            }
            let _ = writeln!(out, "{} = [{}]", named(action)?, quoted.join(", "));
        }
        Ok(out)
    }

    fn check(actions: &Actions) -> Result<(), String> {
        InputMap::default().apply(&Self::write(actions)?)
    }

    fn words(error: &String) -> String {
        error.clone()
    }

    fn describe() -> String {
        format!(
            "-- Which controls drive which action of the game, by the names of the actions, such as\n\
             -- {{ actions = {{ jump = {{ \"space\", \"pad:south\" }} }} }}. New names are new actions.\n\
             -- A minus sign turns a control around, and all controls of an action add up. An action\n\
             -- without controls does nothing. The file counts for games that begin after it is saved.\n\
             -- `mouse:x`, `mouse:y` and `mouse:wheel` are movements. Keys are letters, digits, `f1` to\n\
             -- `f12` and names such as `space`, `shift`, `ctrl`, `enter`, `escape`, `tab`, `left` and\n\
             -- `page_up`. Gamepads have `pad:south`, `pad:left_x`, `pad:right_trigger` and so on.\n\
             export type Input = {{ actions: {{ [string]: {{ string }} }} }}\n\n\
             -- What is not in the file has these controls:\n{}",
            InputMap::default().to_text()
        )
    }

    fn values(text: &str) -> Result<JsonValue, String> {
        let actions = actions_of(text)?.into_iter().map(|(action, controls)| {
            let controls = controls.into_iter().map(JsonValue::String);
            (action, JsonValue::Array(controls.collect()))
        });
        let actions = JsonValue::Object(actions.collect());
        Ok(JsonValue::Object([(SECTION.to_owned(), actions)].into()))
    }

    fn text_of(values: &JsonValue) -> Result<String, String> {
        let values = values.as_table().ok_or("needs { }")?;
        if let Some(name) = values.keys().find(|name| *name != SECTION) {
            return Err(format!("there is no field `{name}`, only `{SECTION}`"));
        }
        let mut actions = Actions::new();
        let given = match values.get(SECTION) {
            Some(given) => given.as_table().ok_or("`actions` needs { }")?.iter(),
            None => Default::default(),
        };
        for (action, controls) in given {
            let wrong =
                || format!("`{action}` needs a list such as {{ \"space\", \"pad:south\" }}");
            let controls = controls.as_list().ok_or_else(wrong)?.iter();
            let controls = controls.map(|control| control.as_str().map(str::to_owned));
            let controls: Option<Vec<String>> = controls.collect();
            actions.insert(action.clone(), controls.ok_or_else(wrong)?);
        }
        Self::write(&actions)
    }

    fn load(file: &Path) -> Result<String, String> {
        load(file)
    }
}

impl Form for InputFormat {
    const TITLE: &'static str = "Controls";

    fn rows(rows: &mut Rows<'_, '_>, document: &mut Document<Self>) {
        let own = document.now().clone();
        rows.section("Set by This Game", |rows| {
            for (action, controls) in &own {
                let mut typed = controls.join(", ");
                let (edit, gone) = rows.removable_text(action, &mut typed);
                document.apply(action, edit, |actions| {
                    actions.insert(action.clone(), controls_in(&typed));
                    Ok(())
                });
                if gone {
                    document.edit("Usual Controls", |actions| {
                        actions.remove(action);
                        Ok(())
                    });
                }
            }
            document.whole_text(rows, "New Action", "", |actions, name| {
                let name = name.trim();
                if !name.is_empty() {
                    actions.entry(named(name)?.to_owned()).or_default();
                }
                Ok(())
            });
        });
        let usual = actions_of(&InputMap::default().to_text()).unwrap_or_default();
        rows.section("As Usual", |rows| {
            for (action, controls) in usual
                .iter()
                .filter(|(action, _)| !own.contains_key(*action))
            {
                let set = |actions: &mut Actions, typed: String| {
                    actions.insert(action.clone(), controls_in(&typed));
                    Ok(())
                };
                document.whole_text(rows, action, &controls.join(", "), set);
            }
        });
    }
}

// --- Network ---------------------------------------------------------------

/// How a server treats its players.
pub struct NetworkFormat;

impl Format for NetworkFormat {
    type Content = NetSettings;
    type Error = String;

    fn read(text: &str) -> Result<NetSettings, String> {
        NetSettings::parse(text)
    }

    fn write(settings: &NetSettings) -> Result<String, String> {
        let head = "# How a server treats its players. What is not here is as usual.\n";
        Ok(format!("{head}{}", settings.to_text()))
    }

    fn check(settings: &NetSettings) -> Result<(), String> {
        NetSettings::parse(&settings.to_text()).map(|_| ())
    }

    fn words(error: &String) -> String {
        error.clone()
    }

    fn describe() -> String {
        format!(
            "-- How a server treats its players. All fields may be left out, and are as usual then.\n\
             -- The file counts for games that begin after it is saved.\n\
             export type Network = {{\n\
             \x20   -- 1 to 256, with the one at the server.\n\
             \x20   max_players: number?,\n\
             \x20   -- 5, 6, 10, 12, 15, 20, 30 or 60.\n\
             \x20   snapshots_per_second: number?,\n\
             \x20   -- For one player, 4 to 1024. What does not fit waits for the next snapshot.\n\
             \x20   kilobytes_per_second: number?,\n\
             \x20   -- Metres beyond which entities are not sent. Without it all of them are.\n\
             \x20   distance: number?,\n\
             \x20   -- How far back shots of players may look, up to 1000.\n\
             \x20   rewind_ms: number?,\n\
             \x20   -- How long the entities of a player wait whose connection broke, up to 3600.\n\
             \x20   rejoin_seconds: number?,\n\
             }}\n\n-- As usual:\n{}",
            NetSettings::default().to_text()
        )
    }

    fn values(text: &str) -> Result<JsonValue, String> {
        let entries = section(text, None)?.entries.into_iter();
        let values = entries.map(|(name, entry)| {
            let value = match entry.value {
                FlatTomlValue::Int(number) => JsonValue::Int(number),
                FlatTomlValue::Float(number) => JsonValue::Float(number),
                other => return Err(format!("`{name}` is no number: {other:?}")),
            };
            Ok((name, value))
        });
        values.collect::<Result<_, _>>().map(JsonValue::Object)
    }

    fn text_of(values: &JsonValue) -> Result<String, String> {
        let mut out = String::new();
        for (name, value) in values.as_table().ok_or("needs { }")? {
            let name = named(name)?;
            let _ = match value {
                JsonValue::Int(number) => writeln!(out, "{name} = {number}"),
                JsonValue::Float(number) => writeln!(out, "{name} = {number:?}"),
                _ => return Err(format!("`{name}` must be a number")),
            };
        }
        Ok(out)
    }

    fn load(file: &Path) -> Result<String, String> {
        load(file)
    }
}

/// How often a server can tell what has changed, which has to divide 60.
const TIMES: [u32; 8] = [5, 6, 10, 12, 15, 20, 30, 60];

impl Form for NetworkFormat {
    const TITLE: &'static str = "Network";

    fn rows(rows: &mut Rows<'_, '_>, document: &mut Document<Self>) {
        use std::time::Duration;
        let (now, usual) = (*document.now(), NetSettings::default());
        let whole = |least: f64, most: f64| NumberSpec::whole().range(least, most);
        document.number(
            rows,
            "Most Players",
            whole(1.0, 256.0),
            Some(usual.max_players as f64),
            now.max_players as f64,
            |settings, to| settings.max_players = to as usize,
        );
        let names = TIMES.map(|times| times.to_string());
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let at = (TIMES.iter()).position(|times| *times == now.snapshots_per_second);
        document.choice(rows, "Snapshots per Second", &names, at, |settings, at| {
            settings.snapshots_per_second = TIMES[at];
            Ok(())
        });
        document.number(
            rows,
            "KB per Second",
            whole(4.0, 1024.0),
            Some(f64::from(usual.bytes_per_second) / 1024.0),
            f64::from(now.bytes_per_second) / 1024.0,
            |settings, to| settings.bytes_per_second = (to * 1024.0) as u32,
        );
        let far = now.distance.is_finite();
        document.toggle(rows, "Only What Is Near", far, |settings, near| {
            settings.distance = if near { 200.0 } else { f32::INFINITY };
        });
        if far {
            document.number(
                rows,
                "Distance",
                NumberSpec::default().range(1.0, 1e6).decimals(0, 1),
                None,
                now.distance.into(),
                |settings, to| settings.distance = to as f32,
            );
        }
        document.number(
            rows,
            "Rewind (ms)",
            whole(0.0, 1000.0),
            Some(usual.rewind.as_millis() as f64),
            now.rewind.as_millis() as f64,
            |settings, to| settings.rewind = Duration::from_millis(to as u64),
        );
        document.number(
            rows,
            "Rejoin (s)",
            whole(0.0, 3600.0),
            Some(usual.rejoin.as_secs() as f64),
            now.rejoin.as_secs() as f64,
            |settings, to| settings.rejoin = Duration::from_secs(to as u64),
        );
    }
}
