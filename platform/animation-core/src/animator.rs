//! One character playing a shared [`AnimGraph`].
//!
//! [`Animator::update`] takes transitions, moves the playheads, fires events,
//! and leaves a local pose and the root movement of the step. After the first
//! few updates it does not allocate, and the same calls give the same bits.
//!
//! A *playhead* is a cycle phase. The samples of a blend space share one, and
//! so do the two sides of a synced transition, which is what keeps their feet
//! in step. A transition is looked at once per update, so a very long step
//! does not pass through intermediate states.

use crate::AnimError;
use crate::blend_space::BlendWeights;
use crate::graph::{AnimGraph, Easing, EventId, Machine, Motion, ParamId, Search, Transition};
use crate::graph_def::{AdditiveReference, CompareOp, LayerMode, ParameterKind, TransitionBlend};
use crate::inertial::Decay;
use crate::math::{Quat, Transform, Vec3};
use crate::motion::{BoundClip, RootMotion};
use crate::seek::{Going, Now, Room};
use crate::skeleton::Pose;
use crate::spring_damper;
use crate::turns::{Needed, blend_each, blend_into, needs};
use crate::warp::Warping;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Cross-fades that can be in flight in one machine. A further transition waits
/// for the oldest to finish.
const ENTRIES: usize = 4;
const CONTRIBUTORS: usize = ENTRIES * 3;

/// An event crossed during the last update.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnimEvent {
    pub name: EventId,
    pub layer: u8,
    /// The clip whose timing placed it, see [`AnimGraph::clip_name`].
    pub clip: u16,
    /// Share of its layer held by the playhead, times the layer weight. A game
    /// can ignore events of a motion that has nearly faded out.
    pub weight: f64,
    /// Where in the step it happened, from 0 to 1.
    pub at: f64,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    state: usize,
    head: usize,
    elapsed: f64,
    duration: f64,
    ease: Easing,
    interruptible: bool,
    /// Weight over the entries below.
    alpha: f64,
    /// Share of the machine's result.
    weight: f64,
    speed: f64,
    blend: BlendWeights,
    /// For a search: the clip that it plays, by its place in the search, and seconds until it looks
    /// again. `None` has not looked yet.
    found: Option<(u16, f64)>,
}

impl Entry {
    fn new(state: usize, head: usize) -> Self {
        Self {
            state,
            head,
            elapsed: 0.0,
            duration: 0.0,
            ease: Easing::Named(crate::easing::Ease::Linear),
            interruptible: true,
            alpha: 1.0,
            weight: 1.0,
            speed: 1.0,
            blend: BlendWeights::EMPTY,
            found: None,
        }
    }
}

#[derive(Debug, Clone)]
struct Head {
    /// Phase interval covered by the last step, not wrapped.
    from: f64,
    to: f64,
    /// No step taken yet, so an event at the start phase is still due.
    fresh: bool,
    leader: Option<usize>,
    /// Last cycle in which each event key fired.
    fired: Vec<i64>,
}

impl Head {
    fn restart(&mut self) {
        self.start_at(0.0);
    }

    fn start_at(&mut self, phase: f64) {
        self.from = phase;
        self.to = phase;
        self.fresh = true;
        self.leader = None;
        self.fired.fill(i64::MIN);
    }
}

#[derive(Debug, Clone)]
struct Run {
    entries: [Entry; ENTRIES],
    len: usize,
    heads: [Head; ENTRIES],
}

struct Params {
    set: Vec<f64>,
    /// `set` as of the previous update, for transitions with an exit time: the
    /// phase was reached during that step, so its conditions are the ones that
    /// held then.
    prior: Vec<f64>,
    /// Value and velocity following `set`.
    smooth: Vec<(f64, f64)>,
    consumed: Vec<bool>,
}

struct Inertia {
    /// The last two layer poses, newest first.
    previous: [Vec<Transform>; 2],
    previous_dt: f64,
    history: u8,
    /// Translation, rotation vector and scale offsets per joint.
    joints: Vec<[[Decay; 3]; 3]>,
    root: [Decay; 4],
    root_velocity: [f64; 4],
    elapsed: f64,
    end: f64,
}

struct LayerRun {
    inertia: Inertia,
    pose: Vec<Transform>,
    /// Pose of a new motion at the start of the step it was switched to.
    start: Vec<Transform>,
}

/// Playback state of one character.
pub struct Animator {
    graph: Arc<AnimGraph>,
    params: Params,
    runs: Vec<Run>,
    layers: Vec<LayerRun>,
    pool: Vec<Vec<Transform>>,
    room: Room,
    pose: Pose,
    root: RootMotion,
    events: Vec<AnimEvent>,
}

/// Where the machines of an [`Animator`] are, for one that goes on from there later. It names
/// everything, so that a graph that was changed since then takes what it still knows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Moment {
    /// By machine: its state, and how far that is in its cycle.
    pub states: BTreeMap<String, (String, f64)>,
    /// By parameter that follows a spring: where it is and how fast it changes.
    pub values: BTreeMap<String, (f64, f64)>,
}

/// What an [`Animator`] said after an update, for a game that plays a step again later.
#[derive(Debug, Clone)]
pub struct Said {
    graph: Arc<AnimGraph>,
    /// The state of each machine.
    states: Box<[usize]>,
    root: RootMotion,
    warping: Option<Warping>,
}

impl Said {
    /// As [`Animator::state`].
    pub fn state(&self, machine: &str) -> Option<&str> {
        let machines = self.graph.machines.iter().zip(&self.states);
        let (machine, state) = machines.into_iter().find(|(m, _)| m.name == machine)?;
        Some(&machine.states[*state].name)
    }

    /// As [`Animator::root_motion`].
    pub fn root_motion(&self) -> RootMotion {
        self.root
    }

    /// As [`Animator::warping`].
    pub fn warping(&self) -> Option<&Warping> {
        self.warping.as_ref()
    }
}

fn reset_machine(graph: &AnimGraph, runs: &mut [Run], m: usize) {
    let state = graph.machines[m].entry;
    let run = &mut runs[m];
    run.entries[0] = Entry::new(state, 0);
    run.len = 1;
    run.heads[0].restart();
    if let Motion::Machine(child) = graph.machines[m].states[state].motion {
        reset_machine(graph, runs, child);
    }
}

fn holds(t: &Transition, params: &Params) -> bool {
    let values = if t.exit_time.is_some() {
        &params.prior
    } else {
        &params.set
    };
    t.when.iter().all(|c| {
        let v = values[c.param];
        match c.op {
            CompareOp::Greater => v > c.value,
            CompareOp::GreaterEqual => v >= c.value,
            CompareOp::Less => v < c.value,
            CompareOp::LessEqual => v <= c.value,
            CompareOp::Equal => v == c.value,
            CompareOp::NotEqual => v != c.value,
            CompareOp::IsTrue | CompareOp::Triggered => v != 0.0,
            CompareOp::IsFalse => v == 0.0,
        }
    })
}

/// Takes at most one transition. Returns the decay time of an inertial one.
fn take_transition(
    graph: &AnimGraph,
    runs: &mut [Run],
    params: &mut Params,
    m: usize,
) -> Option<f64> {
    let machine: &Machine = &graph.machines[m];
    let run = &runs[m];
    let top = run.entries[run.len - 1];
    if top.elapsed < top.duration && !top.interruptible {
        return None;
    }
    let head = &run.heads[top.head];
    let looping = machine.states[top.state].looping;
    let t = machine.transitions.iter().find(|t| {
        let from_here = t.from.map_or(t.to != top.state, |f| f == top.state);
        let room = t.blend == TransitionBlend::Inertial || run.len < ENTRIES;
        // A nested machine has one run state, so it cannot fade with itself.
        // An inertial switch drops what was fading, so it may always return.
        let reentry = t.blend == TransitionBlend::CrossFade
            && matches!(machine.states[t.to].motion, Motion::Machine(_))
            && run.entries[..run.len].iter().any(|e| e.state == t.to);
        let exit = t.exit_time.is_none_or(|e| {
            if looping {
                (head.to - e).floor() > (head.from - e).floor()
            } else {
                head.to >= e
            }
        });
        from_here && room && !reentry && exit && holds(t, params)
    })?;

    for c in &t.when {
        if c.op == CompareOp::Triggered {
            params.consumed[c.param] = true;
        }
    }
    let inertial = t.blend == TransitionBlend::Inertial;
    let run = &mut runs[m];
    let slot = if t.sync {
        top.head
    } else {
        let free = (0..ENTRIES).find(|h| run.entries[..run.len].iter().all(|e| e.head != *h));
        // An inertial switch drops every other entry, freeing their slots.
        let slot = free.unwrap_or((top.head + 1) % ENTRIES);
        run.heads[slot].restart();
        slot
    };
    let mut entry = Entry::new(t.to, slot);
    entry.duration = t.duration;
    entry.ease = t.ease;
    entry.interruptible = t.interruptible;
    if inertial {
        run.len = 0;
    }
    run.entries[run.len] = entry;
    run.len += 1;
    if let Motion::Machine(child) = machine.states[t.to].motion {
        reset_machine(graph, runs, child);
    }
    inertial.then_some(t.duration)
}

/// Lets a search look for something better than what it plays. Returns whether it jumped there from
/// something else that it played.
fn look(
    graph: &AnimGraph,
    search: &Search,
    (entry, head): (&mut Entry, &mut Head),
    params: &Params,
    (seen, room): (&Inertia, &mut Room),
    dt: f64,
) -> bool {
    let moments = &search.moments;
    let playing = entry.found.map(|(clip, wait)| {
        let map = &graph.clips[moments.clip(usize::from(clip))].map;
        let time = map.time(head.to);
        let time = if map.looping {
            time.rem_euclid(map.duration)
        } else {
            time
        };
        let ends = !map.looping && head.to >= 1.0 - 1e-9;
        (clip, wait - dt, time, ends)
    });
    if let Some((clip, wait, _, false)) = playing
        && wait > 1e-9
    {
        entry.found = Some((clip, wait));
        return false;
    }
    let [x, _, z, spin] = seen.root_velocity;
    let way = search.wish(|param| params.smooth[param].0);
    let way = way.way(Vec3::new(x, 0.0, z), spin);
    let now = match playing {
        Some((clip, _, time, _)) => Now::Moment(usize::from(clip), time),
        None if seen.history < 2 || seen.previous_dt <= 0.0 => Now::Nothing,
        None => Now::Pose(Going {
            now: &seen.previous[0],
            before: &seen.previous[1],
            root: RootMotion {
                translation: Vec3::new(x, 0.0, z) * seen.previous_dt,
                yaw: spin * seen.previous_dt,
            },
            seconds: seen.previous_dt,
        }),
    };
    moments.wanted(way, &now, &mut room.wanted);
    let near = playing.filter(|playing| !playing.3);
    let near = near.map(|(clip, _, time, _)| (usize::from(clip), time));
    let most = near.map_or(f32::INFINITY, |playing| moments.cost(&room.wanted, playing));
    let better = moments.find(room, most, near);
    let clip = match (better, playing) {
        (Some(better), _) => {
            let map = &graph.clips[moments.clip(better.clip)].map;
            head.start_at(map.phase_of(better.time));
            better.clip as u16
        }
        (None, Some((clip, ..))) => clip,
        // Every clip has a moment that can be entered.
        (None, None) => 0,
    };
    entry.found = Some((clip, search.every));
    better.is_some() && playing.is_some()
}

/// Transitions, fade clocks and weights for a machine and what it holds. `seen` is what the layer
/// has shown until now.
fn control(
    graph: &AnimGraph,
    runs: &mut [Run],
    params: &mut Params,
    m: usize,
    seen: (&Inertia, &mut Room),
    dt: f64,
) -> Option<f64> {
    let (seen, room) = seen;
    let mut inertial = take_transition(graph, runs, params, m);
    let machine = &graph.machines[m];
    let run = &mut runs[m];
    let mut done = 0;
    for (i, e) in run.entries[..run.len].iter_mut().enumerate() {
        e.elapsed += dt;
        e.alpha = if i == 0 || e.elapsed >= e.duration {
            done = i;
            1.0
        } else {
            e.ease.eval(e.elapsed / e.duration)
        };
    }
    // A finished fade hides everything under it.
    run.entries.copy_within(done..run.len, 0);
    run.len -= done;

    let mut above = 1.0;
    let heads = &mut run.heads;
    for e in run.entries[..run.len].iter_mut().rev() {
        e.weight = e.alpha * above;
        above *= 1.0 - e.alpha;
        let state = &machine.states[e.state];
        e.speed = state.speed
            * state
                .speed_param
                .map_or(1.0, |p| params.smooth[p].0.max(0.0));
        e.blend = match state.motion {
            Motion::Search(s) => {
                let search = &graph.searches[s];
                let head = &mut heads[e.head];
                let place = (&mut *e, head);
                if look(graph, search, place, params, (seen, &mut *room), dt) {
                    inertial = Some(inertial.map_or(search.blend, |a: f64| a.max(search.blend)));
                }
                BlendWeights::single(e.found.map_or(0, |(clip, _)| clip))
            }
            Motion::Space(s) => {
                let space = &graph.spaces[s];
                let x = params.smooth[space.axes[0]].0;
                let y = if space.axis_count == 2 {
                    params.smooth[space.axes[1]].0
                } else {
                    0.0
                };
                space.geometry.weights(x, y)
            }
            _ => BlendWeights::single(0),
        };
    }
    for i in 0..runs[m].len {
        let e = runs[m].entries[i];
        if let Motion::Machine(child) = machine.states[e.state].motion {
            let below = control(graph, runs, params, child, (seen, &mut *room), dt * e.speed);
            inertial = match (inertial, below) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
        }
    }
    inertial
}

/// The phase reached after `dt` seconds. Seconds per phase are the weighted
/// mean over the clips, segment by segment between their sync markers.
fn advance_phase(clips: &[BoundClip], mix: &[(usize, f64)], from: f64, dt: f64) -> f64 {
    let total: f64 = mix.iter().map(|c| c.1).sum();
    let mean = |f: &dyn Fn(&BoundClip) -> f64| {
        mix.iter().map(|&(c, w)| w * f(&clips[c])).sum::<f64>() / total
    };
    let cycle = mean(&|c| c.map.duration);
    if !clips[mix[0].0].map.looping {
        return (from + dt / cycle).min(1.0);
    }
    let whole = (dt / cycle).floor();
    let mut phase = from + whole;
    let mut left = (dt - whole * cycle).max(0.0);
    let boundaries: usize = mix.iter().map(|&(c, _)| clips[c].map.segments()).sum();
    for _ in 0..=boundaries + 1 {
        let next = mix
            .iter()
            .map(|&(c, _)| {
                let k = clips[c].map.segments() as f64;
                ((phase * k + 1e-9).floor() + 1.0) / k
            })
            .fold(f64::INFINITY, f64::min);
        let middle = 0.5 * (phase + next);
        let rate = mean(&|c| c.map.seconds_per_phase(middle));
        let needed = (next - phase) * rate;
        if left < needed {
            return phase + left / rate;
        }
        left -= needed;
        phase = next;
    }
    phase
}

/// The search in the state that a machine is in, if that is one.
fn searches<'a>(graph: &'a AnimGraph, runs: &[Run], mut machine: usize) -> Option<&'a Search> {
    loop {
        let run = &runs[machine];
        let state = run.entries[run.len - 1].state;
        match graph.machines[machine].states[state].motion {
            Motion::Machine(child) => machine = child,
            Motion::Search(search) => return Some(&graph.searches[search]),
            Motion::Clip(_) | Motion::Space(_) => return None,
        }
    }
}

struct EventSink<'a> {
    events: &'a mut Vec<AnimEvent>,
    layer: u8,
}

fn fire(
    clips: &[BoundClip],
    head: &mut Head,
    leader: usize,
    to: f64,
    weight: f64,
    sink: &mut EventSink,
) {
    let from = head.from;
    let clip = &clips[leader];
    // A clip that does not loop has only its first cycle.
    let cycles = |first: i64, last: i64| {
        if clip.map.looping {
            first..=last
        } else {
            first.max(0)..=last.min(0)
        }
    };
    let mut push = |head: &mut Head, key: u16, name: u16, n: i64, at: f64| {
        let last = &mut head.fired[usize::from(key)];
        if n > *last {
            *last = n;
            if weight > 0.0 {
                sink.events.push(AnimEvent {
                    name: EventId(name),
                    layer: sink.layer,
                    clip: leader as u16,
                    weight,
                    at,
                });
            }
        }
    };
    // When another clip takes the lead, an event it places earlier than the old
    // one did may already be behind the playhead. It is due now.
    if let Some(old) = head.leader.filter(|&old| old != leader) {
        for e in &clip.events {
            let Some(before) = clips[old].events.iter().find(|o| o.key == e.key) else {
                continue;
            };
            let first = (from - before.offset).floor() as i64 + 1;
            let last = (from - e.offset).floor() as i64;
            for n in cycles(first, last) {
                push(head, e.key, e.name, n, 0.0);
            }
        }
    }
    for e in &clip.events {
        let start = from - e.offset;
        let first = if head.fresh {
            start.ceil() as i64
        } else {
            start.floor() as i64 + 1
        };
        let last = (to - e.offset).floor() as i64;
        for n in cycles(first, last) {
            let at = if to > from {
                ((n as f64 + e.offset - from) / (to - from)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            push(head, e.key, e.name, n, at);
        }
    }
}

/// Moves every playhead of a machine and what it holds.
fn advance(
    graph: &AnimGraph,
    runs: &mut [Run],
    m: usize,
    dt: f64,
    weight: f64,
    sink: &mut EventSink,
) {
    let machine = &graph.machines[m];
    let run = &mut runs[m];
    for slot in 0..ENTRIES {
        let users = run.entries[..run.len].iter().filter(|e| {
            e.head == slot && !matches!(machine.states[e.state].motion, Motion::Machine(_))
        });
        let share: f64 = users.clone().map(|e| e.weight).sum();
        let mut mix = [(0usize, 0.0); CONTRIBUTORS];
        let (mut count, mut speed, mut total) = (0, 0.0, 0.0);
        for e in users {
            // A fade that has not gained weight yet still has to keep time.
            let own = if share > 0.0 { e.weight } else { 1.0 };
            for &(sample, w) in e.blend.as_slice() {
                let clip = match machine.states[e.state].motion {
                    Motion::Clip(c) => c,
                    Motion::Space(s) => graph.spaces[s].clips[usize::from(sample)],
                    Motion::Search(s) => graph.searches[s].moments.clip(usize::from(sample)),
                    Motion::Machine(_) => continue,
                };
                let w = own * w;
                if w > 0.0 {
                    mix[count] = (clip, w);
                    count += 1;
                    speed += w * e.speed;
                    total += w;
                }
            }
        }
        if count == 0 {
            continue;
        }
        let mix = &mix[..count];
        let head = &mut run.heads[slot];
        // The heaviest clip leads; the current leader keeps a tie.
        let mut leader = mix[0];
        for &c in &mix[1..] {
            if c.1 > leader.1 || (c.1 == leader.1 && head.leader == Some(c.0)) {
                leader = c;
            }
        }
        head.from = head.to;
        let to = advance_phase(&graph.clips, mix, head.from, dt * speed / total);
        fire(&graph.clips, head, leader.0, to, weight * share, sink);
        head.to = to;
        head.leader = Some(leader.0);
        head.fresh = false;
    }
    for i in 0..runs[m].len {
        let e = runs[m].entries[i];
        if let Motion::Machine(child) = machine.states[e.state].motion {
            advance(graph, runs, child, dt * e.speed, weight * e.weight, sink);
        }
    }
}

fn difference(pose: &mut [Transform], reference: &[Transform]) {
    let ratio = |v: f64, r: f64| if r == 0.0 { 1.0 } else { v / r };
    for (p, r) in pose.iter_mut().zip(reference) {
        p.translation -= r.translation;
        p.rotation = (p.rotation * r.rotation.normalized().conjugate()).normalized();
        p.scale = Vec3::new(
            ratio(p.scale.x, r.scale.x),
            ratio(p.scale.y, r.scale.y),
            ratio(p.scale.z, r.scale.z),
        );
    }
}

struct Evaluator<'a> {
    graph: &'a AnimGraph,
    runs: &'a [Run],
    pool: &'a mut Vec<Vec<Transform>>,
    additive: Option<AdditiveReference>,
    needed: Needed<'a>,
}

impl Evaluator<'_> {
    fn scratch(&mut self) -> Vec<Transform> {
        self.pool
            .pop()
            .unwrap_or_else(|| vec![Transform::IDENTITY; self.graph.joints])
    }

    fn clip(&self, clip: usize, head: &Head, out: &mut [Transform]) -> RootMotion {
        let clip = &self.graph.clips[clip];
        let to = clip.map.time(head.to);
        clip.sample(to, self.needed, out);
        match self.additive {
            Some(AdditiveReference::RestPose) => difference(out, &clip.rest),
            Some(AdditiveReference::ClipStart) => difference(out, &clip.start_pose),
            None => {}
        }
        clip.root_delta(clip.map.time(head.from), to)
    }

    fn entry(&mut self, m: usize, i: usize, out: &mut [Transform]) -> RootMotion {
        let (graph, runs) = (self.graph, self.runs);
        let run = &runs[m];
        let e = run.entries[i];
        let head = &run.heads[e.head];
        match graph.machines[m].states[e.state].motion {
            Motion::Clip(c) => self.clip(c, head, out),
            Motion::Search(s) => {
                let clip = e.found.map_or(0, |(clip, _)| usize::from(clip));
                self.clip(graph.searches[s].moments.clip(clip), head, out)
            }
            Motion::Machine(child) => self.machine(child, out),
            Motion::Space(s) => {
                let clips = &graph.spaces[s].clips;
                let mut root = RootMotion::ZERO;
                let mut sum = 0.0;
                for &(sample, w) in e.blend.as_slice() {
                    let clip = clips[usize::from(sample)];
                    if sum == 0.0 {
                        root = self.clip(clip, head, out);
                    } else {
                        let mut other = self.scratch();
                        let delta = self.clip(clip, head, &mut other);
                        let t = w / (sum + w);
                        blend_into(out, &other, t, self.needed);
                        root = root.lerp(delta, t);
                        self.pool.push(other);
                    }
                    sum += w;
                }
                root
            }
        }
    }

    fn machine(&mut self, m: usize, out: &mut [Transform]) -> RootMotion {
        let mut root = self.entry(m, 0, out);
        for i in 1..self.runs[m].len {
            let alpha = self.runs[m].entries[i].alpha;
            let mut other = self.scratch();
            let delta = self.entry(m, i, &mut other);
            blend_into(out, &other, alpha, self.needed);
            root = root.lerp(delta, alpha);
            self.pool.push(other);
        }
        root
    }
}

/// Rotation vector of the shortest rotation.
fn log(q: Quat) -> Vec3 {
    let q = if q.w < 0.0 { q.negated() } else { q };
    let v = Vec3::new(q.x, q.y, q.z);
    let s = v.length();
    if s < 1e-12 {
        v * 2.0
    } else {
        v * (2.0 * s.atan2(q.w) / s)
    }
}

fn exp(v: Vec3) -> Quat {
    let angle = v.length();
    if angle < 1e-12 {
        Quat::IDENTITY
    } else {
        Quat::from_axis_angle(v / angle, angle)
    }
}

fn rotation_from(a: Quat, b: Quat) -> Vec3 {
    log(a.normalized() * b.normalized().conjugate())
}

fn root_velocity(delta: RootMotion, dt: f64) -> [f64; 4] {
    let t = delta.translation;
    [t.x / dt, t.y / dt, t.z / dt, delta.yaw / dt]
}

impl Inertia {
    fn new(joints: usize) -> Self {
        Self {
            previous: [
                vec![Transform::IDENTITY; joints],
                vec![Transform::IDENTITY; joints],
            ],
            previous_dt: 0.0,
            history: 0,
            joints: vec![[[Decay::default(); 3]; 3]; joints],
            root: [Decay::default(); 4],
            root_velocity: [0.0; 4],
            elapsed: 0.0,
            end: 0.0,
        }
    }

    /// Records the offset and relative velocity between what was on screen and
    /// the new motion, whose pose is `start` at the last update and `now` at
    /// this one.
    fn begin(
        &mut self,
        start: &[Transform],
        now: &[Transform],
        root: RootMotion,
        (dt, duration): (f64, f64),
        needed: Needed<'_>,
    ) {
        let [last, before] = &self.previous;
        let moving = self.history >= 2 && dt > 0.0;
        for (j, decays) in self.joints.iter_mut().enumerate() {
            if !needs(needed, j) {
                continue;
            }
            let offsets = [
                last[j].translation - start[j].translation,
                rotation_from(last[j].rotation, start[j].rotation),
                last[j].scale - start[j].scale,
            ];
            let velocities = if moving {
                [
                    (last[j].translation - before[j].translation) / self.previous_dt
                        - (now[j].translation - start[j].translation) / dt,
                    rotation_from(last[j].rotation, before[j].rotation) / self.previous_dt
                        - rotation_from(now[j].rotation, start[j].rotation) / dt,
                    (last[j].scale - before[j].scale) / self.previous_dt
                        - (now[j].scale - start[j].scale) / dt,
                ]
            } else {
                [Vec3::ZERO; 3]
            };
            for ((d, x), v) in decays.iter_mut().zip(offsets).zip(velocities) {
                let axes = [(x.x, v.x), (x.y, v.y), (x.z, v.z)];
                *d = axes.map(|(x, v)| Decay::new(x, v, duration));
            }
        }
        if dt > 0.0 {
            let new = root_velocity(root, dt);
            for ((d, old), new) in self.root.iter_mut().zip(self.root_velocity).zip(new) {
                *d = Decay::new(old - new, 0.0, duration);
            }
        } else {
            self.root = [Decay::default(); 4];
        }
        self.elapsed = 0.0;
        self.end = duration;
    }

    fn apply(
        &mut self,
        pose: &mut [Transform],
        root: &mut RootMotion,
        dt: f64,
        needed: Needed<'_>,
    ) {
        if self.elapsed >= self.end {
            return;
        }
        self.elapsed += dt;
        let t = self.elapsed;
        let joints = pose.iter_mut().zip(&self.joints).enumerate();
        for (_, (p, [translation, rotation, scale])) in joints.filter(|(j, _)| needs(needed, *j)) {
            let at = |d: &[Decay; 3]| Vec3::new(d[0].at(t), d[1].at(t), d[2].at(t));
            p.translation += at(translation);
            p.rotation = (exp(at(rotation)) * p.rotation).normalized();
            p.scale += at(scale);
        }
        let v = self.root.map(|d| d.at(t) * dt);
        root.translation += Vec3::new(v[0], v[1], v[2]);
        root.yaw += v[3];
    }

    fn remember(&mut self, pose: &[Transform], root: RootMotion, dt: f64) {
        if dt <= 0.0 {
            return;
        }
        self.previous.swap(0, 1);
        self.previous[0].copy_from_slice(pose);
        self.previous_dt = dt;
        self.history = (self.history + 1).min(2);
        self.root_velocity = root_velocity(root, dt);
    }
}

impl Animator {
    pub fn new(graph: Arc<AnimGraph>) -> Self {
        let joints = graph.joints;
        let head = Head {
            from: 0.0,
            to: 0.0,
            fresh: true,
            leader: None,
            fired: vec![i64::MIN; graph.event_keys],
        };
        let run = Run {
            entries: [Entry::new(0, 0); ENTRIES],
            len: 1,
            heads: std::array::from_fn(|_| head.clone()),
        };
        let count = graph.parameters.len();
        let mut animator = Self {
            params: Params {
                set: vec![0.0; count],
                prior: vec![0.0; count],
                smooth: vec![(0.0, 0.0); count],
                consumed: vec![false; count],
            },
            runs: vec![run; graph.machines.len()],
            layers: graph
                .layers
                .iter()
                .map(|_| LayerRun {
                    inertia: Inertia::new(joints),
                    pose: vec![Transform::IDENTITY; joints],
                    start: vec![Transform::IDENTITY; joints],
                })
                .collect(),
            pool: (0..graph.machines.len() + 2)
                .map(|_| vec![Transform::IDENTITY; joints])
                .collect(),
            room: Room::default(),
            pose: Pose {
                locals: vec![Transform::IDENTITY; joints],
            },
            root: RootMotion::ZERO,
            events: Vec::with_capacity(graph.event_keys * graph.layers.len() * 2),
            graph,
        };
        animator.reset();
        animator
    }

    pub fn graph(&self) -> &Arc<AnimGraph> {
        &self.graph
    }

    /// Back to the entry states and parameter defaults.
    pub fn reset(&mut self) {
        for (i, p) in self.graph.parameters.iter().enumerate() {
            let v = match p.kind {
                ParameterKind::Float { default, .. } => default,
                ParameterKind::Bool { default } => f64::from(u8::from(default)),
                ParameterKind::Trigger => 0.0,
            };
            self.params.set[i] = v;
            self.params.smooth[i] = (v, 0.0);
        }
        self.params.prior.copy_from_slice(&self.params.set);
        for layer in &self.graph.layers {
            reset_machine(&self.graph, &mut self.runs, layer.machine);
        }
        for layer in &mut self.layers {
            layer.inertia = Inertia::new(self.graph.joints);
        }
        self.pose.locals.copy_from_slice(&self.graph.rest);
        self.root = RootMotion::ZERO;
        self.events.clear();
    }

    fn set(
        &mut self,
        id: ParamId,
        value: f64,
        fits: fn(ParameterKind) -> bool,
    ) -> Result<(), AnimError> {
        let i = usize::from(id.0);
        match self.graph.parameters.get(i) {
            Some(p) if fits(p.kind) => {
                self.params.set[i] = value;
                if p.spring.is_none() {
                    self.params.smooth[i] = (value, 0.0);
                }
                Ok(())
            }
            Some(p) => Err(AnimError::InvalidInput(format!(
                "parameter \"{}\" has another type",
                p.name
            ))),
            None => Err(AnimError::InvalidInput("unknown parameter".into())),
        }
    }

    pub fn set_float(&mut self, id: ParamId, value: f64) -> Result<(), AnimError> {
        if !value.is_finite() {
            return Err(AnimError::NonFinite("parameter value".into()));
        }
        self.set(id, value, |k| matches!(k, ParameterKind::Float { .. }))
    }

    pub fn set_bool(&mut self, id: ParamId, value: bool) -> Result<(), AnimError> {
        self.set(id, f64::from(u8::from(value)), |k| {
            matches!(k, ParameterKind::Bool { .. })
        })
    }

    pub fn set_trigger(&mut self, id: ParamId) -> Result<(), AnimError> {
        self.set(id, 1.0, |k| matches!(k, ParameterKind::Trigger))
    }

    /// The value blend spaces see: smoothed if the parameter asks for it.
    pub fn value(&self, id: ParamId) -> f64 {
        self.params
            .smooth
            .get(usize::from(id.0))
            .map_or(0.0, |v| v.0)
    }

    /// Where it is now. Of states that fade into each other it has the new one.
    pub fn moment(&self) -> Moment {
        let machines = self.graph.machines.iter().zip(&self.runs);
        let states = machines.map(|(machine, run)| {
            let entry = &run.entries[run.len - 1];
            let state = machine.states[entry.state].name.clone();
            (machine.name.clone(), (state, run.heads[entry.head].to))
        });
        let values = self.graph.parameters.iter().zip(&self.params.smooth);
        let values = values.filter(|(p, _)| p.spring.is_some());
        Moment {
            states: states.collect(),
            values: values.map(|(p, now)| (p.name.clone(), *now)).collect(),
        }
    }

    /// Goes on from a moment, with the parameters as they are set. Nothing fades into it, and no
    /// event of what lies before it happens again.
    pub fn go_on_from(&mut self, moment: &Moment) -> Result<(), AnimError> {
        let graph = self.graph.clone();
        for (machine, run) in graph.machines.iter().zip(&mut self.runs) {
            let Some((state, phase)) = moment.states.get(&machine.name) else {
                continue;
            };
            if let Some(state) = machine.states.iter().position(|s| s.name == *state)
                && phase.is_finite()
            {
                run.entries[0] = Entry::new(state, 0);
                run.len = 1;
                run.heads[0].start_at(*phase);
                run.heads[0].fresh = false;
            }
        }
        for (parameter, smooth) in graph.parameters.iter().zip(&mut self.params.smooth) {
            if let Some((value, speed)) = moment.values.get(&parameter.name)
                && parameter.spring.is_some()
                && value.is_finite()
                && speed.is_finite()
            {
                *smooth = (*value, *speed);
            }
        }
        for layer in &mut self.layers {
            layer.inertia = Inertia::new(graph.joints);
        }
        self.params.prior.copy_from_slice(&self.params.set);
        self.go(0.0, false)
    }

    /// Moves the character on by `dt` seconds.
    pub fn update(&mut self, dt: f64) -> Result<(), AnimError> {
        self.go(dt, true)
    }

    /// `changes` says whether machines may go to another state.
    fn go(&mut self, dt: f64, changes: bool) -> Result<(), AnimError> {
        if !dt.is_finite() || dt < 0.0 {
            return Err(AnimError::InvalidInput(format!(
                "time step must be zero or more, got {dt}"
            )));
        }
        let graph = &*self.graph;
        for (i, p) in graph.parameters.iter().enumerate() {
            if let Some(spring) = &p.spring {
                let (x, v) = self.params.smooth[i];
                self.params.smooth[i] =
                    spring_damper::step(spring, x, v, self.params.set[i], dt)
                        .map_err(|e| AnimError::NonFinite(format!("{}: {e}", p.name)))?;
            }
        }
        self.events.clear();
        self.params.consumed.fill(false);
        for (index, (layer, run)) in graph.layers.iter().zip(&mut self.layers).enumerate() {
            let param = layer
                .weight_param
                .map_or(1.0, |p| self.params.smooth[p].0.clamp(0.0, 1.0));
            let weight = layer.weight * param;
            let additive = match layer.mode {
                LayerMode::Override => None,
                LayerMode::Additive(reference) => Some(reference),
            };
            let needed = layer.needed.as_deref();
            let seen = (&run.inertia, &mut self.room);
            let machine = layer.machine;
            let request = match changes {
                true => control(graph, &mut self.runs, &mut self.params, machine, seen, dt),
                false => None,
            };
            let request = request.filter(|_| run.inertia.history > 0);
            if request.is_some() {
                // Playheads have not moved yet: this is the new motion's start.
                Evaluator {
                    graph,
                    runs: &self.runs,
                    pool: &mut self.pool,
                    additive,
                    needed,
                }
                .machine(layer.machine, &mut run.start);
            }
            let mut sink = EventSink {
                events: &mut self.events,
                layer: index as u8,
            };
            advance(graph, &mut self.runs, layer.machine, dt, weight, &mut sink);
            let mut root = Evaluator {
                graph,
                runs: &self.runs,
                pool: &mut self.pool,
                additive,
                needed,
            }
            .machine(layer.machine, &mut run.pose);
            if let Some(duration) = request {
                let times = (dt, duration);
                run.inertia
                    .begin(&run.start, &run.pose, root, times, needed);
            }
            run.inertia.apply(&mut run.pose, &mut root, dt, needed);
            run.inertia.remember(&run.pose, root, dt);

            if index == 0 {
                if let Some(search) = searches(graph, &self.runs, layer.machine) {
                    root.yaw += search.steer(|param| self.params.smooth[param].0, root, dt);
                }
                self.root = root;
                self.pose.locals.copy_from_slice(&run.pose);
                continue;
            }
            if additive.is_none() {
                let parts = layer.mask.iter().map(|mask| weight * mask);
                blend_each(&mut self.pose.locals, &run.pose, parts);
                continue;
            }
            let joints = self.pose.locals.iter_mut().zip(&run.pose).zip(&layer.mask);
            for ((out, src), mask) in joints {
                let w = weight * mask;
                if w <= 0.0 {
                    continue;
                }
                let d = Transform::IDENTITY.lerp(*src, w);
                out.translation += d.translation;
                out.rotation = (d.rotation * out.rotation).normalized();
                out.scale = Vec3::new(
                    out.scale.x * d.scale.x,
                    out.scale.y * d.scale.y,
                    out.scale.z * d.scale.z,
                );
            }
        }
        for (i, consumed) in self.params.consumed.iter().enumerate() {
            if *consumed {
                self.params.set[i] = 0.0;
                self.params.smooth[i] = (0.0, 0.0);
            }
        }
        self.params.prior.copy_from_slice(&self.params.set);
        self.events.sort_unstable_by(|a, b| {
            a.at.total_cmp(&b.at)
                .then(a.layer.cmp(&b.layer))
                .then(a.name.cmp(&b.name))
                .then(a.clip.cmp(&b.clip))
        });
        Ok(())
    }

    /// Local joint transforms, with root motion taken out of the root joint.
    pub fn pose(&self) -> &Pose {
        &self.pose
    }

    /// Movement of the character during the last update, in its own frame.
    pub fn root_motion(&self) -> RootMotion {
        self.root
    }

    /// What it says now, to keep.
    pub fn said(&self) -> Said {
        let now = |run: &Run| run.entries[run.len - 1].state;
        Said {
            graph: self.graph.clone(),
            states: self.runs.iter().map(now).collect(),
            root: self.root,
            warping: self.warping(),
        }
    }

    /// The stretch of a clip that the first layer went through in the last update, if the graph says
    /// that it can end where the game wants. While one state fades into another the new one counts.
    pub fn warping(&self) -> Option<Warping> {
        let graph = &*self.graph;
        let mut machine = graph.layers.first()?.machine;
        let head = loop {
            let run = &self.runs[machine];
            let entry = &run.entries[run.len - 1];
            match graph.machines[machine].states[entry.state].motion {
                Motion::Machine(child) => machine = child,
                _ => break &run.heads[entry.head],
            }
        };
        let leader = head.leader?;
        let clip = &graph.clips[leader];
        let step = [head.from, head.to].map(|phase| clip.map.time(phase));
        let warp = graph
            .warps
            .iter()
            .position(|warp| warp.clip == leader && warp.is_between(step[0], step[1]))?;
        Some(Warping {
            graph: self.graph.clone(),
            warp,
            step,
            root: self.root,
        })
    }

    /// Events of the last update in the order they happened.
    pub fn events(&self) -> &[AnimEvent] {
        &self.events
    }

    fn run(&self, machine: &str) -> Option<(&Machine, &Run)> {
        let i = self.graph.machines.iter().position(|m| m.name == machine)?;
        Some((&self.graph.machines[i], &self.runs[i]))
    }

    /// The state a machine is in or fading to.
    pub fn state(&self, machine: &str) -> Option<&str> {
        let (m, run) = self.run(machine)?;
        Some(&m.states[run.entries[run.len - 1].state].name)
    }

    /// The clip that leads in the state that a machine is in, and how many seconds into it that is.
    /// In a search this is what it found.
    pub fn playing(&self, machine: &str) -> Option<(&str, f64)> {
        let (_, run) = self.run(machine)?;
        let head = &run.heads[run.entries[run.len - 1].head];
        let clip = &self.graph.clips[head.leader?];
        let time = clip.map.time(head.to);
        let time = if clip.map.looping {
            time.rem_euclid(clip.map.duration)
        } else {
            time
        };
        Some((&clip.name, time))
    }

    /// Every state still contributing to a machine, oldest first, with its
    /// share and cycle phase.
    pub fn blending(&self, machine: &str) -> impl Iterator<Item = (&str, f64, f64)> {
        self.run(machine).into_iter().flat_map(|(m, run)| {
            run.entries[..run.len].iter().map(|e| {
                (
                    m.states[e.state].name.as_str(),
                    e.weight,
                    run.heads[e.head].to,
                )
            })
        })
    }
}
