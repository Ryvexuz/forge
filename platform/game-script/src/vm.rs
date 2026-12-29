//! One interpreter per script file.
//!
//! All entities with the same script share it: the file is compiled once, each entity gets its own
//! global variables, and the memory limit covers them together. Different scripts cannot reach each
//! other's tables at all.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use mlua::chunk::{ChunkMode, Compiler};
use mlua::{Error, FromLuaMulti, Function, IntoLuaMulti, Lua, LuaOptions, StdLib, Table, Value};

use crate::api;
use crate::host::EntityId;
use crate::safepoint;
use crate::shared::Shared;

/// Everything `require` can find, by path.
pub(crate) type Sources = Rc<RefCell<BTreeMap<String, Rc<str>>>>;

/// Hooks the runtime calls, in the order the documentation lists them.
pub const HOOKS: [&str; 21] = [
    "start",
    "fixed_update",
    "frame_update",
    "on_trigger_enter",
    "on_trigger_exit",
    "on_collision",
    "on_break",
    "on_joint_break",
    "on_event",
    "on_reload",
    "on_return",
    "on_destroy",
    "control",
    "client_start",
    "on_net_change",
    "on_player_joined",
    "on_player_left",
    "on_arrived",
    "on_unreachable",
    "on_link",
    "on_quit",
];

/// Built-in functions that reach outside the sandbox, or whose results differ from run to run.
/// So are `os`, `debug` and `math.randomseed`, which are never there.
pub const REMOVED: [&str; 8] = [
    "collectgarbage",
    "gcinfo",
    "getfenv",
    "setfenv",
    "loadstring",
    "newproxy",
    "_G",
    "_VERSION",
];

/// Module paths remembered per interpreter. They live outside its memory limit.
const MAX_MODULES: usize = 1_000;

/// Modules of one interpreter. `None` marks one that is still loading.
type Modules = Rc<RefCell<BTreeMap<String, Option<Value>>>>;

/// Every module path one interpreter ever asked for, also those that are missing or broken, so
/// that a reload of the module repairs the script.
type Asked = Rc<RefCell<BTreeSet<String>>>;

pub(crate) struct ScriptVm {
    pub lua: Lua,
    main: Function,
    env_meta: Table,
    require: Function,
    asked: Asked,
}

/// Compiles without running. The name puts `path:line:` in front of errors.
pub(crate) fn compile(
    lua: &Lua,
    path: &str,
    source: &str,
    env: Option<Table>,
) -> mlua::Result<Function> {
    // Text mode matters: precompiled code is not checked and could crash the interpreter.
    let chunk = lua
        .load(source)
        .set_name(format!("={path}"))
        .set_mode(ChunkMode::Text);
    #[cfg(feature = "debugger")]
    let chunk = match crate::debug::compiler(lua, path) {
        Some(compiler) => chunk.set_compiler(compiler),
        None => chunk,
    };
    let function = match env {
        Some(env) => chunk.set_environment(env).into_function(),
        None => chunk.into_function(),
    }?;
    #[cfg(feature = "debugger")]
    crate::debug::compiled(lua, path, &function)?;
    Ok(function)
}

/// Calls a function of a script from outside of all scripts.
pub(crate) fn invoke<R: FromLuaMulti>(
    lua: &Lua,
    function: &Function,
    args: impl IntoLuaMulti,
) -> mlua::Result<R> {
    #[cfg(feature = "debugger")]
    return crate::debug::call(lua, function, args);
    #[cfg(not(feature = "debugger"))]
    {
        let _ = lua;
        function.call(args)
    }
}

/// A table that finds missing names in the read-only globals.
fn new_env(lua: &Lua, meta: &Table) -> mlua::Result<Table> {
    let env = lua.create_table()?;
    env.set_metatable(Some(meta.clone()))?;
    Ok(env)
}

/// `entity` is another one for each that runs the script, so what it stands for cannot be remembered
/// with the code. Unless the compiler knows, it tries that first at every use.
///
/// Native code would round `lerp` once on processors that can multiply and add in one go, and twice
/// on others. As a plain call it gives the same number everywhere.
fn compiler() -> Compiler {
    Compiler::new()
        .set_optimization_level(1)
        .set_mutable_globals(["entity"])
        .set_disabled_builtins(["math.lerp", "vector.lerp"])
}

/// An interpreter with its limits, that knows nothing of the engine yet.
pub(crate) fn interpreter(shared: &Rc<Shared>) -> mlua::Result<Lua> {
    let libraries = StdLib::COROUTINE
        | StdLib::TABLE
        | StdLib::STRING
        | StdLib::UTF8
        | StdLib::BIT
        | StdLib::MATH
        | StdLib::BUFFER
        | StdLib::VECTOR;
    let lua = Lua::new_with(libraries, LuaOptions::default())?;
    lua.set_memory_limit(shared.limits.memory_per_script)?;
    // Level 1 keeps every line and function in tracebacks.
    lua.set_compiler(compiler().set_debug_level(1));
    #[cfg(feature = "debugger")]
    if crate::debug::listen(&lua, shared)? {
        // Level 2 also keeps the names of locals. The code is the same, except in files that
        // have breakpoints.
        lua.set_compiler(compiler().set_debug_level(2));
        // Native code keeps no values where a debugger could see them.
        lua.enable_jit(false);
    }
    safepoint::watch(&lua, shared);

    let globals = lua.globals();
    // Each file gets a `require` of ours in place of the one that comes with the interpreter.
    for name in REMOVED.into_iter().chain(["require"]) {
        globals.raw_set(name, Value::Nil)?;
    }
    Ok(lua)
}

impl ScriptVm {
    pub fn new(path: &str, sources: &Sources, shared: &Rc<Shared>) -> mlua::Result<Self> {
        let lua = interpreter(shared)?;
        api::install(&lua, shared)?;
        Self::finish(lua, path, sources)
    }

    /// Loads a script into an interpreter that has everything else already. Nothing that it has
    /// can be changed any more.
    pub fn finish(lua: Lua, path: &str, sources: &Sources) -> mlua::Result<Self> {
        let globals = lua.globals();
        let env_meta = lua.create_table()?;
        env_meta.raw_set("__index", &globals)?;
        let asked = Asked::default();
        let loader = Loader {
            sources: sources.clone(),
            modules: Modules::default(),
            asked: asked.clone(),
            env_meta: env_meta.clone(),
        };
        // Every file has its own, because `./` starts at its folder. It must not be among the
        // globals: the interpreter looks names up there once while it loads a file, and a module
        // would get the `require` of the script.
        let require = loader.function(&lua, path)?;
        // From here on every library and the globals are read-only.
        lua.sandbox(true)?;

        // Names that differ between entities are missing in this environment. The compiled code
        // therefore looks them up at run time instead of remembering one entity's values.
        let load_env = new_env(&lua, &env_meta)?;
        load_env.set_safeenv(true);
        let source = find(sources, path)?;
        let main = compile(&lua, path, &source, Some(load_env))?;
        Ok(Self {
            lua,
            main,
            env_meta,
            require,
            asked,
        })
    }

    /// Runs the body of the script for one entity and returns its global variables.
    pub fn load(&self, entity: EntityId) -> mlua::Result<Table> {
        let env = new_env(&self.lua, &self.env_meta)?;
        env.raw_set("entity", api::entity(&self.lua, entity)?)?;
        env.raw_set("require", &self.require)?;
        // The globals cannot change, so the interpreter may take its fast paths.
        env.set_safeenv(true);
        let body = self.main.deep_clone()?;
        body.set_environment(env.clone())?;
        invoke::<()>(&self.lua, &body, ())?;
        Ok(env)
    }

    /// Runs the script once, without an entity, and gives what it returns.
    pub fn run(&self) -> mlua::Result<Value> {
        let env = new_env(&self.lua, &self.env_meta)?;
        env.raw_set("require", &self.require)?;
        env.set_safeenv(true);
        let body = self.main.deep_clone()?;
        body.set_environment(env)?;
        invoke(&self.lua, &body, ())
    }

    /// Whether the script has asked for `path` with `require`.
    pub fn uses(&self, path: &str) -> bool {
        self.asked.borrow().contains(path)
    }
}

fn find(sources: &Sources, path: &str) -> mlua::Result<Rc<str>> {
    sources
        .borrow()
        .get(path)
        .cloned()
        .ok_or_else(|| Error::runtime(format!("there is no script `{path}`")))
}

/// Finds modules among the scripts the game provided. There is no way to the file system.
#[derive(Clone)]
struct Loader {
    sources: Sources,
    modules: Modules,
    asked: Asked,
    env_meta: Table,
}

impl Loader {
    /// The `require` function for code in the file `from`.
    fn function(self, lua: &Lua, from: &str) -> mlua::Result<Function> {
        let from = from.to_owned();
        lua.create_function(move |lua, name: String| self.load(lua, &from, &name))
    }

    fn load(&self, lua: &Lua, from: &str, name: &str) -> mlua::Result<Value> {
        let path = required_path(from, name)
            .ok_or_else(|| Error::runtime(format!("`{name}` leads out of the project")))?;
        let mut asked = self.asked.borrow_mut();
        if asked.len() < MAX_MODULES {
            asked.insert(path.clone());
        }
        drop(asked);
        match self.modules.borrow().get(&path) {
            Some(Some(module)) => return Ok(module.clone()),
            Some(None) => {
                return Err(Error::runtime(format!(
                    "`{path}` requires itself in a circle"
                )));
            }
            None => {}
        }
        let source = find(&self.sources, &path)?;
        self.modules.borrow_mut().insert(path.clone(), None);
        let module = self.run(lua, &path, &source);
        match &module {
            Ok(value) => self.modules.borrow_mut().insert(path, Some(value.clone())),
            Err(_) => self.modules.borrow_mut().remove(&path),
        };
        module
    }

    fn run(&self, lua: &Lua, path: &str, source: &str) -> mlua::Result<Value> {
        let env = new_env(lua, &self.env_meta)?;
        env.raw_set("require", self.clone().function(lua, path)?)?;
        env.set_safeenv(true);
        let value: Value = invoke(lua, &compile(lua, path, source, Some(env))?, ())?;
        if value.is_nil() {
            return Err(Error::runtime(format!(
                "module `{path}` must return a value"
            )));
        }
        Ok(value)
    }
}

/// The path of the module that `require(name)` finds in the script `from`, or `None` if it leads out
/// of the project. Whether there is such a file is another question.
pub fn required_path(from: &str, name: &str) -> Option<String> {
    module_path(from.rsplit_once('/').map_or("", |(folder, _)| folder), name)
}

/// The modules that a script names in `require("…")`, by their paths and each once. A name that is
/// put together while the script runs is not known.
pub fn requires(from: &str, source: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut rest = source;
    // The word before, and whether it belongs to a table, as in `loader.require`.
    let (mut asked, mut member) = (false, false);
    while let Some(c) = rest.chars().next() {
        if let Some(comment) = rest.strip_prefix("--") {
            let end = match long_text(comment) {
                Some((_, length)) => length,
                None => comment.find('\n').unwrap_or(comment.len()),
            };
            rest = &comment[end..];
        } else if c.is_ascii_alphabetic() || c == '_' {
            let other = |c: char| !(c.is_ascii_alphanumeric() || c == '_');
            let (word, after) = rest.split_at(rest.find(other).unwrap_or(rest.len()));
            asked = word == "require" && !member;
            member = false;
            rest = after;
        } else if let Some((text, length)) = short_text(rest).or_else(|| long_text(rest)) {
            let path = asked.then(|| required_path(from, text)).flatten();
            if let Some(path) = path.filter(|path| !paths.contains(path)) {
                paths.push(path);
            }
            (asked, member) = (false, false);
            rest = &rest[length..];
        } else {
            asked &= c == '(' || c.is_whitespace();
            member = c == '.' || c == ':' || (member && c.is_whitespace());
            rest = &rest[c.len_utf8()..];
        }
    }
    paths
}

/// What is between the quotes that `rest` begins with, and how long it is with them.
fn short_text(rest: &str) -> Option<(&str, usize)> {
    let quote = rest
        .chars()
        .next()
        .filter(|c| matches!(c, '"' | '\'' | '`'))?;
    let mut escaped = false;
    for (at, c) in rest.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '\n' if quote != '`' => return Some((&rest[1..at], at)),
            c if c == quote => return Some((&rest[1..at], at + 1)),
            _ => {}
        }
    }
    Some((&rest[1..], rest.len()))
}

/// The same for `[[text]]` and `[=[text]=]`.
fn long_text(rest: &str) -> Option<(&str, usize)> {
    let inside = rest.strip_prefix('[')?;
    let level = inside.len() - inside.trim_start_matches('=').len();
    let inside = inside[level..].strip_prefix('[')?;
    let end = format!("]{}]", "=".repeat(level));
    let length = inside.find(&end);
    let text = &inside[..length.unwrap_or(inside.len())];
    let all = level + 2 + text.len() + length.map_or(0, |_| end.len());
    Some((text, all))
}

/// `./x` and `../x` start at the folder of the file that asks, everything else at the project.
pub(crate) fn module_path(folder: &str, name: &str) -> Option<String> {
    let relative = name.starts_with("./") || name.starts_with("../");
    let mut parts: Vec<&str> = match relative {
        true => folder.split('/').filter(|part| !part.is_empty()).collect(),
        false => Vec::new(),
    };
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    let mut path = parts.join("/");
    if !path.ends_with(".luau") {
        path.push_str(".luau");
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::{module_path, requires};

    #[test]
    fn finds_what_a_script_requires() {
        let script = r#"
            -- require("./comment")
            --[[ require("./long") ]]
            local a = require("./lib/plan")
            local b = require "scripts/lib/panels"
            local again = require ( './lib/plan.luau' )
            local c = require([[../shared/dice]])
            local text = "require('./text')"
            loader.require("./member")
            loader:require("./method")
            require(name .. "./made")
            local open = "never ends
            local last = require("../../outside")
        "#;
        let paths = [
            "scripts/lib/plan.luau",
            "scripts/lib/panels.luau",
            "shared/dice.luau",
        ];
        assert_eq!(requires("scripts/rules.luau", script), paths);
        assert_eq!(requires("a.luau", "require"), [""; 0]);
        assert_eq!(requires("a.luau", "require('b"), ["b.luau"]);
        assert_eq!(requires("a.luau", "--[==[ \u{e9}"), [""; 0]);
    }

    #[test]
    fn module_paths_stay_in_the_project() {
        let find = |folder, name| module_path(folder, name);
        assert_eq!(find("scripts", "./a").as_deref(), Some("scripts/a.luau"));
        assert_eq!(
            find("scripts/x", "../a.luau").as_deref(),
            Some("scripts/a.luau")
        );
        assert_eq!(find("scripts/x", "lib/a").as_deref(), Some("lib/a.luau"));
        assert_eq!(find("", "./a").as_deref(), Some("a.luau"));
        assert_eq!(find("scripts", "../../a"), None);
        assert_eq!(find("scripts", "a/../../b"), None);
    }
}
