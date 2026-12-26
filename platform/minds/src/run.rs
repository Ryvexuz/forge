//! Goes through a tree, step by step.

use std::sync::Arc;

use foundation::rng::Rng;

use crate::def::{Again, Does, Join, MindDef, NodeDef, Score, Turns, Value};
use crate::test::{Measure, Test};

/// Nodes of one tree, with those of all files that it goes on in.
const MAX_NODES: usize = 4096;
/// How deep files can go on in others.
const MAX_FILES_DEEP: usize = 16;
/// Seconds between two looks at things that change by themselves, such as distances. Somebody who
/// has nothing to do tries again after as long.
const LOOKS: f64 = 0.1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Running,
    /// Whether it succeeded.
    Over(bool),
}

/// What a character knows and can do.
pub trait Body {
    /// Changes whenever something under a name does.
    fn revision(&self) -> u64;
    fn measure(&mut self, of: &Measure) -> Option<Value>;
    /// `None` forgets it.
    fn remember(&mut self, key: &str, value: Option<Value>);
    /// Begins something that is none of the ways to go through children, no wait, and no `Set`.
    /// `node` tells apart what goes on at the same time.
    fn begin(&mut self, node: usize, does: &Does) -> Status;
    /// Asked in every step while it goes on.
    fn go_on(&mut self, node: usize, does: &Does) -> Status;
    /// It is to stop before it is over.
    fn stop(&mut self, node: usize, does: &Does);
    /// Runs a task that is done beside others.
    fn serve(&mut self, task: &str);
}

#[derive(Debug)]
struct Step {
    /// Without its children.
    def: NodeDef,
    children: Vec<usize>,
    /// The file it is in, and its place there: how many nodes come before it.
    file: usize,
    place: usize,
}

/// Reads a mind that another file names.
type Load<'a> = dyn FnMut(&str, &str) -> Result<(String, MindDef), String> + 'a;

/// A tree that is ready to run, with those of all other files in it. Many characters share one.
#[derive(Debug)]
pub struct Plan {
    steps: Vec<Step>,
    files: Vec<String>,
}

impl Plan {
    /// `load` reads the minds that this one goes on in: it is given the file that names another,
    /// and what it says there, and returns the name of the other file and what is in it. The first
    /// file is called `name`.
    pub fn new(
        name: &str,
        def: &MindDef,
        mut load: impl FnMut(&str, &str) -> Result<(String, MindDef), String>,
    ) -> Result<Self, String> {
        let mut plan = Self {
            steps: Vec::new(),
            files: vec![name.to_owned()],
        };
        plan.add(&def.root, 0, &mut 0, &mut vec![0], &mut load)?;
        Ok(plan)
    }

    fn add(
        &mut self,
        node: &NodeDef,
        file: usize,
        place: &mut usize,
        open: &mut Vec<usize>,
        load: &mut Load,
    ) -> Result<usize, String> {
        if self.steps.len() >= MAX_NODES {
            return Err(format!("more than {MAX_NODES} nodes"));
        }
        let mut def = node.clone();
        if let Some(children) = def.children_mut() {
            children.clear();
        }
        let at = self.steps.len();
        self.steps.push(Step {
            def,
            children: Vec::new(),
            file,
            place: *place,
        });
        *place += 1;
        let mut children = Vec::new();
        if let Does::Mind { file: named } = &node.does {
            let (name, inner) = load(&self.files[file], named)?;
            let known = self.files.iter().position(|known| *known == name);
            let inner_file = known.unwrap_or_else(|| {
                self.files.push(name.clone());
                self.files.len() - 1
            });
            if open.contains(&inner_file) || open.len() >= MAX_FILES_DEEP {
                return Err(format!("`{name}` goes on in itself"));
            }
            open.push(inner_file);
            children.push(self.add(&inner.root, inner_file, &mut 0, open, load)?);
            open.pop();
        }
        for child in node.children() {
            children.push(self.add(child, file, place, open, load)?);
        }
        self.steps[at].children = children;
        Ok(at)
    }

    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub fn node(&self, at: usize) -> Option<&NodeDef> {
        self.steps.get(at).map(|step| &step.def)
    }

    /// The file of a node, and how many nodes come before it there.
    pub fn origin(&self, at: usize) -> Option<(&str, usize)> {
        let step = self.steps.get(at)?;
        Some((&self.files[step.file], step.place))
    }
}

/// How it goes with one node.
#[derive(Clone, Debug)]
struct State {
    running: bool,
    /// It has not been worked on since it began, or began again.
    fresh: bool,
    begun: f64,
    /// May begin again from here on.
    ready: f64,
    /// When a wait is over, or a repetition may begin.
    until: f64,
    times: u32,
    /// Which child goes on.
    at: usize,
    /// For each child: whether it could begin at the last look, or what came out of it.
    marks: Vec<Option<bool>>,
    /// When each service is due.
    due: Vec<f64>,
    last: Option<bool>,
    ended: f64,
}

impl State {
    const fn new() -> Self {
        Self {
            running: false,
            fresh: false,
            begun: 0.0,
            ready: 0.0,
            until: 0.0,
            times: 0,
            at: 0,
            marks: Vec::new(),
            due: Vec::new(),
            last: None,
            ended: f64::NEG_INFINITY,
        }
    }
}

/// What an editor shows of a node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    pub running: bool,
    /// What came out of it the last time, and how many seconds ago. `None` if it was stopped.
    pub last: Option<bool>,
    pub ago: f64,
}

/// The mind of one character.
#[derive(Debug)]
pub struct Mind {
    plan: Arc<Plan>,
    states: Vec<State>,
    /// Seconds of its life.
    now: f64,
    rng: Rng,
    known: Option<u64>,
    next_look: f64,
}

/// One step of a mind.
struct Pass<'a, B> {
    plan: &'a Plan,
    states: &'a mut [State],
    rng: &'a mut Rng,
    now: f64,
    /// Something may have changed since the last step.
    look: bool,
    body: &'a mut B,
}

impl Mind {
    /// `seed` is another number for each character, so that they do not all do the same.
    pub fn new(plan: Arc<Plan>, seed: u64) -> Self {
        let mut rng = Rng::from_seed(seed);
        Self {
            states: vec![State::new(); plan.len()],
            // They do not all look around in the same step.
            next_look: rng.next_f64_unit() * LOOKS,
            plan,
            now: 0.0,
            rng,
            known: None,
        }
    }

    pub fn plan(&self) -> &Arc<Plan> {
        &self.plan
    }

    /// Goes on by `dt` seconds.
    pub fn step(&mut self, dt: f32, body: &mut impl Body) {
        self.now += f64::from(dt);
        let revision = body.revision();
        let look = self.known != Some(revision) || self.now >= self.next_look;
        if look {
            self.known = Some(revision);
            self.next_look = self.now + LOOKS;
        }
        let root = &self.states[0];
        if !root.running && self.now < root.until {
            return;
        }
        let mut pass = Pass {
            plan: &self.plan,
            states: &mut self.states,
            rng: &mut self.rng,
            now: self.now,
            look,
            body,
        };
        if pass.go(0) != Status::Running {
            self.states[0].until = self.now + LOOKS;
        }
    }

    /// Stops everything. The next step begins from the start.
    pub fn stop(&mut self, body: &mut impl Body) {
        let mut pass = Pass {
            plan: &self.plan,
            states: &mut self.states,
            rng: &mut self.rng,
            now: self.now,
            look: true,
            body,
        };
        pass.stop(0);
        self.states.fill(State::new());
        self.known = None;
    }

    pub fn shown(&self, node: usize) -> Option<Shown> {
        let state = self.states.get(node)?;
        Some(Shown {
            running: state.running,
            last: state.last,
            ago: self.now - state.ended,
        })
    }

    /// The titles of what goes on that is not made of others.
    pub fn doing(&self) -> Vec<String> {
        let all = self.plan.steps.iter().zip(&self.states);
        let leaves = all.filter(|(step, state)| state.running && step.children.is_empty());
        leaves.map(|(step, _)| step.def.title()).collect()
    }
}

impl<B: Body> Pass<'_, B> {
    fn holds(&mut self, tests: &[Test]) -> bool {
        tests.iter().all(|test| {
            let value = self.body.measure(&test.of);
            test.holds(value.as_ref())
        })
    }

    /// Whether it could begin, but for chance.
    fn can(&mut self, node: usize) -> bool {
        self.now >= self.states[node].ready && self.holds(&self.plan.steps[node].def.when)
    }

    fn lucky(&mut self, node: usize) -> bool {
        let chance = f64::from(self.plan.steps[node].def.chance);
        chance >= 1.0 || self.rng.next_f64_unit() < chance
    }

    fn enter(&mut self, node: usize) {
        let state = &mut self.states[node];
        state.running = true;
        state.fresh = true;
        state.begun = self.now;
        state.times = 0;
        state.until = 0.0;
        state.due.clear();
        let services = self.plan.steps[node].def.during.len();
        state.due.resize(services, self.now);
    }

    /// Notes that it is over.
    fn leave(&mut self, node: usize, last: Option<bool>) {
        let cooldown = f64::from(self.plan.steps[node].def.cooldown);
        let state = &mut self.states[node];
        state.running = false;
        state.last = last;
        state.ended = self.now;
        state.ready = self.now + cooldown;
    }

    fn stop(&mut self, node: usize) {
        if !self.states[node].running {
            return;
        }
        self.halt(node);
        self.leave(node, None);
    }

    /// Stops what a node does, but not the node itself.
    fn halt(&mut self, node: usize) {
        let step = &self.plan.steps[node];
        for &child in &step.children {
            self.stop(child);
        }
        let own = matches!(
            step.def.does,
            Does::Wait { .. } | Does::Set { .. } | Does::Nothing
        );
        if step.children.is_empty() && !own && is_leaf(&step.def.does) && !self.states[node].fresh {
            self.body.stop(node, &step.def.does);
        }
    }

    fn over(&mut self, node: usize, good: bool) -> Status {
        let good = match self.plan.steps[node].def.counts {
            Turns::AsItIs => good,
            Turns::Inverted => !good,
            Turns::Success => true,
            Turns::Failure => false,
        };
        self.leave(node, Some(good));
        Status::Over(good)
    }

    /// Goes on with a node, or begins it if it can.
    fn go(&mut self, node: usize) -> Status {
        let plan = self.plan;
        let def = &plan.steps[node].def;
        if !self.states[node].running {
            if !self.can(node) || !self.lucky(node) {
                return Status::Over(false);
            }
            self.enter(node);
        } else if self.look && !def.keep && !def.when.is_empty() && !self.holds(&def.when) {
            self.stop(node);
            return Status::Over(false);
        }
        let limit = f64::from(def.limit);
        // The steps of a second do not add up to exactly one.
        if limit > 0.0 && self.now - self.states[node].begun >= limit - 1e-6 {
            self.halt(node);
            return self.over(node, false);
        }
        for (number, service) in def.during.iter().enumerate() {
            if self.now >= self.states[node].due[number] - 1e-6 {
                self.states[node].due[number] = self.now + f64::from(service.every);
                self.body.serve(&service.task);
            }
        }
        if self.now < self.states[node].until && def.again != Again::Once && self.states[node].fresh
        {
            return Status::Running;
        }
        let Status::Over(good) = self.work(node) else {
            return Status::Running;
        };
        let state = &mut self.states[node];
        state.times += 1;
        let ends = match def.again {
            Again::Once => Some(good),
            Again::Times(times) if !good || state.times >= times => Some(good),
            Again::UntilItFails if !good => Some(true),
            Again::UntilItSucceeds if good => Some(true),
            _ => None,
        };
        match ends {
            Some(good) => self.over(node, good),
            None => {
                // Not before the next step, or something that takes no time would never end.
                state.fresh = true;
                state.until = self.now + 1e-6;
                Status::Running
            }
        }
    }

    fn work(&mut self, node: usize) -> Status {
        let plan = self.plan;
        let step = &plan.steps[node];
        let fresh = std::mem::replace(&mut self.states[node].fresh, false);
        let children = &step.children;
        if fresh {
            let state = &mut self.states[node];
            state.at = 0;
            state.marks.clear();
            state.marks.resize(children.len(), None);
        }
        match &step.def.does {
            Does::First { .. } => self.first(node, children),
            Does::All { .. } => {
                while let Some(&child) = children.get(self.states[node].at) {
                    match self.go(child) {
                        Status::Over(true) => self.states[node].at += 1,
                        other => return other,
                    }
                }
                Status::Over(true)
            }
            Does::Random { weights, .. } => self.random(node, children, weights, fresh),
            Does::Best { scores, loyal, .. } => self.best(node, children, scores, *loyal, fresh),
            Does::Together { until, .. } => self.together(node, children, *until),
            Does::Mind { .. } => self.go(children[0]),
            Does::Wait { seconds, spread } => {
                if fresh {
                    let by = f64::from(*spread) * (self.rng.next_f64_unit() * 2.0 - 1.0);
                    self.states[node].until = self.now + (f64::from(*seconds) + by).max(0.0);
                }
                match self.now >= self.states[node].until - 1e-6 {
                    true => Status::Over(true),
                    false => Status::Running,
                }
            }
            Does::Set { key, value } => {
                self.body.remember(key, value.clone());
                Status::Over(true)
            }
            Does::Nothing => Status::Over(true),
            does if fresh => self.body.begin(node, does),
            does => self.body.go_on(node, does),
        }
    }

    fn first(&mut self, node: usize, children: &[usize]) -> Status {
        if self.look {
            for number in 0..self.states[node].at.min(children.len()) {
                let child = children[number];
                let can = self.can(child);
                let could = self.states[node].marks[number].replace(can);
                // One that could begin before had its turn already.
                if can && could != Some(true) && self.lucky(child) {
                    let now = children[self.states[node].at];
                    self.stop(now);
                    self.states[node].at = number;
                    self.enter(child);
                    break;
                }
            }
        }
        while let Some(&child) = children.get(self.states[node].at) {
            match self.go(child) {
                Status::Over(false) => {
                    let can = self.can(child);
                    let state = &mut self.states[node];
                    state.marks[state.at] = Some(can);
                    state.at += 1;
                }
                other => return other,
            }
        }
        Status::Over(false)
    }

    fn random(&mut self, node: usize, children: &[usize], weights: &[f32], fresh: bool) -> Status {
        let mut chosen = (!fresh).then(|| self.states[node].at);
        loop {
            let at = match chosen.take() {
                Some(at) => at,
                None => {
                    let left: Vec<(usize, f64)> = (0..children.len())
                        .filter(|&at| self.states[node].marks[at].is_none())
                        .map(|at| (at, f64::from(weights.get(at).copied().unwrap_or(1.0))))
                        .collect();
                    let left: Vec<_> = (left.into_iter())
                        .filter(|&(at, weight)| weight > 0.0 && self.can(children[at]))
                        .collect();
                    let whole: f64 = left.iter().map(|(_, weight)| weight).sum();
                    let mut mark = self.rng.next_f64_unit() * whole;
                    let hit = left.iter().find(|(_, weight)| {
                        mark -= weight;
                        mark < 0.0
                    });
                    let Some((at, _)) = hit.or(left.last()) else {
                        return Status::Over(false);
                    };
                    *at
                }
            };
            self.states[node].at = at;
            match self.go(children[at]) {
                Status::Over(false) => self.states[node].marks[at] = Some(false),
                other => return other,
            }
        }
    }

    fn score(&mut self, scores: &[Score]) -> f64 {
        let mut whole = 1.0;
        for score in scores {
            let value = match self.body.measure(&score.of) {
                Some(Value::Number(number)) => number,
                Some(Value::Bool(false)) | None => 0.0,
                Some(_) => 1.0,
            };
            whole *= score.at(value);
        }
        // Many of them would make all small.
        whole.powf(1.0 / scores.len().max(1) as f64)
    }

    fn best(
        &mut self,
        node: usize,
        children: &[usize],
        scores: &[Vec<Score>],
        loyal: f32,
        fresh: bool,
    ) -> Status {
        let mut chosen = (!fresh).then(|| self.states[node].at);
        loop {
            if self.look || chosen.is_none() {
                let now = chosen.map(|at| self.score(&scores[at]) + f64::from(loyal));
                let mut best = chosen.zip(now);
                for at in 0..children.len() {
                    let tried = self.states[node].marks[at].is_some();
                    if tried || chosen == Some(at) || !self.can(children[at]) {
                        continue;
                    }
                    let score = self.score(&scores[at]);
                    if score > 0.0 && best.is_none_or(|(_, than)| score > than) {
                        best = Some((at, score));
                    }
                }
                let Some((at, _)) = best else {
                    return Status::Over(false);
                };
                if let Some(before) = chosen.filter(|before| *before != at) {
                    self.stop(children[before]);
                }
                self.states[node].at = at;
            }
            let at = self.states[node].at;
            match self.go(children[at]) {
                Status::Over(false) => {
                    self.states[node].marks[at] = Some(false);
                    chosen = None;
                }
                other => return other,
            }
        }
    }

    fn together(&mut self, node: usize, children: &[usize], until: Join) -> Status {
        for (at, &child) in children.iter().enumerate() {
            if self.states[node].marks[at].is_some() {
                continue;
            }
            if let Status::Over(good) = self.go(child) {
                if until == Join::Main && at > 0 {
                    // It begins again in the next step.
                    continue;
                }
                self.states[node].marks[at] = Some(good);
                if until == Join::Main {
                    break;
                }
            }
        }
        let marks = &self.states[node].marks;
        let done = marks.iter().all(Option::is_some);
        let any = |good| marks.contains(&Some(good));
        let over = match until {
            Join::Main => marks.first().copied().unwrap_or(Some(true)),
            Join::All if any(false) => Some(false),
            Join::Any if any(true) => Some(true),
            _ => done.then_some(until == Join::All),
        };
        let Some(good) = over else {
            return Status::Running;
        };
        children.iter().for_each(|&child| self.stop(child));
        Status::Over(good)
    }
}

/// Whether it is none of the ways to go through children.
fn is_leaf(does: &Does) -> bool {
    !matches!(
        does,
        Does::First { .. }
            | Does::All { .. }
            | Does::Random { .. }
            | Does::Best { .. }
            | Does::Together { .. }
            | Does::Mind { .. }
    )
}
