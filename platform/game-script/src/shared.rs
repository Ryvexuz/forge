//! State that the interpreters and the runtime use together: the lent host, the running script,
//! its limits, timers and queues.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_int;
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::{Duration, Instant};

use foundation::rng::Rng;
use mlua::state::{GcIncParams, GcMode};
use mlua::{Error, Function, Lua, MultiValue, Table, Thread, Value, VmState, ffi};

use crate::fault::FaultKind;
use crate::host::{EntityId, GameHost, ScriptBinding};
use crate::interface::Screens;
use crate::net::{Allowance, Call, NetDeclaration, PlayerId, Side};
use crate::runtime::Event;
use crate::thread_time::thread_time;
use crate::value::{MAX_ITEMS, ScriptValue};

/// Due times are compared in microseconds, so that sums of many small steps still hit whole seconds
/// and timers for the same moment keep the order they were made in.
fn microseconds(seconds: f64) -> u64 {
    // Out of range values end at the largest number, which no game reaches.
    (seconds * 1e6).round() as u64
}

/// Reading the clock costs more than a safepoint, so it is read once per this many.
const CLOCK_INTERVAL: u32 = 64;
/// Work units, a power of two, between two chances for a program to do something else.
const REST_INTERVAL: u32 = 1024;

/// Whether the script may go on, see [`crate::ToolHost::rest`].
type Rest = dyn Fn() -> bool;

/// What one script may use before it is stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptLimits {
    /// Bytes for one script file, all entities that run it together. A fresh interpreter needs
    /// roughly 100 KiB of it.
    pub memory_per_script: usize,
    /// Work units per entity in one fixed step, and again in one frame. A function call, a loop pass
    /// or the use of an entity's field is about one unit, expensive game calls are more. Counted,
    /// not timed, so a script that goes too far stops at the same place on every computer.
    pub work_per_step: u32,
    /// Last resort against calls that spend long inside a single unit. It is measured in time, so it
    /// must be far above anything a healthy script needs. Time in which the thread of the game stood
    /// still does not count.
    pub max_call_time: Duration,
    /// Values that leave the interpreter in one piece, such as an event or the inputs of a command,
    /// with those in tables inside of it.
    pub values_at_once: usize,
}

impl ScriptLimits {
    /// For scripts of tools, which make a whole level in one go while somebody can stop them. The
    /// heights of the finest small ground, 1025 points along each side, are a little less than what
    /// they may hand over at once. Scripts of a game never get these.
    pub fn tools() -> Self {
        Self {
            memory_per_script: 96 * 1024 * 1024,
            work_per_step: 20_000_000,
            values_at_once: 1_100_000,
            ..Self::default()
        }
    }
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self {
            memory_per_script: 16 * 1024 * 1024,
            work_per_step: 200_000,
            max_call_time: Duration::from_secs(2),
            values_at_once: MAX_ITEMS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// The body of the script runs, before `start`.
    Load,
    /// Everything that belongs to a fixed step of the server.
    Step,
    /// `control`, on the server and ahead of it on the computer of the player.
    Control,
    /// Hooks for the computers where somebody plays.
    Client,
    /// `frame_update`.
    Frame,
}

/// What `parameters` and `persist` need while a script loads, and what they found.
#[derive(Default)]
pub(crate) struct Loading {
    pub params: BTreeMap<String, ScriptValue>,
    pub declared: Option<BTreeMap<String, ScriptValue>>,
    /// State from before a hot reload.
    pub kept: Option<BTreeMap<String, ScriptValue>>,
    pub persisted: Option<Table>,
    /// Kept entries that the new version does not declare, or declares with another type.
    pub dropped: Vec<String>,
    pub net: NetDeclaration,
}

pub(crate) enum Action {
    Call(Function, Vec<Value>),
    Repeat(Function, f64),
    Resume(Thread),
}

pub(crate) struct Timer {
    pub id: u64,
    pub entity: EntityId,
    /// The phase it was made in, in which it runs as well.
    pub phase: Phase,
    pub action: Action,
}

/// Waiting tasks, ordered by due time and then by age.
#[derive(Default)]
pub(crate) struct Timers {
    /// By due time in microseconds and age, with the exact due time.
    queue: BTreeMap<(u64, u64), (f64, Timer)>,
    keys: BTreeMap<u64, (u64, u64)>,
    next_id: u64,
    next_age: u64,
}

impl Timers {
    pub fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Whether a timer or a task still waits.
    pub fn waits(&self, id: u64) -> bool {
        self.keys.contains_key(&id)
    }

    pub fn add(&mut self, due: f64, timer: Timer) {
        let key = (microseconds(due), self.next_age);
        self.next_age += 1;
        self.keys.insert(timer.id, key);
        self.queue.insert(key, (due, timer));
    }

    pub fn cancel(&mut self, id: u64, entity: EntityId) -> bool {
        let Some(key) = self.keys.get(&id) else {
            return false;
        };
        if self
            .queue
            .get(key)
            .is_none_or(|(_, timer)| timer.entity != entity)
        {
            return false;
        }
        self.queue.remove(key);
        self.keys.remove(&id);
        true
    }

    pub fn remove_entities(&mut self, entities: &BTreeSet<EntityId>) {
        let before = self.queue.len();
        (self.queue).retain(|_, (_, timer)| !entities.contains(&timer.entity));
        if self.queue.len() == before {
            return;
        }
        let queue = &self.queue;
        self.keys.retain(|_, key| queue.contains_key(key));
    }

    /// Marks the present, so that timers added from now on wait for the next step.
    pub fn age(&self) -> u64 {
        self.next_age
    }

    /// Takes the next timer that is due and older than `age`.
    pub fn take_due(&mut self, now: f64, age: u64) -> Option<(f64, Timer)> {
        let latest = microseconds(now);
        let key = *self
            .queue
            .range(..=(latest, u64::MAX))
            .map(|(key, _)| key)
            .find(|(_, added)| *added < age)?;
        let (due, timer) = self.queue.remove(&key)?;
        self.keys.remove(&timer.id);
        Some((due, timer))
    }

    pub fn hash(&self, out: &mut foundation::hash::Fnv1a64Hasher) {
        for (due, timer) in self.queue.values() {
            out.update(&due.to_bits().to_le_bytes());
            out.update(&timer.entity.to_le_bytes());
        }
    }
}

pub(crate) struct Shared {
    pub limits: ScriptLimits,
    host: Cell<Option<NonNull<dyn GameHost>>>,
    rest: Cell<Option<NonNull<Rest>>>,
    pub phase: Cell<Phase>,
    /// Whose hook is running.
    pub entity: Cell<EntityId>,
    pub script: RefCell<Rc<str>>,
    pub time: Cell<f64>,
    pub tick: Cell<u64>,
    /// Work the running entity has done in this step.
    pub work: Cell<u32>,
    /// The most room that any interpreter had between its blocks when somebody looked.
    gaps: Cell<usize>,
    /// Bytes in use from which every unit of work looks for the exact use of memory.
    near: Cell<usize>,
    call_started: Cell<Instant>,
    /// For how long the thread had run at some time before the call.
    ran_before: Cell<Duration>,
    /// Set when a limit was hit. Survives a `pcall` in the script that swallows the error.
    pub stop: RefCell<Option<(FaultKind, Error)>>,
    pub rng: RefCell<Rng>,
    pub timers: RefCell<Timers>,
    /// Tasks that somebody asks about, and whether they succeeded once they are over.
    pub watched: RefCell<BTreeMap<u64, (EntityId, Option<bool>)>>,
    /// Sent events, with their target, for the next step.
    pub events: RefCell<Vec<(Option<EntityId>, Event)>>,
    /// Entities that go away at the end of this step.
    pub doomed: RefCell<BTreeSet<EntityId>>,
    pub spawned: RefCell<Vec<(EntityId, ScriptBinding)>>,
    pub loading: RefCell<Loading>,
    pub side: Cell<Side>,
    /// Whether steps of `control` that ran before are run again.
    pub replay: Cell<bool>,
    /// Whether an event is running that every computer gets by itself.
    pub everywhere: Cell<bool>,
    /// The player whose call is running.
    pub caller: Cell<Option<(PlayerId, u32)>>,
    pub nets: RefCell<BTreeMap<EntityId, Rc<NetDeclaration>>>,
    pub allowances: RefCell<BTreeMap<(EntityId, PlayerId, String), Allowance>>,
    /// Calls to run on this computer.
    pub calls: RefCell<Vec<Call>>,
    /// Replicated values that changed, with the old value.
    pub changes: RefCell<Vec<(EntityId, String, Option<ScriptValue>)>>,
    pub screens: RefCell<Screens>,
    #[cfg(feature = "debugger")]
    pub debugger: RefCell<Option<Rc<crate::debug::Debugger>>>,
}

/// See [`Shared::keep`].
#[cfg(feature = "debugger")]
pub(crate) struct Kept {
    work: u32,
    started: Instant,
    stop: Option<(FaultKind, Error)>,
    rng: Rng,
}

impl Shared {
    pub fn new(limits: ScriptLimits) -> Self {
        Self {
            limits,
            host: Cell::new(None),
            rest: Cell::new(None),
            phase: Cell::new(Phase::Load),
            entity: Cell::new(0),
            script: RefCell::new(Rc::from("")),
            time: Cell::new(0.0),
            tick: Cell::new(0),
            work: Cell::new(0),
            gaps: Cell::new(0),
            near: Cell::new(limits.memory_per_script / 2),
            call_started: Cell::new(Instant::now()),
            ran_before: Cell::new(Duration::ZERO),
            stop: RefCell::new(None),
            rng: RefCell::new(Rng::from_seed(0)),
            timers: RefCell::new(Timers::default()),
            watched: RefCell::new(BTreeMap::new()),
            events: RefCell::new(Vec::new()),
            doomed: RefCell::new(BTreeSet::new()),
            spawned: RefCell::new(Vec::new()),
            loading: RefCell::new(Loading::default()),
            side: Cell::new(Side {
                server: true,
                shows: true,
            }),
            replay: Cell::new(false),
            everywhere: Cell::new(false),
            caller: Cell::new(None),
            nets: RefCell::new(BTreeMap::new()),
            allowances: RefCell::new(BTreeMap::new()),
            calls: RefCell::new(Vec::new()),
            changes: RefCell::new(Vec::new()),
            screens: RefCell::new(Screens::default()),
            #[cfg(feature = "debugger")]
            debugger: RefCell::default(),
        }
    }

    /// Makes `host` reachable for the interpreters while `run` runs.
    pub fn lend<R>(&self, host: &mut dyn GameHost, run: impl FnOnce() -> R) -> R {
        /// Takes the pointer back even if `run` panics.
        struct TakeBack<'a>(&'a Cell<Option<NonNull<dyn GameHost>>>);
        impl Drop for TakeBack<'_> {
            fn drop(&mut self) {
                self.0.set(None);
            }
        }
        self.side.set(host.side());
        let pointer: NonNull<dyn GameHost + '_> = NonNull::from(host);
        // SAFETY: Only the lifetime changes. `TakeBack` clears the slot before this function
        // returns or unwinds, so the pointer is never used after the borrow of `host` ends.
        let pointer = unsafe {
            std::mem::transmute::<NonNull<dyn GameHost + '_>, NonNull<dyn GameHost + 'static>>(
                pointer,
            )
        };
        self.start_running();
        let _take_back = TakeBack(&self.host);
        self.host.set(Some(pointer));
        run()
    }

    /// Asks `rest` again and again while `run` runs, also from within long work of the interpreter.
    pub fn resting<R>(&self, rest: &dyn Fn() -> bool, run: impl FnOnce() -> R) -> R {
        /// Takes the pointer back even if `run` panics.
        struct TakeBack<'a>(&'a Cell<Option<NonNull<Rest>>>);
        impl Drop for TakeBack<'_> {
            fn drop(&mut self) {
                self.0.set(None);
            }
        }
        let pointer: NonNull<dyn Fn() -> bool + '_> = NonNull::from(rest);
        // SAFETY: Only the lifetime changes. `TakeBack` clears the slot before this function
        // returns or unwinds, so the pointer is never used after the borrow of `rest` ends.
        let pointer = unsafe {
            std::mem::transmute::<NonNull<dyn Fn() -> bool + '_>, NonNull<Rest>>(pointer)
        };
        let _take_back = TakeBack(&self.rest);
        self.rest.set(Some(pointer));
        run()
    }

    /// Calls the lent host.
    pub fn host<R>(&self, call: impl FnOnce(&mut dyn GameHost) -> R) -> mlua::Result<R> {
        /// Puts the pointer back even if the host panics.
        struct PutBack<'a>(
            &'a Cell<Option<NonNull<dyn GameHost>>>,
            NonNull<dyn GameHost>,
        );
        impl Drop for PutBack<'_> {
            fn drop(&mut self) {
                self.0.set(Some(self.1));
            }
        }
        let mut pointer = self
            .host
            .take()
            .ok_or_else(|| Error::runtime("the game is not available right now"))?;
        let _put_back = PutBack(&self.host, pointer);
        // SAFETY: `lend` stored a pointer made from a `&mut` that is still borrowed there. The slot
        // is empty while `call` runs, so no second reference can exist at the same time.
        Ok(call(unsafe { pointer.as_mut() }))
    }

    /// Prepares the limits for one call into a script.
    pub fn enter(&self, entity: EntityId, script: &Rc<str>, phase: Phase, work: u32) {
        self.entity.set(entity);
        self.script.replace(script.clone());
        self.phase.set(phase);
        self.work.set(work);
        self.call_started.set(Instant::now());
        self.stop.replace(None);
        #[cfg(feature = "debugger")]
        if let Some(debugger) = &*self.debugger.borrow() {
            debugger.enter();
        }
    }

    /// What went wrong in a call, if anything. A limit that was hit counts even if the script
    /// caught the error.
    pub fn verdict(&self, result: mlua::Result<()>) -> Option<(Option<FaultKind>, Error)> {
        match (self.stop.take(), result) {
            (Some((kind, error)), _) => Some((Some(kind), error)),
            (None, Err(error)) => Some((None, error)),
            (None, Ok(())) => None,
        }
    }

    /// The script stood still for so long, which does not count.
    pub fn forget_time(&self, time: Duration) {
        self.call_started.set(self.call_started.get() + time);
    }

    /// Lets code of the editor run without a trace in the limits and the random numbers. Give what
    /// comes back to [`Self::put_back`].
    #[cfg(feature = "debugger")]
    pub fn keep(&self) -> Kept {
        Kept {
            work: self.work.replace(0),
            started: self.call_started.replace(Instant::now()),
            stop: self.stop.take(),
            rng: self.rng.borrow().clone(),
        }
    }

    #[cfg(feature = "debugger")]
    pub fn put_back(&self, kept: Kept) {
        self.work.set(kept.work);
        self.call_started.set(kept.started);
        self.stop.replace(kept.stop);
        self.rng.replace(kept.rng);
    }

    /// How long the call has been running.
    pub fn call_time(&self) -> Duration {
        self.call_started.get().elapsed()
    }

    /// Calls from here on are not to blame for what this thread did before.
    fn start_running(&self) {
        self.ran_before.set(thread_time().unwrap_or_default());
    }

    /// Whether the call has been running for longer than it may. While the thread stands still, for
    /// example because the computer sleeps, the clock goes on, so that alone says nothing.
    fn is_stalled(&self) -> bool {
        let limit = self.limits.max_call_time;
        if self.call_time() <= limit {
            return false;
        }
        // What other calls did since `start_running` counts as well. Asking before each call would
        // take longer than most calls.
        let ran = thread_time().map(|time| time.saturating_sub(self.ran_before.get()));
        let Some(ran) = ran.filter(|ran| *ran <= limit) else {
            return true;
        };
        let now = Instant::now();
        self.call_started.set(now.checked_sub(ran).unwrap_or(now));
        false
    }

    /// The interpreter calls this at every function call and loop pass.
    pub fn safepoint(&self, lua: &Lua) -> mlua::Result<VmState> {
        self.charge(lua, 1)?;
        // Collecting early keeps garbage from being mistaken for memory in use. What remains has to
        // leave a tenth free, so that full collections stay rare.
        let limit = self.limits.memory_per_script;
        let soft = limit - limit / 4;
        let used = lua.used_memory();
        // SAFETY: The count of bytes can be read at any time.
        let bytes = lua.exec_raw_lua(|raw| unsafe { ffi::lua_totalbytes(raw.state(), -1) });
        let gaps = self.gaps.get().max(used.saturating_sub(bytes));
        self.gaps.set(gaps);
        // With some room for gaps that grow until somebody looks again.
        let near = soft.saturating_sub(gaps + limit / 16);
        self.near.set(near.max(limit / 2));
        if used > soft {
            lua.gc_collect()?;
            let kept = lua.used_memory();
            if kept > soft - soft / 10 {
                return Err(self.stop(lua, FaultKind::Memory));
            }
            // By itself the interpreter lets garbage grow until twice as much is in use as it needs.
            // If that is more than there may be, everything would be collected here at once again
            // and again. With this it is done in small parts before.
            let goal = (soft - soft / 8) * 100 / kept.max(1);
            let goal = goal.clamp(110, 200) as c_int;
            lua.gc_set_mode(GcMode::Incremental(GcIncParams::default().goal(goal)));
        }
        if self.work.get().is_multiple_of(CLOCK_INTERVAL) && self.is_stalled() {
            return Err(self.stop(lua, FaultKind::Stalled));
        }
        Ok(VmState::Continue)
    }

    /// Whether so many units can be counted without anything else that [`Self::safepoint`] does.
    /// `bytes` is what the interpreter uses, without the room between its blocks.
    pub fn is_free(&self, units: u32, bytes: usize) -> bool {
        let work = self.work.get();
        let Some(after) = work.checked_add(units) else {
            return false;
        };
        // The clock, whoever wants to rest, and the exact use of memory have their turn at round
        // numbers. Memory also has it at once when the use is anywhere near the limit.
        after <= self.limits.work_per_step
            && after / CLOCK_INTERVAL == work / CLOCK_INTERVAL
            && bytes < self.near.get()
    }

    /// Counts work and stops the script once it has done too much.
    pub fn charge(&self, lua: &Lua, units: u32) -> mlua::Result<()> {
        let before = self.work.get();
        let work = before.saturating_add(units);
        self.work.set(work);
        if work / REST_INTERVAL != before / REST_INTERVAL
            && let Some(rest) = self.rest.get()
        {
            // SAFETY: `resting` stored a pointer to something that is still borrowed there, and
            // only shared references to it are ever made.
            if !unsafe { rest.as_ref() }() {
                // Whatever it catches, nothing works from now on.
                self.work.set(u32::MAX);
                return Err(self.stop(lua, FaultKind::Stopped));
            }
            // It has just shown that it is not stuck.
            self.call_started.set(Instant::now());
            self.start_running();
        }
        if work > self.limits.work_per_step {
            return Err(self.stop(lua, FaultKind::Budget));
        }
        Ok(())
    }

    fn stop(&self, lua: &Lua, kind: FaultKind) -> Error {
        let message = match kind {
            FaultKind::Budget => format!(
                "the script did more than {} units of work in one step; look for a loop that never ends",
                self.limits.work_per_step
            ),
            FaultKind::Memory => self.memory_message(),
            FaultKind::Stopped => "the script was stopped".to_owned(),
            _ => format!("one call ran longer than {:?}", self.limits.max_call_time),
        };
        // The traceback says where. Without memory for it the message alone has to do.
        let text = lua
            .traceback(Some(&message), 0)
            .and_then(|text| text.to_str().map(|text| text.to_owned()))
            .unwrap_or(message);
        let error = Error::runtime(text);
        self.stop.borrow_mut().get_or_insert((kind, error.clone()));
        error
    }

    pub fn memory_message(&self) -> String {
        format!(
            "the script needs more than its {} KiB of memory",
            self.limits.memory_per_script / 1024
        )
    }

    /// Refuses game changes outside fixed steps, where replays would not repeat them.
    pub fn need_step(&self, what: &str) -> mlua::Result<()> {
        match self.phase.get() {
            Phase::Step => Ok(()),
            Phase::Control if self.side.get().server => Ok(()),
            Phase::Control => Err(Error::runtime(format!(
                "`{what}` is for the server; `control` runs on the player's computer too, so ask `net.is_server()` first"
            ))),
            Phase::Client => Err(Error::runtime(format!(
                "`{what}` changes the game, which only the server can do; ask it with `entity:call`"
            ))),
            Phase::Load => self.need_running(what),
            Phase::Frame => Err(Error::runtime(format!(
                "`{what}` changes the game, so it works in fixed steps only, not in `frame_update`"
            ))),
        }
    }

    /// Refuses effects while the body of the script runs, because a hot reload runs it again.
    pub fn need_running(&self, what: &str) -> mlua::Result<()> {
        if self.phase.get() == Phase::Load {
            return Err(Error::runtime(format!(
                "`{what}` does not work while the script loads; call it in `start` or later"
            )));
        }
        Ok(())
    }

    /// Like [`Self::need_step`], but `control` may change what it controls and everybody may change
    /// what exists on their own computer only.
    pub fn need_control(&self, what: &str, id: EntityId) -> mlua::Result<()> {
        let mine = match self.phase.get() {
            Phase::Control if !self.side.get().server => {
                let me = self.entity.get();
                me == id || self.host(|host| host.subtree(me).contains(&id) || host.is_local(id))?
            }
            Phase::Client => self.host(|host| host.is_local(id))?,
            _ => false,
        };
        if mine { Ok(()) } else { self.need_step(what) }
    }

    /// Whether what runs now decides the game, rather than what one player sees.
    pub fn is_for_everyone(&self) -> bool {
        matches!(self.phase.get(), Phase::Step | Phase::Control) && !self.everywhere.get()
    }

    /// Nothing that can be seen or heard happens twice.
    pub fn is_replay(&self) -> bool {
        self.phase.get() == Phase::Control && self.replay.get()
    }

    pub fn is_doomed(&self, entity: EntityId) -> bool {
        self.doomed.borrow().contains(&entity)
    }

    /// Runs a task until it ends or waits, and queues it again if it waits. Returns what it
    /// returned when it ended.
    pub fn run_task(
        &self,
        id: u64,
        thread: Thread,
        args: Vec<Value>,
    ) -> mlua::Result<Option<MultiValue>> {
        #[cfg(feature = "debugger")]
        let out = crate::debug::resume(&thread, args)?;
        #[cfg(not(feature = "debugger"))]
        let out: MultiValue = thread.resume(MultiValue::from_vec(args))?;
        if !thread.is_resumable() {
            return Ok(Some(out));
        }
        let seconds = match out.front() {
            None | Some(Value::Nil) => 0.0,
            Some(Value::Integer(seconds)) => *seconds as f64,
            Some(Value::Number(seconds)) if !seconds.is_nan() => *seconds,
            Some(other) => {
                return Err(Error::runtime(format!(
                    "a task can only pause with task.wait, not by yielding a {}",
                    crate::api::kind(other)
                )));
            }
        };
        self.timers.borrow_mut().add(
            self.time.get() + seconds.max(0.0),
            Timer {
                id,
                entity: self.entity.get(),
                phase: self.phase.get(),
                action: Action::Resume(thread),
            },
        );
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The computer may sleep within a call, or something may stop the program for a while.
    #[test]
    fn only_time_in_which_the_thread_runs_counts() -> mlua::Result<()> {
        let limit = Duration::from_millis(200);
        let shared = Rc::new(Shared::new(ScriptLimits {
            work_per_step: u32::MAX,
            max_call_time: limit,
            ..ScriptLimits::default()
        }));
        let lua = crate::vm::interpreter(&shared)?;
        let sleep = lua.create_function(move |_, ()| {
            std::thread::sleep(limit + limit / 2);
            Ok(())
        })?;
        lua.globals().set("sleep", sleep)?;
        let call = |source: &str| {
            shared.start_running();
            shared.enter(1, &Rc::from("test"), Phase::Step, 0);
            let begin = Instant::now();
            let failed = shared.verdict(lua.load(source).exec());
            (failed.map(|(kind, _)| kind), begin.elapsed())
        };
        let (failed, took) = call("for i = 1, 3 do sleep() for j = 1, 200 do end end");
        assert_eq!(failed, None);
        assert!(took > limit * 4);
        // Whoever slept is still stopped for running too long.
        let (failed, took) = call("sleep() while true do end");
        assert_eq!(failed, Some(Some(FaultKind::Stalled)));
        assert!(took > limit * 2, "{took:?}");
        Ok(())
    }
}
