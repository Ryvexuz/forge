//! Runs the hooks of every scripted entity in a fixed order.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::Duration;

use foundation::hash::Fnv1a64Hasher;
use foundation::native::validate_relative_path;
use foundation::rng::{Rng, SplitMix64};
use foundation::vec::Vec3;
use mlua::{Function, IntoLuaMulti, Lua, MultiValue, Table, Value};

use crate::api::{entity, entity_or_nil, from_lua, kind, set_material, to_lua, vector};
use crate::fault::{Fault, FaultKind};
use crate::host::{EntityId, GameHost, LogLevel, ScriptBinding};
use crate::interface::Handler;
use crate::minds::TaskState;
use crate::nav::WalkEvent;
use crate::net::{self, Audience, Call, NetDeclaration, PlayerId};
use crate::shared::{Action, Loading, Phase, ScriptLimits, Shared, Timer};
use crate::value::ScriptValue;
use crate::vm::{HOOKS, ScriptVm, Sources, compile, invoke, module_path};

const MAX_SCRIPT_BYTES: usize = 1024 * 1024;
const MAX_PATH: usize = 200;
/// Faults kept for [`ScriptRuntime::take_faults`]. Older ones are in the log.
const MAX_FAULTS: usize = 1_000;
/// Copies of one script that may run out of work in a single step. After that the others stop too,
/// or a thousand copies of an endless loop would freeze the game for a thousand budgets.
const RUNAWAY_COPIES: usize = 3;
/// Different warnings that are remembered so that none comes twice.
const MAX_WARNED: usize = 1_000;
/// All calls of one player in a step get this part of the work a script may do.
const CALL_SHARE: u32 = 4;

/// A message for `on_event`.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub name: String,
    pub data: Option<ScriptValue>,
    /// The entity whose script sent it. `None` for the game itself.
    pub sender: Option<EntityId>,
    /// Every computer gets this event by itself, so sounds and animations that its hooks start stay
    /// on theirs.
    pub everywhere: bool,
}

/// Something physics found between two entities. Both get told.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    pub a: EntityId,
    pub b: EntityId,
    pub kind: ContactKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ContactKind {
    TriggerEnter,
    TriggerExit,
    Collision {
        point: Vec3,
        /// Points from `b` towards `a`.
        normal: Vec3,
        impulse: f32,
    },
}

impl ContactKind {
    const fn rank(&self) -> u8 {
        match self {
            Self::TriggerExit => 0,
            Self::TriggerEnter => 1,
            Self::Collision { .. } => 2,
        }
    }
}

/// What is left of a script while its entity is not loaded. A script that keeps nothing with
/// `persist` and has no `on_return` leaves nothing and starts anew.
#[derive(Clone, Debug, PartialEq)]
pub struct KeptScript {
    /// The `persist` table.
    pub state: BTreeMap<String, ScriptValue>,
    /// Where the random numbers go on.
    pub seed: u64,
}

/// What a hot reload did.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ReloadReport {
    /// Scripts that use the changed file.
    pub scripts: Vec<String>,
    /// Entities that run the new version now.
    pub entities: usize,
    /// Kept state the new version no longer declares, or declares with another type.
    pub dropped_state: BTreeSet<String>,
}

/// The hooks a script defines, in the order of [`HOOKS`].
#[derive(Default)]
struct Hooks([Option<Function>; HOOKS.len()]);

impl Hooks {
    fn get(&self, name: &str) -> Option<&Function> {
        let index = HOOKS.iter().position(|hook| *hook == name)?;
        self.0[index].as_ref()
    }

    /// Writes down that `id` has these hooks, or no longer.
    fn note(&self, id: EntityId, having: &mut [BTreeSet<EntityId>; HOOKS.len()], has: bool) {
        for (hook, all) in self.0.iter().zip(having) {
            match (hook, has) {
                (Some(_), true) => all.insert(id),
                (Some(_), false) => all.remove(&id),
                (None, _) => continue,
            };
        }
    }
}

/// What a script file left behind once it ran for one entity.
struct Loaded {
    hooks: Hooks,
    env: Option<Table>,
    persisted: Option<Table>,
    declared: BTreeMap<String, ScriptValue>,
    dropped: Vec<String>,
    warnings: Vec<String>,
    net: NetDeclaration,
    rng: Rng,
}

/// The new version of a script during a hot reload, before it replaces the old one.
struct Staged {
    script: Rc<str>,
    vm: Rc<ScriptVm>,
    entities: Vec<(EntityId, Loaded)>,
}

struct Instance {
    script: Rc<str>,
    /// Its interpreter, once the script has been loaded.
    vm: Option<Rc<ScriptVm>>,
    params: BTreeMap<String, ScriptValue>,
    hooks: Hooks,
    /// Its global variables.
    env: Option<Table>,
    persisted: Option<Table>,
    /// State saved from a stopped script, for the day a reload repairs it, or from before the
    /// entity was put away.
    kept: Option<BTreeMap<String, ScriptValue>>,
    /// It was there before, so it has `on_return` instead of `start`.
    returns: bool,
    started: bool,
    stopped: bool,
    rng: Rng,
    /// Separate, so that the number of frames drawn does not change what fixed steps draw.
    frame_rng: Rng,
    /// What it has done in the round, see [`ScriptRuntime::round`].
    work: (u64, u32),
    /// Only this computer has the entity, so nothing that decides the game runs for it.
    local: bool,
}

/// How code of a script ended.
enum Ran {
    /// The script does not run.
    Skipped,
    Fine,
    Failed(Box<Fault>),
}

/// Calls and time by script and hook.
type Costs = BTreeMap<(Rc<str>, &'static str), (u32, Duration)>;

/// What one hook of one script cost, all entities together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptCost {
    pub script: String,
    /// Such as `fixed_update`, `event`, `timer` or `call`.
    pub hook: &'static str,
    pub calls: u32,
    pub time: Duration,
}

/// Runs scripts for one game world.
///
/// It is not `Send`: create and use it on the thread that runs the game.
pub struct ScriptRuntime {
    shared: Rc<Shared>,
    sources: Sources,
    /// Interpreters of scripts in use. A script that does not compile keeps its fault.
    vms: BTreeMap<Rc<str>, Result<Rc<ScriptVm>, Box<Fault>>>,
    declared: BTreeMap<Rc<str>, BTreeMap<String, ScriptValue>>,
    instances: BTreeMap<EntityId, Instance>,
    /// Who has which hook, in the order of [`HOOKS`]. Most scripts wait for something to happen, and
    /// a step does not even look at them.
    having: [BTreeSet<EntityId>; HOOKS.len()],
    /// Counts up whenever everybody may do a full share of work again.
    round: u64,
    /// Entities whose script has not been loaded yet.
    waiting: BTreeSet<EntityId>,
    faults: Vec<Fault>,
    /// Copies per script that ran out of work in this step.
    runaways: BTreeMap<Rc<str>, usize>,
    /// Players who came or left since the last step.
    arrivals: Vec<(PlayerId, bool)>,
    /// Work that the calls of each player did in this step.
    call_work: BTreeMap<PlayerId, u32>,
    /// Warnings already logged, so that a thousand copies of a script log each one once.
    warned: BTreeSet<String>,
    /// By script and hook, while somebody wants to know.
    costs: Option<Costs>,
    /// Compiles files without running them.
    checker: Lua,
    seed: u64,
}

impl ScriptRuntime {
    /// The same `seed` and the same calls give the same game.
    pub fn new(limits: ScriptLimits, seed: u64) -> Self {
        Self {
            shared: Rc::new(Shared::new(limits)),
            sources: Sources::default(),
            vms: BTreeMap::new(),
            declared: BTreeMap::new(),
            instances: BTreeMap::new(),
            having: Default::default(),
            round: 0,
            waiting: BTreeSet::new(),
            faults: Vec::new(),
            runaways: BTreeMap::new(),
            arrivals: Vec::new(),
            call_work: BTreeMap::new(),
            warned: BTreeSet::new(),
            costs: None,
            checker: Lua::new(),
            seed,
        }
    }

    /// Lets somebody stop the scripts that are loaded from now on.
    #[cfg(feature = "debugger")]
    pub fn set_debugger(&mut self, debugger: Rc<crate::debug::Debugger>) {
        self.shared.debugger.replace(Some(debugger));
    }

    /// Takes over breakpoints that were set since the last time.
    fn follow_debugger(&self) {
        #[cfg(feature = "debugger")]
        if self.shared.debugger.borrow().is_some() {
            for vm in self.running_vms() {
                // It only fails without memory, and the script notices that itself.
                let _ = crate::debug::refresh(&vm.lua);
            }
        }
    }

    /// Forgets every entity, timer and event and starts again at time zero. Scripts stay.
    pub fn restart(&mut self, seed: u64) {
        let limits = self.shared.limits;
        self.instances.clear();
        self.having = Default::default();
        self.waiting.clear();
        self.vms.clear();
        self.runaways.clear();
        self.warned.clear();
        self.arrivals.clear();
        let shared = Rc::new(Shared::new(limits));
        #[cfg(feature = "debugger")]
        shared.debugger.swap(&self.shared.debugger);
        self.shared = shared;
        self.seed = seed;
    }

    /// Adds a script or module under the path that bindings and `require` use. Checks that it
    /// compiles, runs nothing.
    pub fn add_script(&mut self, path: &str, source: &str) -> Result<(), Box<Fault>> {
        self.check(path, source)?;
        if self.vms.contains_key(path) || self.running_vms().any(|vm| vm.uses(path)) {
            return Err(self.refusal(path, "the script is running; use reload_script".to_owned()));
        }
        self.sources
            .borrow_mut()
            .insert(path.to_owned(), Rc::from(source));
        Ok(())
    }

    /// Replaces a script or module while the game runs.
    ///
    /// Entities keep the entries of their `persist` table and their random numbers. Timers, waiting
    /// tasks and screens of the old version end, so scripts start theirs again in `on_reload`; `start`
    /// does not run a second time. Entities that an error had stopped run again.
    ///
    /// If the new version does not compile, or fails while it loads for any entity, everything
    /// stays as it was and the fault is returned.
    pub fn reload_script(
        &mut self,
        host: &mut dyn GameHost,
        path: &str,
        source: &str,
    ) -> Result<ReloadReport, Box<Fault>> {
        self.check(path, source)?;
        let shared = self.shared.clone();
        shared.lend(host, || self.reload(path, source))
    }

    fn reload(&mut self, path: &str, source: &str) -> Result<ReloadReport, Box<Fault>> {
        let old = self
            .sources
            .borrow_mut()
            .insert(path.to_owned(), Rc::from(source));
        match self.stage(path) {
            Ok(staged) => Ok(self.commit(staged)),
            Err(fault) => {
                let mut sources = self.sources.borrow_mut();
                match old {
                    Some(old) => sources.insert(path.to_owned(), old),
                    None => sources.remove(path),
                };
                Err(fault)
            }
        }
    }

    /// Loads the new version next to the old one.
    fn stage(&mut self, path: &str) -> Result<Vec<Staged>, Box<Fault>> {
        let affected: Vec<Rc<str>> = self
            .vms
            .iter()
            .filter(|(script, vm)| ***script == *path || vm.as_ref().is_ok_and(|vm| vm.uses(path)))
            .map(|(script, _)| script.clone())
            .collect();
        let mut staged = Vec::new();
        for script in affected {
            let vm = self.new_vm(&script)?;
            let mut entities = Vec::new();
            let running: Vec<EntityId> = self
                .instances
                .iter()
                .filter(|(id, instance)| {
                    instance.script == script && instance.started && !self.waiting.contains(id)
                })
                .map(|(id, _)| *id)
                .collect();
            for id in running {
                let (kept, lost) = self.state_map(id).unwrap_or_default();
                let mut loaded = self.load_body(&vm, id, Some(kept))?;
                loaded.dropped.extend(lost);
                entities.push((id, loaded));
            }
            staged.push(Staged {
                script,
                vm,
                entities,
            });
        }
        Ok(staged)
    }

    fn commit(&mut self, staged: Vec<Staged>) -> ReloadReport {
        let mut report = ReloadReport::default();
        let mut reloaded = BTreeSet::new();
        self.renew_work();
        self.warned.clear();
        for Staged {
            script,
            vm,
            entities,
        } in staged
        {
            report.scripts.push(script.to_string());
            for (id, loaded) in entities {
                report.dropped_state.extend(loaded.dropped.iter().cloned());
                (self.shared.timers.borrow_mut()).remove_entities(&BTreeSet::from([id]));
                self.shared
                    .screens
                    .borrow_mut()
                    .leave(&BTreeSet::from([id]));
                self.install(id, &vm, loaded);
                reloaded.insert(id);
            }
            // Those that failed before their first `start` get another complete try.
            for (id, instance) in &mut self.instances {
                if instance.script == script && !instance.started {
                    instance.stopped = false;
                    self.waiting.insert(*id);
                }
            }
            self.vms.insert(script, Ok(vm));
        }
        report.entities = reloaded.len();
        for id in reloaded {
            let phase = self.usual_phase(id);
            self.call_hook(id, phase, "on_reload", |_| Ok(()));
        }
        self.shared.close_screens();
        report
    }

    /// Gives an entity a script. It loads and starts at the beginning of the next fixed step.
    /// Replaces the script the entity had, without `on_destroy`.
    pub fn attach(&mut self, entity: EntityId, binding: ScriptBinding) {
        self.detach(entity);
        // Each entity has its own stream, so one more script does not shift the others.
        let mut streams = SplitMix64::new(self.seed ^ entity.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        self.waiting.insert(entity);
        self.instances.insert(
            entity,
            Instance {
                script: Rc::from(binding.script),
                vm: None,
                params: binding.params,
                hooks: Hooks::default(),
                env: None,
                persisted: None,
                kept: None,
                returns: false,
                started: false,
                stopped: false,
                rng: Rng::from_seed(streams.next_u64()),
                frame_rng: Rng::from_seed(streams.next_u64()),
                work: (0, 0),
                local: false,
            },
        );
    }

    /// Takes the scripts of entities away that will come back, without `on_destroy`. Timers and
    /// tasks end. Returns what [`Self::bring_back`] needs.
    pub fn put_away(&mut self, entities: &[EntityId]) -> BTreeMap<EntityId, KeptScript> {
        let mut out = BTreeMap::new();
        let mut had = BTreeSet::new();
        for id in entities {
            if let Some(kept) = self.kept(*id) {
                out.insert(*id, kept);
            }
            self.waiting.remove(id);
            if self.remove_instance(*id) {
                had.insert(*id);
            }
        }
        self.forget_all(&had);
        out
    }

    /// What [`Self::put_away`] would return for an entity, for a saved game.
    pub fn kept(&self, entity: EntityId) -> Option<KeptScript> {
        let state = self.state_map(entity).map(|(state, _)| state);
        let instance = self.instances.get(&entity)?;
        // One that has not run yet starts as if nothing had been, unless it was there before.
        let new = self.waiting.contains(&entity) && !instance.returns;
        if new || (state.is_none() && instance.hooks.get("on_return").is_none()) {
            return None;
        }
        Some(KeptScript {
            state: state.unwrap_or_default(),
            seed: instance.rng.clone().next_u64(),
        })
    }

    /// Like [`Self::attach`], for an entity that was put away. The body of the script runs with
    /// what `persist` kept, and then `on_return` in place of `start`, if there is one.
    pub fn bring_back(&mut self, entity: EntityId, binding: ScriptBinding, kept: KeptScript) {
        self.attach(entity, binding);
        if let Some(instance) = self.instances.get_mut(&entity) {
            instance.kept = Some(kept.state);
            instance.returns = true;
            instance.rng = Rng::from_seed(kept.seed);
        }
    }

    /// Takes the script of an entity away without running `on_destroy`.
    pub fn detach(&mut self, entity: EntityId) {
        self.waiting.remove(&entity);
        if self.remove_instance(entity) {
            self.forget_all(&BTreeSet::from([entity]));
        }
    }

    /// Returns whether the entity had a script.
    fn remove_instance(&mut self, id: EntityId) -> bool {
        let Some(instance) = self.instances.remove(&id) else {
            return false;
        };
        instance.hooks.note(id, &mut self.having, false);
        true
    }

    /// Drops what the interpreters share about entities.
    fn forget_all(&self, entities: &BTreeSet<EntityId>) {
        if entities.is_empty() {
            return;
        }
        self.shared.timers.borrow_mut().remove_entities(entities);
        self.shared.screens.borrow_mut().leave(entities);
        let mut watched = self.shared.watched.borrow_mut();
        watched.retain(|_, (entity, _)| !entities.contains(entity));
        let mut nets = self.shared.nets.borrow_mut();
        for id in entities {
            nets.remove(id);
        }
        let mut allowances = self.shared.allowances.borrow_mut();
        allowances.retain(|(id, _, _), _| !entities.contains(id));
    }

    /// Destroys an entity at the end of the next fixed step, as `entity:destroy()` does. Use this
    /// instead of removing it from the game directly, so that `on_destroy` runs.
    pub fn destroy(&mut self, entity: EntityId) {
        self.shared.doomed.borrow_mut().insert(entity);
    }

    /// Queues an event for the next fixed step, for one entity or for every scripted one.
    pub fn send_event(&mut self, target: Option<EntityId>, event: Event) {
        self.shared.events.borrow_mut().push((target, event));
    }

    /// Has the function of a script called that belongs to a handler of [`GameHost::show_screen`].
    /// `value` is the new value of a control.
    pub fn screen_used(&mut self, handler: u64, value: Option<ScriptValue>) {
        self.shared.screens.borrow_mut().used.push((handler, value));
    }

    /// Runs one fixed step. `contacts` are those physics found since the last one, in any order.
    ///
    /// Order: new scripts load and start, contacts, screens, events, timers, `fixed_update`, and last
    /// `on_destroy`. Within each part entities go by ascending id.
    pub fn fixed_update(&mut self, host: &mut dyn GameHost, dt: f64, contacts: &[Contact]) {
        self.follow_debugger();
        let shared = self.shared.clone();
        shared.lend(host, || self.step(dt, contacts));
    }

    /// Runs `control` of an entity for one step, which ends `time` seconds after the level started.
    /// `replay` says that the same step ran before from another place.
    pub fn control(
        &mut self,
        host: &mut dyn GameHost,
        entity: EntityId,
        (time, dt): (f64, f64),
        replay: bool,
    ) {
        if !self.has_control(entity) {
            return;
        }
        self.follow_debugger();
        let shared = self.shared.clone();
        let before = shared.time.replace(time);
        shared.replay.set(replay);
        // The server and the computer of the player draw the same numbers for the same step.
        let step = (time / dt).round() as u64;
        let mut streams = SplitMix64::new(step ^ entity.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut rng = Rng::from_seed(streams.next_u64());
        shared.lend(host, || {
            if let Some(instance) = self.instances.get_mut(&entity) {
                instance.work = (self.round, 0);
                std::mem::swap(&mut instance.frame_rng, &mut rng);
            }
            self.call_hook(entity, Phase::Control, "control", |_| Ok(dt));
            if let Some(instance) = self.instances.get_mut(&entity) {
                std::mem::swap(&mut instance.frame_rng, &mut rng);
            }
        });
        shared.replay.set(false);
        shared.time.set(before);
    }

    /// Whether the script of the entity runs and has the hook `control`.
    pub fn has_control(&self, entity: EntityId) -> bool {
        self.has_hook(entity, "control")
    }

    /// Whether the script of the entity runs and does something in every step.
    pub fn has_step(&self, entity: EntityId) -> bool {
        self.has_hook(entity, "fixed_update")
    }

    /// The entities that have `control`, in ascending order.
    pub fn steered(&self) -> Vec<EntityId> {
        self.ids_with("control")
    }

    /// Runs one step on a computer that only shows what a server decides, `time` seconds after the
    /// level started. New scripts load, and the hooks for players' computers run. What only this
    /// computer has gets the hooks of a server here, also from `contacts`.
    pub fn client_update(
        &mut self,
        host: &mut dyn GameHost,
        (time, dt): (f64, f64),
        contacts: &[Contact],
    ) {
        self.follow_debugger();
        let shared = self.shared.clone();
        shared.time.set(time);
        shared.lend(host, || {
            self.renew_work();
            let events = shared.events.take();
            let age = shared.timers.borrow().age();
            self.adopt_spawned();
            self.start_waiting();
            self.deliver_contacts(contacts);
            self.show_changes();
            self.run_calls(false);
            self.use_screens();
            self.deliver_events(events);
            self.run_timers(age);
            for id in self.ids_with("fixed_update") {
                self.call_hook(id, Phase::Step, "fixed_update", |_| Ok(dt));
            }
            self.adopt_spawned();
            self.destroy_doomed();
            shared.close_screens();
        });
    }

    /// Calls `on_player_joined` or `on_player_left` of every script in the next fixed step.
    pub fn player_changed(&mut self, player: PlayerId, joined: bool) {
        self.arrivals.push((player, joined));
        if !joined {
            let mut allowances = self.shared.allowances.borrow_mut();
            allowances.retain(|(_, from, _), _| *from != player);
        }
    }

    /// Takes a call that came over the network and was `bytes` long there. `owner` is the owner of
    /// the entity. A call that its script did not declare like this is refused with the reason.
    pub fn receive_call(
        &mut self,
        call: Call,
        bytes: usize,
        owner: Option<PlayerId>,
    ) -> Result<(), String> {
        self.shared.check_call(&call, bytes, owner)?;
        self.shared.calls.borrow_mut().push(call);
        Ok(())
    }

    /// Has `on_net_change` called for a value that arrived from the server.
    pub fn value_changed(&mut self, entity: EntityId, key: String, old: Option<ScriptValue>) {
        self.shared.changes.borrow_mut().push((entity, key, old));
    }

    /// The properties of an entity that its script wants others to see. `None` until it is loaded.
    pub fn with_replicated<R>(
        &self,
        entity: EntityId,
        read: impl FnOnce(&BTreeMap<String, Audience>) -> R,
    ) -> Option<R> {
        let nets = self.shared.nets.borrow();
        nets.get(&entity)?.replicated.as_ref().map(read)
    }

    /// Whether the entity has a script that has not been loaded yet.
    pub fn is_waiting(&self, entity: EntityId) -> bool {
        self.waiting.contains(&entity)
    }

    /// Runs what players do to menus, events and calls while the time of the game stands still or is
    /// slower than usual. Timers, contacts and `fixed_update` wait for the next step.
    pub fn stand_still(&mut self, host: &mut dyn GameHost) {
        let shared = self.shared.clone();
        shared.lend(host, || {
            self.renew_work();
            let events = shared.events.take();
            self.adopt_spawned();
            self.start_waiting();
            self.run_calls(true);
            self.use_screens();
            self.deliver_events(events);
            self.adopt_spawned();
            self.destroy_doomed();
            self.show_changes();
            self.run_calls(false);
            shared.close_screens();
        });
    }

    /// Calls `on_quit` of every script that has it. Returns whether any does, because then it is up
    /// to the scripts whether the program ends.
    pub fn asked_to_quit(&mut self, host: &mut dyn GameHost) -> bool {
        let started = |id: &EntityId| self.instances.get(id).is_some_and(|i| i.started);
        let ids: Vec<EntityId> = self
            .ids_with("on_quit")
            .into_iter()
            .filter(started)
            .collect();
        let shared = self.shared.clone();
        shared.lend(host, || {
            self.renew_work();
            for id in &ids {
                let phase = self.usual_phase(*id);
                self.call_hook(*id, phase, "on_quit", |_| Ok(()));
            }
            shared.close_screens();
        });
        !ids.is_empty()
    }

    /// Runs `frame_update` once per drawn frame, after the fixed steps of that frame. Scripts
    /// cannot change the game here, apart from placing entities such as cameras.
    ///
    /// `dt` is how far the time of the game went, and `real` how long the frame took.
    pub fn frame_update(&mut self, host: &mut dyn GameHost, dt: f64, real: f64) {
        self.follow_debugger();
        let shared = self.shared.clone();
        shared.lend(host, || {
            self.renew_work();
            for id in self.ids_with("frame_update") {
                self.call_hook(id, Phase::Frame, "frame_update", |_| Ok((dt, real)));
            }
            shared.close_screens();
        });
    }

    /// Runs a function of an entity's script as a task, which may wait. `None` if there is no such
    /// function or no script that runs. Whoever gets [`TaskState::Running`] has to ask for its end
    /// with [`Self::task_state`] or stop it with [`Self::end_task`].
    pub fn begin_task(
        &mut self,
        host: &mut dyn GameHost,
        entity: EntityId,
        name: &str,
        with: Option<&ScriptValue>,
    ) -> Option<TaskState> {
        let env = self.instances.get(&entity)?.env.clone()?;
        let Ok(Value::Function(function)) = env.raw_get::<Value>(name) else {
            return None;
        };
        let shared = self.shared.clone();
        let mut state = TaskState::Over(false);
        shared.lend(host, || {
            let phase = self.usual_phase(entity);
            self.call(entity, phase, "mind", |_, lua| {
                let args = with.map(|value| to_lua(lua, value)).transpose()?;
                let id = shared.timers.borrow_mut().new_id();
                let thread = lua.create_thread(function)?;
                let args = args.into_iter().collect();
                state = match shared.run_task(id, thread, args)? {
                    Some(result) => TaskState::Over(succeeded(&result)),
                    None => {
                        shared.watched.borrow_mut().insert(id, (entity, None));
                        TaskState::Running(id)
                    }
                };
                Ok(())
            });
        });
        Some(state)
    }

    /// How a task goes that [`Self::begin_task`] began. Once it is over it is forgotten.
    pub fn task_state(&self, id: u64) -> TaskState {
        let mut watched = self.shared.watched.borrow_mut();
        match watched.get(&id) {
            // Its script has stopped or is gone.
            Some((_, None)) if !self.shared.timers.borrow().waits(id) => {}
            Some((_, None)) => return TaskState::Running(id),
            Some((_, Some(good))) => {
                let good = *good;
                watched.remove(&id);
                return TaskState::Over(good);
            }
            None => {}
        }
        watched.remove(&id);
        TaskState::Over(false)
    }

    /// Stops a task where it waits.
    pub fn end_task(&mut self, entity: EntityId, id: u64) {
        self.shared.watched.borrow_mut().remove(&id);
        self.shared.timers.borrow_mut().cancel(id, entity);
    }

    /// Everything that went wrong since the last call. The host's log has it too.
    pub fn take_faults(&mut self) -> Vec<Fault> {
        std::mem::take(&mut self.faults)
    }

    /// Whether the entity has a script that an error has not stopped.
    pub fn is_running(&self, entity: EntityId) -> bool {
        self.instances
            .get(&entity)
            .is_some_and(|instance| !instance.stopped)
    }

    /// The `persist` table of an entity. Entries that are not plain data, such as functions, are
    /// left out.
    pub fn state(&self, entity: EntityId) -> Option<ScriptValue> {
        Some(ScriptValue::Map(self.state_map(entity)?.0))
    }

    /// The parameters a script declares and their defaults, once it has been loaded. For the
    /// property panel of an editor.
    pub fn declared_parameters(&self, script: &str) -> Option<&BTreeMap<String, ScriptValue>> {
        self.declared.get(script)
    }

    /// Begins or ends to count what scripts cost.
    pub fn count_costs(&mut self, on: bool) {
        self.costs = on.then(BTreeMap::new);
    }

    /// What scripts cost since the last call.
    pub fn take_costs(&mut self) -> Vec<ScriptCost> {
        let costs = self.costs.as_mut().map(std::mem::take).into_iter();
        let costs = costs
            .flatten()
            .map(|((script, hook), (calls, time))| ScriptCost {
                script: script.to_string(),
                hook,
                calls,
                time,
            });
        costs.collect()
    }

    /// Bytes the interpreter of a script uses now.
    pub fn used_memory(&self, script: &str) -> Option<usize> {
        let vm = self.vms.get(script)?.as_ref().ok()?;
        Some(vm.lua.used_memory())
    }

    /// Seconds of fixed steps so far.
    pub fn time(&self) -> f64 {
        self.shared.time.get()
    }

    /// A number that differs as soon as script state, random numbers, timers or waiting events
    /// differ. Two runs of a replay must agree on it after every step.
    pub fn checksum(&self) -> u64 {
        let mut hash = Fnv1a64Hasher::new();
        hash.update(&self.shared.tick.get().to_le_bytes());
        hash.update(&self.shared.time.get().to_bits().to_le_bytes());
        for (id, instance) in &self.instances {
            hash.update(&id.to_le_bytes());
            ScriptValue::Text(instance.script.to_string()).add_to_hash(&mut hash);
            hash.update(&[u8::from(instance.started), u8::from(instance.stopped)]);
            hash.update(&instance.rng.clone().next_u64().to_le_bytes());
            if let Some(state) = self.state(*id) {
                state.add_to_hash(&mut hash);
            }
        }
        self.shared.timers.borrow().hash(&mut hash);
        for (target, event) in self.shared.events.borrow().iter() {
            hash.update(&target.unwrap_or(0).to_le_bytes());
            hash.update(&event.sender.unwrap_or(0).to_le_bytes());
            ScriptValue::Text(event.name.clone()).add_to_hash(&mut hash);
            if let Some(data) = &event.data {
                data.add_to_hash(&mut hash);
            }
        }
        hash.finish()
    }

    // ------------------------------------------------------------ a fixed step

    fn step(&mut self, dt: f64, contacts: &[Contact]) {
        self.shared.time.set(self.shared.time.get() + dt);
        self.shared.tick.set(self.shared.tick.get() + 1);
        self.renew_work();
        // What scripts send or time from here on waits for the next step.
        let events = self.shared.events.take();
        let age = self.shared.timers.borrow().age();
        self.doom_children();
        self.adopt_spawned();
        self.start_waiting();
        for (player, joined) in std::mem::take(&mut self.arrivals) {
            let hook = if joined {
                "on_player_joined"
            } else {
                "on_player_left"
            };
            for id in self.ids_with(hook) {
                self.call_hook(id, Phase::Step, hook, |_| Ok(player));
            }
        }
        self.deliver_contacts(contacts);
        self.deliver_breaks();
        self.deliver_joint_breaks();
        self.deliver_walk_events();
        self.run_calls(true);
        self.use_screens();
        self.deliver_events(events);
        self.run_timers(age);
        for id in self.ids_with("fixed_update") {
            self.call_hook(id, Phase::Step, "fixed_update", |_| Ok(dt));
        }
        self.adopt_spawned();
        self.destroy_doomed();
        self.show_changes();
        self.run_calls(false);
        self.shared.close_screens();
    }

    /// The hooks that decide the game run on the server, and not for things that only one computer
    /// has.
    fn serves(&self, id: EntityId) -> bool {
        self.shared.side.get().server && self.instances.get(&id).is_some_and(|i| !i.local)
    }

    /// Whether the entity gets the hooks that decide what it does: on the server, or on the only
    /// computer that has it.
    fn lives(&self, id: EntityId) -> bool {
        self.serves(id) || self.instances.get(&id).is_some_and(|i| i.local)
    }

    /// The phase of hooks that run on every computer.
    fn usual_phase(&self, id: EntityId) -> Phase {
        if self.serves(id) {
            Phase::Step
        } else {
            Phase::Client
        }
    }

    /// Tells scripts which replicated values are new.
    fn show_changes(&mut self) {
        let changes = self.shared.changes.take();
        if !self.shared.side.get().shows {
            return;
        }
        let shared = self.shared.clone();
        for (id, key, old) in changes {
            self.call_hook(id, Phase::Client, "on_net_change", |lua| {
                let new = shared.host(|host| host.property(id, &key))?;
                let [new, old] = [&new, &old].map(|value| match value {
                    Some(value) => to_lua(lua, value),
                    None => Ok(Value::Nil),
                });
                Ok((key.as_str(), new?, old?))
            });
        }
    }

    /// Runs the calls that wait for the server, or those that wait for a player's computer.
    fn run_calls(&mut self, to_server: bool) {
        let (now, later) = (self.shared.calls.take().into_iter())
            .partition(|call: &Call| call.from.is_some() == to_server);
        self.shared.calls.replace(later);
        for call in now {
            let Some(spec) = self.shared.run_of(&call) else {
                continue;
            };
            let run =
                |_: &Hooks, lua: &Lua| invoke::<()>(lua, &spec.run, net::arguments(lua, &call)?);
            let Some(player) = call.from else {
                self.call(call.entity, Phase::Client, "call", run);
                continue;
            };
            if self.shared.is_doomed(call.entity) || !self.serves(call.entity) {
                continue;
            }
            // The work of players is counted apart from that of the script, and a fault only ends
            // the call. Otherwise a player could stop the script for everybody.
            let limit = self.shared.limits.work_per_step;
            let used = self.call_work.get(&player).copied();
            let used = used.unwrap_or(limit - limit / CALL_SHARE);
            let Some(instance) = self.instances.get_mut(&call.entity) else {
                continue;
            };
            let own = std::mem::replace(&mut instance.work, (self.round, used));
            self.shared.caller.set(Some((player, call.late)));
            let ran = self.run(call.entity, Phase::Step, "call", run);
            self.shared.caller.set(None);
            if let Some(instance) = self.instances.get_mut(&call.entity) {
                self.call_work.insert(player, instance.work.1);
                instance.work = own;
            }
            if let Ran::Failed(fault) = ran {
                let text = format!("`{}` called by player {player}: {fault}", call.name);
                if self.warned.len() < MAX_WARNED && self.warned.insert(text) {
                    self.report(fault);
                }
            }
        }
    }

    /// Entities the game itself destroyed since the last step take their children along.
    fn doom_children(&self) {
        let roots = self.shared.doomed.borrow().clone();
        for root in roots {
            let all = self.shared.host(|host| match host.exists(root) {
                true => host.subtree(root),
                false => Vec::new(),
            });
            self.shared
                .doomed
                .borrow_mut()
                .extend(all.unwrap_or_default());
        }
    }

    fn renew_work(&mut self) {
        self.runaways.clear();
        self.call_work.clear();
        self.round += 1;
    }

    /// The entities whose script runs and has the hook `name`, in ascending order.
    fn ids_with(&self, name: &str) -> Vec<EntityId> {
        let index = HOOKS.iter().position(|hook| *hook == name);
        index.map_or_else(Vec::new, |index| {
            self.having[index].iter().copied().collect()
        })
    }

    /// Takes over the scripts of entities that `world.spawn` created.
    fn adopt_spawned(&mut self) {
        let spawned = self.shared.spawned.take();
        for (id, binding) in spawned {
            // It may have been destroyed again already.
            if self.shared.host(|host| host.exists(id)).unwrap_or(false) {
                self.attach(id, binding);
                let local = self.shared.host(|host| host.is_local(id));
                if let Some(instance) = self.instances.get_mut(&id) {
                    instance.local = local.unwrap_or(false);
                }
            }
        }
    }

    fn start_waiting(&mut self) {
        let waiting = std::mem::take(&mut self.waiting);
        for &id in &waiting {
            self.load_first_time(id);
        }
        // Separate from loading, so that every script exists before the first one starts.
        let shows = self.shared.side.get().shows;
        for &id in &waiting {
            let back = (self.instances.get(&id))
                .is_some_and(|i| i.returns && i.hooks.get("on_return").is_some());
            let hook = if back { "on_return" } else { "start" };
            let fine = !self.lives(id) || self.call_hook(id, Phase::Step, hook, |_| Ok(()));
            if fine
                && self.is_running(id)
                && !self.shared.is_doomed(id)
                && let Some(instance) = self.instances.get_mut(&id)
            {
                instance.started = true;
            }
        }
        for &id in waiting.iter().filter(|_| shows) {
            self.call_hook(id, Phase::Client, "client_start", |_| Ok(()));
        }
    }

    fn load_first_time(&mut self, id: EntityId) {
        let Some(script) = self
            .instances
            .get(&id)
            .map(|instance| instance.script.clone())
        else {
            return;
        };
        if !self.vms.contains_key(&script) {
            let vm = self.new_vm(&script);
            if let Err(fault) = &vm {
                self.report(fault.clone());
            }
            self.vms.insert(script.clone(), vm);
        }
        let Some(Ok(vm)) = self.vms.get(&script).cloned() else {
            // Reported once above, not again for every entity.
            self.stop(id, None);
            return;
        };
        let instance = self.instances.get(&id);
        let kept = instance.filter(|i| i.returns).and_then(|i| i.kept.clone());
        match self.load_body(&vm, id, kept) {
            Ok(loaded) => self.install(id, &vm, loaded),
            Err(fault) => self.stop(id, Some(fault)),
        }
    }

    /// Tells scripts what came apart.
    fn deliver_breaks(&mut self) {
        let events = self
            .shared
            .host(|host| host.breaking().map(|host| host.take_breaks()));
        for (id, event) in events.ok().flatten().unwrap_or_default() {
            self.call_hook(id, Phase::Step, "on_break", |lua| {
                crate::breaking::event(lua, &event)
            });
        }
    }

    /// Tells scripts which joints gave way.
    fn deliver_joint_breaks(&mut self) {
        let events = self
            .shared
            .host(|host| host.joints().map(|host| host.take_joint_breaks()));
        for (id, event) in events.ok().flatten().unwrap_or_default() {
            self.call_hook(id, Phase::Step, "on_joint_break", |lua| {
                crate::joints::event(lua, &event)
            });
        }
    }

    /// Hooks of walkers that arrived, cannot, or stand at a link.
    fn deliver_walk_events(&mut self) {
        let events = self
            .shared
            .host(|host| host.navigation().map(|nav| nav.take_walk_events()));
        let Ok(Some(events)) = events else {
            return;
        };
        for (id, event) in events {
            match event {
                WalkEvent::Arrived => {
                    self.call_hook(id, Phase::Step, "on_arrived", |_| Ok(()));
                }
                WalkEvent::Unreachable => {
                    self.call_hook(id, Phase::Step, "on_unreachable", |_| Ok(()));
                }
                WalkEvent::Link { from, to } => {
                    self.call_hook(id, Phase::Step, "on_link", |_| {
                        Ok((vector(from), vector(to)))
                    });
                }
            }
        }
    }

    /// Whether the script of the entity runs and has the hook `name`.
    pub fn has_hook(&self, entity: EntityId, name: &str) -> bool {
        self.instances
            .get(&entity)
            .is_some_and(|instance| !instance.stopped && instance.hooks.get(name).is_some())
    }

    fn deliver_contacts(&mut self, contacts: &[Contact]) {
        let mut contacts = contacts.to_vec();
        contacts.sort_by_key(|c| (c.kind.rank(), c.a.min(c.b), c.a.max(c.b)));
        for contact in contacts {
            for (me, other, side) in [(contact.a, contact.b, 1.0), (contact.b, contact.a, -1.0)] {
                match contact.kind {
                    ContactKind::TriggerEnter => {
                        self.call_hook(me, Phase::Step, "on_trigger_enter", |lua| {
                            entity(lua, other)
                        });
                    }
                    ContactKind::TriggerExit => {
                        self.call_hook(me, Phase::Step, "on_trigger_exit", |lua| {
                            entity(lua, other)
                        });
                    }
                    ContactKind::Collision {
                        point,
                        normal,
                        impulse,
                    } => {
                        let shared = self.shared.clone();
                        self.call_hook(me, Phase::Step, "on_collision", |lua| {
                            let hit = lua.create_table_with_capacity(0, 4)?;
                            hit.raw_set("point", vector(point))?;
                            hit.raw_set("normal", vector(normal * side))?;
                            hit.raw_set("impulse", impulse)?;
                            set_material(lua, &shared, &hit, point, other)?;
                            Ok((entity(lua, other)?, hit))
                        });
                    }
                }
            }
        }
    }

    /// Runs what belongs to the buttons and controls that the player has used.
    fn use_screens(&mut self) {
        let used = std::mem::take(&mut self.shared.screens.borrow_mut().used);
        for (number, value) in used {
            let handler = self.shared.screens.borrow().handler(number);
            let Some(Handler { entity, run, .. }) = handler else {
                continue;
            };
            if self.shared.is_doomed(entity) {
                continue;
            }
            let shared = self.shared.clone();
            let phase = self.usual_phase(entity);
            self.call(entity, phase, "ui", |_, lua| {
                let args = value.map(|value| to_lua(lua, &value)).transpose()?;
                let id = shared.timers.borrow_mut().new_id();
                let thread = lua.create_thread(run)?;
                let args = args.into_iter().collect();
                shared.run_task(id, thread, args).map(|_| ())
            });
        }
        self.shared.screens.borrow_mut().forget_old();
    }

    fn deliver_events(&mut self, events: Vec<(Option<EntityId>, Event)>) {
        let everyone = match events.iter().any(|(target, _)| target.is_none()) {
            true => self.ids_with("on_event"),
            false => Vec::new(),
        };
        for (target, event) in events {
            if let Some(id) = target.filter(|id| !self.instances.contains_key(id)) {
                let _ = self.shared.host(|host| host.keep_event(id, &event));
                continue;
            }
            self.shared.everywhere.set(event.everywhere);
            let receivers = match &target {
                Some(id) => std::slice::from_ref(id),
                None => everyone.as_slice(),
            };
            for &id in receivers {
                let phase = self.usual_phase(id);
                self.call_hook(id, phase, "on_event", |lua| {
                    let data = match &event.data {
                        Some(data) => to_lua(lua, data)?,
                        None => Value::Nil,
                    };
                    let sender = entity_or_nil(lua, event.sender)?;
                    Ok((event.name.as_str(), data, sender))
                });
            }
        }
        self.shared.everywhere.set(false);
    }

    /// Runs the due timers that are older than `age`.
    fn run_timers(&mut self, age: u64) {
        let now = self.shared.time.get();
        loop {
            let next = self.shared.timers.borrow_mut().take_due(now, age);
            let Some((due, timer)) = next else {
                return;
            };
            let Timer {
                id,
                entity,
                phase,
                action,
            } = timer;
            let shared = self.shared.clone();
            if shared.is_doomed(entity) {
                continue;
            }
            self.call(entity, phase, "task", |_, lua| match action {
                Action::Resume(thread) => {
                    let result = shared.run_task(id, thread, Vec::new())?;
                    if let Some(result) = result
                        && let Some(end) = shared.watched.borrow_mut().get_mut(&id)
                    {
                        end.1 = Some(succeeded(&result));
                    }
                    Ok(())
                }
                Action::Call(function, args) => shared
                    .run_task(id, lua.create_thread(function)?, args)
                    .map(|_| ()),
                Action::Repeat(function, seconds) => {
                    let thread = lua.create_thread(function.clone())?;
                    // Queued again first, so that the function can cancel its own timer.
                    let again = Timer {
                        id,
                        entity,
                        phase,
                        action: Action::Repeat(function, seconds),
                    };
                    shared
                        .timers
                        .borrow_mut()
                        .add((due + seconds).max(now), again);
                    let run = shared.timers.borrow_mut().new_id();
                    let result = shared.run_task(run, thread, Vec::new())?;
                    if matches!(
                        result.as_ref().and_then(|r| r.front()),
                        Some(Value::Boolean(false))
                    ) {
                        shared.timers.borrow_mut().cancel(id, entity);
                    }
                    Ok(())
                }
            });
        }
    }

    fn destroy_doomed(&mut self) {
        let mut gone = BTreeSet::new();
        loop {
            let next = self
                .shared
                .doomed
                .borrow()
                .iter()
                .find(|id| !gone.contains(*id))
                .copied();
            let Some(root) = next else {
                break;
            };
            gone.insert(root);
            let all = self
                .shared
                .host(|host| match host.exists(root) {
                    true => host.subtree(root),
                    false => Vec::new(),
                })
                .unwrap_or_default();
            for &id in &all {
                if self.lives(id) {
                    self.run_hook(id, Phase::Step, "on_destroy", |_| Ok(()));
                }
                gone.insert(id);
            }
            let _ = self.shared.host(|host| host.destroy(root));
            for id in &all {
                self.remove_instance(*id);
                self.waiting.remove(id);
            }
            self.forget_all(&all.into_iter().collect());
            // The game may have removed the entity by itself.
            self.detach(root);
        }
        self.shared.doomed.borrow_mut().clear();
    }

    // ------------------------------------------------------------ single calls

    /// Calls a hook if the script has it. Returns whether the script is fine.
    fn call_hook<A: IntoLuaMulti>(
        &mut self,
        id: EntityId,
        phase: Phase,
        hook: &'static str,
        args: impl FnOnce(&Lua) -> mlua::Result<A>,
    ) -> bool {
        !self.shared.is_doomed(id) && self.run_hook(id, phase, hook, args)
    }

    /// Like [`Self::call_hook`], also for an entity that is about to go away.
    fn run_hook<A: IntoLuaMulti>(
        &mut self,
        id: EntityId,
        phase: Phase,
        hook: &'static str,
        args: impl FnOnce(&Lua) -> mlua::Result<A>,
    ) -> bool {
        if let Some(instance) = self.instances.get(&id)
            && !instance.stopped
            && instance.hooks.get(hook).is_none()
        {
            let runs = phase != Phase::Step || self.shared.side.get().server || instance.local;
            return runs && !self.waiting.contains(&id);
        }
        self.call(id, phase, hook, |hooks, lua| match hooks.get(hook) {
            Some(function) => invoke(lua, function, args(lua)?),
            None => Ok(()),
        })
    }

    /// Runs code of an entity's script within its limits. A script that fails is stopped. Returns
    /// whether the script is fine.
    fn call(
        &mut self,
        id: EntityId,
        phase: Phase,
        hook: &'static str,
        run: impl FnOnce(&Hooks, &Lua) -> mlua::Result<()>,
    ) -> bool {
        match self.run(id, phase, hook, run) {
            Ran::Skipped => false,
            Ran::Fine => true,
            Ran::Failed(fault) => {
                self.stop(id, Some(fault));
                false
            }
        }
    }

    fn run(
        &mut self,
        id: EntityId,
        phase: Phase,
        hook: &'static str,
        run: impl FnOnce(&Hooks, &Lua) -> mlua::Result<()>,
    ) -> Ran {
        if self.waiting.contains(&id) {
            return Ran::Skipped;
        }
        let Some(instance) = self.instances.get_mut(&id).filter(|i| !i.stopped) else {
            return Ran::Skipped;
        };
        let phase = match phase {
            // Things that only this computer has decide about themselves and nothing else.
            Phase::Step if instance.local => Phase::Client,
            Phase::Step if !self.shared.side.get().server => return Ran::Skipped,
            _ => phase,
        };
        let Some(vm) = &instance.vm else {
            return Ran::Skipped;
        };
        let rng = match phase {
            Phase::Frame | Phase::Client | Phase::Control => &mut instance.frame_rng,
            Phase::Load | Phase::Step => &mut instance.rng,
        };
        let shared = &self.shared;
        let work = match instance.work {
            (round, work) if round == self.round => work,
            _ => 0,
        };
        shared.enter(id, &instance.script, phase, work);
        std::mem::swap(&mut *shared.rng.borrow_mut(), rng);
        let result = run(&instance.hooks, &vm.lua);
        std::mem::swap(&mut *shared.rng.borrow_mut(), rng);
        instance.work = (self.round, shared.work.get());
        if let Some(costs) = &mut self.costs {
            let cost = costs.entry((instance.script.clone(), hook)).or_default();
            cost.0 += 1;
            cost.1 += shared.call_time();
        }
        let Some((kind, error)) = shared.verdict(result) else {
            return Ran::Fine;
        };
        let mut fault = Box::new(Fault::new(&error, kind, &instance.script, Some(id), hook));
        if fault.kind == FaultKind::Memory {
            fault.message = shared.memory_message();
            // The interpreter had no memory left to say where. The hook is the best guess.
            if let (None, Some(function)) = (fault.line, instance.hooks.get(hook)) {
                let place = function.info();
                fault.line = place.line_defined.and_then(|line| u32::try_from(line).ok());
            }
        }
        Ran::Failed(fault)
    }

    /// Ends the script of an entity. Its state is kept for a reload.
    fn stop(&mut self, id: EntityId, fault: Option<Box<Fault>>) {
        let kept = self.state_map(id).map(|(state, _)| state);
        let Some(instance) = self.instances.get_mut(&id) else {
            return;
        };
        let script = instance.script.clone();
        instance.stopped = true;
        instance.kept = kept;
        std::mem::take(&mut instance.hooks).note(id, &mut self.having, false);
        instance.vm = None;
        instance.env = None;
        instance.persisted = None;
        (self.shared.timers.borrow_mut()).remove_entities(&BTreeSet::from([id]));
        self.shared
            .screens
            .borrow_mut()
            .leave(&BTreeSet::from([id]));
        let Some(fault) = fault else {
            return;
        };
        let kind = fault.kind;
        self.report(fault);
        match kind {
            FaultKind::Memory => {
                if let Some(Ok(vm)) = self.vms.get(&script) {
                    // Makes room for the other entities. If this fails they report it themselves.
                    let _ = vm.lua.gc_collect();
                }
            }
            FaultKind::Budget | FaultKind::Stalled | FaultKind::Stopped => {
                let copies = self.runaways.entry(script.clone()).or_default();
                *copies += 1;
                if *copies == RUNAWAY_COPIES {
                    self.stop_all(&script);
                }
            }
            FaultKind::Syntax | FaultKind::Error => {}
        }
    }

    fn stop_all(&mut self, script: &Rc<str>) {
        let rest: Vec<EntityId> = self
            .instances
            .iter()
            .filter(|(_, instance)| instance.script == *script && !instance.stopped)
            .map(|(id, _)| *id)
            .collect();
        for &id in &rest {
            self.waiting.remove(&id);
            self.stop(id, None);
        }
        self.report(self.refusal(
            script,
            format!(
                "{RUNAWAY_COPIES} copies did not finish in one step, so the other {} were stopped too",
                rest.len()
            ),
        ));
    }

    fn report(&mut self, fault: Box<Fault>) {
        let _ = self
            .shared
            .host(|host| host.log(LogLevel::Error, &fault.to_string()));
        if self.faults.len() == MAX_FAULTS {
            self.faults.remove(0);
        }
        self.faults.push(*fault);
    }

    // ------------------------------------------------------------ loading

    /// Checks the path and the syntax.
    fn check(&self, path: &str, source: &str) -> Result<(), Box<Fault>> {
        if module_path("", path).as_deref() != Some(path)
            || validate_relative_path("script", path).is_err()
            || path.contains('\\')
            || path.len() > MAX_PATH
        {
            return Err(self.refusal(
                path,
                format!("a script needs a plain relative path that ends with .luau, at most {MAX_PATH} characters"),
            ));
        }
        if source.len() > MAX_SCRIPT_BYTES {
            return Err(self.refusal(
                path,
                format!("the script is larger than {MAX_SCRIPT_BYTES} bytes"),
            ));
        }
        compile(&self.checker, path, source, None)
            .map(|_| ())
            .map_err(|error| Box::new(Fault::new(&error, None, path, None, "load")))
    }

    fn refusal(&self, path: &str, message: String) -> Box<Fault> {
        Box::new(Fault {
            kind: FaultKind::Error,
            script: path.to_owned(),
            entity: None,
            hook: "load".to_owned(),
            file: path.to_owned(),
            line: None,
            message,
            stack: Vec::new(),
        })
    }

    fn running_vms(&self) -> impl Iterator<Item = &ScriptVm> {
        self.vms.values().filter_map(|vm| vm.as_deref().ok())
    }

    fn new_vm(&self, script: &Rc<str>) -> Result<Rc<ScriptVm>, Box<Fault>> {
        self.shared.enter(0, script, Phase::Load, 0);
        let result = ScriptVm::new(script, &self.sources, &self.shared);
        let stopped = self.shared.stop.take();
        result.map(Rc::new).map_err(|error| {
            let (kind, error) = match stopped {
                Some((kind, error)) => (Some(kind), error),
                None => (None, error),
            };
            Box::new(Fault::new(&error, kind, script, None, "load"))
        })
    }

    /// Runs the body of a script for one entity. `kept` is its state from before a reload.
    fn load_body(
        &self,
        vm: &ScriptVm,
        id: EntityId,
        kept: Option<BTreeMap<String, ScriptValue>>,
    ) -> Result<Loaded, Box<Fault>> {
        let shared = &self.shared;
        let Some(instance) = self.instances.get(&id) else {
            return Err(self.refusal("", format!("entity {id} has no script")));
        };
        let script = &instance.script;
        shared.loading.replace(Loading {
            params: instance.params.clone(),
            kept,
            ..Loading::default()
        });
        shared.rng.replace(instance.rng.clone());
        shared.enter(id, script, Phase::Load, 0);
        let mut globals = None;
        let result = vm.load(id).map(|env| globals = Some(env));
        let verdict = shared.verdict(result);
        let loading = shared.loading.take();
        let failed = |kind, error| {
            let mut fault = Box::new(Fault::new(&error, kind, script, Some(id), "load"));
            if fault.kind == FaultKind::Memory {
                fault.message = shared.memory_message();
            }
            fault
        };
        if let Some((kind, error)) = verdict {
            return Err(failed(kind, error));
        }
        let (hooks, mut warnings) = globals
            .as_ref()
            .map_or_else(|| Ok(Default::default()), |env| find_hooks(env, script))
            .map_err(|error| failed(None, error))?;
        let declared = loading.declared.unwrap_or_default();
        for key in instance
            .params
            .keys()
            .filter(|key| !declared.contains_key(*key))
        {
            warnings.push(format!(
                "{script}: the level sets `{key}`, which the script does not declare with `parameters`"
            ));
        }
        let mut dropped = loading.dropped;
        // Still there if the new version does not call `persist` at all.
        dropped.extend(loading.kept.unwrap_or_default().into_keys());
        Ok(Loaded {
            hooks,
            env: globals,
            persisted: loading.persisted,
            declared,
            dropped,
            warnings,
            net: loading.net,
            rng: shared.rng.borrow().clone(),
        })
    }

    fn install(&mut self, id: EntityId, vm: &Rc<ScriptVm>, loaded: Loaded) {
        let Some(instance) = self.instances.get_mut(&id) else {
            return;
        };
        instance.hooks.note(id, &mut self.having, false);
        loaded.hooks.note(id, &mut self.having, true);
        instance.hooks = loaded.hooks;
        instance.vm = Some(vm.clone());
        instance.env = loaded.env;
        instance.persisted = loaded.persisted;
        instance.kept = None;
        instance.stopped = false;
        instance.rng = loaded.rng;
        self.shared
            .nets
            .borrow_mut()
            .insert(id, Rc::new(loaded.net));
        if self.declared.get(&instance.script) != Some(&loaded.declared) {
            self.declared
                .insert(instance.script.clone(), loaded.declared);
        }
        for warning in loaded.warnings {
            if self.warned.len() < MAX_WARNED && !self.warned.contains(&warning) {
                let _ = self
                    .shared
                    .host(|host| host.log(LogLevel::Warning, &warning));
                self.warned.insert(warning);
            }
        }
    }

    /// A copy of the `persist` table, and the names of entries that are not plain data.
    fn state_map(&self, id: EntityId) -> Option<(BTreeMap<String, ScriptValue>, Vec<String>)> {
        let instance = self.instances.get(&id)?;
        if let Some(kept) = &instance.kept {
            return Some((kept.clone(), Vec::new()));
        }
        let table = instance.persisted.as_ref()?;
        let vm = self.vms.get(&instance.script)?.as_ref().ok()?;
        let mut state = BTreeMap::new();
        let mut lost = Vec::new();
        for (key, value) in table.pairs::<Value, Value>().flatten() {
            let name = key.to_string().unwrap_or_default();
            // Copying is limited like the work of a script, but it is not the script's work.
            self.shared.enter(id, &instance.script, Phase::Load, 0);
            match from_lua(&vm.lua, &self.shared, &value) {
                Ok(value) if key.is_string() => {
                    state.insert(name, value);
                }
                _ => lost.push(name),
            }
            self.shared.stop.take();
        }
        Some((state, lost))
    }
}

/// A task that returns `false` has failed.
fn succeeded(result: &MultiValue) -> bool {
    !matches!(result.front(), Some(Value::Boolean(false)))
}

/// Collects the hooks among the global variables of a script, and warns about likely mistakes.
fn find_hooks(env: &Table, script: &str) -> mlua::Result<(Hooks, Vec<String>)> {
    let mut hooks = Hooks::default();
    let mut warnings = Vec::new();
    for (slot, name) in hooks.0.iter_mut().zip(HOOKS) {
        match env.raw_get(name)? {
            Value::Function(function) => *slot = Some(function),
            Value::Nil => {}
            other => warnings.push(format!(
                "{script}: `{name}` is a {}, not a function",
                kind(&other)
            )),
        }
    }
    for pair in env.pairs::<Value, Value>() {
        let (Value::String(name), Value::Function(_)) = pair? else {
            continue;
        };
        let name = name.to_string_lossy();
        let looks_like_one = name.starts_with("on_") || name.ends_with("update");
        if looks_like_one && !HOOKS.contains(&name.as_str()) {
            warnings.push(format!(
                "{script}: the engine never calls `{name}`; hooks are {}",
                HOOKS.join(", ")
            ));
        }
    }
    warnings.sort();
    Ok((hooks, warnings))
}
