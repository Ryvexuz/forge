//! Characters that decide by themselves: they see and hear, and do what the tree of their mind says.
//!
//! What a character knows are the properties of its entity, so that scripts read and change the same.
//! [`minds`] has the trees and the senses. Here is what they work with: walkers, figures, sounds,
//! scripts, rays and the ground.
//!
//! Only the computer that decides about an entity thinks for it, which is the server for what
//! everybody sees. Minds are not saved: they begin anew from what is known.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use foundation::quat::Quat;
use foundation::rng::Rng;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::{
    AnimationRequest, EntityId, Event, GameHost, GraphValue, LogLevel, MindHost, NavHost, Ray,
    ScriptRuntime, ScriptValue, Sensed, SoundRequest, TaskState, WalkOptions, WalkTarget, Walking,
};
use live_link::level_document::{self, AssetKind, Components};
use minds::{
    Body, Does, Goal, Hearing, LOOKS, Measure, Mind, MindDef, News, Noise, Plan, Seen, Senses,
    SensesDef, Sight, Spot, SpotsDef, Status, Value, best_spot,
};

use super::bodies::Bodies;
use super::entities::Entities;
use super::project::{LoadedLevel, neighbour};
use super::state::{STEP, World};
use super::walk::GoalTo;

/// Everybody looks around once in so many steps, and not all in the same one.
const LOOK_EVERY: u64 = 6;
/// How many looks at others everybody together has in a step. In a crowd each has fewer, and takes
/// longer to get through all.
const MOST_LOOKS: usize = 300;
/// How many begin to think in one step. The rest of a crowd that arrives at once begins later,
/// because all of them look for a first place to go to.
const MOST_BEGIN: usize = 48;
/// Seconds after which it is worked out again whether a way leads somewhere.
const WAY_AGAIN: f64 = 1.0;
/// How far up the head is, in parts of the way from the middle to the top.
const HEAD: f32 = 0.85;
/// Metres around a noise where nothing is in its way.
const BESIDE: f32 = 0.3;
/// Metres that a target has to move until that is news.
const A_LITTLE: f32 = 0.05;
/// How far somebody who flees looks for a place, in metres.
const FLIGHT: f32 = 15.0;
/// Places that are looked at for a flight.
const FLIGHT_TRIES: u32 = 24;
/// Different complaints of one character that are logged.
const MOST_SAID: usize = 32;

/// What senses find out, by the name of the property.
const TARGET: &str = "target";
const TARGET_AT: &str = "target_at";
const TARGET_SEEN: &str = "target_seen";
const HEARD_AT: &str = "heard_at";

/// Something that takes time.
#[derive(Clone, Copy, Debug)]
enum Busy {
    Walks,
    Turns,
    /// A clip, until then.
    Plays(f64),
    Task(u64),
}

#[derive(Debug, Default)]
struct Thinker {
    /// Taken out while it thinks.
    mind: Option<Mind>,
    /// The asset of the mind.
    asset: Option<String>,
    /// Another asset or none, from the next step on.
    next: Option<Option<String>>,
    /// Everything is stopped, because it cannot do anything.
    rests: bool,
    senses: Option<(SensesDef, Senses)>,
    /// Changes whenever a property does.
    revision: u64,
    /// When it came into being.
    since: f64,
    /// When properties changed after that.
    changed: BTreeMap<String, f64>,
    busy: BTreeMap<usize, Busy>,
    /// Whether a way leads somewhere, and when that was looked for.
    ways: BTreeMap<String, (f64, bool)>,
    /// Tasks that go on beside others.
    served: BTreeMap<String, u64>,
    said: BTreeSet<String>,
}

/// Things by where they are along the ground, to find those near a place without asking all.
#[derive(Debug)]
struct Around<T>(HashMap<[i32; 2], Vec<(Vec3, T)>>);

impl<T> Default for Around<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<T: Copy> Around<T> {
    /// Metres along a side of a cell.
    const CELL: f32 = 8.0;

    fn put(&mut self, at: Vec3, what: T) {
        let cell = [at.x, at.z].map(|v| (v / Self::CELL).floor() as i32);
        self.0.entry(cell).or_default().push((at, what));
    }

    /// All within `reach` metres along the ground, in the order of `key`.
    fn near<K: Ord>(&self, at: Vec3, reach: f32, key: impl Fn(&T) -> K) -> Vec<(Vec3, T)> {
        let span = |v: f32| {
            let cell = |v: f32| (v / Self::CELL).floor() as i32;
            cell(v - reach)..=cell(v + reach)
        };
        let mut out = Vec::new();
        for x in span(at.x) {
            for z in span(at.z) {
                let all = self.0.get(&[x, z]).into_iter().flatten();
                let near = all.filter(|(there, _)| (there.x - at.x).hypot(there.z - at.z) <= reach);
                out.extend(near.copied());
            }
        }
        out.sort_by_key(|(_, what)| key(what));
        out
    }
}

/// Where those with one mind stand, and with `true` where they go.
type Taken = Around<(EntityId, bool)>;

#[derive(Debug)]
pub(super) struct Minds {
    all: BTreeMap<EntityId, Thinker>,
    noises: Vec<Noise>,
    /// By the asset of their mind, as far as somebody has asked in this step.
    taken: HashMap<String, Taken>,
    /// How many began to think in this step.
    begun: usize,
    /// Seconds since the start.
    now: f64,
    steps: u64,
    seed: u64,
    rng: Rng,
}

impl Minds {
    pub fn new(seed: u64) -> Self {
        Self {
            all: BTreeMap::new(),
            noises: Vec::new(),
            taken: HashMap::new(),
            begun: 0,
            now: 0.0,
            steps: 0,
            seed,
            rng: Rng::from_seed(seed),
        }
    }

    pub fn restart(&mut self) {
        *self = Self::new(self.seed);
    }

    pub fn add(&mut self, id: EntityId, parts: &Components) {
        if parts.mind.is_none() && parts.senses.is_none() {
            return;
        }
        let senses = parts.senses.as_ref();
        let thinker = Thinker {
            since: self.now,
            next: parts.mind.is_some().then(|| parts.mind.clone()),
            senses: senses.map(|senses| (senses_of(senses), Senses::default())),
            ..Thinker::default()
        };
        self.all.insert(id, thinker);
    }

    pub fn forget(&mut self, id: EntityId) {
        self.all.remove(&id);
    }

    /// A property of an entity has another value.
    pub fn changed(&mut self, id: EntityId, key: &str) {
        let now = self.now;
        if let Some(thinker) = self.all.get_mut(&id) {
            thinker.revision += 1;
            match thinker.changed.get_mut(key) {
                Some(when) => *when = now,
                None => {
                    thinker.changed.insert(key.to_owned(), now);
                }
            }
        }
    }
}

fn senses_of(senses: &level_document::Senses) -> SensesDef {
    SensesDef {
        of: senses.of.clone(),
        sight: (senses.sight > 0.0).then_some(Sight {
            range: senses.sight,
            angle: senses.angle,
            near: senses.near,
            notice: senses.notice,
        }),
        hearing: (senses.hearing > 0.0).then_some(Hearing {
            good: senses.hearing,
        }),
        remember: senses.remember,
    }
}

fn value_of(value: &ScriptValue) -> Value {
    match value {
        ScriptValue::Bool(value) => Value::Bool(*value),
        ScriptValue::Number(value) => Value::Number(*value),
        ScriptValue::Text(value) => Value::Text(value.clone()),
        ScriptValue::Vec3(value) => Value::Point(Vec3::from_array(*value)),
        ScriptValue::Entity(value) => Value::Entity(*value),
        // It is there, and more a mind cannot say about it.
        ScriptValue::List(_) | ScriptValue::Map(_) => Value::Bool(true),
    }
}

fn script_value(value: &Value) -> ScriptValue {
    match value {
        Value::Bool(value) => ScriptValue::Bool(*value),
        Value::Number(value) => ScriptValue::Number(*value),
        Value::Text(value) => ScriptValue::Text(value.clone()),
        Value::Point(value) => ScriptValue::Vec3(value.to_array()),
        Value::Entity(value) => ScriptValue::Entity(*value),
    }
}

/// Turns something that stands about the upright axis, by at most so many radians. Says how far it is
/// from there to where it is to look.
fn turned_to(now: Quat, way: Vec3, most: f32) -> (Quat, f32) {
    let heading = |way: Vec3| (-way.x).atan2(-way.z);
    let facing = heading(super::state::forward(now));
    let whole = std::f32::consts::TAU;
    let mut turn = (heading(way) - facing).rem_euclid(whole);
    if turn > std::f32::consts::PI {
        turn -= whole;
    }
    let by = turn.clamp(-most, most);
    let next = Quat::from_axis_angle(Vec3::Y, facing + by);
    (next, (turn - by).abs())
}

impl LoadedLevel {
    /// Makes the minds of the level ready, each with those that it goes on in.
    pub(super) fn make_minds(&mut self, problems: &mut Vec<String>) {
        let files = std::mem::take(&mut self.mind_files);
        for (name, def) in &files {
            match self.plan(name, def, &files) {
                Ok(plan) => {
                    self.minds.insert(name.clone(), Arc::new(plan));
                }
                Err(problem) => {
                    let level = &self.name;
                    problems.push(format!("level `{level}`: mind `{name}`: {problem}"));
                }
            }
        }
    }

    fn plan(
        &self,
        name: &str,
        def: &MindDef,
        files: &BTreeMap<String, MindDef>,
    ) -> Result<Plan, String> {
        let level = &self.document;
        let plan = Plan::new(name, def, |from, file| {
            let from = level.assets.get(from).ok_or("it is no asset")?;
            let (name, found) = neighbour(level, from, file)?;
            if found.kind != AssetKind::Mind {
                return Err(format!("`{file}` is no mind"));
            }
            let def = files.get(name);
            let def = def.ok_or_else(|| format!("`{file}` cannot be read"))?;
            Ok((name.clone(), def.clone()))
        })?;
        for node in (0..plan.len()).filter_map(|at| plan.node(at)) {
            if let Does::Sound { sound } = &node.does
                && let Some(problem) = self.unknown_sound(&(sound.clone(), None))
            {
                return Err(problem);
            }
        }
        Ok(plan)
    }
}

/// Where the parts of a character are in the world.
#[derive(Clone, Copy, Debug)]
struct Stature {
    feet: Vec3,
    middle: Vec3,
    /// From the middle to the top.
    up: f32,
}

impl Stature {
    fn eyes(&self) -> Vec3 {
        self.middle + Vec3::Y * (self.up * HEAD)
    }
}

/// What senses ask the world, on any thread.
#[derive(Clone, Copy)]
struct Outside<'a> {
    entities: &'a Entities,
    bodies: &'a Bodies,
}

impl Outside<'_> {
    /// Whether nothing is between two points but the things of some entities.
    fn clear(self, from: Vec3, to: Vec3, own: &[EntityId], other: Option<EntityId>) -> bool {
        let way = to - from;
        let far = way.length();
        if far < 1e-3 {
            return true;
        }
        let ray = Ray {
            origin: from,
            direction: way / far,
            max_distance: far,
            ignore: None,
        };
        let hit = self.bodies.raycast(ray, own);
        hit.is_none_or(|hit| {
            other.is_some_and(|other| {
                hit.entity == other || self.entities.own_things(other).contains(&hit.entity)
            })
        })
    }
}

/// Somebody who looks or listens in this step.
struct Sensing {
    id: EntityId,
    own: Stature,
    ahead: Vec3,
    looks: bool,
    def: SensesDef,
    senses: Senses,
    news: Vec<News>,
}

impl Sensing {
    fn listen(&mut self, outside: Outside<'_>, noises: &[Noise], now: f64) {
        let entities = outside.entities;
        self.senses.keep(|id| entities.get(id).is_some());
        let things = entities.own_things(self.id);
        for noise in noises.iter().filter(|noise| noise.by != Some(self.id)) {
            // It cannot tell whose noise that is, unless it is of those it listens for.
            let counts = |by: &EntityId| {
                let by = entities.get(*by);
                by.is_some_and(|by| {
                    self.def
                        .of
                        .iter()
                        .any(|tag| by.components.tags.contains(tag))
                })
            };
            let by = noise.by.filter(counts);
            let noise = Noise { by, ..*noise };
            // What makes the noise is not in its way, nor is the ground it lies on.
            let clear = |from: Vec3, to: Vec3| {
                let short = (to - from) * (1.0 - BESIDE / from.distance(to).max(BESIDE));
                outside.clear(from, from + short, &things, noise.by)
            };
            let heard = (self.senses).hear(&self.def, self.own.eyes(), now, &noise, clear);
            self.news.extend(heard);
        }
    }

    fn look(
        &mut self,
        outside: Outside<'_>,
        tagged: &BTreeMap<String, Around<Seen>>,
        time: (f64, f32, usize),
    ) {
        let eyes = self.own.eyes();
        // Whoever is seen already stays so a little further out.
        let sight = self.def.sight;
        let reach = sight.map_or(0.0, |sight| sight.range.max(sight.near) * 1.2);
        let mut others: Vec<Seen> = Vec::new();
        for tag in &self.def.of {
            let near = tagged.get(tag);
            let near = near.map(|all| all.near(eyes, reach, |seen| seen.entity));
            let near = near.into_iter().flatten().map(|(_, seen)| seen);
            // Somebody can have two of the tags.
            let known = others.len();
            others.extend(near.filter(|seen| seen.entity != self.id));
            if known > 0 {
                others.sort_by_key(|seen| seen.entity);
                others.dedup_by_key(|seen| seen.entity);
            }
        }
        let things = outside.entities.own_things(self.id);
        let clear = |from, to, other| outside.clear(from, to, &things, Some(other));
        let eyes = (eyes, self.ahead);
        let news = self.senses.look(&self.def, eyes, time, others, clear);
        self.news.extend(news);
    }
}

/// What goes on in a character, for the people who make it. See [`World::watch_mind`].
#[derive(Clone, Debug, Default)]
pub struct MindReport {
    /// The nodes of one file, in its order.
    pub nodes: Vec<minds::Shown>,
    /// Everything that it knows, by name.
    pub known: Vec<(String, String)>,
}

impl World {
    /// Those who have a mind with nodes from an asset, and what people call them. No two are
    /// called the same.
    pub fn who_thinks(&self, asset: &str) -> Vec<(EntityId, String)> {
        let has = |thinker: &Thinker| {
            let plan = thinker.mind.as_ref().map(Mind::plan);
            plan.is_some_and(|plan| {
                (0..plan.len()).any(|at| plan.origin(at).is_some_and(|(file, _)| file == asset))
            })
        };
        let all = self.minds.all.iter().filter(|(_, thinker)| has(thinker));
        let named: Vec<(EntityId, &str)> = all
            .filter_map(|(id, _)| Some((*id, self.entities.get(*id)?.name.as_str())))
            .collect();
        let mut times: BTreeMap<&str, usize> = BTreeMap::new();
        for (_, name) in &named {
            *times.entry(name).or_default() += 1;
        }
        let called = |(id, name): &(EntityId, &str)| {
            let name = match times[name] {
                1 if !name.is_empty() => (*name).to_owned(),
                _ => format!("{name} #{id}").trim_start().to_owned(),
            };
            (*id, name)
        };
        named.iter().map(called).collect()
    }

    /// What goes on in the nodes that a character has from an asset, and what it knows.
    pub fn watch_mind(&self, id: EntityId, asset: &str) -> Option<MindReport> {
        let mind = self.minds.all.get(&id)?.mind.as_ref()?;
        let mut nodes: BTreeMap<usize, minds::Shown> = BTreeMap::new();
        for at in 0..mind.plan().len() {
            let (Some((file, place)), Some(new)) = (mind.plan().origin(at), mind.shown(at)) else {
                continue;
            };
            if file != asset {
                continue;
            }
            // A file can be there twice, and then the one shows with which more goes on.
            let known = nodes.entry(place).or_insert(new);
            if (new.running, -new.ago) > (known.running, -known.ago) {
                *known = new;
            }
        }
        let known = self.entities.get(id)?.properties.iter();
        Some(MindReport {
            nodes: nodes.into_values().collect(),
            known: known
                .map(|(name, value)| (name.clone(), self.in_words(value)))
                .collect(),
        })
    }

    /// A value for people.
    fn in_words(&self, value: &ScriptValue) -> String {
        match value {
            ScriptValue::Bool(true) => "yes".to_owned(),
            ScriptValue::Bool(false) => "no".to_owned(),
            ScriptValue::Number(value) => format!("{}", (value * 100.0).round() / 100.0),
            ScriptValue::Text(value) => value.clone(),
            ScriptValue::Vec3([x, y, z]) => format!("{x:.1}, {y:.1}, {z:.1}"),
            ScriptValue::Entity(id) => match self.entities.get(*id) {
                Some(entity) if !entity.name.is_empty() => entity.name.clone(),
                Some(_) => format!("#{id}"),
                None => format!("#{id}, which is gone"),
            },
            ScriptValue::List(all) => format!("list of {}", all.len()),
            ScriptValue::Map(all) => format!("table of {}", all.len()),
        }
    }

    fn stature(&self, id: EntityId) -> Option<Stature> {
        self.entities.get(id)?;
        let (feet, up) = self.footing(id)?;
        Some(Stature {
            feet,
            middle: feet + Vec3::Y * up,
            up,
        })
    }

    /// The way it looks, over level ground or not.
    fn ahead(&self, id: EntityId) -> Vec3 {
        let turn = self.entities.get(id).map(|entity| entity.world().rotation);
        turn.map_or(-Vec3::Z, super::state::forward)
    }

    fn outside(&self) -> Outside<'_> {
        Outside {
            entities: &self.entities,
            bodies: &self.bodies,
        }
    }

    /// See [`Outside::clear`].
    fn clear(&self, from: Vec3, to: Vec3, own: &[EntityId], other: Option<EntityId>) -> bool {
        self.outside().clear(from, to, own, other)
    }

    /// Whether somebody with these eyes sees somebody.
    fn sees(&self, eyes: Vec3, own: &[EntityId], other: EntityId) -> bool {
        self.stature(other).is_some_and(|there| {
            self.clear(eyes, there.middle, own, Some(other))
                || self.clear(eyes, there.eyes(), own, Some(other))
        })
    }

    /// Remembers something that the senses found out.
    fn know(&mut self, id: EntityId, key: &str, value: Option<ScriptValue>) {
        let same = match (self.property(id, key), &value) {
            (Some(ScriptValue::Vec3(a)), Some(ScriptValue::Vec3(b))) => {
                Vec3::from_array(a).distance(Vec3::from_array(*b)) < A_LITTLE
            }
            (old, new) => old == *new,
        };
        if !same {
            // The entity is there, so that cannot fail.
            let _ = self.set_property(id, key, value);
        }
    }

    /// Lets everybody think for a step.
    pub(super) fn step_minds(&mut self, scripts: &mut ScriptRuntime) {
        profiler::zone!("minds");
        let noises = std::mem::take(&mut self.minds.noises);
        if self.minds.all.is_empty() {
            return;
        }
        self.minds.now += STEP;
        self.minds.steps += 1;
        self.minds.taken.clear();
        self.minds.begun = 0;
        let ids: Vec<EntityId> = self.minds.all.keys().copied().collect();
        self.use_senses(&ids, &noises, scripts);
        for id in ids {
            self.think(id, scripts);
        }
    }

    /// Lets everybody look and listen. That changes nothing that others sense, so it is done for
    /// many at a time. What they found out is told afterwards, one after the other.
    fn use_senses(&mut self, ids: &[EntityId], noises: &[Noise], scripts: &mut ScriptRuntime) {
        profiler::zone!("senses");
        let (steps, now) = (self.minds.steps, self.minds.now);
        let looks = |id: EntityId| (steps + id).is_multiple_of(LOOK_EVERY);
        let lookers = ids.iter().filter(|id| looks(**id)).count();
        let most = (MOST_LOOKS / lookers.max(1)).clamp(2, LOOKS);
        // Those with a tag, for all who look out for them in this step.
        let mut tagged: BTreeMap<String, Around<Seen>> = BTreeMap::new();
        let mut all: Vec<Sensing> = Vec::new();
        for &id in ids.iter().filter(|id| looks(**id) || !noises.is_empty()) {
            let Some(own) = self.stature(id) else {
                continue;
            };
            let ahead = self.ahead(id);
            let thinker = self.minds.all.get_mut(&id);
            let Some((def, senses)) = thinker.and_then(|thinker| thinker.senses.take()) else {
                continue;
            };
            let looks = looks(id);
            for tag in def.of.iter().filter(|_| looks && def.sight.is_some()) {
                if !tagged.contains_key(tag) {
                    tagged.insert(tag.clone(), self.those_with(tag));
                }
            }
            all.push(Sensing {
                id,
                own,
                ahead,
                looks,
                def,
                senses,
                news: Vec::new(),
            });
        }
        let outside = self.outside();
        self.pool.change(&mut all, 4, |one| {
            one.listen(outside, noises, now);
            if one.looks {
                one.look(
                    outside,
                    &tagged,
                    (now, LOOK_EVERY as f32 * STEP as f32, most),
                );
            }
        });
        for one in all {
            self.tell_news(one.id, one.own, &one.senses, &one.news, scripts);
            if let Some(thinker) = self.minds.all.get_mut(&one.id) {
                thinker.senses = Some((one.def, one.senses));
            }
        }
    }

    fn those_with(&self, tag: &str) -> Around<Seen> {
        let mut out = Around::default();
        for entity in self.entities.tagged(tag) {
            if let Some(there) = self.stature(entity) {
                let new = Seen {
                    entity,
                    at: there.middle,
                    up: there.up * HEAD,
                };
                out.put(there.middle, new);
            }
        }
        out
    }

    /// Puts what the senses found out where minds and scripts find it.
    fn tell_news(
        &mut self,
        id: EntityId,
        own: Stature,
        senses: &Senses,
        news: &[News],
        scripts: &mut ScriptRuntime,
    ) {
        let before = match self.property(id, TARGET) {
            Some(ScriptValue::Entity(before)) => Some(before),
            _ => None,
        };
        let target = senses.target(own.middle, before);
        let known = target.and_then(|target| senses.of(target)).copied();
        self.know(id, TARGET, target.map(ScriptValue::Entity));
        // It stays, to have a look there.
        if let Some(known) = known {
            let feet = target.filter(|_| known.seen).and_then(|t| self.stature(t));
            let at = feet.map_or(known.at, |there| there.feet);
            self.know(id, TARGET_AT, Some(ScriptValue::Vec3(at.to_array())));
        }
        let seen = known.is_some_and(|known| known.seen);
        self.know(id, TARGET_SEEN, seen.then_some(ScriptValue::Bool(true)));
        for one in news {
            let (name, data) = match *one {
                News::Sees(other) => ("sees", ScriptValue::Entity(other)),
                News::Lost(other) => ("loses", ScriptValue::Entity(other)),
                News::Forgets(other) => ("forgets", ScriptValue::Entity(other)),
                News::Hears { by, at } => {
                    let at = ScriptValue::Vec3(at.to_array());
                    self.know(id, HEARD_AT, Some(at.clone()));
                    let mut data = BTreeMap::from([("at".to_owned(), at)]);
                    if let Some(by) = by {
                        data.insert("by".to_owned(), ScriptValue::Entity(by));
                    }
                    ("hears", ScriptValue::Map(data))
                }
            };
            if scripts.has_hook(id, "on_event") {
                let event = Event {
                    name: name.to_owned(),
                    data: Some(data),
                    sender: None,
                    everywhere: false,
                };
                scripts.send_event(Some(id), event);
            }
        }
    }

    fn think(&mut self, id: EntityId, scripts: &mut ScriptRuntime) {
        // Scripts say in `start` what it is like.
        if scripts.is_waiting(id) {
            return;
        }
        let helpless = self.is_limp(id) || self.sequences.is_led(id);
        let Some(thinker) = self.minds.all.get_mut(&id) else {
            return;
        };
        let next = thinker.next.take();
        let Some(mut mind) = thinker.mind.take() else {
            if let Some(Some(asset)) = next {
                if self.minds.begun < MOST_BEGIN {
                    self.minds.begun += 1;
                    self.give_mind(id, asset);
                } else {
                    thinker.next = Some(Some(asset));
                }
            }
            return;
        };
        let rested = std::mem::replace(&mut thinker.rests, helpless || next.is_some());
        let mut body = Doer {
            world: self,
            scripts,
            id,
        };
        if helpless || next.is_some() {
            if !rested {
                mind.stop(&mut body);
                body.end_served();
            }
        } else {
            mind.step(STEP as f32, &mut body);
        }
        // A task may have done away with it.
        let Some(thinker) = self.minds.all.get_mut(&id) else {
            return;
        };
        match next {
            None => thinker.mind = Some(mind),
            Some(None) => thinker.asset = None,
            Some(Some(asset)) => self.give_mind(id, asset),
        }
    }

    fn give_mind(&mut self, id: EntityId, asset: String) {
        // The level was checked, and so were scripts that name another.
        let Some(plan) = self.level.minds.get(&asset).cloned() else {
            return;
        };
        let seed = self.minds.seed ^ id.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        if let Some(thinker) = self.minds.all.get_mut(&id) {
            thinker.mind = Some(Mind::new(plan, seed));
            thinker.asset = Some(asset);
            thinker.rests = false;
        }
    }

    /// Logs what is wrong with a mind, once.
    fn mind_errs(&mut self, id: EntityId, problem: &str) {
        let Some(thinker) = self.minds.all.get_mut(&id) else {
            return;
        };
        if thinker.said.len() < MOST_SAID && thinker.said.insert(problem.to_owned()) {
            let name = self.name(id).unwrap_or_default();
            self.log(LogLevel::Error, &format!("mind of `{name}`: {problem}"));
        }
    }

    /// Places to walk to within `most` metres of a point.
    fn places(&mut self, id: EntityId, around: Vec3, most: f32, count: usize) -> Vec<Spot> {
        let walker = |parts: &Components| parts.walker.as_ref()?.size.clone();
        let size = (self.entities.get(id)).and_then(|entity| walker(&entity.components));
        let mut rng = self.minds.rng.clone();
        let places = self.places_around(around, most, count, &mut rng, size.as_deref());
        self.minds.rng = rng;
        let spots = places.into_iter().map(|at| Spot { at, way: None });
        spots.collect()
    }

    /// Where others with the same mind are, and where they go, near a place.
    fn taken(&mut self, id: EntityId, middle: Vec3, reach: f32) -> Vec<Vec3> {
        let Some(asset) = self.minds.all.get(&id).and_then(|own| own.asset.clone()) else {
            return Vec::new();
        };
        if !self.minds.taken.contains_key(&asset) {
            let mut taken = Taken::default();
            for (&other, one) in &self.minds.all {
                if one.asset.as_ref() != Some(&asset) {
                    continue;
                }
                if let Some(there) = self.stature(other) {
                    taken.put(there.feet, (other, false));
                }
                if let Some(to) = self.heads_for(other) {
                    taken.put(to, (other, true));
                }
            }
            self.minds.taken.insert(asset.clone(), taken);
        }
        let near = self.minds.taken[&asset].near(middle, reach, |what| *what);
        let others = near.into_iter().filter(|(_, (other, _))| *other != id);
        // Some may have changed their minds since.
        let others = others.filter(|(at, (other, goes))| {
            !goes || self.heads_for(*other).is_some_and(|to| to == *at)
        });
        others.map(|(at, _)| at).collect()
    }

    /// The place that somebody walks to, unless that is an entity.
    fn heads_for(&self, id: EntityId) -> Option<Vec3> {
        match self.walk.goal(id)?.to {
            GoalTo::Target(WalkTarget::Point(to)) => Some(to),
            _ => None,
        }
    }
}

/// What a mind works with, for one step.
struct Doer<'a> {
    world: &'a mut World,
    scripts: &'a mut ScriptRuntime,
    id: EntityId,
}

impl Doer<'_> {
    fn thinker(&mut self) -> Option<&mut Thinker> {
        self.world.minds.all.get_mut(&self.id)
    }

    fn value(&self, key: &str) -> Option<Value> {
        let value = value_of(&self.world.property(self.id, key)?);
        match value {
            Value::Entity(id) if self.world.entities.get(id).is_none() => None,
            value => Some(value),
        }
    }

    /// Where something is that stands under a name.
    fn place(&self, key: &str) -> Option<Vec3> {
        match self.value(key)? {
            Value::Point(at) => Some(at),
            Value::Entity(id) => self.world.stature(id).map(|there| there.feet),
            _ => None,
        }
    }

    fn goal(&self, goal: &Goal) -> Option<WalkTarget> {
        match goal {
            Goal::Point(at) => Some(WalkTarget::Point(*at)),
            Goal::Key(key) => match self.value(key)? {
                Value::Point(at) => Some(WalkTarget::Point(at)),
                Value::Entity(id) => Some(WalkTarget::Entity(id)),
                _ => None,
            },
        }
    }

    fn goal_at(&self, goal: &Goal) -> Option<Vec3> {
        match self.goal(goal)? {
            WalkTarget::Point(at) => Some(at),
            WalkTarget::Entity(id) => self.world.stature(id).map(|there| there.feet),
        }
    }

    /// Whether somebody at a point, as tall as this one, and what is under a name see each other.
    fn in_sight(&self, own: Stature, feet: Vec3, key: &str) -> bool {
        let things = self.world.own_things(self.id);
        let eyes = own.eyes() - own.feet + feet;
        match self.value(key) {
            Some(Value::Entity(other)) => {
                let world = &*self.world;
                let there = world.stature(other);
                there.is_some_and(|there| {
                    let middle = own.middle - own.feet + feet;
                    // Towards the other one, as a ray that begins inside of them ends there.
                    [eyes, middle]
                        .into_iter()
                        .any(|point| world.clear(point, there.eyes(), &things, Some(other)))
                })
            }
            // Something that lies on the ground there.
            Some(Value::Point(at)) => {
                let at = at + Vec3::Y * 0.1;
                self.world.clear(eyes, at, &things, None)
            }
            _ => false,
        }
    }

    fn reaches(&mut self, key: &str) -> bool {
        let now = self.world.minds.now;
        let known = self.thinker().and_then(|own| own.ways.get(key).copied());
        if let Some((_, there)) = known.filter(|(when, _)| now - when < WAY_AGAIN) {
            return there;
        }
        let from = self.world.stature(self.id).map(|own| own.feet);
        let ways = from.zip(self.place(key));
        let there = ways.is_some_and(|(from, to)| {
            let way = self.world.path(from, to, None);
            way.is_ok_and(|way| way.complete)
        });
        if let Some(own) = self.thinker() {
            own.ways.insert(key.to_owned(), (now, there));
        }
        there
    }

    fn complain(&mut self, problem: &str) -> Status {
        self.world.mind_errs(self.id, problem);
        Status::Over(false)
    }

    fn busy(&mut self, node: usize, with: Busy) -> Status {
        if let Some(own) = self.thinker() {
            own.busy.insert(node, with);
        }
        Status::Running
    }

    fn over(&mut self, node: usize, good: bool) -> Status {
        if let Some(own) = self.thinker() {
            own.busy.remove(&node);
        }
        Status::Over(good)
    }

    fn walk(&mut self, node: usize, to: WalkTarget, near: f32, speed: Option<f32>) -> Status {
        let options = WalkOptions {
            speed,
            arrive: (near > 0.0).then_some(near),
            size: None,
        };
        let before = self.world.heads_for(self.id);
        match self.world.walk_to(self.id, to, options) {
            Ok(true) => {
                if let WalkTarget::Point(to) = to
                    && before != Some(to)
                {
                    let minds = &mut self.world.minds;
                    let asset = minds.all.get(&self.id).and_then(|own| own.asset.as_ref());
                    if let Some(taken) = asset.and_then(|asset| minds.taken.get_mut(asset)) {
                        taken.put(to, (self.id, true));
                    }
                }
                self.busy(node, Busy::Walks)
            }
            Ok(false) => self.complain(
                "cannot walk; it needs `walker` and a collider, and the level `navigation`",
            ),
            Err(error) => self.complain(&error),
        }
    }

    /// Goes to a place that is further away from something. Fails if there is none.
    fn flee(&mut self, node: usize, from: Vec3, away: f32, speed: Option<f32>) -> Status {
        let Some(own) = self.world.stature(self.id) else {
            return Status::Over(false);
        };
        let now = own.feet.distance(from);
        if now >= away {
            return self.over(node, true);
        }
        let most = FLIGHT.min(away);
        let spots = SpotsDef {
            within: [0.0, most],
            away_from: Some(TARGET.into()),
            ..SpotsDef::default()
        };
        let count = FLIGHT_TRIES as usize;
        let places = self.world.places(self.id, own.feet, most, count);
        // Not past the one that it flees from.
        let open = places.into_iter().filter(|spot| {
            let way = spot.at - own.feet;
            let part = (from - own.feet).dot(way) / way.dot(way).max(1e-6);
            (own.feet + way * part.clamp(0.0, 1.0)).distance(from) > now.min(1.5) * 0.7
        });
        let best = best_spot(&spots, own.feet, open, &[], |_| Some(from), |_, _| true);
        match best.filter(|best| best.distance(from) > now + 0.5) {
            Some(best) => self.walk(node, WalkTarget::Point(best), 0.0, speed),
            None => {
                self.stop_walking();
                self.over(node, false)
            }
        }
    }

    fn stop_walking(&mut self) {
        if let Err(error) = NavHost::stop_walking(self.world, self.id) {
            self.world.mind_errs(self.id, &error);
        }
    }

    fn go(&mut self, node: usize, does: &Does) -> Status {
        let Does::Go {
            to,
            near,
            speed,
            away,
        } = does
        else {
            return Status::Over(false);
        };
        let Some(goal) = self.goal(to) else {
            self.stop_walking();
            return self.over(node, false);
        };
        let state = self.world.walking(self.id);
        if *away > 0.0 {
            let Some(from) = self.goal_at(to) else {
                return self.over(node, false);
            };
            let far = self
                .world
                .stature(self.id)
                .map(|own| own.feet.distance(from));
            if far.is_some_and(|far| far >= *away) {
                self.stop_walking();
                return self.over(node, true);
            }
            return match state {
                Walking::Planning | Walking::Walking | Walking::OnLink => Status::Running,
                _ => self.flee(node, from, *away, *speed),
            };
        }
        match state {
            Walking::Arrived => {
                self.stop_walking();
                self.over(node, true)
            }
            // Something else has stopped it.
            Walking::Unreachable | Walking::Idle => {
                self.stop_walking();
                self.over(node, false)
            }
            Walking::Planning | Walking::Walking | Walking::OnLink => {
                // The place under a name may be another one by now.
                match self.walk(node, goal, *near, *speed) {
                    Status::Running => Status::Running,
                    over => {
                        self.over(node, false);
                        over
                    }
                }
            }
        }
    }

    fn turn(&mut self, node: usize, to: &Goal, within: f32, speed: f32) -> Status {
        let own = self.world.entities.get(self.id).map(|own| own.world());
        let Some((own, to)) = own.zip(self.goal_at(to)) else {
            return self.over(node, false);
        };
        let way = to - own.translation;
        if way.x.hypot(way.z) < 1e-3 {
            return self.over(node, true);
        }
        let most = (speed * STEP as f32).to_radians();
        let (rotation, left) = turned_to(own.rotation, way, most);
        let turned = Transform::new(own.translation, rotation, own.scale);
        if let Err(error) = self.world.set_transform(self.id, turned) {
            return self.complain(&error);
        }
        match left <= within.to_radians() {
            true => self.over(node, true),
            false => self.busy(node, Busy::Turns),
        }
    }

    fn play(&mut self, node: usize, clip: &str, blend: f32) -> Status {
        let everyone = !self.world.is_local(self.id);
        let request = AnimationRequest {
            clip: Some(clip.to_owned()),
            looping: false,
            speed: 1.0,
            blend,
            everyone,
        };
        let length = self.world.clip_length(self.id, clip);
        match length.and_then(|length| {
            self.world.play_animation(self.id, request)?;
            Ok(length)
        }) {
            Ok(length) => {
                let until = self.world.minds.now + length;
                self.busy(node, Busy::Plays(until))
            }
            Err(error) => self.complain(&error),
        }
    }

    fn task(&mut self, node: usize, task: &str, with: Option<&Value>) -> Status {
        let with = with.map(script_value);
        let begun = (self.scripts).begin_task(self.world, self.id, task, with.as_ref());
        match begun {
            Some(TaskState::Over(good)) => Status::Over(good),
            Some(TaskState::Running(task)) => self.busy(node, Busy::Task(task)),
            None => self.no_task(task),
        }
    }

    fn no_task(&mut self, task: &str) -> Status {
        match self.scripts.is_running(self.id) {
            true => self.complain(&format!("its script has no function `{task}`")),
            false => self.complain(&format!("no script runs that could have `{task}`")),
        }
    }

    fn find(&mut self, key: &str, spots: &SpotsDef) -> Status {
        let Some(own) = self.world.stature(self.id) else {
            return Status::Over(false);
        };
        let middle = match &spots.around {
            None => Some(own.feet),
            Some(goal) => self.goal_at(goal),
        };
        let Some(middle) = middle else {
            return Status::Over(false);
        };
        // More where many are too near.
        let [least, most] = spots.within;
        let share = 1.0 - (least / most) * (least / most);
        let count = (spots.tries as f32 / share.max(0.25)).ceil() as usize;
        let places = self.world.places(self.id, middle, most, count);
        let taken = match spots.apart > 0.0 {
            true => self.world.taken(self.id, middle, most + spots.apart),
            false => Vec::new(),
        };
        let place = |key: &str| self.place(key);
        let sees = |at: Vec3, key: &str| self.in_sight(own, at, key);
        let best = best_spot(spots, middle, places, &taken, place, sees);
        self.remember(key, best.map(Value::Point));
        Status::Over(best.is_some())
    }

    fn tell(&mut self, event: &str, value: Option<&Value>, to: Option<&str>) -> Status {
        let to = match to.map(|key| self.value(key)) {
            None => self.id,
            Some(Some(Value::Entity(to))) => to,
            Some(_) => return Status::Over(false),
        };
        let event = Event {
            name: event.to_owned(),
            data: value.map(script_value),
            sender: Some(self.id),
            everywhere: false,
        };
        self.scripts.send_event(Some(to), event);
        Status::Over(true)
    }

    fn animate(&mut self, name: &str, value: Option<&Value>) -> Status {
        let value = match value {
            Some(Value::Bool(on)) => GraphValue::Switch(*on),
            Some(Value::Number(number)) => GraphValue::Number(*number),
            _ => GraphValue::Trigger,
        };
        let everyone = !self.world.is_local(self.id);
        let given = self.world.set_graph_value(self.id, name, value, everyone);
        self.done(given)
    }

    fn done(&mut self, result: Result<(), String>) -> Status {
        match result {
            Ok(()) => Status::Over(true),
            Err(error) => self.complain(&error),
        }
    }

    /// Stops the tasks that go on beside others.
    fn end_served(&mut self) {
        let served = self.thinker().map(|own| std::mem::take(&mut own.served));
        for task in served.into_iter().flat_map(BTreeMap::into_values) {
            self.scripts.end_task(self.id, task);
        }
    }
}

impl Body for Doer<'_> {
    fn revision(&self) -> u64 {
        let own = self.world.minds.all.get(&self.id);
        own.map_or(0, |own| own.revision)
    }

    fn measure(&mut self, of: &Measure) -> Option<Value> {
        match of {
            Measure::Key(key) => self.value(key),
            Measure::Distance(key) => {
                let own = self.world.stature(self.id)?;
                let far = self.place(key)?.distance(own.feet);
                Some(Value::Number(f64::from(far)))
            }
            Measure::Sees(key) => {
                let own = self.world.stature(self.id)?;
                let sees = match self.value(key)? {
                    Value::Entity(other) => {
                        let things = self.world.own_things(self.id);
                        self.world.sees(own.eyes(), &things, other)
                    }
                    _ => self.in_sight(own, own.feet, key),
                };
                Some(Value::Bool(sees))
            }
            Measure::Reaches(key) => {
                self.value(key)?;
                Some(Value::Bool(self.reaches(key)))
            }
            Measure::Age(key) => {
                let now = self.world.minds.now;
                let there = self.value(key).is_some();
                let own = self.thinker()?;
                let since = own.changed.get(key).copied();
                let since = since.or(there.then_some(own.since))?;
                Some(Value::Number(now - since))
            }
        }
    }

    fn remember(&mut self, key: &str, value: Option<Value>) {
        let value = value.as_ref().map(script_value);
        if self.world.property(self.id, key) != value {
            // The entity is there, so that cannot fail.
            let _ = self.world.set_property(self.id, key, value);
        }
    }

    fn begin(&mut self, node: usize, does: &Does) -> Status {
        match does {
            Does::Go {
                to,
                near,
                speed,
                away,
            } => {
                let Some(goal) = self.goal(to) else {
                    return Status::Over(false);
                };
                match self.goal_at(to).filter(|_| *away > 0.0) {
                    Some(from) => self.flee(node, from, *away, *speed),
                    None => self.walk(node, goal, *near, *speed),
                }
            }
            Does::Face { to, within, speed } => self.turn(node, to, *within, *speed),
            Does::Animate { name, value } => self.animate(name, value.as_ref()),
            Does::Play { clip, blend } => self.play(node, clip, *blend),
            Does::Sound { sound } => {
                let request = SoundRequest {
                    sound: sound.clone(),
                    at: None,
                    on: Some(self.id),
                    volume: 1.0,
                    pitch: 1.0,
                    looping: false,
                    start: 0.0,
                    params: Vec::new(),
                    states: Vec::new(),
                    seed: self.world.minds.rng.next_u64(),
                    everyone: !self.world.is_local(self.id),
                };
                let played = self.world.play_sound(request);
                self.done(played.map(|_| ()))
            }
            Does::Tell { event, value, to } => self.tell(event, value.as_ref(), to.as_deref()),
            Does::Task { task, with } => self.task(node, task, with.as_ref()),
            Does::Find { key, spots } => self.find(key, spots),
            // The rest goes through others, or is the business of the mind.
            _ => Status::Over(true),
        }
    }

    fn go_on(&mut self, node: usize, does: &Does) -> Status {
        let busy = self.thinker().and_then(|own| own.busy.get(&node).copied());
        match (busy, does) {
            (Some(Busy::Walks), _) => self.go(node, does),
            (Some(Busy::Turns), Does::Face { to, within, speed }) => {
                self.turn(node, to, *within, *speed)
            }
            (Some(Busy::Plays(until)), _) => match self.world.minds.now >= until - 1e-6 {
                true => self.over(node, true),
                false => Status::Running,
            },
            (Some(Busy::Task(task)), _) => match self.scripts.task_state(task) {
                TaskState::Running(_) => Status::Running,
                TaskState::Over(good) => self.over(node, good),
            },
            _ => Status::Over(false),
        }
    }

    fn stop(&mut self, node: usize, does: &Does) {
        let busy = self.thinker().and_then(|own| own.busy.remove(&node));
        match busy {
            Some(Busy::Walks) => self.stop_walking(),
            Some(Busy::Task(task)) => self.scripts.end_task(self.id, task),
            Some(Busy::Plays(_)) => {
                let Does::Play { clip, blend } = does else {
                    return;
                };
                let animation = self.world.animations.get(&self.id);
                let plays =
                    animation.is_some_and(|now| now.has_graph() && now.clip() == Some(clip));
                if plays {
                    let request = AnimationRequest {
                        clip: None,
                        looping: false,
                        speed: 1.0,
                        blend: *blend,
                        everyone: !self.world.is_local(self.id),
                    };
                    let back = self.world.play_animation(self.id, request);
                    self.done(back);
                }
            }
            Some(Busy::Turns) | None => {}
        }
    }

    fn serve(&mut self, task: &str) {
        let before = self.thinker().and_then(|own| own.served.remove(task));
        if let Some(before) = before
            && let TaskState::Running(id) = self.scripts.task_state(before)
        {
            // Not again before it is over.
            if let Some(own) = self.thinker() {
                own.served.insert(task.to_owned(), id);
            }
            return;
        }
        match self.scripts.begin_task(self.world, self.id, task, None) {
            Some(TaskState::Running(id)) => {
                if let Some(own) = self.thinker() {
                    own.served.insert(task.to_owned(), id);
                }
            }
            Some(TaskState::Over(_)) => {}
            None => {
                self.no_task(task);
            }
        }
    }
}

impl MindHost for World {
    fn make_noise(&mut self, at: Vec3, loud: f32, by: Option<EntityId>) -> Result<(), String> {
        if !self.minds.all.is_empty() {
            self.minds.noises.push(Noise { at, loud, by });
        }
        Ok(())
    }

    fn notice(&mut self, entity: EntityId, other: EntityId) -> Result<(), String> {
        self.known(entity)?;
        let now = self.minds.now;
        let there = self.stature(other);
        let there = there.ok_or_else(|| self.missing(other))?;
        if let Some((_, senses)) = self
            .minds
            .all
            .get_mut(&entity)
            .and_then(|thinker| thinker.senses.as_mut())
        {
            senses.feel(other, there.middle, now);
        }
        Ok(())
    }

    fn sensed(&self, entity: EntityId) -> Vec<Sensed> {
        let thinker = self.minds.all.get(&entity);
        let Some((_, senses)) = thinker.and_then(|thinker| thinker.senses.as_ref()) else {
            return Vec::new();
        };
        let known = senses.known().map(|(entity, known)| Sensed {
            entity,
            seen: known.seen,
            at: known.at,
            ago: (self.minds.now - known.when) as f32,
        });
        let mut all: Vec<Sensed> = known.collect();
        all.sort_by(|a, b| b.seen.cmp(&a.seen).then(a.ago.total_cmp(&b.ago)));
        all
    }

    fn use_mind(&mut self, entity: EntityId, mind: Option<&str>) -> Result<(), String> {
        self.known(entity)?;
        if let Some(mind) = mind.filter(|mind| !self.level.minds.contains_key(*mind)) {
            return Err(format!("the level has no mind `{mind}`"));
        }
        let thinker = match mind {
            Some(_) => Some(self.minds.all.entry(entity).or_default()),
            None => self.minds.all.get_mut(&entity),
        };
        if let Some(thinker) = thinker {
            thinker.next = Some(mind.map(str::to_owned));
        }
        Ok(())
    }

    fn doing(&self, entity: EntityId) -> Vec<String> {
        let thinker = self.minds.all.get(&entity);
        let mind = thinker.and_then(|thinker| thinker.mind.as_ref());
        mind.map_or_else(Vec::new, Mind::doing)
    }
}
