//! Scripts for tools: Luau that calls the commands of a program, such as those of the level editor.
//!
//! They run in the same sandbox as the scripts of a game, with [`ScriptLimits::tools`], but
//! instead of the game they see a table for each area of the commands: `object.create({ … })` runs
//! the command `object.create`. A command that is refused is an error, which `pcall` can catch.
//!
//! A program implements [`ToolHost`] and calls [`run_tool`]. What the checker and completion need
//! to know about the commands is made by [`tool_definitions`].

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Instant;

use foundation::rng::Rng;
use mlua::{Error, Lua, Result, Table, Value, Variadic};
use reflect::command::{CommandDesc, Loose};
use reflect::desc::Kind;

use crate::api::{basics, from_lua_or_nil, show};
use crate::fault::Fault;
use crate::shared::{Phase, ScriptLimits, Shared};
use crate::value::ScriptValue;
use crate::vm::{ScriptVm, Sources, interpreter};

mod types;

pub use types::{command_definitions, tool_definitions};

/// The folder of a project that these scripts are in.
pub const TOOL_FOLDER: &str = "tools/";

/// Whether a script of a project is one for tools, by its path.
pub fn is_tool(path: &str) -> bool {
    path.starts_with(TOOL_FOLDER)
}

/// Work units of one command. A script can call so many that nobody would wait for them.
const COMMAND: u32 = 10;
/// Letters of one printed value.
const LONGEST: usize = 4_000;

/// What a tool script talks to.
pub trait ToolHost {
    /// Runs a command, whose name can end with a version. The error is for the writer of the script.
    fn call(&mut self, name: &str, inputs: Loose) -> std::result::Result<Loose, String>;
    fn print(&mut self, line: &str);
    /// The script has worked for a little while, a fraction of a millisecond, and would go on. A
    /// program can do something else first. With `false` the script ends here.
    fn rest(&mut self) -> bool {
        true
    }
}

/// What a tool script is.
#[derive(Clone, Copy, Debug)]
pub struct Tool<'a> {
    /// Its path in the project, where `./` in `require` starts.
    pub path: &'a str,
    /// It and the modules that it can `require`, by their paths.
    pub sources: &'a BTreeMap<String, String>,
    /// What it finds in `arguments`.
    pub arguments: &'a [String],
    /// Where its random numbers begin. The same seed gives the same numbers.
    pub seed: u64,
    pub limits: ScriptLimits,
}

/// Runs a script from its first line to its last, and gives what it returns. What it did before a
/// mistake is done: the program takes it back. The time that commands need does not count for the
/// longest time of the script.
pub fn run_tool(
    tool: Tool<'_>,
    commands: &[&CommandDesc],
    host: &mut dyn ToolHost,
) -> std::result::Result<Loose, Box<Fault>> {
    let shared = Rc::new(Shared::new(tool.limits));
    *shared.rng.borrow_mut() = Rng::from_seed(tool.seed);
    let sources = tool.sources.iter();
    let sources = sources.map(|(path, text)| (path.clone(), Rc::from(text.as_str())));
    let sources: Sources = Rc::new(RefCell::new(sources.collect()));
    shared.enter(0, &Rc::from(tool.path), Phase::Load, 0);
    let mut returned = Loose::None;
    let done = run(&tool, commands, host, &shared, &sources).map(|value| returned = value);
    match shared.verdict(done) {
        None => Ok(returned),
        Some((kind, error)) => {
            let fault = Fault::new(&error, kind, tool.path, None, "tool");
            Err(Box::new(fault))
        }
    }
}

fn run(
    tool: &Tool<'_>,
    commands: &[&CommandDesc],
    host: &mut dyn ToolHost,
    shared: &Rc<Shared>,
    sources: &Sources,
) -> Result<Loose> {
    let lua = interpreter(shared)?;
    let host = RefCell::new(host);
    let answers: BTreeMap<String, Kind> = commands
        .iter()
        .map(|desc| {
            let answer = Kind::Struct(Box::new(desc.answer.clone()));
            (desc.name.clone(), answer)
        })
        .collect();
    let call = |lua: &Lua, name: &str, inputs: &Value| {
        shared.charge(lua, COMMAND)?;
        let inputs = from_lua_or_nil(lua, shared, inputs)?;
        let inputs = inputs.map_or(Loose::None, loose);
        let began = Instant::now();
        let answer = host.borrow_mut().call(name, inputs);
        shared.forget_time(began.elapsed());
        let answer = answer.map_err(Error::runtime)?;
        // Only the newest version is described. An older one answers with plain lists.
        let kind = answers.get(name);
        give(lua, shared, kind, &answer)
    };
    let print = |lua: &Lua, values: &[Value]| {
        let values: Vec<String> = values
            .iter()
            .map(|value| written(lua, shared, value))
            .collect::<Result<_>>()?;
        let line = values.join(" ");
        shared.charge(lua, 1 + (line.len() / 64) as u32)?;
        host.borrow_mut().print(&line);
        Ok(())
    };
    // Nobody rests while the host does something for the script.
    let rest = || host.try_borrow_mut().map_or(true, |mut host| host.rest());
    let body = || {
        lua.scope(|scope| {
            let globals = lua.globals();
            basics(&lua, shared)?;
            let printed =
                scope.create_function(|lua, values: Variadic<Value>| print(lua, &values))?;
            globals.raw_set("print", printed)?;
            let any = |lua: &Lua, (name, inputs): (String, Value)| call(lua, &name, &inputs);
            globals.raw_set("command", scope.create_function(any)?)?;
            let call = &call;
            for desc in commands {
                let mut table = globals.clone();
                let mut area = String::new();
                let mut words = desc.name.split('.').peekable();
                while let Some(word) = words.next() {
                    if words.peek().is_none() {
                        let run = move |lua: &Lua, inputs: Value| call(lua, &desc.name, &inputs);
                        table.raw_set(word, scope.create_function(run)?)?;
                        break;
                    }
                    table = match table.raw_get::<Value>(word)? {
                        Value::Table(inner) => inner,
                        Value::Nil => {
                            let inner = lua.create_table()?;
                            // Whoever talks to the script knows best what was meant instead.
                            let area = format!("{area}{word}.");
                            let other = move |lua: &Lua, (_, name): (Value, Value)| {
                                call(lua, &format!("{area}{}", name.to_string()?), &Value::Nil)
                            };
                            let about = lua.create_table()?;
                            about.raw_set("__index", scope.create_function(other)?)?;
                            inner.set_metatable(Some(about))?;
                            table.raw_set(word, &inner)?;
                            inner
                        }
                        _ => {
                            return Err(Error::runtime(format!("`{word}` is no area of commands")));
                        }
                    };
                    area = format!("{area}{word}.");
                }
            }
            let arguments = lua.create_sequence_from(tool.arguments.iter().map(String::as_str))?;
            globals.raw_set("arguments", arguments)?;
            let vm = ScriptVm::finish(lua.clone(), tool.path, sources)?;
            let returned = vm.run()?;
            let returned = from_lua_or_nil(&lua, shared, &returned)?;
            Ok(returned.map_or(Loose::None, loose))
        })
    };
    shared.resting(&rest, body)
}

/// Plain data as commands take it. A vector is a list of three numbers.
fn loose(value: ScriptValue) -> Loose {
    match value {
        ScriptValue::Bool(value) => Loose::Bool(value),
        ScriptValue::Number(value) => Loose::Number(value),
        ScriptValue::Text(value) => Loose::Text(value),
        ScriptValue::Vec3(values) => Loose::List(values.map(|v| Loose::Number(exact(v))).into()),
        // No tool script has one.
        ScriptValue::Entity(_) => Loose::None,
        ScriptValue::List(items) => Loose::List(items.into_iter().map(loose).collect()),
        ScriptValue::Map(map) => Loose::Map(map.into_iter().map(|(k, v)| (k, loose(v))).collect()),
    }
}

/// The number that somebody wrote: 0.1 in a vector is the closest single number to it, which is
/// 0.10000000149 as a double one.
fn exact(value: f32) -> f64 {
    value.to_string().parse().unwrap_or(f64::from(value))
}

/// The opposite of [`loose`]. Three numbers that belong together are a vector.
fn give(lua: &Lua, shared: &Shared, kind: Option<&Kind>, value: &Loose) -> Result<Value> {
    shared.charge(lua, 1)?;
    let kind = match kind {
        Some(Kind::Option(inner)) => return give(lua, shared, Some(inner), value),
        kind => kind,
    };
    Ok(match value {
        Loose::None => Value::Nil,
        Loose::Bool(value) => Value::Boolean(*value),
        Loose::Number(value) => Value::Number(*value),
        Loose::Text(text) => Value::String(lua.create_string(text)?),
        Loose::List(items) => {
            if let (Some(kind), [Loose::Number(x), Loose::Number(y), Loose::Number(z)]) =
                (kind, &items[..])
                && is_vector(kind)
            {
                let vector = mlua::Vector::new(*x as f32, *y as f32, *z as f32);
                return Ok(Value::Vector(vector));
            }
            let inner = match kind {
                Some(Kind::List(inner) | Kind::Array(inner, _)) => Some(&**inner),
                _ => None,
            };
            let table = lua.create_table_with_capacity(items.len(), 0)?;
            for item in items {
                table.raw_push(give(lua, shared, inner, item)?)?;
            }
            Value::Table(table)
        }
        Loose::Map(map) => {
            let table: Table = lua.create_table_with_capacity(0, map.len())?;
            for (name, item) in map {
                let inner = match kind {
                    Some(Kind::Struct(desc)) => {
                        let mut fields = desc.fields().iter();
                        fields.find(|field| field.name == *name).map(|f| &f.kind)
                    }
                    _ => None,
                };
                table.raw_set(name.as_str(), give(lua, shared, inner, item)?)?;
            }
            Value::Table(table)
        }
    })
}

fn is_vector(kind: &Kind) -> bool {
    matches!(kind, Kind::Array(inner, 3) if matches!(**inner, Kind::F64))
}

/// Text for `print`. Tables are written out, unlike in a game, because that is what a tool is
/// often for.
fn written(lua: &Lua, shared: &Shared, value: &Value) -> Result<String> {
    let mut text = match value {
        Value::Table(table) if table.metatable().is_none() => {
            match from_lua_or_nil(lua, shared, value) {
                Ok(Some(data)) => loose(data).to_string(),
                _ => show(value)?,
            }
        }
        value => show(value)?,
    };
    if text.len() > LONGEST {
        let end = (0..=LONGEST).rev().find(|&at| text.is_char_boundary(at));
        text.truncate(end.unwrap_or(0));
        text += " …";
    }
    Ok(text)
}
