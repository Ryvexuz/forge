//! Stops scripts in the middle of a line's work, for the editor.
//!
//! Only with the feature `debugger`, which games that are given to players are built without.
//!
//! A script that reaches a breakpoint calls the function that [`Debugger::on_stop`] was given, from
//! where it is, and goes on when that returns. Until then the step of the game is not over. Whoever
//! wants to do something else meanwhile, such as drawing, runs the game on a stack of its own.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::{CStr, c_char, c_int};
use std::rc::Rc;
use std::time::Instant;

use mlua::chunk::Compiler;
use mlua::ffi::{self, lua_State};
use mlua::{Error, FromLuaMulti, Function, IntoLuaMulti, Lua, MultiValue, Thread, Value};

use crate::host::LogLevel;
use crate::shared::Shared;

/// How many entries of a table are listed.
const MAX_ENTRIES: usize = 1_000;
/// How much of a text is shown.
const MAX_TEXT: usize = 300;
/// A function of Luau has at most 200 locals, and an expression needs some itself.
const MAX_NAMES: usize = 150;
/// Room on a stack for what is done here, without what depends on [`MAX_NAMES`].
const ROOM: c_int = 40;

/// A line at which scripts stop.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Breakpoint {
    /// Counted from 1. A line without code stands for the next one that has some.
    pub line: u32,
    /// Counts only where this expression is neither `false` nor `nil`.
    pub condition: Option<String>,
    /// So many passes go by before it does anything.
    pub skip: u32,
    /// Writes this to the log instead of stopping. What is between braces is worked out, as in a
    /// text in backticks.
    pub log: Option<String>,
    /// It does nothing for now.
    pub off: bool,
}

/// What happens after a stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Go {
    /// Until the next breakpoint.
    On,
    /// To the next line, without looking into functions that are called.
    Over,
    /// To the next line, wherever it is.
    Into,
    /// To the function that called this one.
    Out,
}

/// Why a script stands still.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    Breakpoint,
    Step,
    /// Somebody wanted to see what runs, wherever that is.
    Pause,
    /// The script fails here. It is stopped when it goes on.
    Error(String),
    /// The condition of a breakpoint cannot be told.
    Condition(String),
}

/// A function that is running, or waits for one that it called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// The path of the script or module.
    pub file: String,
    /// Counted from 1.
    pub line: u32,
    /// `None` for the body of a file and for functions without a name.
    pub function: Option<String>,
    level: c_int,
}

/// A value under its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub name: String,
    pub text: String,
    /// The kind of it, such as `table`.
    pub kind: String,
    /// What [`Stop::inside`] wants to have for what it is made of, if there is something.
    pub inside: Option<Inside>,
    /// Where it is kept, for [`Stop::set`].
    pub slot: Option<Slot>,
}

impl Shown {
    /// Luau code for the value, if it is short.
    pub fn code(&self) -> Option<String> {
        match self.kind.as_str() {
            "nil" | "boolean" | "number" => Some(self.text.clone()),
            "string" if !self.text.ends_with('…') => Some(self.text.clone()),
            "vector" => Some(format!("vector.create({})", self.text)),
            _ => None,
        }
    }
}

/// A place that a value can be put into, until the script goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot(Kept);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kept {
    /// The local with this number at a level of the stack.
    Local(c_int, c_int),
    /// The same for what is declared around the function.
    Outer(c_int, c_int),
    /// Under a key of a table or an entity, both in the registry.
    Entry(c_int, c_int),
}

/// Something that can be looked into, until the script goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Inside(c_int);

type OnStop = Rc<dyn Fn(&mut Stop<'_>) -> Go>;

/// What an editor wants to know of the scripts of a game.
#[derive(Default)]
pub struct Debugger {
    breakpoints: RefCell<BTreeMap<String, Vec<Breakpoint>>>,
    /// Counts what happened to `breakpoints`.
    changes: Cell<u64>,
    /// How often scripts came by breakpoints, by the file and the line that was asked for.
    passes: RefCell<BTreeMap<String, BTreeMap<u32, u32>>>,
    at_errors: Cell<bool>,
    on_stop: RefCell<Option<OnStop>>,
    step: Cell<Option<Step>>,
    /// An expression of the editor runs, or a script stands still already.
    busy: Cell<bool>,
    /// The error that somebody has seen already. It passes through all that called what failed.
    told: RefCell<Option<String>>,
}

#[derive(Clone, Copy)]
struct Step {
    go: Go,
    thread: *mut lua_State,
    depth: c_int,
    line: c_int,
    /// In a task, which goes on after other scripts have run.
    in_task: bool,
}

impl Step {
    /// To wherever a script runs next.
    const ANYWHERE: Self = Self {
        go: Go::Into,
        thread: std::ptr::null_mut(),
        depth: 0,
        line: 0,
        in_task: true,
    };

    fn is_anywhere(&self) -> bool {
        self.thread.is_null()
    }
}

impl Debugger {
    /// Who is asked when a script stops. Without anybody, none does.
    pub fn on_stop(&self, ask: impl Fn(&mut Stop<'_>) -> Go + 'static) {
        self.on_stop.replace(Some(Rc::new(ask)));
    }

    /// From now on no script stops.
    pub fn let_go(&self) {
        self.on_stop.replace(None);
        self.step.set(None);
    }

    /// Takes the place of all breakpoints in a file.
    pub fn set_breakpoints(&self, file: &str, list: Vec<Breakpoint>) {
        let mut all = self.breakpoints.borrow_mut();
        let before = all.get(file).map_or(&[][..], Vec::as_slice);
        if before == list {
            return;
        }
        // One that is as it was goes on counting.
        if let Some(passes) = self.passes.borrow_mut().get_mut(file) {
            passes.retain(|line, _| {
                let mut same = before.iter().filter(|one| one.line == *line);
                same.any(|one| list.contains(one))
            });
        }
        if list.is_empty() {
            all.remove(file);
        } else {
            all.insert(file.to_owned(), list);
        }
        self.changes.set(self.changes.get() + 1);
    }

    /// Takes away those in all other files.
    pub fn clear_breakpoints_but(&self, keep: impl Fn(&str) -> bool) {
        let mut all = self.breakpoints.borrow_mut();
        let before = all.len();
        all.retain(|file, _| keep(file));
        if all.len() != before {
            self.changes.set(self.changes.get() + 1);
        }
    }

    /// Whether a script stops where it makes a mistake that ends it.
    pub fn stop_at_errors(&self, stop: bool) {
        self.at_errors.set(stop);
    }

    /// Stops at the next line that any script comes to.
    pub fn pause(&self) {
        self.step.set(Some(Step::ANYWHERE));
        self.changes.set(self.changes.get() + 1);
    }

    /// How often scripts came by a breakpoint, where its condition was true.
    pub fn passes(&self, file: &str, line: u32) -> u32 {
        let all = self.passes.borrow();
        all.get(file)
            .and_then(|lines| lines.get(&line))
            .map_or(0, |count| *count)
    }

    /// Counts one more.
    fn pass(&self, file: &str, line: u32) -> u32 {
        let mut all = self.passes.borrow_mut();
        if !all.contains_key(file) {
            all.insert(file.to_owned(), BTreeMap::new());
        }
        let Some(lines) = all.get_mut(file) else {
            return 0;
        };
        let count = lines.entry(line).or_default();
        *count = count.saturating_add(1);
        *count
    }

    fn is_pausing(&self) -> bool {
        self.step.get().is_some_and(|step| step.is_anywhere())
    }

    pub(crate) fn changes(&self) -> u64 {
        self.changes.get()
    }

    /// Another call into a script begins, so stepping through the one before is over.
    pub(crate) fn enter(&self) {
        self.told.replace(None);
        if self.step.get().is_some_and(|step| !step.in_task) {
            self.step.set(None);
        }
    }

    fn is_deaf(&self) -> bool {
        self.busy.get() || self.on_stop.borrow().is_none()
    }
}

/// A compiled file of an interpreter.
struct Chunk {
    file: String,
    /// Its place in the registry of the interpreter.
    function: c_int,
    /// Lines that breakpoints are for, and where they are.
    set: Vec<(u32, c_int)>,
    /// Every line with code, while somebody steps through the scripts.
    armed: Vec<c_int>,
}

/// What an interpreter knows of the debugger.
pub(crate) struct Watched {
    debugger: Rc<Debugger>,
    shared: Rc<Shared>,
    chunks: RefCell<Vec<Chunk>>,
    seen: Cell<u64>,
    /// Whether `armed` is in use.
    armed: Cell<bool>,
}

/// Lets an interpreter that has not compiled anything so far listen to the debugger, if there is one.
pub(crate) fn listen(lua: &Lua, shared: &Rc<Shared>) -> mlua::Result<bool> {
    let Some(debugger) = shared.debugger.borrow().clone() else {
        return Ok(false);
    };
    lua.set_app_data(Rc::new(Watched {
        seen: Cell::new(debugger.changes()),
        armed: Cell::new(debugger.is_pausing()),
        debugger,
        shared: shared.clone(),
        chunks: RefCell::default(),
    }));
    // SAFETY: the callbacks have the types that Luau wants and live as long as the program.
    unsafe {
        lua.exec_raw::<()>((), |state| {
            let callbacks = ffi::lua_callbacks(state);
            (*callbacks).debugbreak = Some(at_breakpoint);
        })?;
    }
    Ok(true)
}

/// How a file with breakpoints is compiled. Otherwise locals that never change are not there, and
/// others are gone after the last line that needs them. The code is slower and does the same.
pub(crate) fn compiler(lua: &Lua, file: &str) -> Option<Compiler> {
    let watched = watched(lua)?;
    let asked = watched.debugger.breakpoints.borrow().contains_key(file);
    asked.then(|| Compiler::new().set_optimization_level(0).set_debug_level(2))
}

/// Remembers a file that was compiled, and sets its breakpoints.
pub(crate) fn compiled(lua: &Lua, file: &str, function: &Function) -> mlua::Result<()> {
    let Some(watched) = watched(lua) else {
        return Ok(());
    };
    let place = Cell::new(0);
    // SAFETY: the function is at the top of the stack.
    unsafe { lua.exec_raw::<()>(function, |state| place.set(ffi::lua_ref(state, -1)))? };
    let mut chunk = Chunk {
        file: file.to_owned(),
        function: place.get(),
        set: Vec::new(),
        armed: Vec::new(),
    };
    // SAFETY: there is room for one more value, and the registry has the function.
    unsafe {
        lua.exec_raw::<()>((), |state| {
            set(state, &watched.debugger, &mut chunk, watched.armed.get());
        })?
    };
    watched.chunks.borrow_mut().push(chunk);
    Ok(())
}

/// Sets the breakpoints of an interpreter anew if they changed.
pub(crate) fn refresh(lua: &Lua) -> mlua::Result<()> {
    let Some(watched) = watched(lua).filter(|w| w.seen.get() != w.debugger.changes()) else {
        return Ok(());
    };
    if watched.debugger.is_pausing() {
        watched.armed.set(true);
    }
    // SAFETY: there is room for one more value.
    unsafe { lua.exec_raw::<()>((), |state| watched.set(state)) }
}

fn watched(lua: &Lua) -> Option<Rc<Watched>> {
    lua.app_data_ref::<Rc<Watched>>().map(|all| all.clone())
}

/// # Safety
/// The state has to be one of an interpreter that lives, and `Lua` made it.
unsafe fn watched_by(state: *mut lua_State) -> Option<Rc<Watched>> {
    // SAFETY: the caller says so, and the reference ends with this function.
    watched(unsafe { Lua::get_or_init_from_ptr(state) })
}

/// Puts the breakpoints into the code of a file.
///
/// # Safety
/// The registry has to hold the function of the chunk, and the stack needs room for a value.
unsafe fn set(state: *mut lua_State, debugger: &Debugger, chunk: &mut Chunk, all_lines: bool) {
    // SAFETY: the caller says so. The value is a function made of Luau code.
    unsafe {
        ffi::lua_rawgeti(state, ffi::LUA_REGISTRYINDEX, chunk.function.into());
        let old = chunk.set.drain(..).map(|(_, line)| line);
        for line in old.chain(chunk.armed.drain(..)) {
            ffi::lua_breakpoint(state, -1, line, 0);
        }
        // Luau can also tell of every instruction, but not once a function runs already.
        if all_lines {
            // It gives the next line with code.
            let next = |after: &c_int| Some(ffi::lua_breakpoint(state, -1, after + 1, 1));
            let lines = std::iter::successors(next(&0), next);
            chunk.armed.extend(lines.take_while(|line| *line > 0));
        }
        let all = debugger.breakpoints.borrow();
        let list = all.get(&chunk.file).into_iter().flatten();
        for breakpoint in list.filter(|one| !one.off) {
            let asked = c_int::try_from(breakpoint.line).unwrap_or(c_int::MAX);
            let line = ffi::lua_breakpoint(state, -1, asked, 1);
            if line > 0 {
                chunk.set.push((breakpoint.line, line));
            }
        }
        ffi::lua_pop(state, 1);
    }
}

impl Watched {
    /// # Safety
    /// The state has to belong to this interpreter and to have room for a value.
    unsafe fn set(&self, state: *mut lua_State) {
        self.seen.set(self.debugger.changes());
        for chunk in self.chunks.borrow_mut().iter_mut() {
            // SAFETY: the function is in the registry since the chunk was made.
            unsafe { set(state, &self.debugger, chunk, self.armed.get()) };
        }
    }

    /// The breakpoints that a line of a file is there for.
    fn at(&self, file: &str, line: c_int) -> Vec<Breakpoint> {
        let chunks = self.chunks.borrow();
        let asked: Vec<u32> = (chunks.iter().filter(|chunk| chunk.file == file))
            .flat_map(|chunk| chunk.set.iter())
            .filter(|(_, place)| *place == line)
            .map(|(asked, _)| *asked)
            .collect();
        let all = self.debugger.breakpoints.borrow();
        (all.get(file).into_iter().flatten())
            .filter(|one| !one.off && asked.contains(&one.line))
            .cloned()
            .collect()
    }

    /// Whether some file has a breakpoint in this line.
    fn has(&self, line: c_int) -> bool {
        let chunks = self.chunks.borrow();
        let mut set = chunks.iter().flat_map(|chunk| chunk.set.iter());
        set.any(|(_, place)| *place == line)
    }

    /// A script comes to a line that has a breakpoint, or that somebody stepped to.
    ///
    /// # Safety
    /// The state has to be the one that runs.
    unsafe fn hit(&self, state: *mut lua_State, stepped: Option<Why>) {
        // SAFETY: the caller says so.
        unsafe {
            let Some((file, line)) = place(state, 0) else {
                return;
            };
            let mut why = stepped;
            for breakpoint in self.at(&file, line) {
                let condition = breakpoint.condition.filter(|text| !text.trim().is_empty());
                let holds = condition.map_or(Ok(true), |condition| {
                    self.with(state, |stop| stop.is_true(&condition), Why::Breakpoint)
                });
                match holds {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(problem) => {
                        why = Some(Why::Condition(problem));
                        continue;
                    }
                }
                if self.debugger.pass(&file, breakpoint.line) <= breakpoint.skip {
                    continue;
                }
                let Some(log) = breakpoint.log else {
                    why = Some(Why::Breakpoint);
                    continue;
                };
                match self.with(state, |stop| stop.filled(&log), Why::Breakpoint) {
                    // Steps that are repeated for a player far away have said it already.
                    Ok(_) if self.shared.is_replay() => {}
                    Ok(text) => {
                        let text = format!("{file}:{line}: {text}");
                        // Without a game nobody reads it.
                        let _ = self.shared.host(|host| host.log(LogLevel::Info, &text));
                    }
                    Err(problem) => why = Some(Why::Condition(problem)),
                }
            }
            if let Some(why) = why {
                self.stop(state, why);
            }
        }
    }

    /// Asks what comes next, while the script stands still.
    ///
    /// # Safety
    /// The state has to be the one that runs, or one that just failed.
    unsafe fn stop(&self, state: *mut lua_State, why: Why) {
        let Some(ask) = self.debugger.on_stop.borrow().clone() else {
            return;
        };
        self.debugger.step.set(None);
        // What failed goes nowhere from here.
        let failed = matches!(why, Why::Error(_));
        // SAFETY: the caller says so.
        let go = unsafe { self.with(state, |stop| ask(stop), why) };
        // SAFETY: see above.
        unsafe {
            let stepping = go != Go::On && !failed && self.debugger.on_stop.borrow().is_some();
            if stepping {
                self.debugger.step.set(Some(Step {
                    go,
                    thread: state,
                    depth: ffi::lua_stackdepth(state),
                    line: info(state, 0, c"l").map_or(0, |frame| frame.currentline),
                    in_task: ffi::lua_mainthread(state) != state,
                }));
            }
            let armed = self.armed.replace(stepping);
            if armed != stepping || self.seen.get() != self.debugger.changes() {
                ffi::lua_rawcheckstack(state, 1);
                self.set(state);
            }
        }
    }

    /// Lets `run` look at a script. It costs the script nothing: neither time nor memory nor work.
    ///
    /// # Safety
    /// The state has to be the one that runs, or one that just failed.
    unsafe fn with<R>(
        &self,
        state: *mut lua_State,
        run: impl FnOnce(&mut Stop<'_>) -> R,
        why: Why,
    ) -> R {
        let began = Instant::now();
        // SAFETY: the interpreter lives, because it runs.
        let lua = unsafe { Lua::get_or_init_from_ptr(state) };
        // Then nothing that is allocated here fails, which would leave through Rust code.
        let limit = lua.set_memory_limit(0);
        self.debugger.busy.set(true);
        // SAFETY: the stack gets the room that is needed, and is as before at the end.
        let done = unsafe {
            ffi::lua_rawcheckstack(state, ROOM + 2 * MAX_NAMES as c_int);
            let top = ffi::lua_gettop(state);
            let desk = ffi::lua_newthread(state);
            ffi::lua_rawcheckstack(desk, ROOM + 2 * MAX_NAMES as c_int);
            let mut stop = Stop {
                watched: self,
                state,
                desk,
                why,
                held: Vec::new(),
            };
            let done = run(&mut stop);
            for place in std::mem::take(&mut stop.held) {
                ffi::lua_unref(state, place);
            }
            ffi::lua_settop(state, top);
            done
        };
        self.debugger.busy.set(false);
        if limit.is_ok() {
            // Nothing is allocated by this, so it cannot fail.
            let _ = lua.set_memory_limit(self.shared.limits.memory_per_script);
        }
        self.shared.forget_time(began.elapsed());
        done
    }
}

/// The file and line of a level of the stack, if Luau code runs there.
///
/// # Safety
/// The state has to be valid.
unsafe fn place(state: *mut lua_State, level: c_int) -> Option<(String, c_int)> {
    // SAFETY: the caller says so.
    let frame = unsafe { info(state, level, c"sl") }?;
    // SAFETY: Luau filled in the source, which lives as long as the function.
    let source = unsafe { text_of(frame.source) }?;
    let file = source.strip_prefix('=')?;
    (frame.currentline > 0).then(|| (file.to_owned(), frame.currentline))
}

/// # Safety
/// The state has to be valid.
unsafe fn info(state: *mut lua_State, level: c_int, what: &CStr) -> Option<ffi::lua_Debug> {
    // SAFETY: all of it are numbers and pointers, for which zero is a value.
    let mut frame: ffi::lua_Debug = unsafe { std::mem::zeroed() };
    // SAFETY: the pointers are valid.
    let there = unsafe { ffi::lua_getinfo(state, level, what.as_ptr(), &mut frame) };
    (there != 0).then_some(frame)
}

/// # Safety
/// The pointer has to be null or a text that ends with zero.
unsafe fn text_of(text: *const c_char) -> Option<String> {
    (!text.is_null()).then(|| {
        // SAFETY: the caller says so.
        let text = unsafe { CStr::from_ptr(text) };
        text.to_string_lossy().into_owned()
    })
}

/// The text at a place of the stack, which has to be one.
///
/// # Safety
/// The state has to be valid and to have a text at the index.
unsafe fn string(state: *mut lua_State, index: c_int) -> String {
    let mut length = 0;
    // SAFETY: the text lives as long as it is on the stack.
    unsafe {
        let start = ffi::lua_tolstring(state, index, &mut length);
        if start.is_null() {
            return String::new();
        }
        String::from_utf8_lossy(std::slice::from_raw_parts(start.cast(), length)).into_owned()
    }
}

/// The instruction that a breakpoint replaced is about to run.
unsafe extern "C-unwind" fn at_breakpoint(state: *mut lua_State, _: *mut ffi::lua_Debug) {
    // SAFETY: Luau calls this from the state that runs, and `listen` came before.
    unsafe {
        let Some(watched) = watched_by(state).filter(|w| !w.debugger.busy.get()) else {
            return;
        };
        let step = watched.debugger.step.get();
        if watched.armed.get() && step.is_none() {
            // What was stepped through is over.
            watched.armed.set(false);
            ffi::lua_rawcheckstack(state, 1);
            watched.set(state);
        }
        if watched.debugger.is_deaf() {
            return;
        }
        let line = info(state, 0, c"l").map_or(0, |frame| frame.currentline);
        let there = step.is_some_and(|step| step.is_over(state, line));
        if there || watched.has(line) {
            let why = step.filter(|_| there).map(|step| match step.is_anywhere() {
                true => Why::Pause,
                false => Why::Step,
            });
            watched.hit(state, why);
        }
    }
}

impl Step {
    /// Whether the way to go ends here.
    ///
    /// # Safety
    /// The state has to be the one that runs.
    unsafe fn is_over(&self, state: *mut lua_State, line: c_int) -> bool {
        // SAFETY: the caller says so.
        let depth = unsafe { ffi::lua_stackdepth(state) };
        let same = state == self.thread;
        let above = same && depth < self.depth;
        match self.go {
            Go::On => false,
            Go::Out => above,
            Go::Over => above || (same && depth == self.depth && line != self.line),
            Go::Into => !same || depth != self.depth || line != self.line,
        }
    }
}

/// Calls a function of a script. Where it fails, it can be looked at before its stack is gone.
pub(crate) fn call<R: FromLuaMulti>(
    lua: &Lua,
    function: &Function,
    args: impl IntoLuaMulti,
) -> mlua::Result<R> {
    if !watched(lua).is_some_and(|w| w.debugger.at_errors.get() && !w.debugger.is_deaf()) {
        return function.call(args);
    }
    let mut args = args.into_lua_multi(lua)?;
    args.push_front(Value::Function(function.clone()));
    let status = Cell::new(ffi::LUA_OK);
    // SAFETY: the stack holds the function and what it gets, and has room for one more value.
    let left: MultiValue = unsafe {
        lua.exec_raw(args, |state| {
            let count = ffi::lua_gettop(state);
            ffi::lua_pushcfunction(state, at_error);
            ffi::lua_insert(state, 1);
            status.set(ffi::lua_pcall(state, count - 1, ffi::LUA_MULTRET, 1));
            ffi::lua_remove(state, 1);
        })?
    };
    match status.get() {
        ffi::LUA_OK => R::from_lua_multi(left, lua),
        status => Err(caught(status, left)),
    }
}

/// Handles an error as `mlua` does, after somebody has looked at it.
unsafe extern "C-unwind" fn at_error(state: *mut lua_State) -> c_int {
    // SAFETY: Luau calls this with the error, above what failed.
    unsafe {
        failed(state);
        if ffi::lua_type(state, -1) != ffi::LUA_TUSERDATA {
            let text = ffi::luaL_tolstring(state, -1, std::ptr::null_mut());
            ffi::luaL_traceback(state, state, text, 0);
        }
    }
    1
}

/// Stops where a script made a mistake, which is at the top of the stack.
///
/// # Safety
/// The state has to be one that just failed.
unsafe fn failed(state: *mut lua_State) {
    // SAFETY: the caller says so.
    unsafe {
        let Some(watched) = watched_by(state)
            .filter(|watched| watched.debugger.at_errors.get() && !watched.debugger.is_deaf())
        else {
            return;
        };
        let text = watched.with(state, |stop| stop.top(), Why::Step);
        // The rest is where, which can be seen.
        let text = text.lines().next().unwrap_or_default();
        let text = text.strip_prefix("runtime error: ").unwrap_or(text);
        let text = text.to_owned();
        let known = |told: &String| !told.is_empty() && text.contains(told.as_str());
        if watched.debugger.told.borrow().as_ref().is_some_and(known) {
            return;
        }
        watched.debugger.told.replace(Some(text.clone()));
        watched.stop(state, Why::Error(text));
    }
}

/// Lets a task go on. Where it fails, it can be looked at as well: `mlua` empties its stack first.
pub(crate) fn resume(thread: &Thread, args: Vec<Value>) -> mlua::Result<MultiValue> {
    let args = MultiValue::from_vec(args);
    let lua = thread.weak_lua().upgrade();
    if !watched(&lua).is_some_and(|w| w.debugger.at_errors.get() && !w.debugger.is_deaf()) {
        return thread.resume(args);
    }
    let task = thread.state();
    let status = Cell::new(ffi::LUA_OK);
    // SAFETY: `thread` keeps the task alive, which waits or has not begun, because nothing else is
    // given to the runtime as one. Both stacks get room for what is moved between them.
    let left: MultiValue = unsafe {
        lua.exec_raw(args, |state| {
            let count = ffi::lua_gettop(state);
            ffi::lua_rawcheckstack(task, count);
            ffi::lua_xmove(state, task, count);
            let ended = ffi::lua_resume_(task, state, count);
            status.set(ended);
            if matches!(ended, ffi::LUA_OK | ffi::LUA_YIELD) {
                let count = ffi::lua_gettop(task);
                ffi::lua_rawcheckstack(state, count);
                ffi::lua_xmove(task, state, count);
                return;
            }
            failed(task);
            ffi::lua_xmove(task, state, 1);
            if ended != ffi::LUA_ERRMEM && ffi::lua_type(state, -1) != ffi::LUA_TUSERDATA {
                let text = ffi::luaL_tolstring(state, -1, std::ptr::null_mut());
                ffi::luaL_traceback(state, task, text, 0);
                ffi::lua_insert(state, 1);
            }
        })?
    };
    match status.get() {
        ffi::LUA_OK | ffi::LUA_YIELD => Ok(left),
        status => Err(caught(status, left)),
    }
}

/// The error that a protected call left.
fn caught(status: c_int, mut left: MultiValue) -> Error {
    match left.pop_front().unwrap_or(Value::Nil) {
        Value::Error(error) => *error,
        error => {
            let text = match &error {
                Value::String(text) => text.to_string_lossy(),
                other => format!("{other:?}"),
            };
            match status {
                ffi::LUA_ERRMEM => Error::MemoryError(text),
                _ => Error::RuntimeError(text),
            }
        }
    }
}

/// A script that stands still.
pub struct Stop<'a> {
    watched: &'a Watched,
    state: *mut lua_State,
    /// A stack to work on, so that the one of the script stays as it is.
    desk: *mut lua_State,
    why: Why,
    /// Values in the registry that have to be let go.
    held: Vec<c_int>,
}

impl Stop<'_> {
    pub fn why(&self) -> &Why {
        &self.why
    }

    /// The entity whose script it is.
    pub fn entity(&self) -> crate::host::EntityId {
        self.watched.shared.entity.get()
    }

    /// What that entity is called.
    pub fn name(&self) -> String {
        let shared = &self.watched.shared;
        let name = shared.host(|host| host.name(shared.entity.get()));
        name.ok()
            .flatten()
            .unwrap_or_else(|| format!("#{}", self.entity()))
    }

    /// The functions that are running, the innermost first. In a task these are the ones of the task.
    pub fn frames(&self) -> Vec<Frame> {
        // SAFETY: the script stands still while this lives, so its stack is as Luau left it.
        unsafe {
            let depth = ffi::lua_stackdepth(self.state);
            (0..depth)
                .filter_map(|level| {
                    let (file, line) = place(self.state, level)?;
                    let named = info(self.state, level, c"n")?;
                    Some(Frame {
                        file,
                        line: line.unsigned_abs(),
                        function: text_of(named.name).filter(|name| !name.is_empty()),
                        level,
                    })
                })
                .collect()
        }
    }

    /// What the function itself declared up to where it is, and what it was given.
    pub fn locals(&mut self, frame: &Frame) -> Vec<Shown> {
        // SAFETY: the values are moved to the desk, where `take` finds them.
        unsafe {
            let names = self.push_locals(frame);
            self.take(names, |n| Kept::Local(frame.level, n))
        }
    }

    /// What the function uses of what is declared around it.
    pub fn outer(&mut self, frame: &Frame) -> Vec<Shown> {
        // SAFETY: as above.
        unsafe {
            let names = self.push_outer(frame);
            self.take(names, |n| Kept::Outer(frame.level, n))
        }
    }

    /// The global variables of the script, without its functions.
    pub fn globals(&mut self, frame: &Frame) -> Vec<Shown> {
        // SAFETY: the environment of a function is a table.
        unsafe {
            if !self.push_function(frame) {
                return Vec::new();
            }
            ffi::lua_getfenv(self.desk, -1);
            let mut all = self.entries(false);
            ffi::lua_pop(self.desk, 2);
            all.retain(|shown| shown.kind != "function");
            all
        }
    }

    /// What a table or an entity is made of.
    pub fn inside(&mut self, what: Inside) -> Vec<Shown> {
        if !self.held.contains(&what.0) {
            return Vec::new();
        }
        // SAFETY: the registry has it, because it is held.
        unsafe {
            ffi::lua_rawgeti(self.desk, ffi::LUA_REGISTRYINDEX, what.0.into());
            let all = match ffi::lua_type(self.desk, -1) {
                ffi::LUA_TTABLE => self.entries(true),
                ffi::LUA_TUSERDATA => self.fields(),
                _ => Vec::new(),
            };
            ffi::lua_pop(self.desk, 1);
            all
        }
    }

    /// What an expression is worth in a function. It may call functions, and what they do happens.
    pub fn evaluate(&mut self, frame: &Frame, text: &str) -> Result<Shown, String> {
        // SAFETY: `run` leaves one value on the desk.
        unsafe {
            self.run(frame, text)?;
            let shown = self.shown(text.trim().to_owned());
            ffi::lua_pop(self.desk, 1);
            if shown.kind == "nil" && is_name(&shown.name) && !self.knows(frame, &shown.name) {
                return Err(format!(
                    "nothing is called `{}` here; where the file had no breakpoint when it was loaded, locals that never change are missing",
                    shown.name
                ));
            }
            Ok(shown)
        }
    }

    /// Puts what an expression is worth in a function somewhere else.
    pub fn set(&mut self, frame: &Frame, slot: Slot, text: &str) -> Result<(), String> {
        /// Writes under a key, which may fail.
        unsafe extern "C-unwind" fn write(state: *mut lua_State) -> c_int {
            // SAFETY: it is called with the thing, the key and the value.
            unsafe { ffi::lua_settable(state, 1) };
            0
        }
        if let Slot(Kept::Entry(thing, key)) = slot
            && !(self.held.contains(&thing) && self.held.contains(&key))
        {
            return Err("this is over".to_owned());
        }
        let (desk, state) = (self.desk, self.state);
        // SAFETY: `run` leaves one value on the desk, and both stacks are as before at the end.
        unsafe {
            let (bottom, top) = (ffi::lua_gettop(desk), ffi::lua_gettop(state));
            self.run(frame, text)?;
            let done = match slot.0 {
                Kept::Local(level, n) => {
                    ffi::lua_xmove(desk, state, 1);
                    !ffi::lua_setlocal(state, level, n).is_null()
                }
                Kept::Outer(level, n) => {
                    let there = info(state, level, c"f").is_some();
                    if there {
                        ffi::lua_xmove(state, desk, 1);
                        ffi::lua_insert(desk, -2);
                    }
                    there && !ffi::lua_setupvalue(desk, -2, n).is_null()
                }
                Kept::Entry(thing, key) => {
                    ffi::lua_rawgeti(desk, ffi::LUA_REGISTRYINDEX, thing.into());
                    // Scripts must not write into settings, but the person who looks may.
                    let locked = ffi::lua_type(desk, -1) == ffi::LUA_TTABLE
                        && ffi::lua_getreadonly(desk, -1) != 0;
                    if locked {
                        ffi::lua_setreadonly(desk, -1, 0);
                    }
                    ffi::lua_pushcfunction(desk, write);
                    ffi::lua_pushvalue(desk, -2);
                    ffi::lua_rawgeti(desk, ffi::LUA_REGISTRYINDEX, key.into());
                    ffi::lua_pushvalue(desk, bottom + 1);
                    let shared = &self.watched.shared;
                    let kept = shared.keep();
                    let failed = ffi::lua_pcall(desk, 3, 0, 0) != ffi::LUA_OK;
                    shared.put_back(kept);
                    if locked {
                        // Below what the call left.
                        ffi::lua_setreadonly(desk, bottom + 2, 1);
                    }
                    if failed {
                        let problem = self.problem();
                        ffi::lua_settop(desk, bottom);
                        return Err(problem);
                    }
                    true
                }
            };
            ffi::lua_settop(desk, bottom);
            ffi::lua_settop(state, top);
            done.then_some(()).ok_or("this is over".to_owned())
        }
    }

    /// What the error at the top of the desk says, without where that is.
    fn problem(&mut self) -> String {
        let said = self.top();
        let first = said.lines().next().unwrap_or_default();
        let first = first.strip_prefix("runtime error: ").unwrap_or(first);
        first
            .strip_prefix("expression:1: ")
            .unwrap_or(first)
            .to_owned()
    }

    /// A text with what is between its braces worked out.
    fn filled(&mut self, text: &str) -> Result<String, String> {
        let Some(frame) = self.frames().into_iter().next() else {
            return Ok(text.to_owned());
        };
        // SAFETY: `run` leaves one value on the desk.
        unsafe {
            self.run(&frame, &format!("`{}`", text.replace('`', "\\`")))?;
            let text = self.text(false);
            ffi::lua_pop(self.desk, 1);
            Ok(text)
        }
    }

    fn knows(&mut self, frame: &Frame, name: &str) -> bool {
        let known = |all: Vec<Shown>| all.iter().any(|shown| shown.name == name);
        known(self.locals(frame)) || known(self.outer(frame))
    }

    fn is_true(&mut self, text: &str) -> Result<bool, String> {
        let Some(frame) = self.frames().into_iter().next() else {
            return Ok(true);
        };
        // SAFETY: `run` leaves one value on the desk.
        unsafe {
            self.run(&frame, text)?;
            let yes = ffi::lua_toboolean(self.desk, -1) != 0;
            ffi::lua_pop(self.desk, 1);
            Ok(yes)
        }
    }

    /// Puts what an expression is worth on the desk.
    ///
    /// # Safety
    /// None beyond that the value has to be taken away.
    unsafe fn run(&mut self, frame: &Frame, text: &str) -> Result<(), String> {
        let desk = self.desk;
        // SAFETY: the desk has room for the names, and all that can fail runs in a protected call.
        unsafe {
            let bottom = ffi::lua_gettop(desk);
            // What is declared later hides what has the same name.
            let mut names = self.push_outer(frame);
            names.extend(self.push_locals(frame));
            let mut source = String::new();
            if !names.is_empty() {
                let names: Vec<&str> = names.iter().map(|(name, _)| name.as_str()).collect();
                source = format!("local {} = ... ", names.join(","));
            }
            // The end keeps a comment from hiding the bracket.
            source += &format!("return ({text}\n)");
            let bytes: &[u8] = source.as_bytes();
            let mut problem = ffi::luaL_loadbuffer(
                desk,
                bytes.as_ptr().cast(),
                bytes.len(),
                c"=expression".as_ptr(),
            ) != ffi::LUA_OK;
            if !problem {
                ffi::lua_insert(desk, bottom + 1);
                if self.push_function(frame) {
                    ffi::lua_getfenv(desk, -1);
                    ffi::lua_remove(desk, -2);
                    ffi::lua_setfenv(desk, bottom + 1);
                }
                let shared = &self.watched.shared;
                let kept = shared.keep();
                problem = ffi::lua_pcall(desk, names.len() as c_int, 1, 0) != ffi::LUA_OK;
                shared.put_back(kept);
            }
            if problem {
                let problem = self.problem();
                ffi::lua_settop(desk, bottom);
                return Err(problem);
            }
            Ok(())
        }
    }

    /// What is at the top of the desk, or of the stack of the script if the desk is empty, as text.
    fn top(&mut self) -> String {
        // SAFETY: there is room, and the value stays.
        unsafe {
            if ffi::lua_gettop(self.desk) > 0 {
                return self.text(false);
            }
            // The desk itself is above it.
            ffi::lua_pushvalue(self.state, -2);
            ffi::lua_xmove(self.state, self.desk, 1);
            let text = self.text(false);
            ffi::lua_pop(self.desk, 1);
            text
        }
    }

    /// Puts the function of a frame on the desk.
    ///
    /// # Safety
    /// The value has to be taken away.
    unsafe fn push_function(&mut self, frame: &Frame) -> bool {
        // SAFETY: with `f`, the function is on the stack if the level is there.
        unsafe {
            if info(self.state, frame.level, c"f").is_none() {
                return false;
            }
            ffi::lua_xmove(self.state, self.desk, 1);
            true
        }
    }

    /// Puts the locals of a frame on the desk and gives their names and numbers.
    ///
    /// # Safety
    /// The values have to be taken away.
    unsafe fn push_locals(&mut self, frame: &Frame) -> Vec<(String, c_int)> {
        // SAFETY: each one that has a name is on the stack.
        unsafe { self.push_names(|state, n| ffi::lua_getlocal(state, frame.level, n)) }
    }

    /// The same for what is declared around it.
    ///
    /// # Safety
    /// The values have to be taken away.
    unsafe fn push_outer(&mut self, frame: &Frame) -> Vec<(String, c_int)> {
        // SAFETY: the function is below while its values are read, and then goes.
        unsafe {
            if !self.push_function(frame) {
                return Vec::new();
            }
            let (desk, bottom) = (self.desk, ffi::lua_gettop(self.desk));
            let mut names = Vec::new();
            for n in 1..=c_int::try_from(MAX_NAMES).unwrap_or(c_int::MAX) {
                let name = ffi::lua_getupvalue(desk, bottom, n);
                if name.is_null() {
                    break;
                }
                match text_of(name).filter(|name| is_name(name)) {
                    Some(name) => names.push((name, n)),
                    None => ffi::lua_pop(desk, 1),
                }
            }
            ffi::lua_remove(desk, bottom);
            names
        }
    }

    /// # Safety
    /// `next` has to put a value on the stack if it gives a name.
    unsafe fn push_names(
        &mut self,
        next: impl Fn(*mut lua_State, c_int) -> *const c_char,
    ) -> Vec<(String, c_int)> {
        let mut names = Vec::new();
        for n in 1..=c_int::try_from(MAX_NAMES).unwrap_or(c_int::MAX) {
            // SAFETY: the caller says so.
            unsafe {
                let name = next(self.state, n);
                if name.is_null() {
                    break;
                }
                match text_of(name).filter(|name| is_name(name)) {
                    Some(name) => {
                        ffi::lua_xmove(self.state, self.desk, 1);
                        names.push((name, n));
                    }
                    None => ffi::lua_pop(self.state, 1),
                }
            }
        }
        names
    }

    /// Takes the values with these names from the desk. What another one hides is left out.
    ///
    /// # Safety
    /// They have to be there, the last one at the top.
    unsafe fn take(
        &mut self,
        names: Vec<(String, c_int)>,
        kept: impl Fn(c_int) -> Kept,
    ) -> Vec<Shown> {
        let mut all: Vec<Shown> = Vec::new();
        for (name, n) in names.into_iter().rev() {
            // SAFETY: the caller says so.
            unsafe {
                if !all.iter().any(|shown| shown.name == name) {
                    let slot = Some(Slot(kept(n)));
                    let shown = self.shown(name);
                    all.push(Shown { slot, ..shown });
                }
                ffi::lua_pop(self.desk, 1);
            }
        }
        all.reverse();
        all
    }

    /// The value at the top of the desk.
    ///
    /// # Safety
    /// There has to be one.
    unsafe fn shown(&mut self, name: String) -> Shown {
        let desk = self.desk;
        // SAFETY: the caller says so. The registry gets its own reference.
        unsafe {
            let kind = ffi::lua_type(desk, -1);
            let text = self.text(true);
            let full = match kind {
                ffi::LUA_TTABLE => {
                    ffi::lua_pushnil(desk);
                    let any = ffi::lua_next(desk, -2) != 0;
                    ffi::lua_pop(desk, if any { 2 } else { 0 });
                    any
                }
                ffi::LUA_TUSERDATA => {
                    let any = self.push_getters();
                    ffi::lua_pop(desk, any.into());
                    any
                }
                _ => false,
            };
            let inside = full.then(|| Inside(self.hold(-1)));
            let kind = match kind {
                ffi::LUA_TUSERDATA if full => "Entity".to_owned(),
                ffi::LUA_TTHREAD => "task".to_owned(),
                _ => text_of(ffi::lua_typename(desk, kind)).unwrap_or_default(),
            };
            Shown {
                name,
                text,
                kind,
                inside,
                slot: None,
            }
        }
    }

    /// Keeps a value of the desk until the script goes on.
    ///
    /// # Safety
    /// There has to be one at the index.
    unsafe fn hold(&mut self, index: c_int) -> c_int {
        // SAFETY: the caller says so. The registry gets its own reference.
        let place = unsafe { ffi::lua_ref(self.desk, index) };
        self.held.push(place);
        place
    }

    /// What the value at the top of the desk says. Texts can be put into quotes.
    ///
    /// # Safety
    /// There has to be one.
    unsafe fn text(&mut self, quoted: bool) -> String {
        /// `tostring`, which may run code of the engine that fails.
        unsafe extern "C-unwind" fn say(state: *mut lua_State) -> c_int {
            // SAFETY: it is called with one value.
            unsafe { ffi::luaL_tolstring_(state, 1, std::ptr::null_mut()) };
            1
        }
        let desk = self.desk;
        // SAFETY: the caller says so, and whatever is pushed is taken away again.
        unsafe {
            match ffi::lua_type(desk, -1) {
                ffi::LUA_TSTRING => {
                    let text = string(desk, -1);
                    if !quoted {
                        return text;
                    }
                    // What `text.get` gives has marks in it that nobody can read.
                    let text = words::readable(&text);
                    let short: String = text.chars().take(MAX_TEXT).collect();
                    let more = if short.len() < text.len() { "…" } else { "" };
                    format!("{short:?}{more}")
                }
                ffi::LUA_TTABLE => {
                    let mut count = 0;
                    ffi::lua_pushnil(desk);
                    while ffi::lua_next(desk, -2) != 0 {
                        ffi::lua_pop(desk, 1);
                        count += 1;
                        if count > MAX_ENTRIES {
                            ffi::lua_pop(desk, 1);
                            return format!("more than {MAX_ENTRIES} entries");
                        }
                    }
                    match count {
                        0 => "empty".to_owned(),
                        1 => "1 entry".to_owned(),
                        many => format!("{many} entries"),
                    }
                }
                ffi::LUA_TFUNCTION => match info(desk, -1, c"s") {
                    // A place on the stack instead of a level is below zero.
                    Some(from) if from.linedefined > 0 => {
                        let file = text_of(from.short_src).unwrap_or_default();
                        format!("function in {file}:{}", from.linedefined)
                    }
                    _ => "function".to_owned(),
                },
                ffi::LUA_TTHREAD => "task".to_owned(),
                _ => {
                    ffi::lua_pushcfunction(desk, say);
                    ffi::lua_pushvalue(desk, -2);
                    let failed = ffi::lua_pcall(desk, 1, 1, 0) != ffi::LUA_OK;
                    let text = if failed && ffi::lua_type(desk, -1) != ffi::LUA_TSTRING {
                        "?".to_owned()
                    } else {
                        string(desk, -1)
                    };
                    ffi::lua_pop(desk, 1);
                    text
                }
            }
        }
    }

    /// The entries of the table at the top of the desk: first the list, then the names.
    ///
    /// # Safety
    /// There has to be one.
    unsafe fn entries(&mut self, quoted: bool) -> Vec<Shown> {
        let desk = self.desk;
        let mut all: Vec<(Option<f64>, Shown)> = Vec::new();
        let mut more = false;
        // SAFETY: the key stays for `lua_next`, and what is pushed for its text goes.
        unsafe {
            let table = self.hold(-1);
            ffi::lua_pushnil(desk);
            while ffi::lua_next(desk, -2) != 0 {
                if all.len() == MAX_ENTRIES {
                    ffi::lua_pop(desk, 2);
                    more = true;
                    break;
                }
                ffi::lua_pushvalue(desk, -2);
                let number = (ffi::lua_type(desk, -1) == ffi::LUA_TNUMBER)
                    .then(|| ffi::lua_tonumber(desk, -1));
                let plain = (ffi::lua_type(desk, -1) == ffi::LUA_TSTRING)
                    .then(|| string(desk, -1))
                    .filter(|name| !quoted || is_name(name));
                let name = match plain {
                    Some(name) => name,
                    None => format!("[{}]", self.text(true)),
                };
                let slot = Some(Slot(Kept::Entry(table, self.hold(-1))));
                ffi::lua_pop(desk, 1);
                let shown = self.shown(name);
                ffi::lua_pop(desk, 1);
                all.push((number, Shown { slot, ..shown }));
            }
        }
        all.sort_by(|(a, x), (b, y)| match (a, b) {
            (Some(a), Some(b)) => a.total_cmp(b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => x.name.cmp(&y.name),
        });
        let mut all: Vec<Shown> = all.into_iter().map(|(_, shown)| shown).collect();
        if more {
            all.push(Shown {
                name: "…".to_owned(),
                text: format!("only {MAX_ENTRIES} are listed"),
                kind: String::new(),
                inside: None,
                slot: None,
            });
        }
        all
    }

    /// Puts the table with the fields of the userdata at the top of the desk on it, if it has some.
    ///
    /// Fields are in a table that the function `__index` of the metatable holds first, both in `mlua`
    /// and in [`crate::entity`].
    ///
    /// # Safety
    /// There has to be one.
    unsafe fn push_getters(&mut self) -> bool {
        let desk = self.desk;
        // SAFETY: what is pushed is taken away, but for the table.
        unsafe {
            if ffi::lua_getmetatable(desk, -1) == 0 {
                return false;
            }
            ffi::lua_rawgetfield(desk, -1, c"__index".as_ptr());
            ffi::lua_remove(desk, -2);
            if ffi::lua_type(desk, -1) != ffi::LUA_TFUNCTION
                || ffi::lua_getupvalue(desk, -1, 1).is_null()
            {
                ffi::lua_pop(desk, 1);
                return false;
            }
            ffi::lua_remove(desk, -2);
            if ffi::lua_type(desk, -1) != ffi::LUA_TTABLE {
                ffi::lua_pop(desk, 1);
                return false;
            }
            true
        }
    }

    /// The fields of the userdata at the top of the desk.
    ///
    /// # Safety
    /// There has to be one.
    unsafe fn fields(&mut self) -> Vec<Shown> {
        /// Reads a field, which may fail.
        unsafe extern "C-unwind" fn read(state: *mut lua_State) -> c_int {
            // SAFETY: it is called with the thing and the name.
            unsafe { ffi::lua_gettable(state, 1) };
            1
        }
        let desk = self.desk;
        let mut names = Vec::new();
        // SAFETY: what is pushed is taken away.
        unsafe {
            if !self.push_getters() {
                return Vec::new();
            }
            ffi::lua_pushnil(desk);
            while ffi::lua_next(desk, -2) != 0 {
                ffi::lua_pop(desk, 1);
                if ffi::lua_type(desk, -1) == ffi::LUA_TSTRING {
                    names.push(string(desk, -1));
                }
            }
            ffi::lua_pop(desk, 1);
            names.sort();
            let shared = self.watched.shared.clone();
            let thing = self.hold(-1);
            let mut all = Vec::new();
            for name in names {
                ffi::lua_pushcfunction(desk, read);
                ffi::lua_pushvalue(desk, -2);
                ffi::lua_pushlstring(desk, name.as_ptr().cast(), name.len());
                let kept = shared.keep();
                let fine = ffi::lua_pcall(desk, 2, 1, 0) == ffi::LUA_OK;
                shared.put_back(kept);
                // What it has not, because it is another kind of thing, is only in the way.
                if fine && ffi::lua_type(desk, -1) != ffi::LUA_TNIL {
                    ffi::lua_pushlstring(desk, name.as_ptr().cast(), name.len());
                    let slot = Some(Slot(Kept::Entry(thing, self.hold(-1))));
                    ffi::lua_pop(desk, 1);
                    let shown = self.shown(name);
                    all.push(Shown { slot, ..shown });
                }
                ffi::lua_pop(desk, 1);
            }
            all
        }
    }
}

/// Whether Luau code can use it as a name. Values that the compiler needs itself have others.
fn is_name(text: &str) -> bool {
    let mut letters = text.chars();
    letters
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && letters.all(|c| c == '_' || c.is_ascii_alphanumeric())
}
