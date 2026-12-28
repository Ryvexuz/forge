//! Writes down what somebody does, as a script that does the same again.
//!
//! Commands are noted as they are called, with the objects that they were for. What the mouse does
//! in the view is noted as the command that it comes to, once it is over. A step that came about in
//! another way is described by what it has changed. Steps that were undone are left out.

use std::collections::{BTreeMap, BTreeSet};

use foundation::transform::Transform;
use live_link::level_document::{MAX_AUTHORED_ENTITY_ID, prefab_child_id};
use reflect::command::{Call, CommandDesc, Commands, Effect, Loose};
use reflect::desc::{Kind, TypeDesc};
use reflect::reflect;

use super::making::calls_between;
use super::{Desk, command, degrees, ground, in_project, numbers};
use crate::level_edit::{Deed, LevelEditor, NewPath};
use crate::session::Session;

/// One command that was called.
struct Noted {
    call: Call,
    /// The step that it is part of.
    step: u64,
    token: Option<u64>,
    /// What it answered, with the objects that it made.
    answer: Loose,
}

/// What was done since somebody asked to write it down.
pub struct Recorder {
    /// The last step before that.
    start: u64,
    noted: Vec<Noted>,
    /// What is chosen in the end counts as well.
    chosen: bool,
}

/// Commands that put something where somebody looks if they do not say where.
const WHERE: [&str; 3] = ["object.create", "prefab.place", "object.from_file"];
/// It cannot be called from a script, so what it does is written down instead.
const INSIDE: &str = "script.run";

fn number(value: u64) -> Loose {
    Loose::Number(value as f64)
}

fn all_of(ids: impl IntoIterator<Item = u64>) -> Loose {
    Loose::List(ids.into_iter().map(number).collect())
}

/// Points of a path as commands count them.
fn points_of(points: &BTreeSet<usize>) -> Loose {
    all_of(points.iter().map(|&point| point as u64 + 1))
}

/// `inputs` with what the command takes from the screen: what is chosen, and where somebody looks.
fn in_full<D: Desk>(desk: &D, desc: &CommandDesc, inputs: &Loose) -> Loose {
    let mut map = match inputs {
        Loose::Map(map) => map.clone(),
        _ => BTreeMap::new(),
    };
    let editor = &desk.session().editor;
    let lacks = |map: &BTreeMap<String, Loose>, name: &str| {
        let known = desc.inputs.fields().iter().any(|field| field.name == name);
        known && matches!(map.get(name), None | Some(Loose::None))
    };
    if lacks(&map, "ids") {
        map.insert("ids".into(), all_of(editor.selection().iter().copied()));
    }
    let mut chosen = editor.selection().iter();
    if !WHERE.contains(&desc.name.as_str())
        && lacks(&map, "id")
        && let (Some(&id), None) = (chosen.next(), chosen.next())
    {
        map.insert("id".into(), number(id));
    }
    if WHERE.contains(&desc.name.as_str()) && lacks(&map, "at") && !map.contains_key("parent") {
        let at = desk.here().map(super::tidy);
        map.insert("at".into(), at.into());
    }
    match map.is_empty() {
        true => Loose::None,
        false => Loose::Map(map),
    }
}

/// Whether two values name the same things, so that the later one makes the earlier one useless.
fn same_shape(a: &Loose, b: &Loose) -> bool {
    match (a, b) {
        (Loose::Map(a), Loose::Map(b)) => {
            let keys = a.keys().eq(b.keys());
            // The objects have to be the same ones, and not only as many.
            let same = |key: &String| !matches!(key.as_str(), "id" | "ids") || a[key] == b[key];
            keys && a
                .iter()
                .all(|(key, value)| same(key) && same_shape(value, &b[key]))
        }
        (Loose::Map(_), _) | (_, Loose::Map(_)) => false,
        _ => true,
    }
}

impl Recorder {
    fn note(&mut self, editor: &LevelEditor, call: Call, answer: Loose, token: Option<u64>) {
        let step = editor.coming_step();
        if token.is_some() {
            // One step goes on for as long as the token is the same.
            let goes_on = |noted: &&mut Noted| noted.token == token && !editor.has_step(noted.step);
            for noted in self.noted.iter_mut().rev().take_while(goes_on) {
                noted.step = step;
            }
            let adds_up = matches!(&call.inputs, Loose::Map(map) if map.contains_key("by"));
            let again = |old: &Noted| {
                let same = old.token == token && old.step == step && old.call.name == call.name;
                same && same_shape(&old.call.inputs, &call.inputs)
            };
            if !adds_up {
                self.noted.retain(|old| !again(old));
            }
        }
        self.noted.push(Noted {
            call,
            step,
            token,
            answer,
        });
    }
}

impl Session {
    pub fn records(&self) -> bool {
        self.recorder.is_some()
    }

    pub(super) fn record(&mut self, on: bool) {
        self.recorder = on.then(|| Recorder {
            start: self.editor.last_step(),
            noted: Vec::new(),
            chosen: false,
        });
    }

    /// Writes down what somebody did in a view, which is in the level already.
    pub fn note_deeds(&mut self, deeds: Vec<Deed>) {
        if self.recorder.is_none() {
            return;
        }
        for deed in deeds {
            let call = self.call_of(&deed);
            let Some(recorder) = &mut self.recorder else {
                return;
            };
            match call {
                Some(_) if deed == Deed::Chose => recorder.chosen = true,
                Some(call) => {
                    let answer = match &deed {
                        Deed::DrewPath { id, .. } => [("id", number(*id))].into(),
                        _ => Loose::None,
                    };
                    recorder.note(&self.editor, call, answer, None);
                }
                None => {}
            }
        }
    }

    /// The command that something in the view comes to.
    pub fn call_of(&self, deed: &Deed) -> Option<Call> {
        let editor = &self.editor;
        let this = |id: &u64| ("id", number(*id));
        Some(match deed {
            Deed::Chose => {
                let ids = all_of(editor.selection().iter().copied());
                Call::new("object.choose", [("ids", ids)])
            }
            Deed::Placed(before) => placed(editor, before)?,
            Deed::Stroked(stroke) => ground::stroke_call(editor.level().terrain.as_ref()?, stroke),
            Deed::LedLinkTo { id } => {
                let to = editor.nav_link(*id)?.end.map(super::tidy);
                let link = [("to", to.into())].into();
                Call::new(
                    "object.change",
                    [("ids", all_of([*id])), ("nav_link", link)],
                )
            }
            Deed::InsertedPoint { id, along } => {
                Call::new("path.insert", [this(id), ("along", (*along).into())])
            }
            Deed::RemovedPoints { id, points } => {
                let points = points_of(points);
                Call::new("path.remove_points", [this(id), ("points", points)])
            }
            Deed::MovedPoints { id, points, by } => {
                let points = points_of(points);
                let by = by.to_array().into();
                Call::new(
                    "path.move_points",
                    [this(id), ("points", points), ("by", by)],
                )
            }
            Deed::MovedBend {
                id,
                point,
                after,
                to,
                both,
            } => Call::new(
                "path.set_handle",
                [
                    this(id),
                    ("point", number(*point as u64 + 1)),
                    ("after", (*after).into()),
                    ("to", to.to_array().into()),
                    ("both", (*both).into()),
                ],
            ),
            Deed::DrewPath { kind, through, .. } => {
                let kind = match kind {
                    NewPath::Plain => "plain",
                    NewPath::Road => "road",
                    NewPath::River => "river",
                };
                let through = through.iter().map(|at| at.to_array().into()).collect();
                let through = Loose::List(through);
                Call::new("path.create", [("kind", kind.into()), ("through", through)])
            }
            Deed::Lengthened { id, to } => {
                Call::new("path.lengthen", [this(id), ("to", to.to_array().into())])
            }
            Deed::Closed { id } => Call::new("path.close", [this(id)]),
        })
    }
}

/// `object.place` for what was dragged, or `object.place_each` if each went to another place.
fn placed(editor: &LevelEditor, before: &[(u64, Transform)]) -> Option<Call> {
    let mut places = Vec::with_capacity(before.len());
    for (id, was) in before {
        let is = editor.local(*id)?;
        let mut place = BTreeMap::new();
        if is.translation != was.translation {
            place.insert("at".to_owned(), numbers(is.translation).into());
        }
        if is.rotation != was.rotation {
            place.insert("turn".to_owned(), degrees(is.rotation).into());
        }
        if is.scale != was.scale {
            place.insert("scale".to_owned(), numbers(is.scale).into());
        }
        if !place.is_empty() {
            places.push((*id, place));
        }
    }
    let (_, first) = places.first()?;
    if places.iter().all(|(_, place)| place == first) {
        let mut all = first.clone();
        all.insert("ids".into(), all_of(places.iter().map(|(id, _)| *id)));
        return Some(Call::new("object.place", Loose::Map(all)));
    }
    let places = places.into_iter().map(|(id, mut place)| {
        place.insert("id".into(), number(id));
        Loose::Map(place)
    });
    let places = Loose::List(places.collect());
    Some(Call::new("object.place_each", [("places", places)]))
}

// --- Noting commands ---------------------------------------------------------

/// A command that is about to run, if it has to be written down.
pub(super) struct Begun(Call);

/// Call this before a command runs.
pub(super) fn begin<D: Desk>(desk: &mut D, desc: &CommandDesc, inputs: &Loose) -> Option<Begun> {
    let session = desk.session();
    let chooses = desc.name.starts_with("object.choose");
    let for_all = super::changes::table().get(&desc.name).is_ok();
    // Commands inside of another one, or of a script, belong to that one.
    if !session.records() || session.noting || !for_all || desc.name == INSIDE {
        return None;
    }
    if chooses {
        desk.session_mut().recorder.as_mut()?.chosen = true;
        return None;
    }
    // What happens in a file is described by what is different in it in the end.
    let in_file = desc.name.starts_with("content.");
    if desc.effect != Effect::Changes || in_file {
        return None;
    }
    let inputs = in_full(desk, desc, inputs);
    desk.session_mut().noting = true;
    let name = desc.name.clone();
    Some(Begun(Call { name, inputs }))
}

/// Call this when it has run, with what it answered if it worked.
pub(super) fn end(
    session: &mut Session,
    begun: Option<Begun>,
    answer: Option<&Loose>,
    token: Option<u64>,
) {
    let Some(Begun(call)) = begun else {
        return;
    };
    session.noting = false;
    if let (Some(recorder), Some(answer)) = (&mut session.recorder, answer) {
        recorder.note(&session.editor, call, answer.clone(), token);
    }
}

// --- The script --------------------------------------------------------------

/// Goes through all objects that a value names.
fn each_object(
    kind: &Kind,
    unit: Option<&str>,
    value: &mut Loose,
    look: &mut dyn FnMut(&mut Loose),
) {
    match (kind, value) {
        (Kind::Option(kind), value) => each_object(kind, unit, value, look),
        (Kind::List(kind) | Kind::Array(kind, _), Loose::List(items)) => {
            for item in items {
                each_object(kind, unit, item, look);
            }
        }
        (Kind::Struct(desc), Loose::Map(map)) => {
            for field in desc.fields() {
                if let Some(value) = map.get_mut(&field.name) {
                    each_object(&field.kind, field.unit.as_deref(), value, look);
                }
            }
        }
        (_, value @ Loose::Number(_)) if unit == Some("object") => look(value),
        _ => {}
    }
}

fn objects_in(desc: &TypeDesc, value: &Loose) -> Vec<u64> {
    let mut found = Vec::new();
    let kind = Kind::Struct(Box::new(desc.clone()));
    each_object(&kind, None, &mut value.clone(), &mut |id| {
        found.extend(id.number().map(|id| id as u64));
    });
    found
}

/// The line of a script so far.
struct Line {
    text: String,
    /// Which objects it made, by where they are in its answer.
    makes: Vec<(u64, String)>,
}

struct Writer<'a, D> {
    all: &'a Commands<D>,
    lines: Vec<Line>,
    /// Objects that lines before have made.
    made: BTreeSet<u64>,
}

/// What stands for an object until it is known whether it needs a name.
fn mark(id: u64) -> String {
    format!("@@object_{id}@@")
}

impl<D> Writer<'_, D> {
    fn say(&mut self, text: String) {
        let makes = Vec::new();
        self.lines.push(Line { text, makes });
    }

    fn call(&mut self, call: &Call, answer: &Loose) {
        let Ok(command) = self.all.get(&call.name) else {
            return;
        };
        let desc = command.desc();
        let known = objects_in(&desc.inputs, &call.inputs);
        let answered = objects_in(&desc.answer, answer).into_iter().enumerate();
        let one = answer.get("id").is_some();
        let new = answered.filter(|(_, id)| !known.contains(id) && !self.made.contains(id));
        let makes: Vec<(u64, String)> = new
            .map(|(at, id)| match one {
                true => (id, ".id".to_owned()),
                false => (id, format!(".ids[{}]", at + 1)),
            })
            .collect();
        let mut inputs = call.inputs.clone();
        let kind = Kind::Struct(Box::new(desc.inputs.clone()));
        let made = &self.made;
        each_object(&kind, None, &mut inputs, &mut |value| {
            let id = value.number().unwrap_or(0.0) as u64;
            // A part of a copy is counted from the copy.
            let owner = match id > MAX_AUTHORED_ENTITY_ID {
                true => id >> 16 & MAX_AUTHORED_ENTITY_ID,
                false => id,
            };
            if made.contains(&owner) {
                *value = Loose::Text(mark(id));
            }
        });
        self.made.extend(makes.iter().map(|(id, _)| *id));
        let name = call.name.clone();
        let text = Call { name, inputs }.to_string();
        self.lines.push(Line { text, makes });
    }

    fn text(self) -> String {
        let mut text = String::new();
        let later = |from: usize, id: u64| {
            let own = format!("\"{}\"", mark(id));
            let lines = self.lines[from + 1..].iter();
            // Any part of a copy needs it too.
            let part = |line: &Line| {
                let marks = line.text.split("\"@@object_").skip(1);
                let ids = marks.filter_map(|rest| rest.split("@@\"").next()?.parse::<u64>().ok());
                ids.into_iter()
                    .any(|other| other > MAX_AUTHORED_ENTITY_ID && owner_of(other) == id)
            };
            lines
                .into_iter()
                .any(|line| line.text.contains(&own) || part(line))
        };
        for (at, line) in self.lines.iter().enumerate() {
            let mut own = line.text.clone();
            while let Some(start) = own.find("\"@@object_") {
                let rest = &own[start + "\"@@object_".len()..];
                let Some(end) = rest.find("@@\"") else {
                    break;
                };
                let id: u64 = rest[..end].parse().unwrap_or(0);
                let owner = owner_of(id);
                let name = match owner == id {
                    true => format!("object_{id}"),
                    false => {
                        // The number that `prefab_child_id` gives.
                        let rest = prefab_child_id(0, 0) + (id & 0xffff);
                        format!("object_{owner} * 65536 + {rest}")
                    }
                };
                let whole = "\"@@object_".len() + end + "@@\"".len();
                own.replace_range(start..start + whole, &name);
            }
            let used: Vec<&(u64, String)> = (line.makes.iter())
                .filter(|(id, _)| later(at, *id))
                .collect();
            match &used[..] {
                [] => text += &own,
                [(id, place)] => text += &format!("local object_{id} = {own}{place}"),
                several => {
                    text += &format!("local made_{} = {own}", at + 1);
                    for (id, place) in several {
                        text += &format!("\nlocal object_{id} = made_{}{place}", at + 1);
                    }
                }
            }
            text.push('\n');
        }
        text
    }
}

fn owner_of(id: u64) -> u64 {
    match id > MAX_AUTHORED_ENTITY_ID {
        true => id >> 16 & MAX_AUTHORED_ENTITY_ID,
        false => id,
    }
}

impl Session {
    /// What was done since [`Self::record`], as a script.
    fn recorded(&self) -> Option<String> {
        let recorder = self.recorder.as_ref()?;
        let editor = &self.editor;
        let mut writer = Writer {
            all: super::changes::table(),
            lines: Vec::new(),
            made: BTreeSet::new(),
        };
        let of = |step: u64| {
            recorder
                .noted
                .iter()
                .filter(move |noted| noted.step == step)
        };
        // Steps that are too long ago to be undone.
        let steps = editor.steps_after(recorder.start);
        let first = steps.first().copied().unwrap_or(u64::MAX);
        let old = recorder.noted.iter();
        for noted in old.filter(|noted| noted.step < first && editor.has_step(noted.step)) {
            writer.call(&noted.call, &noted.answer);
        }
        for step in steps {
            let mut any = false;
            for noted in of(step) {
                any = true;
                writer.call(&noted.call, &noted.answer);
            }
            if any {
                continue;
            }
            let Some([before, after]) = editor.around(step) else {
                continue;
            };
            match calls_between(&before, &after) {
                Ok(making) => {
                    for mut call in making.calls {
                        // The next free number is as good as this one.
                        let mut answer = Loose::None;
                        if matches!(call.name.as_str(), "object.create" | "prefab.place")
                            && let Loose::Map(inputs) = &mut call.inputs
                            && let Some(id) = inputs.remove("id")
                        {
                            answer = [("id", id)].into();
                        }
                        writer.call(&call, &answer);
                    }
                    for missing in making.missing {
                        writer.say(format!("-- No command does this: {missing}."));
                    }
                }
                Err(error) => writer.say(format!("-- A step is missing: {error}")),
            }
        }
        if recorder.chosen {
            let ids = editor.selection().iter().copied();
            let call = Call::new("object.choose", [("ids", all_of(ids))]);
            writer.call(&call, &Loose::None);
        }
        Some(writer.text())
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Record {
        #[reflect(help = "Without it, the other way around.")]
        on: Option<bool>,
        #[reflect(help = "The new script in the folder `tools`. Without it, a name that is free.")]
        path: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Recorded {
        #[reflect(help = "The new script, once it is over.")]
        path: Option<String>,
        #[reflect(help = "What it says.")]
        text: Option<String>
    }
}

fn free_path(session: &Session) -> String {
    let names = std::iter::once(String::new()).chain((2..).map(|n| format!("_{n}")));
    let mut paths = names.map(|n| format!("{}recorded{n}.luau", game_script::TOOL_FOLDER));
    let free = |path: &String| session.root().join(path).symlink_metadata().is_err();
    paths.find(free).unwrap_or_default()
}

fn record<D: Desk>(desk: &mut D, what: Record) -> Result<Recorded, String> {
    let session = desk.session_mut();
    if session.scripting {
        return Err("a script cannot write down what it does".to_owned());
    }
    let on = what.on.unwrap_or(!session.records());
    let nothing = Recorded {
        path: None,
        text: None,
    };
    if on {
        if !session.records() {
            session.record(true);
            desk.note_files(true);
        }
        return Ok(nothing);
    }
    let Some(level) = session.recorded() else {
        return Ok(nothing);
    };
    // Files first, because the level uses them.
    let mut text = String::new();
    for call in desk.noted_files() {
        text += &format!("{call}\n");
    }
    text += &level;
    let session = desk.session_mut();
    let path = what.path.unwrap_or_else(|| free_path(session));
    if !game_script::is_tool(&path) {
        let folder = game_script::TOOL_FOLDER;
        return Err(format!("`{path}` is no script in the folder `{folder}`"));
    }
    let file = in_project(session, &path)?;
    if file.symlink_metadata().is_ok() {
        return Err(format!("`{path}` is there already"));
    }
    let wrong = |e: std::io::Error| format!("`{path}` cannot be written: {e}");
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder).map_err(wrong)?;
    }
    std::fs::write(&file, &text).map_err(wrong)?;
    session.record(false);
    desk.note_files(false);
    desk.made_file(&path);
    Ok(Recorded {
        path: Some(path),
        text: Some(text),
    })
}

pub(super) fn add<D: Desk + 'static>(all: &mut Commands<D>) {
    let help = "Begins to write down what is done to the level, or ends that and makes a script of \
                it that does the same again.";
    all.add(command(
        ("script.record", "Record Script", help),
        Effect::Files,
        record,
    ));
}
