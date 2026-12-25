//! One interpreter per script file.
//!
//! All entities with the same script share it: the file is compiled once, each entity gets its own
//! global variables, and the memory limit covers them together. Different scripts cannot reach each
//! other's tables at all.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use mlua::chunk::{ChunkMode, Compiler};
use mlua::{Error, Function, Lua, LuaOptions, StdLib, Table, Value};

use crate::api;
use crate::host::EntityId;
use crate::shared::Shared;

/// Everything `require` can find, by path.
pub(crate) type Sources = Rc<RefCell<BTreeMap<String, Rc<str>>>>;

/// Hooks the runtime calls, in the order the documentation lists them.
pub(crate) const HOOKS: [&str; 21] = [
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
const REMOVED: [&str; 9] = [
    "require", // The one that comes with the interpreter. Each file gets ours.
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
    match env {
        Some(env) => chunk.set_environment(env).into_function(),
        None => chunk.into_function(),
    }
}

/// A table that finds missing names in the read-only globals.
fn new_env(lua: &Lua, meta: &Table) -> mlua::Result<Table> {
    let env = lua.create_table()?;
    env.set_metatable(Some(meta.clone()))?;
    Ok(env)
}

impl ScriptVm {
    pub fn new(path: &str, sources: &Sources, shared: &Rc<Shared>) -> mlua::Result<Self> {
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
        lua.set_compiler(Compiler::new().set_optimization_level(1).set_debug_level(1));
        let watch = shared.clone();
        lua.set_interrupt(move |lua| watch.safepoint(lua));

        let globals = lua.globals();
        for name in REMOVED {
            globals.raw_set(name, Value::Nil)?;
        }
        api::install(&lua, shared)?;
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
        body.call::<()>(())?;
        Ok(env)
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
        let folder = from
            .rsplit_once('/')
            .map_or("", |(folder, _)| folder)
            .to_owned();
        lua.create_function(move |lua, name: String| self.load(lua, &folder, &name))
    }

    fn load(&self, lua: &Lua, folder: &str, name: &str) -> mlua::Result<Value> {
        let path = module_path(folder, name)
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
        let value: Value = compile(lua, path, source, Some(env))?.call(())?;
        if value.is_nil() {
            return Err(Error::runtime(format!(
                "module `{path}` must return a value"
            )));
        }
        Ok(value)
    }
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
    use super::module_path;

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
