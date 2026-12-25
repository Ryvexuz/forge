//! Effects that are going on.

use std::f32::consts::TAU;
use std::ops::Range;
use std::sync::Arc;

use foundation::quat::Quat;
use foundation::vec::Vec3;

use crate::curve::{Table, mix};
use crate::def::*;
use crate::noise::Flow;
use crate::random::three;

/// Rays that an effect may cast in one step. Particles that have to wait keep the surface they
/// know of.
const RAYS: usize = 2000;
/// How far ahead, in seconds, a particle looks for something to hit.
const AHEAD: f32 = 0.2;
/// Step in seconds in which an effect catches up with its warm-up.
const WARM_STEP: f32 = 1.0 / 30.0;

/// An effect that has been checked, with its curves prepared.
#[derive(Debug)]
pub struct Effect {
    def: EffectDef,
    ready: Vec<Ready>,
}

#[derive(Debug)]
struct Ready {
    rate: Table<f32>,
    size: Table<f32>,
    color: Table<[f32; 4]>,
    trail: Option<(Table<f32>, Table<[f32; 4]>)>,
    /// Largest distance from a particle's middle to its edge, for a size of 1.
    reach: f32,
    /// Emitters that start where one of these ended or hit something.
    ended: Vec<usize>,
    hit: Vec<usize>,
}

impl Effect {
    pub fn new(def: EffectDef) -> Result<Self, String> {
        def.check()?;
        let after = |name: &str, when: When| -> Vec<usize> {
            let starts = |e: &EmitterDef| {
                (e.after.as_ref()).is_some_and(|a| a.emitter == name && a.when == when)
            };
            let all = def.emitters.iter().enumerate();
            all.filter(|(_, e)| starts(e)).map(|(i, _)| i).collect()
        };
        let ready = def.emitters.iter().map(|e| Ready {
            rate: Table::<f32>::new(&e.rate_over),
            size: Table::<f32>::new(&e.size_over),
            color: Table::<[f32; 4]>::new(&e.color_over),
            trail: (e.trail.as_ref()).map(|t| {
                (
                    Table::<f32>::new(&t.width_over),
                    Table::<[f32; 4]>::new(&t.color_over),
                )
            }),
            reach: 0.5 * e.size_over.most() * (1.0 + e.aspect * e.aspect).sqrt(),
            ended: after(&e.name, When::Ended),
            hit: after(&e.name, When::Hit),
        });
        let ready = ready.collect();
        Ok(Self { def, ready })
    }

    pub fn def(&self) -> &EffectDef {
        &self.def
    }
}

/// Where an effect is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub position: Vec3,
    pub rotation: Quat,
    pub scale: f32,
}

impl Default for Place {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: 1.0,
        }
    }
}

impl Place {
    fn between(self, to: Self, part: f32) -> Self {
        Self {
            position: self.position.lerp(to.position, part),
            rotation: self.rotation.slerp(to.rotation, part),
            scale: self.scale + (to.scale - self.scale) * part,
        }
    }
}

/// What moves particles from outside.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Air {
    pub gravity: Vec3,
    /// Metres per second.
    pub wind: Vec3,
}

impl Default for Air {
    fn default() -> Self {
        Self {
            gravity: Vec3::new(0.0, -9.81, 0.0),
            wind: Vec3::ZERO,
        }
    }
}

/// What particles can hit.
pub trait Solid {
    /// The distance to the first surface along `way`, which has length 1, and the direction
    /// that surface faces.
    fn ray(&self, from: Vec3, way: Vec3, reach: f32) -> Option<(f32, Vec3)>;
}

/// Changes to an effect in one place. 1 leaves everything as it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    /// Particles that appear.
    pub amount: f32,
    pub size: f32,
    pub speed: f32,
    pub tint: [f32; 4],
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            amount: 1.0,
            size: 1.0,
            speed: 1.0,
            tint: [1.0; 4],
        }
    }
}

/// The particles of one emitter, by property. Speeds are in metres per second.
#[derive(Clone, Default)]
struct Parts {
    at: [Vec<f32>; 3],
    speed: [Vec<f32>; 3],
    /// Share of the life that is over.
    age: Vec<f32>,
    /// Lives per second.
    pace: Vec<f32>,
    size: Vec<f32>,
    /// Radians, and radians per second.
    angle: Vec<f32>,
    spin: Vec<f32>,
    /// Place between the two colours.
    tone: Vec<f32>,
    /// A random number to begin the images with.
    first: Vec<f32>,
    /// The surface it may hit next: its direction, and how far along that it is.
    /// Only for those that can hit something.
    surface: Vec<[f32; 4]>,
    /// Seconds until it has to look again.
    look: Vec<f32>,
    /// Earlier places, newest first. Only for those with a trail, which have `points` each.
    past: Vec<[f32; 3]>,
}

struct New {
    at: Vec3,
    speed: Vec3,
    age: f32,
    pace: f32,
    size: f32,
    angle: f32,
    spin: f32,
    tone: f32,
    first: f32,
}

impl Parts {
    fn len(&self) -> usize {
        self.age.len()
    }

    fn at(&self, i: usize) -> Vec3 {
        Vec3::new(self.at[0][i], self.at[1][i], self.at[2][i])
    }

    fn speed(&self, i: usize) -> Vec3 {
        Vec3::new(self.speed[0][i], self.speed[1][i], self.speed[2][i])
    }

    fn set(of: &mut [Vec<f32>; 3], i: usize, value: Vec3) {
        of[0][i] = value.x;
        of[1][i] = value.y;
        of[2][i] = value.z;
    }

    fn push(&mut self, new: &New, hits: bool, points: usize) {
        for (all, value) in self.at.iter_mut().zip([new.at.x, new.at.y, new.at.z]) {
            all.push(value);
        }
        for (all, value) in (self.speed.iter_mut()).zip([new.speed.x, new.speed.y, new.speed.z]) {
            all.push(value);
        }
        self.age.push(new.age);
        self.pace.push(new.pace);
        self.size.push(new.size);
        self.angle.push(new.angle);
        self.spin.push(new.spin);
        self.tone.push(new.tone);
        self.first.push(new.first);
        if hits {
            self.surface.push([0.0; 4]);
            self.look.push(0.0);
        }
        let past = self.past.len() + points;
        self.past.resize(past, [new.at.x, new.at.y, new.at.z]);
    }

    /// Has what a changed emitter needs of each particle, and nothing else. There were `points` for
    /// each trail.
    fn suit(&mut self, emitter: &EmitterDef, before: usize) {
        let hits = if emitter.hits.is_some() {
            self.len()
        } else {
            0
        };
        self.surface.resize(hits, [0.0; 4]);
        self.look.resize(hits, 0.0);
        let points = points(emitter);
        if points != before {
            // Trails begin again where the particles are.
            self.past.clear();
            for i in 0..self.len() {
                let Vec3 { x, y, z } = self.at(i);
                let past = self.past.len() + points;
                self.past.resize(past, [x, y, z]);
            }
        }
    }

    /// Puts the last particle in the place of this one.
    fn remove(&mut self, i: usize, points: usize) {
        for all in self.at.iter_mut().chain(&mut self.speed).chain([
            &mut self.age,
            &mut self.pace,
            &mut self.size,
            &mut self.angle,
            &mut self.spin,
            &mut self.tone,
            &mut self.first,
        ]) {
            all.swap_remove(i);
        }
        if !self.surface.is_empty() {
            self.surface.swap_remove(i);
            self.look.swap_remove(i);
        }
        if points > 0 {
            let last = self.past.len() - points;
            self.past.copy_within(last.., i * points);
            self.past.truncate(last);
        }
    }
}

/// One emitter of an effect that is going on.
#[derive(Clone)]
struct Group {
    seed: u32,
    parts: Parts,
    /// Particles that have appeared so far.
    born: u32,
    bursts: u32,
    /// Fractions of particles that are due by time and by distance.
    due: [f32; 2],
    /// Seconds since the last point of the trails.
    since: f32,
    /// Corners of a box around all particles, and the size of the largest.
    low: Vec3,
    high: Vec3,
    largest: f32,
    fastest: f32,
    ended: Vec<(Vec3, Vec3)>,
    hit: Vec<(Vec3, Vec3)>,
}

impl Group {
    fn new(seed: u32, index: u32, place: Place) -> Self {
        Self {
            seed: seed.wrapping_add(index.wrapping_mul(0x9e37_79b9)),
            parts: Parts::default(),
            born: 0,
            bursts: 0,
            due: [0.0; 2],
            since: 0.0,
            low: place.position,
            high: place.position,
            largest: 0.0,
            fastest: 0.0,
            ended: Vec::new(),
            hit: Vec::new(),
        }
    }
}

/// Points kept for the trail of a particle: two more than it has, so that its end is always
/// between two of them.
fn points(emitter: &EmitterDef) -> usize {
    (emitter.trail.as_ref()).map_or(0, |t| usize::from(t.points) + 2)
}

/// What the level does to the particles of an emitter, in the space that they are in.
struct Forces {
    gravity: Vec3,
    wind: Vec3,
    drag: f32,
}

impl Forces {
    fn new(e: &EmitterDef, place: Place, air: &Air) -> Self {
        let inside = |v: Vec3| match e.local {
            true => place.rotation.conjugate().rotate_vec(v),
            false => v,
        };
        Self {
            gravity: inside(air.gravity * e.gravity),
            wind: inside(air.wind * e.wind),
            drag: e.drag,
        }
    }
}

/// An effect going on somewhere.
#[derive(Clone)]
pub struct Running {
    effect: Arc<Effect>,
    seed: u32,
    groups: Vec<Group>,
    /// Seconds since it began.
    time: f64,
    /// Length of the last step.
    step: f32,
    before: Place,
    place: Place,
    stopped: bool,
    pub tuning: Tuning,
}

impl std::fmt::Debug for Running {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Running")
            .field("time", &self.time)
            .field("particles", &self.count())
            .field("stopped", &self.stopped)
            .finish_non_exhaustive()
    }
}

impl Running {
    /// Starts an effect. Another `seed` gives other particles.
    pub fn new(effect: Arc<Effect>, seed: u32, place: Place, tuning: Tuning, air: &Air) -> Self {
        let groups = 0..effect.ready.len() as u32;
        let mut new = Self {
            groups: (groups.map(|index| Group::new(seed, index, place))).collect(),
            seed,
            effect,
            time: 0.0,
            step: 0.0,
            before: place,
            place,
            stopped: false,
            tuning,
        };
        let warm = (new.effect.def.warm_up / WARM_STEP).round() as u32;
        for _ in 0..warm {
            // Nothing is in the way of what nobody sees.
            new.step(WARM_STEP, place, air, None);
        }
        new
    }

    pub fn effect(&self) -> &Arc<Effect> {
        &self.effect
    }

    /// Goes on as another version of the effect, for editors. Particles that are there stay, with
    /// the size and speed they began with, and follow everything else. Emitters are the same if
    /// they have the same name, or else the same place in an effect with as many.
    pub fn change(&mut self, effect: Arc<Effect>) {
        let before = std::mem::replace(&mut self.effect, effect);
        let (old, new) = (&before.def.emitters, &self.effect.def.emitters);
        let mut groups: Vec<Option<Group>> = self.groups.drain(..).map(Some).collect();
        let known = |name: &str| old.iter().position(|e| e.name == name);
        let from: Vec<Option<usize>> = (new.iter().enumerate())
            .map(|(index, emitter)| {
                known(&emitter.name).or_else(|| {
                    let there = old.len() == new.len();
                    (there && !new.iter().any(|e| e.name == old[index].name)).then_some(index)
                })
            })
            .collect();
        for (index, (emitter, from)) in new.iter().zip(from).enumerate() {
            let kept = from.and_then(|from| Some((groups[from].take()?, &old[from])));
            let group = match kept {
                // Its particles are in another space now.
                Some((group, was)) if was.local != emitter.local => Group {
                    parts: Parts::default(),
                    ..group
                },
                Some((mut group, was)) => {
                    group.parts.suit(emitter, points(was));
                    group
                }
                None => Group::new(self.seed, index as u32, self.place),
            };
            self.groups.push(group);
        }
        for (group, ready) in self.groups.iter_mut().zip(&self.effect.ready) {
            group.measure(ready.reach);
        }
    }

    /// No new particles appear. Those that are there live on.
    pub fn stop(&mut self) {
        self.stopped = true;
    }

    pub fn place(&self) -> Place {
        self.place
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// Nothing is there and nothing will come.
    pub fn finished(&self) -> bool {
        let over = |e: &EmitterDef| {
            // Without a rate, nothing comes after the last burst.
            let last = match e.rate > 0.0 || e.per_metre > 0.0 {
                true => e.seconds,
                false => e.bursts.iter().map(|b| b.at).fold(0.0, f32::max),
            };
            e.after.is_some() || (!e.looping && self.time > f64::from(e.delay + last))
        };
        self.count() == 0 && (self.stopped || self.effect.def.emitters.iter().all(over))
    }

    /// Particles that are there.
    pub fn count(&self) -> usize {
        self.groups.iter().map(|g| g.parts.len()).sum()
    }

    /// Puts it somewhere else without moving there, so that nothing appears along the way.
    pub fn jump(&mut self, place: Place) {
        self.before = place;
        self.place = place;
    }

    /// Goes on by `seconds`, during which the effect moves to `place`.
    pub fn step(&mut self, seconds: f32, place: Place, air: &Air, solid: Option<&dyn Solid>) {
        if !(seconds > 0.0 && seconds.is_finite()) {
            return;
        }
        self.before = self.place;
        self.place = place;
        self.step = seconds;
        let effect = self.effect.clone();
        let from = self.time;
        self.time += f64::from(seconds);
        let mut rays = RAYS;
        for ((group, emitter), ready) in (self.groups.iter_mut())
            .zip(&effect.def.emitters)
            .zip(&effect.ready)
        {
            group.advance(
                emitter, ready, seconds, self.time, place, air, solid, &mut rays,
            );
        }
        let moved = place.position - self.before.position;
        for index in 0..self.groups.len() {
            let (emitter, ready) = (&effect.def.emitters[index], &effect.ready[index]);
            if emitter.after.is_none() && !self.stopped {
                let forces = Forces::new(emitter, place, air);
                self.emit(index, emitter, ready, from, moved, &forces);
            }
            for (starts, events) in [
                (&ready.ended, std::mem::take(&mut self.groups[index].ended)),
                (&ready.hit, std::mem::take(&mut self.groups[index].hit)),
            ] {
                for &child in starts {
                    self.follow(child, &effect.def.emitters[child], &events);
                }
            }
        }
        for (group, ready) in self.groups.iter_mut().zip(&effect.ready) {
            group.measure(ready.reach);
        }
    }

    /// Lets the particles of one step appear.
    fn emit(
        &mut self,
        index: usize,
        e: &EmitterDef,
        ready: &Ready,
        from: f64,
        moved: Vec3,
        forces: &Forces,
    ) {
        let round = f64::from(e.seconds);
        let (from, to) = (from - f64::from(e.delay), self.time - f64::from(e.delay));
        let start = from.max(0.0);
        let end = if e.looping { to } else { to.min(round) };
        if end <= start {
            return;
        }
        let seconds = f64::from(self.step);
        let amount = self.tuning.amount.max(0.0);
        // Moments are shares of the step.
        let share = |time: f64| ((time - from) / seconds) as f32;
        for burst in &e.bursts {
            let at = f64::from(burst.at);
            let mut number = ((start - at) / round).ceil().max(0.0);
            while at + number * round < end && (e.looping || number == 0.0) {
                let group = &mut self.groups[index];
                let [random, ..] = three(group.seed, group.bursts, 100);
                group.bursts = group.bursts.wrapping_add(1);
                let count = (burst.count.pick(random) * amount).round() as u32;
                let when = share(at + number * round);
                for _ in 0..count.min(e.most) {
                    self.spawn(index, e, when, moved, None, forces);
                }
                number += 1.0;
            }
        }
        let phase = ((start + end) * 0.5 / round).fract() as f32;
        let by_time = e.rate * ready.rate.at(phase) * amount * (end - start) as f32;
        let by_distance = e.per_metre * amount * moved.length() * share(end).min(1.0);
        for (which, new) in [by_time, by_distance].into_iter().enumerate() {
            if new <= 0.0 {
                continue;
            }
            let before = self.groups[index].due[which];
            let due = before + new;
            let whole = due.floor();
            self.groups[index].due[which] = due - whole;
            let (first, last) = (share(start), share(end));
            for n in 1..=(whole as u32).min(e.most) {
                // The moment at which this one was due.
                let when = first + (last - first) * ((n as f32 - before) / new).clamp(0.0, 1.0);
                self.spawn(index, e, when, moved, None, forces);
            }
        }
    }

    /// Lets particles appear where others ended or hit something.
    fn follow(&mut self, index: usize, e: &EmitterDef, events: &[(Vec3, Vec3)]) {
        let Some(after) = &e.after else { return };
        // They begin at the end of the step, before anything has moved them.
        let still = Forces::new(e, self.place, &Air::default());
        for &(at, speed) in events {
            let group = &mut self.groups[index];
            let [random, chance, _] = three(group.seed, group.bursts, 100);
            group.bursts = group.bursts.wrapping_add(1);
            // 0.3 of a particle is one in three cases out of ten.
            let count = after.count.pick(random) * self.tuning.amount.max(0.0) + chance;
            for _ in 0..(count as u32).min(e.most) {
                self.spawn(
                    index,
                    e,
                    1.0,
                    Vec3::ZERO,
                    Some((at, speed * after.inherit)),
                    &still,
                );
            }
        }
    }

    /// `when` is a share of the step. `source` replaces the place and velocity of the effect.
    fn spawn(
        &mut self,
        index: usize,
        e: &EmitterDef,
        when: f32,
        moved: Vec3,
        source: Option<(Vec3, Vec3)>,
        forces: &Forces,
    ) {
        let group = &mut self.groups[index];
        let number = group.born;
        if group.parts.len() >= e.most as usize {
            return;
        }
        group.born = group.born.wrapping_add(1);
        let random = |purpose| three(group.seed, number, purpose);
        let scale = self.place.scale;
        let (at, way) = begin(e.shape, random(0), random(1));
        let [life, speed, size] = random(2);
        let along = random(3);
        let [angle, spin, tone] = random(4);
        let [first, ..] = random(5);
        let faster = scale * self.tuning.speed;
        let extra = [0, 1, 2].map(|i| e.velocity[i].pick(along[i]));
        let mut at = at * scale;
        let mut speed = way * (e.speed.pick(speed) * faster) + Vec3::from_array(extra) * faster;
        // Those that move along keep their places relative to the emitter.
        if !e.local {
            let turn = self.place.rotation;
            at = turn.rotate_vec(at);
            speed = turn.rotate_vec(speed);
            match source {
                Some((place, pushed)) => {
                    at += place;
                    speed += pushed;
                }
                None => {
                    at += self.place.position - moved * (1.0 - when);
                    speed += moved * (e.inherit / self.step);
                }
            }
        } else if let Some((place, pushed)) = source {
            let back = self.place.rotation.conjugate();
            at += back.rotate_vec(place - self.place.position);
            speed += back.rotate_vec(pushed);
        }
        // What is left of the step moves it already.
        let left = self.step * (1.0 - when);
        let Forces {
            gravity,
            wind,
            drag,
        } = *forces;
        let new = wind + (speed - wind) * (-drag * left).exp() + gravity * left;
        at += (speed + new) * (0.5 * left);
        let pace = e.life.pick(life).recip();
        let spin = e.spin.pick(spin).to_radians();
        group.parts.push(
            &New {
                at,
                speed: new,
                age: pace * left,
                pace,
                size: e.size.pick(size) * scale * self.tuning.size,
                angle: e.angle.pick(angle).to_radians() + spin * left,
                spin,
                tone,
                first,
            },
            e.hits.is_some(),
            points(e),
        );
    }

    /// What to draw, one batch for each emitter that has particles.
    pub fn batches(&self) -> impl Iterator<Item = Batch<'_>> {
        let count = self.groups.len();
        (0..count)
            .filter(|&index| self.groups[index].parts.len() > 0)
            .map(|index| Batch { of: self, index })
    }
}

/// A place in a shape and the way out of it.
fn begin(shape: Shape, a: [f32; 3], b: [f32; 3]) -> (Vec3, Vec3) {
    let up = Vec3::new(0.0, 1.0, 0.0);
    let around = |share: f32| {
        let (sin, cos) = (share * TAU).sin_cos();
        Vec3::new(cos, 0.0, sin)
    };
    match shape {
        Shape::Cone { angle, radius } => {
            let at = around(a[0]) * (radius * a[1].sqrt());
            // Evenly over the cap of a ball.
            let low = angle.to_radians().cos();
            let height = low + (1.0 - low) * a[2];
            let flat = (1.0 - height * height).max(0.0).sqrt();
            (at, around(b[0]) * flat + up * height)
        }
        Shape::Sphere { radius, shell } => {
            let height = a[0] * 2.0 - 1.0;
            let way = around(a[1]) * (1.0 - height * height).max(0.0).sqrt() + up * height;
            let out = if shell { 1.0 } else { a[2].cbrt() };
            (way * (radius * out), way)
        }
        Shape::Box { size } => {
            let at = [0, 1, 2].map(|i| (a[i] - 0.5) * size[i]);
            (Vec3::from_array(at), up)
        }
        Shape::Ring { radius, width } => {
            let way = around(a[0]);
            (way * (radius + (a[1] - 0.5) * width), way)
        }
    }
}

impl Group {
    #[allow(clippy::too_many_arguments)]
    fn advance(
        &mut self,
        e: &EmitterDef,
        ready: &Ready,
        seconds: f32,
        time: f64,
        place: Place,
        air: &Air,
        solid: Option<&dyn Solid>,
        rays: &mut usize,
    ) {
        if self.parts.len() == 0 {
            return;
        }
        let Forces {
            gravity,
            wind,
            drag,
        } = Forces::new(e, place, air);
        let push = gravity * seconds;
        let keep = (-drag * seconds).exp();
        if let Some(swirl) = e.swirl {
            let (middle, axis) = match e.local {
                true => (Vec3::ZERO, Vec3::new(0.0, 1.0, 0.0)),
                false => (
                    place.position,
                    place.rotation.rotate_vec(Vec3::new(0.0, 1.0, 0.0)),
                ),
            };
            self.swirl(swirl, middle, axis, seconds);
        }
        let Parts { at, speed, .. } = &mut self.parts;
        match e.turbulence.filter(|t| t.speed > 0.0) {
            Some(t) => {
                let flow = Flow::get();
                let per = t.size.recip();
                // The flow repeats after 4 swirls, so this stays small and exact.
                let rise = (time * f64::from(t.drift * per)).rem_euclid(4.0) as f32;
                let [px, py, pz] = at;
                let [vx, vy, vz] = speed;
                let places = px.iter_mut().zip(py).zip(pz);
                let speeds = vx.iter_mut().zip(vy).zip(vz);
                for (((x, y), z), ((u, v), w)) in places.zip(speeds) {
                    let [fx, fy, fz] = flow.at(*x * per, *y * per - rise, *z * per);
                    let to = [
                        wind.x + fx * t.speed,
                        wind.y + fy * t.speed,
                        wind.z + fz * t.speed,
                    ];
                    let new = [
                        to[0] + (*u - to[0]) * keep + push.x,
                        to[1] + (*v - to[1]) * keep + push.y,
                        to[2] + (*w - to[2]) * keep + push.z,
                    ];
                    *x += (*u + new[0]) * (0.5 * seconds);
                    *y += (*v + new[1]) * (0.5 * seconds);
                    *z += (*w + new[2]) * (0.5 * seconds);
                    [*u, *v, *w] = new;
                }
            }
            None => {
                let sides = [(wind.x, push.x), (wind.y, push.y), (wind.z, push.z)];
                for ((at, speed), (to, push)) in at.iter_mut().zip(speed).zip(sides) {
                    for (at, speed) in at.iter_mut().zip(speed) {
                        let new = to + (*speed - to) * keep + push;
                        *at += (*speed + new) * (0.5 * seconds);
                        *speed = new;
                    }
                }
            }
        }
        for (age, pace) in self.parts.age.iter_mut().zip(&self.parts.pace) {
            *age += pace * seconds;
        }
        if e.spin != Span::default() {
            for (angle, spin) in self.parts.angle.iter_mut().zip(&self.parts.spin) {
                *angle += spin * seconds;
            }
        }
        if let (Some(hits), Some(solid)) = (e.hits, solid) {
            let tell = !ready.hit.is_empty();
            self.touch(hits, tell, seconds, gravity, solid, rays);
        }
        let points = points(e);
        let mut i = 0;
        while i < self.parts.len() {
            if self.parts.age[i] < 1.0 {
                i += 1;
                continue;
            }
            if !ready.ended.is_empty() {
                let (at, speed) = (self.parts.at(i), self.parts.speed(i));
                self.ended.push(match e.local {
                    true => (
                        place.position + place.rotation.rotate_vec(at),
                        place.rotation.rotate_vec(speed),
                    ),
                    false => (at, speed),
                });
            }
            self.parts.remove(i, points);
        }
        if let Some(trail) = &e.trail {
            let every = trail.seconds / f32::from(trail.points);
            self.since += seconds;
            let new = ((self.since / every) as usize).min(points);
            self.since %= every;
            if new > 0 {
                let Parts {
                    at, speed, past, ..
                } = &mut self.parts;
                for (i, past) in past.chunks_exact_mut(points).enumerate() {
                    past.copy_within(..points - new, new);
                    for (n, point) in past[..new].iter_mut().enumerate() {
                        // Where it was when the point was due, a little before now.
                        let ago = self.since + n as f32 * every;
                        *point = [0, 1, 2].map(|side| at[side][i] - speed[side][i] * ago);
                    }
                }
            }
        }
    }

    fn swirl(&mut self, swirl: Swirl, middle: Vec3, axis: Vec3, seconds: f32) {
        for i in 0..self.parts.len() {
            let from = self.parts.at(i) - middle;
            let out = from - axis * axis.dot(from);
            let length = out.length();
            if length < 1e-4 {
                continue;
            }
            let out = out * length.recip();
            let force = axis.cross(out) * swirl.around - out * swirl.inwards;
            let speed = self.parts.speed(i) + force * seconds;
            Parts::set(&mut self.parts.speed, i, speed);
        }
    }

    /// Stops particles at surfaces. Each knows the next one it can hit and looks for another
    /// only now and then, since rays are slow.
    fn touch(
        &mut self,
        hits: Hits,
        tell: bool,
        seconds: f32,
        gravity: Vec3,
        solid: &dyn Solid,
        rays: &mut usize,
    ) {
        // Slower than this it lies there rather than bounces.
        let quiet = 0.1 + 1.5 * gravity.length() * seconds;
        let count = self.parts.len();
        for i in 0..count {
            let radius = hits.radius * self.parts.size[i];
            let (mut at, mut speed) = (self.parts.at(i), self.parts.speed(i));
            self.parts.look[i] -= seconds;
            if self.parts.look[i] <= 0.0 && *rays > 0 {
                // Not all of them at once from now on.
                self.parts.look[i] = AHEAD * (0.6 + 0.4 * self.parts.first[i]);
                let way = speed * AHEAD + gravity * (0.5 * AHEAD * AHEAD);
                let reach = way.length();
                if reach > 1e-3 {
                    *rays -= 1;
                    let way = way * reach.recip();
                    let from = at - speed * seconds;
                    let reach = reach + speed.length() * seconds + radius;
                    self.parts.surface[i] = match solid.ray(from, way, reach) {
                        Some((distance, faces)) => {
                            // Whichever side it comes from is the outer one.
                            let faces = if faces.dot(way) > 0.0 { -faces } else { faces };
                            let along = faces.dot(from + way * distance);
                            [faces.x, faces.y, faces.z, along]
                        }
                        None => [0.0; 4],
                    };
                }
            }
            let [x, y, z, along] = self.parts.surface[i];
            let faces = Vec3::new(x, y, z);
            let deep = along + radius - faces.dot(at);
            let into = -speed.dot(faces);
            if deep <= 0.0 || into <= 0.0 || faces == Vec3::ZERO {
                continue;
            }
            at += faces * deep;
            let slide = speed + faces * into;
            if into > quiet {
                speed = slide * (1.0 - hits.friction) + faces * (into * hits.bounce);
                self.parts.age[i] += hits.wear;
                self.parts.look[i] = 0.0;
                if tell {
                    self.hit.push((at, speed));
                }
            } else {
                // Friction works all the time now, not once for each hit.
                speed = slide * (1.0 - hits.friction).powf(seconds * 10.0);
            }
            Parts::set(&mut self.parts.at, i, at);
            Parts::set(&mut self.parts.speed, i, speed);
        }
    }

    /// Finds the box that all particles are in.
    fn measure(&mut self, reach: f32) {
        let ends = |values: &[f32]| {
            let start = (f32::INFINITY, f32::NEG_INFINITY);
            (values.iter()).fold(start, |(low, high), &v| (low.min(v), high.max(v)))
        };
        if self.parts.len() == 0 {
            return;
        }
        let [x, y, z] = [0, 1, 2].map(|i| ends(&self.parts.at[i]));
        self.low = Vec3::new(x.0, y.0, z.0);
        self.high = Vec3::new(x.1, y.1, z.1);
        for &[x, y, z] in &self.parts.past {
            let at = Vec3::new(x, y, z);
            self.low = self.low.min(at);
            self.high = self.high.max(at);
        }
        self.largest = ends(&self.parts.size).1 * reach;
        let [x, y, z] = &self.parts.speed;
        let fastest = (x.iter().zip(y).zip(z))
            .fold(0.0f32, |most, ((x, y), z)| most.max(x * x + y * y + z * z));
        self.fastest = fastest.sqrt();
    }
}

/// A particle as it looks at a moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drawn {
    pub position: Vec3,
    /// Width in metres.
    pub size: f32,
    pub velocity: Vec3,
    /// Radians.
    pub angle: f32,
    /// Linear, with opacity, by which the rest has not been multiplied.
    pub color: [f32; 4],
    /// The image to show, and how far towards the next one.
    pub frame: f32,
    pub aspect: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RibbonPoint {
    pub position: Vec3,
    pub width: f32,
    pub color: [f32; 4],
    /// 0 at the particle, 1 at the end.
    pub along: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LampAt {
    pub position: Vec3,
    /// Color times intensity.
    pub color: [f32; 3],
    pub range: f32,
}

/// The particles of one emitter.
#[derive(Clone, Copy)]
pub struct Batch<'a> {
    of: &'a Running,
    index: usize,
}

impl<'a> Batch<'a> {
    pub fn emitter(&self) -> &'a EmitterDef {
        &self.of.effect.def.emitters[self.index]
    }

    fn group(&self) -> &'a Group {
        &self.of.groups[self.index]
    }

    pub fn len(&self) -> usize {
        self.group().parts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Middle and radius of a ball around everything that is drawn.
    pub fn bounds(&self) -> (Vec3, f32) {
        let group = self.group();
        let stretch = match self.emitter().look.facing {
            Facing::Velocity { stretch } => stretch * group.fastest,
            Facing::Upright { .. } => group.largest,
            _ => 0.0,
        };
        let radius = (group.high - group.low).length() * 0.5
            + group.largest
            + stretch
            + group.fastest * self.of.step;
        let middle = (group.low + group.high) * 0.5;
        match self.emitter().local {
            true => {
                let (from, to) = (self.of.before, self.of.place);
                let moved = (to.position - from.position).length();
                // Turning moves the middle too, by at most this.
                let turned = middle.length() * from.rotation.angular_distance(to.rotation);
                let middle = to.position + to.rotation.rotate_vec(middle);
                (middle, radius + moved + turned)
            }
            false => (middle, radius),
        }
    }

    /// Seconds from the moment to draw to the last step.
    fn back(&self, part: f32) -> f32 {
        self.of.step * (1.0 - part.clamp(0.0, 1.0))
    }

    /// From the particles' space to the level's.
    fn outside(&self, part: f32) -> Option<Place> {
        let place = || self.of.before.between(self.of.place, part);
        self.emitter().local.then(place)
    }

    /// How a particle looks, or `None` before it has appeared.
    #[inline]
    fn one(&self, look: &Drawing<'_>, i: usize) -> Option<Drawn> {
        let parts = look.parts;
        let age = parts.age[i] - parts.pace[i] * look.back;
        if age < 0.0 {
            return None;
        }
        let age = age.min(1.0);
        let over = look.ready.color.at(age);
        let [r, g, b, a] = mix(look.color[0], look.color[1], parts.tone[i]);
        let mut velocity = parts.speed(i);
        let mut position = parts.at(i) - velocity * look.back;
        if let Some(place) = &look.place {
            position = place.position + place.rotation.rotate_vec(position);
            velocity = place.rotation.rotate_vec(velocity);
        }
        let size = parts.size[i] * look.ready.size.at(age);
        position.y += look.raised * size;
        let frame = match look.frames {
            Frames::Life => age * look.images,
            Frames::Rate(rate) => {
                (parts.first[i] * look.images + age / parts.pace[i] * rate) % look.images
            }
            Frames::Any => (parts.first[i] * look.images).floor(),
        };
        Some(Drawn {
            position,
            size,
            velocity,
            angle: parts.angle[i] - parts.spin[i] * look.back,
            color: [
                r * over[0],
                g * over[1],
                b * over[2],
                (a * over[3]).min(1.0),
            ],
            frame,
            aspect: look.aspect,
        })
    }

    fn drawing(&self, part: f32) -> Drawing<'a> {
        let e = self.emitter();
        let tint = self.of.tuning.tint;
        let grid = e.look.grid.map(f32::from);
        Drawing {
            parts: &self.group().parts,
            ready: &self.of.effect.ready[self.index],
            color: (e.color).map(|c| {
                let glow = [e.glow, e.glow, e.glow, 1.0];
                std::array::from_fn(|i| c[i] * tint[i] * glow[i])
            }),
            back: self.back(part),
            place: self.outside(part),
            frames: e.look.frames,
            images: match e.look.frames {
                // The last image stays until the end instead of blending into the first.
                Frames::Life => grid[0] * grid[1] - 1.0,
                _ => grid[0] * grid[1],
            },
            aspect: e.aspect,
            raised: match e.look.facing {
                Facing::Upright { foot } => (0.5 - foot) * e.aspect,
                _ => 0.0,
            },
        }
    }

    /// Adds every particle as it looks at `part` of the way from the step before the last one
    /// to the last one.
    pub fn draw<T>(&self, part: f32, into: &mut Vec<T>, make: impl Fn(Drawn) -> T) {
        if self.emitter().trail.as_ref().is_some_and(|t| t.alone) {
            return;
        }
        let look = self.drawing(part);
        let count = self.len();
        into.extend((0..count).filter_map(|i| self.one(&look, i).map(&make)));
    }

    /// Adds the trails: points, and which of them belong together.
    pub fn trails<T>(
        &self,
        part: f32,
        into: &mut Vec<T>,
        strips: &mut Vec<Range<u32>>,
        make: impl Fn(RibbonPoint) -> T,
    ) {
        let (e, ready) = (self.emitter(), &self.of.effect.ready[self.index]);
        let (Some(trail), Some((widths, colors))) = (&e.trail, &ready.trail) else {
            return;
        };
        let look = self.drawing(part);
        let count = points(e);
        let every = trail.seconds / f32::from(trail.points);
        // The newest point is this old. Below zero it is still to come.
        let since = self.group().since - look.back;
        for (i, past) in look.parts.past.chunks_exact(count).enumerate() {
            let Some(head) = self.one(&look, i) else {
                continue;
            };
            let start = into.len() as u32;
            let mut add = |position: Vec3, along: f32| {
                let over = colors.at(along);
                into.push(make(RibbonPoint {
                    position,
                    width: head.size * widths.at(along),
                    color: std::array::from_fn(|c| head.color[c] * over[c]),
                    along,
                }));
            };
            add(head.position, 0.0);
            let mut last = head.position;
            for (n, &[x, y, z]) in past.iter().enumerate() {
                let mut at = Vec3::new(x, y, z);
                if let Some(place) = &look.place {
                    at = place.position + place.rotation.rotate_vec(at);
                }
                let age = since + n as f32 * every;
                if age <= 0.0 {
                    continue;
                }
                if age >= trail.seconds {
                    // The rest of the way to the end, which would jump otherwise.
                    let share = 1.0 - ((age - trail.seconds) / every).clamp(0.0, 1.0);
                    add(last.lerp(at, share), 1.0);
                    break;
                }
                add(at, age / trail.seconds);
                last = at;
            }
            strips.push(start..into.len() as u32);
        }
    }

    /// Adds the lamps of the brightest particles.
    pub fn lamps(&self, part: f32, into: &mut Vec<LampAt>) {
        let Some(lamp) = self.emitter().lamp else {
            return;
        };
        let look = self.drawing(part);
        let mut lamps: Vec<(f32, LampAt)> = Vec::new();
        for i in 0..self.len() {
            let Some(drawn) = self.one(&look, i) else {
                continue;
            };
            let [r, g, b, a] = drawn.color;
            let bright = r.max(g).max(b) * a;
            if bright <= 0.0 {
                continue;
            }
            // Older ones first where they are the same, so lamps do not jump around.
            let at = lamps.partition_point(|other| other.0 >= bright);
            if at < usize::from(lamp.most) {
                lamps.truncate(usize::from(lamp.most) - 1);
                let color = [r, g, b].map(|v| v * a * lamp.intensity);
                lamps.insert(
                    at,
                    (
                        bright,
                        LampAt {
                            position: drawn.position,
                            color,
                            range: lamp.range,
                        },
                    ),
                );
            }
        }
        into.extend(lamps.into_iter().map(|(_, lamp)| lamp));
    }
}

/// What is the same for all particles of a batch.
struct Drawing<'a> {
    parts: &'a Parts,
    ready: &'a Ready,
    color: [[f32; 4]; 2],
    back: f32,
    place: Option<Place>,
    frames: Frames,
    images: f32,
    aspect: f32,
    /// How far the middle is above its place, for a size of 1.
    raised: f32,
}
