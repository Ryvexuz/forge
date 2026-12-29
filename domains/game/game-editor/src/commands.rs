//! Everything that can be done to a level, once for buttons, menus, keys, scripts and agents.
//!
//! A command is one step to undo, or no change at all if it fails. Objects are called by their
//! ids, and files by their paths in the project. No command reaches outside the project folder.
//!
//! [`level_commands`] is the table. Screens add their own commands to it, such as those for tools
//! and panels, and call everything through [`call`].

use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use foundation::json::JsonValue;
use foundation::native::resolve_under_root;
use foundation::quat::{DQuat, Quat};
use foundation::vec::Vec3;
use live_link::level_document::{AssetKind, LevelDocument};
use reflect::command::{Call, Command, CommandDesc, Commands, Effect, Loose, Record, Refusal};
use reflect::desc::{FieldDesc, Kind, Reflect, SetError, TypeDesc};
use reflect::macros::Field;
use reflect::value::Value;

pub use levels::prefab_name;
pub use scripts::{Script, definitions};

use crate::level_edit::{EditError, LevelEditor, Shapes};
use crate::session::{Session, kind_of};

pub mod changes;
pub mod contents;
pub mod fields;
mod ground;
mod levels;
pub mod making;
mod objects;
pub mod parts;
mod paths;
pub mod recording;
mod scripts;
pub mod world;

/// Whoever has a level open.
pub trait Desk: 'static {
    fn session(&self) -> &Session;
    fn session_mut(&mut self) -> &mut Session;
    /// All commands that this one can do, with [`level_commands`] among them.
    fn table() -> &'static Commands<Self>
    where
        Self: Sized;
    /// What somebody has written in a file of the project and not saved yet.
    fn text(&self, _path: &str) -> Option<String> {
        None
    }
    /// Where something new goes if nobody says so.
    fn here(&self) -> [f32; 3] {
        [0.0; 3]
    }
    /// The level was written to its file.
    fn saved(&mut self) {}
    /// The level was read from its file again.
    fn reloaded(&mut self) {}
    /// A command has put a new file into the project.
    fn made_file(&mut self, _path: &str) {}
    /// What a file with an editor of its own says now, saved or not.
    fn content(&mut self, path: &str) -> Result<JsonValue, String> {
        Err(format!("`{path}` cannot be opened here"))
    }
    /// Lets it say something else, if its editor finds nothing wrong with that.
    fn set_content(&mut self, path: &str, _label: &str, _to: &JsonValue) -> Result<(), String> {
        Err(format!("`{path}` cannot be opened here"))
    }
    /// What such a file can say.
    fn describe_content(&mut self, path: &str) -> Result<String, String> {
        Err(format!("`{path}` cannot be opened here"))
    }
    /// Whether a command may run now, for whoever calls it.
    fn may(&self, _command: &CommandDesc, _inputs: &Loose) -> Result<(), Refusal> {
        Ok(())
    }
    /// A command begins to change things. Another one can begin inside of it.
    fn begins(&mut self) {}
    /// It is over. If it failed, files are again as they were when the outermost one began.
    fn ends(&mut self, _failed: bool) {}
    /// Somebody wants what is done from now on as a script, or has enough of that. Then these are
    /// the calls for what has changed in files.
    fn note_files(&mut self, _on: bool) {}
    fn noted_files(&mut self) -> Vec<Call> {
        Vec::new()
    }
}

impl Desk for Session {
    fn table() -> &'static Commands<Self> {
        static TABLE: LazyLock<Commands<Session>> = LazyLock::new(level_commands);
        &TABLE
    }

    fn session(&self) -> &Session {
        self
    }

    fn session_mut(&mut self) -> &mut Session {
        self
    }
}

/// The commands that need nothing but an open level.
pub fn level_commands<D: Desk + 'static>() -> Commands<D> {
    let mut all = Commands::default();
    objects::add(&mut all);
    paths::add(&mut all);
    ground::add(&mut all);
    levels::add(&mut all);
    scripts::add(&mut all);
    recording::add(&mut all);
    contents::add(&mut all);
    all
}

/// How a call becomes a step to undo.
#[derive(Clone, Copy, Debug, Default)]
pub struct Step<'a> {
    /// What the step is called. Without it, the title of the command.
    pub label: Option<&'a str>,
    /// Steps with the same token are one, as for a slider that is still being dragged.
    pub token: Option<u64>,
}

impl<'a> Step<'a> {
    pub const fn once(label: &'a str) -> Self {
        let label = Some(label);
        Self { label, token: None }
    }

    /// One that goes on for as long as the token is the same.
    pub const fn live(label: &'a str, token: u64) -> Self {
        Self {
            label: Some(label),
            token: Some(token),
        }
    }
}

/// Runs a command. All that it changes is one step to undo, and if it fails, nothing has changed.
pub fn call<D: Desk>(
    all: &Commands<D>,
    desk: &mut D,
    name: &str,
    inputs: &Loose,
    step: Step<'_>,
) -> Result<Loose, Refusal> {
    let command = all.get(name)?;
    desk.may(command.desc(), inputs)?;
    let begun = recording::begin(desk, command.desc(), inputs);
    if command.desc().effect != Effect::Changes {
        return command.run(desk, inputs);
    }
    desk.session_mut().editor.begin_group();
    desk.begins();
    let done = command.run(desk, inputs);
    let editor = &mut desk.session_mut().editor;
    match &done {
        Ok(_) => {
            let label = step.label.unwrap_or(&command.desc().title);
            editor.finish_group(label, step.token);
        }
        Err(_) => editor.abort_group(),
    }
    desk.ends(done.is_err());
    recording::end(desk.session_mut(), begun, done.as_ref().ok(), step.token);
    done
}

// --- Inputs ------------------------------------------------------------------

/// The fields of a part of the level that a command takes next to its own.
pub trait Described {
    fn kind() -> Kind;
}

/// All parts of objects.
#[derive(Clone, Debug, PartialEq)]
pub struct ObjectParts;

impl Described for ObjectParts {
    fn kind() -> Kind {
        parts::kind()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorldParts;

impl Described for WorldParts {
    fn kind() -> Kind {
        world::kind()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayerParts;

impl Described for LayerParts {
    fn kind() -> Kind {
        world::layer_kind()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlantParts;

impl Described for PlantParts {
    fn kind() -> Kind {
        world::plant_kind()
    }
}

/// The fields of `H`, and after them those of `P`.
#[derive(Clone, Debug, PartialEq)]
pub struct With<H, P> {
    pub head: H,
    /// A change as [`fields::write`] takes it.
    pub change: Value,
    of: PhantomData<P>,
}

impl<H, P> With<H, P> {
    pub fn new(head: H, change: Value) -> Self {
        let of = PhantomData;
        Self { head, change, of }
    }
}

fn fields_of(kind: Kind) -> Vec<FieldDesc> {
    match kind {
        Kind::Struct(desc) => desc.fields().to_vec(),
        _ => Vec::new(),
    }
}

impl<H: Record, P: Described> Field for With<H, P> {
    fn kind() -> Kind {
        Kind::Struct(Box::new(Self::desc()))
    }

    fn to_value(&self) -> Value {
        let (Value::Struct(mut all), Value::Struct(rest)) = (self.head.to_value(), &self.change)
        else {
            return Value::Struct(Vec::new());
        };
        all.extend(rest.iter().cloned());
        Value::Struct(all)
    }

    fn from_value(value: Value) -> Option<Self> {
        let Value::Struct(mut all) = value else {
            return None;
        };
        let own = H::desc().fields().len();
        if all.len() < own {
            return None;
        }
        let rest = all.split_off(own);
        Some(Self::new(
            H::from_value(Value::Struct(all))?,
            Value::Struct(rest),
        ))
    }
}

impl<H: Record, P: Described> Reflect for With<H, P> {
    fn desc() -> TypeDesc {
        let head = H::desc();
        let mut fields = head.fields().to_vec();
        fields.extend(fields_of(P::kind()));
        let desc = TypeDesc::new(head.name(), head.version(), fields);
        desc.unwrap_or_else(|e| panic!("{}: {e}", head.name()))
    }

    fn dyn_desc(&self) -> TypeDesc {
        Self::desc()
    }

    fn get(&self, index: usize) -> Option<Value> {
        match self.to_value() {
            Value::Struct(values) => values.into_iter().nth(index),
            _ => None,
        }
    }

    fn set(&mut self, index: usize, _: Value) -> Result<(), SetError> {
        // It is only made and read as a whole.
        let count = Self::desc().fields().len();
        Err(SetError::NoField { index, count })
    }
}

// --- Files -------------------------------------------------------------------

/// The names of files in a level, only to read.
pub struct Paths<'a>(pub &'a LevelDocument);

impl fields::Files for Paths<'_> {
    fn path(&self, asset: &str) -> String {
        let known = self.0.assets.get(asset);
        known.map_or_else(|| asset.to_owned(), |asset| asset.path.clone())
    }

    fn asset(&mut self, _: Option<AssetKind>, path: &str) -> Result<String, String> {
        let mut all = self.0.assets.iter();
        let known = all.find(|(_, asset)| asset.path == path);
        known.map_or_else(
            || Err("it is not in the level".into()),
            |(name, _)| Ok(name.clone()),
        )
    }

    fn bounds(&self, _: &str) -> Option<[[f32; 3]; 2]> {
        None
    }
}

/// Files that come into the level when something uses them.
struct Table<'a>(&'a mut Session);

impl fields::Files for Table<'_> {
    fn path(&self, asset: &str) -> String {
        Paths(self.0.editor.level()).path(asset)
    }

    fn asset(&mut self, kind: Option<AssetKind>, path: &str) -> Result<String, String> {
        let found = kind_of(path);
        let fits = match kind {
            None => found.is_some(),
            Some(AssetKind::Sound) => {
                matches!(found, Some(AssetKind::Sound | AssetKind::SoundBank))
            }
            Some(kind) => found == Some(kind),
        };
        if !fits {
            if kind == Some(AssetKind::Sound)
                && self.0.level_events().iter().any(|event| event == path)
            {
                return Ok(path.to_owned());
            }
            let endings = kind.map(AssetKind::extensions).unwrap_or_default();
            return Err(match endings {
                [] => format!("`{path}` is no file that a level can use"),
                _ => format!("`{path}` does not end with .{}", endings.join(" or .")),
            });
        }
        let level = self.0.editor.level();
        let known = level.assets.iter().find(|(_, asset)| asset.path == path);
        if let Some((name, _)) = known {
            let name = name.clone();
            // It may have been made again just now.
            if found == Some(AssetKind::Model) && self.0.unseen() {
                self.0.read_all();
            }
            return Ok(name);
        }
        let name = self.0.use_file(path, "Use File", 0).map_err(shown)?;
        if found == Some(AssetKind::Model) {
            self.0.read_all();
        }
        Ok(name)
    }

    fn bounds(&self, model: &str) -> Option<[[f32; 3]; 2]> {
        let bounds = self.0.shapes().model_bounds(model)?;
        let sides = bounds.max - bounds.min;
        let short = |v: foundation::vec::DVec3| v.to_array().map(|v| v as f32);
        Some([short(bounds.center()), short(sides)])
    }
}

/// How long commands wait for files.
const PATIENCE: Duration = Duration::from_secs(30);

impl Session {
    /// Whether commands wait until the models that they need are read. A window must not stand
    /// still, so it says no, and reads them with [`Self::update`] in each frame.
    pub fn set_patient(&mut self, patient: bool) {
        if patient {
            // Whoever comes now finds the level as it is on the disk.
            self.finish_saving();
        }
        self.patient = patient;
    }

    /// Reads what the level needs, if there is time for that. `false` if not all of it is there.
    pub fn read_all(&mut self) -> bool {
        let start = Instant::now();
        loop {
            if self.patient {
                self.read_on();
            }
            let changed = self.patient && self.unseen();
            if self.loading() == 0 && !self.laying() && !changed {
                return true;
            }
            if !self.patient || start.elapsed() > PATIENCE {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn table<D: Desk>(desk: &mut D) -> Table<'_> {
    Table(desk.session_mut())
}

/// A path of the project, wherever it leads. An error if it leads out of the project.
pub fn in_project(session: &Session, path: &str) -> Result<PathBuf, String> {
    resolve_under_root(session.root(), "a command", path).map_err(|e| e.to_string())
}

fn shown(error: EditError) -> String {
    error.to_string()
}

// --- Objects -----------------------------------------------------------------

/// The objects that a command is for: those that are named, or else those that are chosen.
fn meant(editor: &LevelEditor, ids: Option<Vec<u64>>) -> Result<Vec<u64>, String> {
    let named = ids.is_some();
    let mut ids = ids.unwrap_or_else(|| editor.selection().iter().copied().collect());
    ids.sort_unstable();
    ids.dedup();
    if let Some(id) = ids.iter().find(|&&id| !editor.exists(id)) {
        return Err(format!("there is no object {id}"));
    }
    if ids.is_empty() {
        return Err(match named {
            true => "`ids` names no object".to_owned(),
            false => "nothing is chosen, and `ids` does not say what is meant".to_owned(),
        });
    }
    Ok(ids)
}

fn meant_one(editor: &LevelEditor, id: Option<u64>) -> Result<u64, String> {
    let ids = meant(editor, id.map(|id| vec![id]))?;
    match ids[..] {
        [id] => Ok(id),
        _ => Err("several objects are chosen, and `id` does not say which is meant".to_owned()),
    }
}

/// Does something to what is chosen, with other objects. Those that were chosen are chosen again
/// after that, if the objects were named and not chosen.
fn with_chosen<R>(
    editor: &mut LevelEditor,
    ids: Option<Vec<u64>>,
    work: impl FnOnce(&mut LevelEditor) -> Result<R, EditError>,
) -> Result<R, String> {
    let named = ids.is_some();
    let ids = meant(editor, ids)?;
    let chosen = editor.selection().clone();
    editor.select(ids);
    let done = work(editor).map_err(shown);
    if named || done.is_err() {
        editor.select(chosen);
    }
    done
}

/// Turns in degrees around x, then y, then z.
pub fn turned(degrees: [f64; 3]) -> Quat {
    // Angles that are short enough are the ones that people write, and mean what they mean in the
    // file of a level.
    if degrees.iter().all(|&angle| tidy(angle as f32) == angle) {
        let [x, y, z] = degrees.map(|angle| (angle as f32).to_radians());
        return Quat::from_euler_xyz(x, y, z);
    }
    let [x, y, z] = degrees.map(f64::to_radians);
    let turn = DQuat::from_euler_xyz(x, y, z);
    Quat::new(turn.w as f32, turn.x as f32, turn.y as f32, turn.z as f32)
}

/// Around x, then y, then z: the shortest angles that are the same turn again.
pub fn degrees(turn: Quat) -> [f64; 3] {
    let wide = DQuat::new(turn.w.into(), turn.x.into(), turn.y.into(), turn.z.into());
    // People mean the way with less turning.
    let (x, y, z) = wide.to_least_euler_xyz();
    let least = [x, y, z].map(f64::to_degrees);
    let same = |angles: &[f64; 3]| {
        let again = turned(*angles);
        again == turn || -again == turn
    };
    let mut shorter = (1..13).map(|places| {
        let whole = 10_f64.powi(places);
        // Adding zero makes 0 of -0.
        least.map(|angle| (angle * whole).round() / whole + 0.0)
    });
    // Very close to a quarter turn around y, x and z are about the same axis. People turn around only one of them.
    if (least[1].abs() - 90.0).abs() < 0.1 {
        let mut x = 2.0 * wide.x.atan2(wide.w).to_degrees();
        x -= (x / 360.0).round() * 360.0;
        let plain = [
            (x * 1e3).round() / 1e3 + 0.0,
            90.0_f64.copysign(least[1]),
            0.0,
        ];
        if same(&plain) {
            return plain;
        }
    }
    // A quaternion that is a little longer or shorter than 1 is no turn exactly.
    let nearly = least.map(|angle| (angle * 1e5).round() / 1e5 + 0.0);
    shorter.find(same).unwrap_or(nearly)
}

/// The shortest number that is the same `f32`.
fn tidy(value: f32) -> f64 {
    value.to_string().parse().unwrap_or_else(|_| value.into())
}

fn vector(values: [f64; 3]) -> Vec3 {
    Vec3::from_array(values.map(|value| value as f32))
}

pub fn numbers(values: Vec3) -> [f64; 3] {
    values.to_array().map(tidy)
}

/// A command for every desk, in few words.
fn command<D, I: Record, A: Record>(
    (name, title, help): (&str, &str, &str),
    effect: Effect,
    run: impl Fn(&mut D, I) -> Result<A, String> + Send + Sync + 'static,
) -> Command<D> {
    Command::new(name, title, help, effect, run)
}
