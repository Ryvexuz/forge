//! Screens that scripts build out of tables, and what happens when the player uses them.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use game_ui::{
    Kind, MAX_DEPTH, MAX_PARTS, Node, Part, PartDef, Prop, ScreenDef, Span, Values, When, is_state,
    state_props,
};
use mlua::{Error, Function, Lua, Table, Value};

use crate::api::{EntityRef, Library, Options, fail, kind, plain, show, vec3};
use crate::host::{EntityId, ScreenOptions, ScreenPlace};
use crate::shared::Shared;
use crate::value::ScriptValue;
use foundation::vec::Vec3;

type Result<T> = mlua::Result<T>;

/// A function of a script that a screen calls.
#[derive(Clone)]
pub(crate) struct Handler {
    pub entity: EntityId,
    pub run: Function,
    screen: Rc<str>,
}

/// The screens that scripts have open.
#[derive(Default)]
pub(crate) struct Screens {
    next: u64,
    handlers: BTreeMap<u64, Handler>,
    /// Of versions of a screen that newer ones have replaced. The player may have used them just
    /// before that, so they count until the next step has told the scripts.
    old: BTreeMap<u64, Handler>,
    owners: BTreeMap<Rc<str>, EntityId>,
    /// What the player did, for the next step.
    pub used: Vec<(u64, Option<ScriptValue>)>,
    /// To take off the screen as soon as there is a game to tell.
    closing: Vec<Rc<str>>,
}

impl Screens {
    fn replace(&mut self, name: &str, new: Option<(EntityId, Vec<(u64, Function)>)>) {
        let (old, kept) = std::mem::take(&mut self.handlers)
            .into_iter()
            .partition::<BTreeMap<_, _>, _>(|(_, h)| &*h.screen == name);
        self.handlers = kept;
        self.old.extend(old);
        let Some((entity, functions)) = new else {
            self.owners.remove(name);
            return;
        };
        let screen: Rc<str> = Rc::from(name);
        self.handlers
            .extend(functions.into_iter().map(|(number, run)| {
                let screen = screen.clone();
                (
                    number,
                    Handler {
                        entity,
                        run,
                        screen,
                    },
                )
            }));
        self.owners.insert(screen, entity);
    }

    pub fn handler(&self, number: u64) -> Option<Handler> {
        let found = self.handlers.get(&number).or(self.old.get(&number));
        found.cloned()
    }

    pub fn forget_old(&mut self) {
        self.old.clear();
    }

    /// Closes what some entities have shown.
    pub fn leave(&mut self, entities: &BTreeSet<EntityId>) {
        let closing = &mut self.closing;
        self.owners.retain(|name, owner| {
            let gone = entities.contains(owner);
            if gone {
                closing.push(name.clone());
            }
            !gone
        });
        self.handlers.retain(|_, h| !entities.contains(&h.entity));
        self.old.retain(|_, h| !entities.contains(&h.entity));
    }
}

impl Shared {
    /// Tells the game about screens whose scripts are gone.
    pub fn close_screens(&self) {
        let gone = std::mem::take(&mut self.screens.borrow_mut().closing);
        for name in gone {
            // Another script may have opened one with this name in the meantime.
            if !self.screens.borrow().owners.contains_key(&name) {
                let _ = self.host(|host| host.close_screen(&name));
            }
        }
    }
}

pub(crate) fn library(lib: &Library<'_>) -> Result<()> {
    for &(name, _) in Part::ALL {
        lib.add(name, move |lua, _, value: Value| {
            let table = match value {
                Value::Table(table) => table,
                Value::Nil => lua.create_table()?,
                Value::String(_) | Value::Integer(_) | Value::Number(_) => {
                    let table = lua.create_table()?;
                    table.raw_push(value)?;
                    table
                }
                other => {
                    return fail(format_args!(
                        "ui.{name} needs a table, not a {}",
                        kind(&other)
                    ));
                }
            };
            table.raw_set("kind", name)?;
            Ok(table)
        })?;
    }
    lib.add(
        "show",
        |lua, s, (name, root, options): (String, Value, Option<Table>)| {
            s.need_running("ui.show")?;
            if s.is_replay() || !s.side.get().shows {
                return Ok(());
            }
            let options = Options::new(options, &["layer", "modal", "on", "at"])?;
            let options = screen_options(&options, ScreenOptions::default())?;
            show_screen(lua, s, &name, &root, options)
        },
    )?;
    lib.add("part", |lua, s, (file, parts): (String, Option<Table>)| {
        let def = s.host(|host| host.screen_file(&file))?;
        let def = def.map_err(Error::runtime)?;
        from_file(lua, s, &file, &def, parts.as_ref())
    })?;
    lib.add(
        "open",
        |lua, s, (file, parts, options): (String, Option<Table>, Option<Table>)| {
            s.need_running("ui.open")?;
            if s.is_replay() || !s.side.get().shows {
                return Ok(());
            }
            let options = Options::new(options, &["name", "layer", "modal", "on", "at"])?;
            let def = s.host(|host| host.screen_file(&file))?;
            let def = def.map_err(Error::runtime)?;
            let name: Option<String> = options.get("name")?;
            let usual = ScreenOptions {
                layer: def.layer,
                modal: def.modal,
                place: None,
            };
            let options = screen_options(&options, usual)?;
            let root = from_file(lua, s, &file, &def, parts.as_ref())?;
            show_screen(lua, s, name.as_ref().unwrap_or(&file), &root, options)
        },
    )?;
    lib.add("close", |_, s, name: String| {
        s.need_running("ui.close")?;
        if s.is_replay() {
            return Ok(());
        }
        s.screens.borrow_mut().replace(&name, None);
        s.host(|host| host.close_screen(&name))
    })?;
    lib.add("is_open", |_, s, name: String| {
        Ok(s.screens.borrow().owners.contains_key(name.as_str()))
    })
}

fn screen_options(options: &Options, usual: ScreenOptions) -> Result<ScreenOptions> {
    let layer = options.number("layer", usual.layer as f32)?;
    let on = match options.get::<Value>("on")? {
        None | Some(Value::Nil) => None,
        Some(Value::UserData(_)) => options.get::<EntityRef>("on")?.map(|on| on.0),
        Some(other) => {
            return fail(format_args!(
                "option `on` must be an entity, not a {}",
                kind(&other)
            ));
        }
    };
    let at = options.get("at")?.map(|at| vec3("at", at)).transpose()?;
    Ok(ScreenOptions {
        layer: layer as i32,
        modal: options.get("modal")?.unwrap_or(usual.modal),
        place: (on.is_some() || at.is_some()).then_some(ScreenPlace {
            entity: on,
            at: at.unwrap_or(Vec3::ZERO),
        }),
    })
}

fn show_screen(
    lua: &Lua,
    s: &Shared,
    name: &str,
    root: &Value,
    options: ScreenOptions,
) -> Result<()> {
    let mut reader = Reader {
        lua,
        shared: s,
        functions: Vec::new(),
        nodes: 0,
    };
    let node = reader.node(root, 0)?;
    let functions = reader.functions;
    s.host(|host| host.show_screen(name, node, options))?
        .map_err(Error::runtime)?;
    let mut screens = s.screens.borrow_mut();
    screens.replace(name, Some((s.entity.get(), functions)));
    Ok(())
}

struct Reader<'a> {
    lua: &'a Lua,
    shared: &'a Shared,
    functions: Vec<(u64, Function)>,
    nodes: usize,
}

/// The entries of a table: list items by their place and the others by name. Holes are fine, so
/// that scripts can write `condition and ui.label(...) or nil`.
type Entries = (BTreeMap<u64, Value>, BTreeMap<String, Value>);

impl Reader<'_> {
    fn entries(&self, table: &Table) -> Result<Entries> {
        let mut items = BTreeMap::new();
        let mut names = BTreeMap::new();
        for pair in table.pairs::<Value, Value>() {
            self.shared.charge(self.lua, 1)?;
            let (key, value) = pair?;
            match key {
                Value::Integer(at) if at > 0 => {
                    items.insert(at as u64, value);
                }
                Value::Number(at) if at >= 1.0 && at.fract() == 0.0 => {
                    items.insert(at as u64, value);
                }
                Value::String(name) => {
                    names.insert(name.to_string_lossy(), value);
                }
                other => {
                    return fail(format_args!("`{}` cannot be a name here", show(&other)?));
                }
            }
        }
        Ok((items, names))
    }

    fn node(&mut self, value: &Value, depth: usize) -> Result<Node> {
        self.nodes += 1;
        if self.nodes > MAX_PARTS || depth > MAX_DEPTH {
            return fail(format_args!(
                "the screen is too large: at most {MAX_PARTS} parts and {MAX_DEPTH} levels, and no part may contain itself"
            ));
        }
        let table = match value {
            Value::Table(table) => table,
            Value::String(_) | Value::Integer(_) | Value::Number(_) => {
                self.shared.charge(self.lua, 1)?;
                return Ok(Node::text(self.text(value)?));
            }
            other => {
                return fail(format_args!(
                    "a {} is no part of a screen; build parts with ui.label and the like",
                    kind(other)
                ));
            }
        };
        let (items, mut names) = self.entries(table)?;
        let kind = match names.remove("kind") {
            Some(Value::String(kind)) => kind.to_string_lossy(),
            _ => {
                return fail(format_args!(
                    "a plain table is no part of a screen; it has to go through one of {}",
                    (Part::ALL.iter().map(|(kind, _)| format!("ui.{kind}")))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        };
        let key = match names.remove("key") {
            Some(value) => Some(self.text(&value)?),
            None => None,
        };
        let name = match &key {
            Some(key) => format!("{kind} `{key}`"),
            None => kind.clone(),
        };
        let shared = self.shared;
        let inside = |error: Error| match error {
            // A limit that was hit has its own words, and the message of a traceback only grows.
            error if stopped(shared) => error,
            error => Error::runtime(format!("in the {name}: {}", plain(&error))),
        };
        let Some(part) = Part::named(&kind) else {
            return fail(format_args!("there is no ui.{kind}"));
        };
        let mut node = self.make(part, items, &mut names, depth).map_err(inside)?;
        node.key = key;
        self.looks(part, &mut node, names).map_err(inside)?;
        Ok(node)
    }

    /// Everything that one kind of part has for itself.
    fn make(
        &mut self,
        part: Part,
        items: BTreeMap<u64, Value>,
        names: &mut BTreeMap<String, Value>,
        depth: usize,
    ) -> Result<Node> {
        let mut own = Values::new();
        for &name in part.own() {
            if let Some(value) = names.remove(name).filter(|value| !value.is_nil()) {
                own.insert(name.to_owned(), self.own(name, &value)?);
            }
        }
        let mut items = items.into_values().filter(shown);
        if part == Part::Image && !own.contains_key("picture") {
            let Some(picture) = items.next() else {
                return fail("it needs the name of a picture");
            };
            let picture = game_ui::Value::Text(self.text(&picture)?);
            own.insert("picture".to_owned(), picture);
        }
        let mut node = Node::make(part, &own).map_err(Error::runtime)?;
        if let Kind::Text(spans) = &mut node.kind {
            for item in items {
                spans.push(self.span(&item)?);
            }
        } else if part.holds() {
            for item in items {
                node.children.push(self.node(&item, depth + 1)?);
            }
        } else if part != Part::Image && items.next().is_some() {
            return fail("it takes only named entries, nothing can be inside");
        }
        Ok(node)
    }

    /// A value that only one kind of part has. Numbers can stand for text.
    fn own(&self, name: &str, value: &Value) -> Result<game_ui::Value> {
        if matches!(name, "text" | "hint" | "picture") {
            return self.text(value).map(game_ui::Value::Text);
        }
        match loose(value, 0) {
            Some(value) => Ok(value),
            None => fail(format_args!("`{name}` cannot be a {}", kind(value))),
        }
    }

    /// What all parts can have.
    fn looks(&mut self, part: Part, node: &mut Node, names: BTreeMap<String, Value>) -> Result<()> {
        let mut states = Vec::new();
        for (name, value) in names.into_iter().filter(|(_, value)| !value.is_nil()) {
            if is_state(&name) {
                states.push((name, value));
            } else if let Some((_, when)) = When::ALL.iter().find(|(known, _)| *known == name) {
                let Value::Function(run) = value else {
                    return fail(format_args!(
                        "`{name}` needs a function, not a {}",
                        kind(&value)
                    ));
                };
                let mut screens = self.shared.screens.borrow_mut();
                screens.next += 1;
                self.functions.push((screens.next, run));
                node.handlers.push((*when, screens.next));
            } else {
                let value = self.loose(&name, &value)?;
                node.set(part, &name, &value).map_err(Error::runtime)?;
            }
        }
        for (name, value) in states {
            let props = self.props(&name, &value)?;
            node.set_state(&name, props);
        }
        Ok(())
    }

    fn loose(&self, name: &str, value: &Value) -> Result<game_ui::Value> {
        match loose(value, 0) {
            Some(value) => Ok(value),
            None => fail(format_args!("`{name}` cannot be a {}", kind(value))),
        }
    }

    fn values(&self, names: BTreeMap<String, Value>) -> Result<Values> {
        let names = names.into_iter().filter(|(_, value)| !value.is_nil());
        let values = names.map(|(name, value)| {
            let value = self.loose(&name, &value)?;
            Ok((name, value))
        });
        values.collect()
    }

    /// Properties for a state, or for coming and going.
    fn props(&self, what: &str, value: &Value) -> Result<Vec<Prop>> {
        let Value::Table(table) = value else {
            return fail(format_args!(
                "`{what}` needs a table, not a {}",
                kind(value)
            ));
        };
        let (items, names) = self.entries(table)?;
        if !items.is_empty() {
            return fail(format_args!("`{what}` takes only named entries"));
        }
        state_props(what, &self.values(names)?).map_err(Error::runtime)
    }

    /// A piece of a label: plain, or a table with the text and its look.
    fn span(&self, value: &Value) -> Result<Span> {
        let Value::Table(table) = value else {
            return Ok(Span {
                text: self.text(value)?,
                props: Vec::new(),
            });
        };
        let (items, mut names) = self.entries(table)?;
        names.remove("kind");
        let mut text = String::new();
        for item in items.values().filter(|item| shown(item)) {
            text.push_str(&self.text(item)?);
        }
        Span::make(text, &self.values(names)?).map_err(Error::runtime)
    }

    fn text(&self, value: &Value) -> Result<String> {
        match value {
            Value::String(text) => {
                // Copies live outside the interpreter's memory limit, so long ones cost work.
                let cost = u32::try_from(text.as_bytes().len() / 64).unwrap_or(u32::MAX);
                self.shared.charge(self.lua, cost)?;
                match text.to_str() {
                    Ok(text) => Ok(text.to_owned()),
                    Err(_) => fail("the text is not valid UTF-8"),
                }
            }
            Value::Integer(_) | Value::Number(_) => show(value),
            other => fail(format_args!("needs a text, not a {}", kind(other))),
        }
    }
}

fn stopped(shared: &Shared) -> bool {
    shared.stop.borrow().is_some()
}

/// Lua's form of a value from a file.
fn tight(lua: &Lua, value: &game_ui::Value) -> Result<Value> {
    use game_ui::Value as Loose;
    Ok(match value {
        Loose::Flag(v) => Value::Boolean(*v),
        Loose::Number(v) => Value::Number(f64::from(*v)),
        Loose::Text(v) => Value::String(lua.create_string(v)?),
        Loose::List(list) => {
            let list = list.iter().map(|value| tight(lua, value));
            Value::Table(lua.create_sequence_from(list.collect::<Result<Vec<_>>>()?)?)
        }
    })
}

/// The parts of a screen file as tables, just as if a script had written them, with what `parts`
/// says about them by their names.
fn from_file(
    lua: &Lua,
    shared: &Shared,
    file: &str,
    def: &ScreenDef,
    parts: Option<&Table>,
) -> Result<Value> {
    let mut filler = Filler {
        lua,
        shared,
        def,
        parts,
        used: BTreeSet::new(),
    };
    let root = filler.part(&def.root)?;
    let Some(parts) = parts else {
        return Ok(root);
    };
    for pair in parts.pairs::<Value, Value>() {
        let name = show(&pair?.0)?;
        if !filler.used.contains(name.as_str()) {
            let mut known = Vec::new();
            def.root.walk(&mut |_, part| {
                if !part.name.is_empty() {
                    known.push(format!("`{}`", part.name));
                }
            });
            // Parts that were left out have parts that nobody needs.
            if known.contains(&format!("`{name}`")) {
                continue;
            }
            return fail(format_args!(
                "the screen `{file}` has no part `{name}`, only {}",
                known.join(", ")
            ));
        }
    }
    Ok(root)
}

struct Filler<'a> {
    lua: &'a Lua,
    shared: &'a Shared,
    def: &'a ScreenDef,
    parts: Option<&'a Table>,
    used: BTreeSet<&'a str>,
}

impl<'a> Filler<'a> {
    fn table(&self, values: &Values) -> Result<Table> {
        let table = self.lua.create_table()?;
        for (name, value) in values {
            table.raw_set(name.as_str(), tight(self.lua, value)?)?;
        }
        Ok(table)
    }

    /// `false` for one that is left out.
    fn part(&mut self, part: &'a PartDef) -> Result<Value> {
        self.shared.charge(self.lua, 1)?;
        let told = match self.parts {
            Some(parts) if !part.name.is_empty() => {
                self.used.insert(&part.name);
                parts.get::<Value>(part.name.as_str())?
            }
            _ => Value::Nil,
        };
        if matches!(told, Value::Boolean(false)) {
            return Ok(told);
        }
        if let Value::Table(other) = &told
            && other.contains_key("kind")?
        {
            // Another part altogether, in its place.
            if !other.contains_key("key")? {
                other.set("key", part.name.as_str())?;
            }
            return Ok(told);
        }
        let (values, states) = self.def.looks_of(part);
        let table = self.table(&values)?;
        for (state, values) in &states {
            table.raw_set(state.as_str(), self.table(values)?)?;
        }
        table.raw_set("kind", part.part.word())?;
        if !part.name.is_empty() {
            table.raw_set("key", part.name.as_str())?;
        }
        let new_inside = match &told {
            Value::Nil => false,
            Value::Table(told) => self.tell(&table, told)?,
            Value::String(_) | Value::Integer(_) | Value::Number(_) => {
                table.raw_push(told.clone())?;
                true
            }
            other => {
                return fail(format_args!(
                    "part `{}` cannot become a {}",
                    part.name,
                    kind(other)
                ));
            }
        };
        if new_inside {
            // A picture may be named like the first thing inside.
            table.raw_remove("picture")?;
            return Ok(Value::Table(table));
        }
        for piece in &part.text {
            let piece_table = self.table(&piece.values)?;
            piece_table.raw_push(piece.text.as_str())?;
            table.raw_push(piece_table)?;
        }
        for child in &part.children {
            table.raw_push(self.part(child)?)?;
        }
        Ok(Value::Table(table))
    }

    /// Puts what a script says over what the file says. Returns whether there is something new
    /// inside.
    fn tell(&self, table: &Table, told: &Table) -> Result<bool> {
        let mut new_inside = false;
        for pair in told.pairs::<Value, Value>() {
            self.shared.charge(self.lua, 1)?;
            let (name, value) = pair?;
            new_inside |= matches!(name, Value::Integer(_) | Value::Number(_));
            // Of looks in a state, what is not named stays.
            if let (Value::String(state), Value::Table(more)) = (&name, &value)
                && is_state(&state.to_string_lossy())
                && let Value::Table(below) = table.raw_get(state)?
            {
                for pair in more.pairs::<Value, Value>() {
                    self.shared.charge(self.lua, 1)?;
                    let (name, value) = pair?;
                    below.raw_set(name, value)?;
                }
                continue;
            }
            table.raw_set(name, value)?;
        }
        Ok(new_inside)
    }
}

/// `false` stands for nothing, as in `lost and ui.label("Lost")`.
fn shown(item: &Value) -> bool {
    !matches!(item, Value::Nil | Value::Boolean(false))
}

/// A value of a property. `None` for what no property can be.
fn loose(value: &Value, depth: usize) -> Option<game_ui::Value> {
    use game_ui::Value as Loose;
    Some(match value {
        Value::Boolean(v) => Loose::Flag(*v),
        Value::Integer(v) => Loose::Number(*v as f32),
        Value::Number(v) => Loose::Number(*v as f32),
        Value::String(v) => Loose::Text(v.to_string_lossy()),
        Value::Vector(v) => {
            let [x, y, z] = [v.x(), v.y(), v.z()].map(Loose::Number);
            Loose::List(vec![x, y, z])
        }
        // No property needs more than a list of colours, which may be lists.
        Value::Table(table) if depth < 3 && table.raw_len() <= 8 => {
            let items = table.sequence_values::<Value>();
            let items = items.map(|item| loose(&item.ok()?, depth + 1));
            Loose::List(items.collect::<Option<_>>()?)
        }
        _ => return None,
    })
}
