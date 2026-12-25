//! Screens that scripts build out of tables, and what happens when the player uses them.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use game_ui::{Fit, Kind, Node, Prop, Span, State, When};
use mlua::{Error, Function, Lua, Table, Value};

use crate::api::{Library, Options, entity_id, fail, kind, plain, show, vec3};
use crate::host::{EntityId, ScreenOptions, ScreenPlace};
use crate::shared::Shared;
use crate::value::ScriptValue;
use foundation::vec::Vec3;

type Result<T> = mlua::Result<T>;

/// Most parts of one screen, and how deep they lie in each other.
const MAX_NODES: usize = 5_000;
const MAX_DEPTH: usize = 48;
/// Characters a text field takes if the script does not say.
const FIELD_LIMIT: usize = 200;

const KINDS: [&str; 11] = [
    "row", "column", "stack", "grid", "scroll", "label", "image", "button", "toggle", "slider",
    "field",
];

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
    for name in KINDS {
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
            let layer = options.number("layer", 0.0)?;
            let on = match options.get::<Value>("on")? {
                None | Some(Value::Nil) => None,
                Some(Value::UserData(entity)) => Some(entity_id(&entity)?),
                Some(other) => {
                    return fail(format_args!(
                        "option `on` must be an entity, not a {}",
                        kind(&other)
                    ));
                }
            };
            let at = options.get("at")?.map(|at| vec3("at", at)).transpose()?;
            let options = ScreenOptions {
                layer: layer as i32,
                modal: options.flag("modal")?,
                place: (on.is_some() || at.is_some()).then_some(ScreenPlace {
                    entity: on,
                    at: at.unwrap_or(Vec3::ZERO),
                }),
            };
            let mut reader = Reader {
                lua,
                shared: s,
                functions: Vec::new(),
                nodes: 0,
            };
            let node = reader.node(&root, 0)?;
            let functions = reader.functions;
            s.host(|host| host.show_screen(&name, node, options))?
                .map_err(Error::runtime)?;
            let mut screens = s.screens.borrow_mut();
            screens.replace(&name, Some((s.entity.get(), functions)));
            Ok(())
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
        if self.nodes > MAX_NODES || depth > MAX_DEPTH {
            return fail(format_args!(
                "the screen is too large: at most {MAX_NODES} parts and {MAX_DEPTH} levels, and no part may contain itself"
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
                    KINDS.map(|kind| format!("ui.{kind}")).join(", ")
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
        let mut node = self.make(&kind, items, &mut names, depth).map_err(inside)?;
        node.key = key;
        self.looks(&kind, &mut node, names).map_err(inside)?;
        Ok(node)
    }

    /// Everything that one kind of part has for itself.
    fn make(
        &mut self,
        kind: &str,
        items: BTreeMap<u64, Value>,
        names: &mut BTreeMap<String, Value>,
        depth: usize,
    ) -> Result<Node> {
        let mut take = |name: &str| names.remove(name).filter(|v| !v.is_nil());
        let node = match kind {
            "row" => Node::new(Kind::Row),
            "column" => Node::new(Kind::Column),
            "stack" => Node::new(Kind::Stack),
            "button" => Node::button(Vec::new()),
            "grid" => {
                let columns = number("columns", take("columns"), 2.0)?;
                if !(1.0..=64.0).contains(&columns) {
                    return fail("`columns` has to be from 1 to 64");
                }
                Node::new(Kind::Grid(columns as u16))
            }
            "scroll" => Node::new(Kind::Scroll {
                across: flag("across", take("across"))?,
            }),
            "label" => {
                let mut spans = Vec::new();
                for item in items.values().filter(|item| shown(item)) {
                    spans.push(self.span(item)?);
                }
                return Ok(Node::new(Kind::Text(spans)));
            }
            "image" => {
                let asset = match items.values().find(|item| shown(item)) {
                    Some(name) => self.text(name)?,
                    None => return fail("it needs the name of a picture"),
                };
                let fit = match (take("fit"), take("slices")) {
                    (None, None) => Fit::Contain,
                    (None, Some(slices)) => Fit::Slices(four("slices", &slices)?),
                    (Some(fit), None) => match &*self.text(&fit)? {
                        "contain" => Fit::Contain,
                        "cover" => Fit::Cover,
                        "fill" => Fit::Fill,
                        _ => return fail("`fit` has to be one of contain, cover, fill"),
                    },
                    _ => return fail("it can have `fit` or `slices`, not both"),
                };
                let part = match take("part") {
                    Some(part) => four("part", &part)?,
                    None => [0.0, 0.0, 1.0, 1.0],
                };
                return Ok(Node::new(Kind::Image { asset, fit, part }));
            }
            "toggle" => {
                let on = flag("on", take("on"))?;
                nothing_inside(&items)?;
                return Ok(Node::new(Kind::Toggle { on }));
            }
            "slider" => {
                let min = number("min", take("min"), 0.0)?;
                let max = number("max", take("max"), 1.0)?;
                if min >= max {
                    return fail("`min` has to be less than `max`");
                }
                let value = number("value", take("value"), min)?.clamp(min, max);
                let step = number("step", take("step"), 0.0)?.max(0.0);
                nothing_inside(&items)?;
                return Ok(Node::new(Kind::Slider {
                    value,
                    min,
                    max,
                    step,
                }));
            }
            "field" => {
                let mut text = |name: &str| match take(name) {
                    Some(value) => self.text(&value),
                    None => Ok(String::new()),
                };
                let (text, hint) = (text("text")?, text("hint")?);
                let limit = number("limit", take("limit"), FIELD_LIMIT as f32)?;
                if !(1.0..=10_000.0).contains(&limit) {
                    return fail("`limit` has to be from 1 to 10000");
                }
                let secret = flag("secret", take("secret"))?;
                nothing_inside(&items)?;
                return Ok(Node::new(Kind::Field {
                    text,
                    hint,
                    limit: limit as usize,
                    secret,
                }));
            }
            other => return fail(format_args!("there is no ui.{other}")),
        };
        let mut children = Vec::with_capacity(items.len());
        for item in items.values().filter(|item| shown(item)) {
            children.push(self.node(item, depth + 1)?);
        }
        Ok(node.holding(children))
    }

    /// What all parts can have.
    fn looks(&mut self, kind: &str, node: &mut Node, names: BTreeMap<String, Value>) -> Result<()> {
        // A colour of its own holds in every state that does not say otherwise.
        if names.get("background").is_some_and(|v| !v.is_nil()) {
            for (_, props) in &mut node.states {
                props.retain(|prop| !matches!(prop, Prop::Background(_)));
            }
        }
        for (name, value) in names.into_iter().filter(|(_, value)| !value.is_nil()) {
            let state = State::ALL.iter().find(|(known, _)| *known == name);
            let when = When::ALL.iter().find(|(known, _)| *known == name);
            match (&*name, state, when) {
                ("disabled", ..) => node.disabled = flag("disabled", Some(value))?,
                ("focus", ..) => node.focus = flag("focus", Some(value))?,
                ("enter", ..) => node.enter = self.props(&name, &value)?,
                ("leave", ..) => node.leave = self.props(&name, &value)?,
                (_, Some((_, state)), _) => {
                    let props = self.props(&name, &value)?;
                    node.states.push((*state, props));
                }
                (_, _, Some((_, when))) => {
                    let Value::Function(run) = value else {
                        return fail(format_args!(
                            "`{name}` needs a function, not a {}",
                            crate::api::kind(&value)
                        ));
                    };
                    let mut screens = self.shared.screens.borrow_mut();
                    screens.next += 1;
                    self.functions.push((screens.next, run));
                    node.handlers.push((*when, screens.next));
                }
                _ => {
                    let prop = self.prop(&name, &value)?;
                    let prop =
                        prop.ok_or_else(|| Error::runtime(format!("a {kind} has no `{name}`")))?;
                    node.props.push(prop);
                }
            }
        }
        Ok(())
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
        nothing_inside(&items)?;
        let mut props = Vec::with_capacity(names.len());
        for (name, value) in names.iter().filter(|(_, value)| !value.is_nil()) {
            match self.prop(name, value)? {
                Some(prop) => props.push(prop),
                None => return fail(format_args!("`{what}` cannot have `{name}`")),
            }
        }
        Ok(props)
    }

    fn prop(&self, name: &str, value: &Value) -> Result<Option<Prop>> {
        let Some(value) = loose(value, 0) else {
            return fail(format_args!("`{name}` cannot be a {}", kind(value)));
        };
        let prop = Prop::parse(name, &value).transpose();
        prop.map_err(Error::runtime)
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
        let mut props = Vec::new();
        for (name, value) in names.iter().filter(|(_, value)| !value.is_nil()) {
            match self.prop(name, value)? {
                Some(prop) if prop.is_about_text() => props.push(prop),
                _ => return fail(format_args!("a piece of a label has no `{name}`")),
            }
        }
        Ok(Span { text, props })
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

/// `false` stands for nothing, as in `lost and ui.label("Lost")`.
fn shown(item: &Value) -> bool {
    !matches!(item, Value::Nil | Value::Boolean(false))
}

fn nothing_inside(items: &BTreeMap<u64, Value>) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    fail("it takes only named entries, nothing can be inside")
}

fn number(name: &str, value: Option<Value>, default: f32) -> Result<f32> {
    let value = match value {
        None => return Ok(default),
        Some(Value::Integer(v)) => v as f32,
        Some(Value::Number(v)) => v as f32,
        Some(other) => {
            return fail(format_args!(
                "`{name}` needs a number, not a {}",
                kind(&other)
            ));
        }
    };
    if value.is_finite() {
        return Ok(value);
    }
    fail(format_args!("`{name}` must be a finite number"))
}

fn flag(name: &str, value: Option<Value>) -> Result<bool> {
    match value {
        None => Ok(false),
        Some(Value::Boolean(v)) => Ok(v),
        Some(other) => fail(format_args!(
            "`{name}` needs true or false, not a {}",
            kind(&other)
        )),
    }
}

fn four(name: &str, value: &Value) -> Result<[f32; 4]> {
    let numbers = match loose(value, 0) {
        Some(game_ui::Value::List(list)) => list
            .iter()
            .map(|item| match item {
                game_ui::Value::Number(v) if v.is_finite() => Some(*v),
                _ => None,
            })
            .collect(),
        _ => None,
    };
    let four = numbers.and_then(|list: Vec<f32>| <[f32; 4]>::try_from(list).ok());
    four.ok_or_else(|| Error::runtime(format!("`{name}` needs four numbers")))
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
