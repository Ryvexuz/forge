//! Cutscenes: entities that let others play roles for some time.
//!
//! One goes by the steps of the game. Before physics it puts everybody where the next moment has
//! them, so that others can stand on what it moves and are pushed by it. The computers of players
//! hear from the server which one plays since when, and work out the same by themselves. So what
//! it moves goes as smoothly there, and only what it makes, fastens and tells scripts is up to the
//! server.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use animation_core::clip::SampledClip;
use foundation::hash::Fnv1a64Hasher;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::space::{place, unplace};
use game_script::{
    EntityId, Event, GameHost as _, GraphValue, NavHost as _, ScriptRuntime, ScriptValue,
    SequenceHost, SequenceNow, SequenceRequest, SoundRequest,
};
use live_link::level_document::{self, Body};
use sequence::{Ends, Happening, PartNow, Playhead, Sequence, SoundDef};

use super::carry::pace;
use super::entities::{Entity, Tie};
use super::look::SceneLook;
use super::models::{Animation, Rig, ToldClip};
use super::net::state::Step;
use super::state::{STEP, World};
use super::stream::start_scripts;

/// Events that scripts hear of with other names than the marks of a file.
const END: &str = "sequence_end";
/// Names of values that scripts read begin with this.
const PROPERTY: &str = "property.";
/// Seconds in which sounds fade when a cutscene is ended before its time.
const HUSH: f32 = 0.2;
/// Seconds by which a computer may be off before it jumps to where the server is.
const OFF: f64 = 0.1;

/// All cutscenes of a world.
#[derive(Debug, Default)]
pub(super) struct Sequences {
    playing: BTreeMap<EntityId, Play>,
    /// Entities that go where a cutscene says. They have no strength of their own.
    led: BTreeSet<EntityId>,
    /// Those of entities that are not here any more.
    lost: Vec<Play>,
    /// What scripts are still to hear.
    news: Vec<(EntityId, Event)>,
    /// What cutscenes made and do not need any more.
    leftover: Vec<EntityId>,
    /// What this computer led and the server places again.
    freed: BTreeSet<EntityId>,
    /// For how many steps a figure that is led has been in the ground.
    sunk: BTreeMap<EntityId, u32>,
    /// Counts those that began, because the picture is from the last one.
    began: u64,
}

/// Steps that somebody is in the ground before that is worth a word. On stairs one is for a moment.
const SUNK_STEPS: u32 = 30;

/// One that plays, or that left everything as it was at its end.
#[derive(Clone, Debug)]
struct Play {
    /// The asset.
    name: String,
    sequence: Arc<Sequence>,
    head: Playhead,
    /// The time after the step before. The same as now after a jump.
    before: f64,
    roles: BTreeMap<String, EntityId>,
    /// Roles that it brought itself.
    made: BTreeSet<EntityId>,
    /// Whether it has done anything yet.
    begun: bool,
    /// It was put to another time, so there is no way there.
    jumps: bool,
    /// What is heard at its time has to begin in the middle, as soon as it goes on.
    misses: bool,
    /// It is at its end and only says how things are.
    over: bool,
    /// Its place in the order in which they began.
    number: u64,
    /// Where it is, if it moves the entity that it belongs to.
    fixed: Option<Transform>,
    /// By entity: where it was before, and what it moves along with then.
    places: BTreeMap<EntityId, (Transform, Option<Tie>)>,
    /// Values as they were before, by entity and name. `None` had no value of its own.
    values: BTreeMap<(EntityId, String), Option<Vec<f32>>>,
    /// Where entities were next to this one when it began to lead them: what has no keys stays.
    rests: BTreeMap<EntityId, Rest>,
    /// Clips for the figures of roles, or `None` for one that cannot play.
    clips: BTreeMap<ClipKey, Option<Arc<SampledClip>>>,
    /// Sounds that end before their time, by when. The others are there until then for a skip.
    sounds: Vec<(u64, f64, f32)>,
    /// How fast they are heard. 0 while it stands still.
    pace: f64,
    /// How fast it leads entities, for when it lets them go.
    paces: BTreeMap<EntityId, Vec3>,
    /// When it was where, for other players.
    since: (Step, f64),
}

/// The figure, the file and the name of a clip.
type ClipKey = (EntityId, Option<String>, String);

/// Where a role is without keys.
#[derive(Clone, Copy, Debug)]
pub struct Rest {
    position: Vec3,
    /// Degrees.
    turn: [f32; 3],
    size: Vec3,
}

/// What another computer has to know of a cutscene, and a saved game.
#[derive(Clone, Debug, PartialEq)]
pub struct Told {
    pub sequence: String,
    /// The step at which it was at `time`.
    pub step: Step,
    pub time: f64,
    pub speed: f64,
    pub over: bool,
    pub roles: BTreeMap<String, EntityId>,
}

/// How a saved game has the cutscene of an entity.
#[derive(Clone, Debug, PartialEq)]
pub enum KeptSequence {
    /// The level begins one, but it is over.
    Ended,
    Playing(Box<KeptPlay>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeptPlay {
    pub sequence: String,
    pub time: f64,
    pub speed: f64,
    pub over: bool,
    pub roles: BTreeMap<String, EntityId>,
    /// Those that it brought itself.
    pub made: BTreeSet<EntityId>,
    /// Where they were before, and what they moved along with.
    pub places: BTreeMap<EntityId, (Transform, Option<Tie>)>,
    /// What properties were before, by entity and name.
    pub values: BTreeMap<(EntityId, String), Option<Vec<f32>>>,
}

/// How a cutscene covers the picture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cover {
    /// A colour over the picture, and how much of it.
    pub fade: ([f32; 3], f32),
    /// How much of the height the black bars above and below take together.
    pub bars: f32,
    /// Who says what.
    pub lines: Vec<(Option<String>, String)>,
}

/// Whose camera a cutscene shows: an entity, or `None` for that of the game.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SceneView {
    pub camera: Option<EntityId>,
    /// The one before, and how much of the way from there is gone.
    pub from: Option<(Option<EntityId>, f32)>,
}

impl Rest {
    pub fn new(at: Transform) -> Self {
        Self {
            position: at.translation,
            turn: degrees(at.rotation),
            size: at.scale,
        }
    }
}

/// Of the two ways to say a turn in degrees around x, y and z, the one that leans less. Somebody
/// upright only turns around y then, whichever way they face.
pub fn degrees(turn: Quat) -> [f32; 3] {
    let (x, y, z) = turn.to_euler_xyz();
    let one = [x, y, z].map(f32::to_degrees);
    let half = |angle: f32| angle - 180.0_f32.copysign(angle);
    let other = [half(one[0]), 180.0 - one[1], half(one[2])];
    let leans = |angles: &[f32; 3]| angles[0].abs() + angles[2].abs();
    if leans(&other) + 1e-3 < leans(&one) {
        other
    } else {
        one
    }
}

/// Where a role is, next to what its place is given by.
pub fn next_to(part: &PartNow<'_>, rest: &Rest) -> Transform {
    let pick = |now: [Option<f32>; 3], rest: [f32; 3]| {
        std::array::from_fn::<_, 3, _>(|axis| now[axis].unwrap_or(rest[axis]))
    };
    let [x, y, z] = pick(part.turn, rest.turn).map(f32::to_radians);
    Transform::new(
        Vec3::from_array(pick(part.position, rest.position.to_array())),
        Quat::from_euler_xyz(x, y, z).normalize(),
        Vec3::from_array(pick(part.size, rest.size.to_array())),
    )
}

/// Whether a cutscene says where a role is.
pub fn has_place(part: &PartNow<'_>) -> bool {
    let axes = [part.position, part.turn, part.size];
    part.held.is_some() || axes.into_iter().flatten().any(|axis| axis.is_some())
}

impl Play {
    fn new(
        name: &str,
        sequence: Arc<Sequence>,
        from: f64,
        speed: f64,
        roles: BTreeMap<String, EntityId>,
        number: u64,
    ) -> Self {
        let from = from.clamp(0.0, sequence.length());
        Self {
            name: name.to_owned(),
            sequence,
            head: Playhead::new(from, speed),
            before: from,
            roles,
            made: BTreeSet::new(),
            begun: false,
            jumps: true,
            misses: true,
            over: false,
            number,
            fixed: None,
            places: BTreeMap::new(),
            values: BTreeMap::new(),
            rests: BTreeMap::new(),
            clips: BTreeMap::new(),
            sounds: Vec::new(),
            pace: 0.0,
            paces: BTreeMap::new(),
            since: (0, from),
        }
    }

    fn role(&self, name: &str) -> Option<EntityId> {
        self.roles.get(name).copied()
    }

    /// The time in a picture that is this part of the way to the last step.
    fn time(&self, part: f32) -> f64 {
        self.before + (self.head.time - self.before) * f64::from(part)
    }

    /// The roles that somebody plays.
    fn cast(&self) -> Vec<(String, EntityId)> {
        let roles = self.roles.iter();
        roles.map(|(role, id)| (role.clone(), *id)).collect()
    }
}

impl Sequences {
    pub fn is_led(&self, id: EntityId) -> bool {
        self.led.contains(&id)
    }

    /// Cutscenes that go on, the last one first.
    fn running(&self) -> Vec<&Play> {
        let mut all: Vec<&Play> = (self.playing.values())
            .filter(|play| play.begun && !play.over)
            .collect();
        all.sort_by_key(|play| std::cmp::Reverse(play.number));
        all
    }

    /// Whose camera the picture is from, if a cutscene says so.
    pub fn view(&self, part: f32) -> Option<SceneView> {
        self.running().into_iter().find_map(|play| {
            let view = play.sequence.view(play.time(part))?;
            let camera = |role: Option<&str>| role.and_then(|role| play.role(role));
            Some(SceneView {
                camera: camera(view.camera),
                from: view.from.map(|(role, share)| (camera(role), share)),
            })
        })
    }

    /// What is over the picture. `None` if no cutscene plays.
    pub fn cover(&self, part: f32) -> Option<Cover> {
        let running = self.running();
        if running.is_empty() {
            return None;
        }
        let mut cover = Cover::default();
        for play in running {
            let time = play.time(part);
            let (share, color) = play.sequence.fade(time);
            if share > cover.fade.1 {
                cover.fade = (color, share);
            }
            cover.bars = cover.bars.max(play.sequence.bars(time));
            let lines = play.sequence.lines(time).into_iter();
            cover
                .lines
                .extend(lines.map(|line| (line.who.clone(), line.text.clone())));
        }
        Some(cover)
    }

    /// Entities that everybody has to know of, because a cutscene shows them.
    pub fn shown(&self) -> impl Iterator<Item = EntityId> {
        let all = self.playing.iter();
        let shows = all.filter(|(_, play)| !play.over && play.sequence.shows());
        shows.flat_map(|(id, play)| std::iter::once(*id).chain(play.roles.values().copied()))
    }

    /// What the server places again from now on.
    pub fn take_freed(&mut self) -> BTreeSet<EntityId> {
        std::mem::take(&mut self.freed)
    }

    /// What other computers have to know of the cutscene of an entity.
    pub fn told(&self, id: EntityId) -> Option<Told> {
        let play = self.playing.get(&id)?;
        Some(Told {
            sequence: play.name.clone(),
            step: play.since.0,
            time: play.since.1,
            speed: play.head.speed,
            over: play.over,
            roles: play.roles.clone(),
        })
    }

    /// What a saved game keeps of the cutscene of an entity. `starts` says that the level begins it.
    pub fn kept(&self, id: EntityId, starts: bool) -> Option<KeptSequence> {
        let Some(play) = self.playing.get(&id) else {
            return starts.then_some(KeptSequence::Ended);
        };
        Some(KeptSequence::Playing(Box::new(KeptPlay {
            sequence: play.name.clone(),
            time: play.head.time,
            speed: play.head.speed,
            over: play.over,
            roles: play.roles.clone(),
            made: play.made.clone(),
            places: play.places.clone(),
            // Nothing else that changed is in a saved game.
            values: (play.values.iter())
                .filter(|((_, name), _)| name.starts_with(PROPERTY))
                .map(|(what, value)| (what.clone(), value.clone()))
                .collect(),
        })))
    }

    pub fn hash(&self, hash: &mut Fnv1a64Hasher) {
        for (id, play) in &self.playing {
            hash.update(&id.to_le_bytes());
            hash.update(&play.head.time.to_bits().to_le_bytes());
        }
    }

    pub fn take_news(&mut self) -> Vec<(EntityId, Event)> {
        std::mem::take(&mut self.news)
    }

    /// The entity is not here any more.
    pub fn entity_gone(&mut self, id: EntityId) {
        self.led.remove(&id);
        if let Some(play) = self.playing.remove(&id) {
            self.lost.push(play);
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

impl World {
    /// Where the camera is after the last step, for what has to be loaded.
    pub(super) fn eye(&self) -> Option<Transform> {
        let scene = self.sequences.view(1.0).and_then(|view| view.camera);
        let scene = scene.and_then(|id| self.entities.get(id));
        let camera = scene.or_else(|| Some(self.entities.camera()?.1));
        camera.map(Entity::world)
    }

    /// Begins the cutscene of an entity that is new, if it has one that begins by itself.
    pub(super) fn sequence_at_start(
        &mut self,
        id: EntityId,
        parts: &level_document::Sequence,
    ) -> Result<(), String> {
        let here = self.party.side.server || self.is_local(id);
        if !parts.start || !here {
            return Ok(());
        }
        let request = SequenceRequest::default();
        self.begin_sequence(id, parts, request)
    }

    fn begin_sequence(
        &mut self,
        id: EntityId,
        parts: &level_document::Sequence,
        request: SequenceRequest,
    ) -> Result<(), String> {
        let name = request.sequence.as_ref().unwrap_or(&parts.asset);
        let sequence = self.level.sequences.get(name).cloned();
        let sequence = sequence.ok_or_else(|| format!("the level has no sequence `{name}`"))?;
        let mut roles = parts.roles.clone();
        if *name != parts.asset {
            // The level gave these roles of another one.
            roles.retain(|role, _| sequence.roles().contains(role));
        }
        for role in request.roles.keys() {
            if !sequence.roles().contains(role) {
                let known: Vec<_> = (sequence.roles().iter())
                    .map(|r| format!("`{r}`"))
                    .collect();
                return Err(format!(
                    "`{name}` has no role `{role}`, only {}",
                    known.join(", ")
                ));
            }
        }
        roles.extend(request.roles);
        let speed = request.speed.unwrap_or_else(|| parts.speed.into());
        self.end_sequence(id, false);
        self.sequences.began += 1;
        let number = self.sequences.began;
        let mut play = Play::new(name, sequence, request.from, speed, roles, number);
        play.since.0 = self.party.step;
        self.sequences.playing.insert(id, play);
        self.note(id);
        Ok(())
    }

    /// Lets all cutscenes go on by some seconds, before physics.
    pub(super) fn step_sequences(&mut self, scripts: &mut ScriptRuntime, seconds: f64) {
        profiler::zone!("cutscenes");
        for play in std::mem::take(&mut self.sequences.lost) {
            // Nobody is left to go on with it. What is over stays as it is.
            if !play.over {
                self.close(play, None);
            }
        }
        let ids: Vec<EntityId> = self.sequences.playing.keys().copied().collect();
        for id in ids {
            let Some(mut play) = self.sequences.playing.remove(&id) else {
                continue;
            };
            if play.over && play.begun {
                self.sequences.playing.insert(id, play);
                continue;
            }
            let seconds = if self.is_local(id) { STEP } else { seconds };
            if !play.begun {
                self.cast(id, &mut play, scripts);
                play.begun = true;
            }
            play.before = play.head.time;
            self.catch_up(&mut play);
            let (length, ends) = (play.sequence.length(), play.sequence.def().ends);
            let was_over = play.over;
            let (ways, over) = match was_over {
                // It is as somebody else left it.
                true => (Vec::new(), true),
                false => play.head.step(seconds, length, ends),
            };
            for &(from, to, first) in &ways {
                self.happen(id, &mut play, (from, to, first));
            }
            let jumps = std::mem::take(&mut play.jumps) || ways.len() > 1;
            if jumps {
                play.before = play.head.time;
            }
            self.show_moment(id, &mut play, jumps);
            self.hush(&mut play, false);
            let here = self.party.side.server || self.is_local(id);
            if over && !was_over && here && play.head.speed != 0.0 {
                self.finish(id, play, true);
            } else {
                self.sequences.playing.insert(id, play);
            }
        }
        for id in std::mem::take(&mut self.sequences.leftover) {
            scripts.destroy(id);
        }
    }

    /// Finds out who plays, and makes those that nobody does.
    fn cast(&mut self, id: EntityId, play: &mut Play, scripts: &mut ScriptRuntime) {
        let here = self.party.side.server || self.is_local(id);
        let everyone = !self.is_local(id);
        let sequence = play.sequence.clone();
        for role in sequence.roles() {
            if play.role(role).is_some() || !here {
                continue;
            }
            let Some(prefab) = sequence.spawns(role) else {
                continue;
            };
            let at = self.entities.get(id).map(Entity::world).unwrap_or_default();
            let rest = Rest::new(Transform::IDENTITY);
            let next = next_to(&sequence.part(role, play.head.time), &rest);
            match self.spawn(prefab, place(at, next), BTreeMap::new(), everyone) {
                Ok(spawned) => {
                    play.made.insert(spawned.root);
                    play.roles.insert(role.clone(), spawned.root);
                    let new = spawned.scripts.into_iter();
                    start_scripts(
                        scripts,
                        new.map(|(id, script)| (id, script, None)).collect(),
                    );
                    self.note(id);
                }
                Err(why) => self.complain(&format!("role `{role}` of `{}`: {why}", play.name)),
            }
        }
        // Whatever it moves cannot be what its own places are next to.
        let moved = play.roles.values();
        let moved = moved.flat_map(|role| self.entities.riders(*role));
        if moved.into_iter().any(|moved| moved == id) {
            play.fixed = self.entities.get(id).map(Entity::world);
        }
    }

    /// Sounds and marks on a way from one time to another.
    fn happen(&mut self, id: EntityId, play: &mut Play, (from, to, first): (f64, f64, bool)) {
        let sequence = play.sequence.clone();
        for (time, what) in sequence.between(from, to, first) {
            match what {
                Happening::Sound(sound) => self.sound(play, sound, time, 0.0),
                Happening::Mark(mark) => {
                    let to = mark.to.as_deref().and_then(|role| play.role(role));
                    self.mark(id, to, &mark.name);
                }
            }
        }
    }

    /// Lets a sound be heard that began at the time `began`, `gone` seconds ago.
    fn sound(&mut self, play: &mut Play, sound: &SoundDef, began: f64, gone: f64) {
        let on = sound.from.as_deref().and_then(|role| play.role(role));
        let on = on.filter(|on| self.exists(*on));
        if sound.from.is_some() && on.is_none() {
            return;
        }
        let name = sound.event.as_ref().unwrap_or(&sound.sound);
        let request = SoundRequest {
            sound: name.clone(),
            at: None,
            on,
            volume: sound.volume,
            // Faster is higher, as on a tape, so that words stay with the lips.
            pitch: play.head.speed as f32,
            looping: false,
            start: f64::from(sound.start) + gone,
            params: Vec::new(),
            states: Vec::new(),
            // After a pause it goes on with the same recording of those that chance picks from.
            seed: seed_of(play.number, name, began),
            // The others play this too.
            everyone: false,
        };
        match self.play_sound(request) {
            Ok(handle) => {
                let until = sound.length.map_or(f64::INFINITY, |l| began + f64::from(l));
                play.sounds.push((handle, until, sound.fade));
            }
            Err(why) => self.wrong_in(play, &why),
        }
    }

    /// After a jump, what was heard elsewhere ends, and what is heard here begins in the middle.
    /// The same goes for a pause. Sounds take on the speed of the cutscene.
    fn catch_up(&mut self, play: &mut Play) {
        if play.over {
            return;
        }
        // Nothing plays backwards.
        let pace = play.head.speed.max(0.0);
        let old = std::mem::replace(&mut play.pace, pace);
        if play.jumps || pace == 0.0 && old > 0.0 {
            self.hush(play, true);
            play.misses = true;
        }
        if pace == 0.0 {
            return;
        }
        if pace != old {
            for (handle, ..) in &play.sounds {
                self.sounds.pace(*handle, pace as f32);
            }
        }
        if !std::mem::take(&mut play.misses) {
            return;
        }
        let sequence = play.sequence.clone();
        let time = play.head.time;
        for now in sequence.under_way(time, play.head.fresh) {
            self.sound(play, now.sound, now.began, (time - now.began).max(0.0));
        }
    }

    /// Scripts hear of a mark.
    fn mark(&mut self, id: EntityId, to: Option<EntityId>, name: &str) {
        let event = Event {
            name: name.to_owned(),
            data: None,
            sender: Some(id),
            everywhere: true,
        };
        let to = to.filter(|to| *to != id);
        for hears in std::iter::once(id).chain(to) {
            self.sequences.news.push((hears, event.clone()));
        }
    }

    /// Ends the sounds whose time is over, or all.
    fn hush(&mut self, play: &mut Play, all: bool) {
        let now = play.head.time;
        let backwards = play.head.speed < 0.0;
        play.sounds.retain(|&(handle, until, fade)| {
            if all {
                self.stop_sound(handle, Some(HUSH));
            } else if now >= until || backwards && until.is_finite() {
                self.stop_sound(handle, Some(fade));
            } else {
                return true;
            }
            false
        });
    }

    /// Puts everything as the cutscene has it at its time.
    fn show_moment(&mut self, id: EntityId, play: &mut Play, jumps: bool) {
        let sequence = play.sequence.clone();
        let time = play.head.time;
        for (role, who) in play.cast() {
            if !self.exists(who) {
                continue;
            }
            let part = sequence.part(&role, time);
            let leaps = jumps || sequence.jumps(&role, play.before, time);
            if !play.over
                && let Err(why) = self.lead(id, play, who, &part, leaps)
            {
                self.wrong_in(play, &format!("role `{role}`: {why}"));
            }
            if !sequence.clips(&role).is_empty() {
                self.pose(play, (&role, who), &part, leaps);
            }
            for (name, value) in &part.values {
                if let Err(why) = self.give(play, who, name, value) {
                    self.wrong_in(play, &format!("role `{role}`: {why}"));
                }
            }
        }
    }

    /// Takes an entity to where the cutscene has it, or lets go of it.
    fn lead(
        &mut self,
        id: EntityId,
        play: &mut Play,
        who: EntityId,
        part: &PartNow<'_>,
        leaps: bool,
    ) -> Result<(), String> {
        let decides = self.party.side.server || self.is_local(who);
        if !has_place(part) || self.is_limp(who) || self.bodies.is_broken(who) {
            return self.let_go(play, who, decides);
        }
        let Some(entity) = self.entities.get(who) else {
            return Ok(());
        };
        let (local, tie, was) = (entity.local(), entity.tie().cloned(), entity.world());
        if !decides && play.fixed.is_some() {
            // Only the server knows where this began.
            return Ok(());
        }
        let kept = play.places.entry(who).or_insert((local, tie.clone()));
        let usual = kept.1.clone();
        if self.sequences.led.insert(who) {
            self.stop_walking(who)?;
            self.fit_body(who)?;
        }
        let mut leaps = leaps;
        let wanted = match part.held {
            Some(held) => {
                let to = play.role(held.to).filter(|to| self.exists(*to));
                let to = to.ok_or_else(|| format!("nobody plays `{}`, who holds it", held.to))?;
                Some(Tie {
                    to: Some(to),
                    joint: held.joint.map(str::to_owned),
                })
            }
            None => usual,
        };
        if wanted != tie {
            if !decides {
                // The server fastens it soon.
                return Ok(());
            }
            self.tie(who, wanted, None)?;
            play.rests.remove(&who);
            leaps = true;
        }
        let base = play
            .fixed
            .or_else(|| self.entities.get(id).map(Entity::world));
        let base = base.unwrap_or_default();
        let next = match part.held {
            Some(_) => self.entities.get(who).map(Entity::local),
            None => Some(unplace(base, was)),
        };
        let rest = play.rests.entry(who);
        let rest = *rest.or_insert_with(|| Rest::new(next.unwrap_or_default()));
        let next = next_to(part, &rest);
        let local = match part.held {
            Some(_) => next,
            None => self.entities.next_to_base(who, place(base, next)),
        };
        self.put(who, local, leaps)?;
        if leaps {
            self.entities.leap(who);
        }
        if let Some(now) = self.entities.get(who).map(Entity::world) {
            self.stream.moved(was.translation, now.translation);
            let (velocity, _) = pace(was, now);
            let known = play.paces.entry(who).or_default();
            if !leaps {
                *known = velocity;
            }
        }
        self.note(who);
        Ok(())
    }

    /// Lets an entity go its own way again, from where it is.
    fn let_go(&mut self, play: &mut Play, who: EntityId, decides: bool) -> Result<(), String> {
        play.rests.remove(&who);
        self.sequences.sunk.remove(&who);
        if !self.sequences.led.remove(&who) {
            return Ok(());
        }
        if !decides {
            self.sequences.freed.insert(who);
        }
        let Some(entity) = self.entities.get(who) else {
            return Ok(());
        };
        let velocity = play.paces.remove(&who).unwrap_or(Vec3::ZERO);
        let tie = entity.tie().cloned();
        if decides && let Some((_, usual)) = play.places.get(&who).filter(|(_, u)| *u != tie) {
            self.tie(who, usual.clone(), None)?;
        }
        self.fit_body(who)?;
        let kind = self.bodies.kind(who);
        if matches!(kind, Some(Body::Dynamic { .. } | Body::Character { .. })) {
            // It goes on as fast as it was taken along.
            self.bodies.set_velocity(who, velocity)?;
        }
        self.note(who);
        Ok(())
    }

    /// Says so when a cutscene leads somebody below the ground. The feet stay on it all the same, so one
    /// only sees that the knees are bent, and wonders why.
    pub(super) fn watch_depth(&mut self, figure: EntityId) {
        let above = |id: &EntityId| self.entities.get(*id).and_then(|entity| entity.parent);
        let mut line = std::iter::successors(Some(figure), above);
        let Some(who) = line.find(|id| self.sequences.led.contains(id)) else {
            return;
        };
        let deep = self.sunk(figure);
        let steps = self.sequences.sunk.entry(who).or_default();
        let Some(deep) = deep.filter(|_| *steps < SUNK_STEPS) else {
            if *steps < SUNK_STEPS {
                *steps = 0;
            }
            return;
        };
        *steps += 1;
        if *steps < SUNK_STEPS {
            return;
        }
        let playing = self.sequences.playing.values().filter(|play| !play.over);
        let found = playing.flat_map(|play| play.cast().into_iter().map(move |role| (play, role)));
        let Some((play, (role, _))) = found.into_iter().find(|(_, (_, id))| *id == who) else {
            return;
        };
        let text = format!(
            "sequence `{}`: role `{role}`: at {:.1} seconds its place is {deep:.2} m below what is under its \
             feet, so it goes with bent knees; its keys have to be higher there",
            play.name, play.head.time
        );
        self.warn(&text);
    }

    /// The figure of a role: its own model, or the first below it that can move.
    fn figure_of(&self, who: EntityId) -> Option<(EntityId, Arc<Rig>)> {
        self.entities.subtree(who).into_iter().find_map(|part| {
            let model = self.entities.get(part)?.components.model.as_ref()?;
            let rig = self.assets.model(&model.asset)?.rig.clone()?;
            Some((part, rig))
        })
    }

    fn pose(
        &mut self,
        play: &mut Play,
        (role, who): (&str, EntityId),
        part: &PartNow<'_>,
        leaps: bool,
    ) {
        let Some((figure, rig)) = self.figure_of(who) else {
            self.wrong_in(play, &format!("role `{role}`: it has no model to animate"));
            return;
        };
        let mut told = Vec::new();
        for now in &part.clips {
            let key = (figure, now.file.map(str::to_owned), now.clip.to_owned());
            let known = play.clips.get(&key).cloned();
            let clip = known.unwrap_or_else(|| {
                let made = self.take_clip(&rig, now.file, now.clip);
                let made = made.map(Arc::new).map_err(|why| {
                    self.wrong_in(play, &format!("role `{role}`: {why}"));
                });
                play.clips.insert(key, made.clone().ok());
                made.ok()
            });
            told.extend(clip.map(|clip| ToldClip {
                clip,
                time: now.time,
                looping: now.looping,
                weight: now.weight,
            }));
        }
        if told.is_empty() && !self.animations.get(&figure).is_some_and(Animation::is_told) {
            return;
        }
        let animation = self.animations.entry(figure);
        let animation = animation.or_insert_with(|| Animation::still(rig));
        animation.tell(told, leaps);
    }

    fn take_clip(&self, rig: &Rig, file: Option<&str>, clip: &str) -> Result<SampledClip, String> {
        let from = match file {
            Some(file) => {
                let model = self.level.models.get(file);
                let model = model.ok_or_else(|| format!("there is no model `{file}`"))?;
                let from = model.rig.as_deref();
                Some(from.ok_or_else(|| format!("nothing in `{file}` moves"))?)
            }
            None => None,
        };
        rig.take_clip(from, clip)
    }

    /// Gives something of a role a value.
    fn give(
        &mut self,
        play: &mut Play,
        who: EntityId,
        name: &str,
        value: &[f32],
    ) -> Result<(), String> {
        if name.starts_with(PROPERTY) && !(self.party.side.server || self.is_local(who)) {
            // Everybody hears of properties anyway.
            return Ok(());
        }
        if play.over && SceneLook::named(name).is_some() {
            // It stays like something that a script did.
            return Ok(());
        }
        let key = (who, name.to_owned());
        let before = self.value_of(who, name);
        self.set_value(who, name, Some(value))?;
        play.values.entry(key).or_insert(before);
        Ok(())
    }

    /// What a value was that a cutscene can change. `None` for one that can only be given back.
    fn value_of(&self, who: EntityId, name: &str) -> Option<Vec<f32>> {
        let entity = self.entities.get(who)?;
        match entity.properties.get(name.strip_prefix(PROPERTY)?)? {
            ScriptValue::Number(number) => Some(vec![*number as f32]),
            ScriptValue::Vec3(all) => Some(all.to_vec()),
            _ => None,
        }
    }

    /// Changes a value. `None` gives back what had no value of its own.
    fn set_value(
        &mut self,
        who: EntityId,
        name: &str,
        value: Option<&[f32]>,
    ) -> Result<(), String> {
        if let Some(look) = SceneLook::named(name) {
            let done = self.set_scene_look(who, look, value);
            return done.map_err(|why| format!("`{name}`: {why}"));
        }
        let one = || match value {
            Some([one]) => Ok(*one),
            _ => Err(format!("`{name}` takes one number")),
        };
        if let Some(shape) = name.strip_prefix("shape.") {
            let weight = value.map(|_| one()).transpose()?;
            return self.set_shape(who, shape, weight, false);
        }
        if let Some(graph) = name.strip_prefix("graph.") {
            return match value {
                Some(_) => {
                    let value = GraphValue::Number(one()?.into());
                    self.set_graph_value(who, graph, value, false)
                }
                None => Ok(()),
            };
        }
        if let (Some(key), None) = (name.strip_prefix(PROPERTY), value) {
            return self.set_property(who, key, None);
        }
        let Some(all) = value else {
            return Ok(());
        };
        if let Some(key) = name.strip_prefix(PROPERTY) {
            let old = self.entities.get(who).and_then(|e| e.properties.get(key));
            if !matches!(
                old,
                None | Some(ScriptValue::Number(_) | ScriptValue::Vec3(_))
            ) {
                return Err(format!("`{name}` is something else than numbers"));
            }
            let value = match *all {
                [one] => ScriptValue::Number(one.into()),
                [x, y, z] => ScriptValue::Vec3([x, y, z]),
                _ => return Err(format!("`{name}` takes one number or three")),
            };
            return self.set_property(who, key, Some(value));
        }
        match self.entities.get(who) {
            Some(_) => Err(format!("there is no value `{name}`")),
            None => Ok(()),
        }
    }

    /// Ends the cutscene of an entity. With `whole` it is as if it had played to its end.
    fn end_sequence(&mut self, id: EntityId, whole: bool) {
        let Some(mut play) = self.sequences.playing.remove(&id) else {
            return;
        };
        if play.over {
            // Everything stays, but belongs to nobody any more.
            self.note(id);
            return;
        }
        if whole && play.sequence.def().ends != Ends::Again {
            let end = if play.head.speed < 0.0 {
                0.0
            } else {
                play.sequence.length()
            };
            let sequence = play.sequence.clone();
            for (_, what) in sequence.between(play.head.time, end, play.head.fresh) {
                if let Happening::Mark(mark) = what
                    && mark.always
                {
                    let to = mark.to.as_deref().and_then(|role| play.role(role));
                    self.mark(id, to, &mark.name);
                }
            }
            play.head.time = end;
            play.before = end;
            if play.begun && sequence.def().ends == Ends::Stay {
                self.show_moment(id, &mut play, true);
            }
        }
        self.hush(&mut play, true);
        self.finish(id, play, whole);
    }

    /// A cutscene is over. `whole` says that it came to its end.
    fn finish(&mut self, id: EntityId, mut play: Play, whole: bool) {
        let stays = whole && play.sequence.def().ends == Ends::Stay;
        self.ended(id, &play, whole);
        if stays {
            for (_, who) in play.cast() {
                let decides = self.party.side.server || self.is_local(who);
                if let Err(why) = self.let_go(&mut play, who, decides) {
                    self.wrong_in(&play, &why);
                }
            }
            self.end_looks(&mut play, true);
            play.over = true;
            play.since = (self.party.step, play.head.time);
            play.places.clear();
            play.values.clear();
            self.sequences.playing.insert(id, play);
        } else {
            self.close(play, Some(id));
        }
        self.note(id);
    }

    /// How things look is not up to a cutscene any more.
    fn end_looks(&mut self, play: &mut Play, stays: bool) {
        let looks: Vec<_> = (play.values.keys())
            .filter_map(|(who, name)| Some((*who, SceneLook::named(name)?)))
            .filter(|(who, _)| self.exists(*who))
            .collect();
        for (who, look) in looks {
            if let Err(why) = self.end_scene_look(who, look, stays) {
                self.wrong_in(play, &why);
            }
        }
    }

    /// Puts everything back as it was before a cutscene.
    fn close(&mut self, mut play: Play, of: Option<EntityId>) {
        self.hush(&mut play, of.is_none());
        let made = std::mem::take(&mut play.made);
        for (role, who) in play.cast() {
            if made.contains(&who) {
                self.sequences.led.remove(&who);
                if self.exists(who) {
                    self.sequences.leftover.push(who);
                }
                continue;
            }
            if !self.exists(who) {
                continue;
            }
            let decides = self.party.side.server || self.is_local(who);
            let mut back = || {
                self.let_go(&mut play, who, decides)?;
                if let Some((local, _)) = play.places.get(&who).filter(|_| decides) {
                    let local = *local;
                    self.put(who, local, true)?;
                    let kind = self.bodies.kind(who);
                    if matches!(kind, Some(Body::Dynamic { .. } | Body::Character { .. })) {
                        self.bodies.set_velocity(who, Vec3::ZERO)?;
                    }
                    self.note(who);
                }
                Ok::<_, String>(())
            };
            if let Err(why) = back() {
                self.complain(&format!("role `{role}` of `{}`: {why}", play.name));
            }
            if let Some((figure, _)) = self.figure_of(who)
                && let Some(animation) = self.animations.get_mut(&figure)
            {
                animation.tell(Vec::new(), true);
            }
        }
        for ((who, name), value) in std::mem::take(&mut play.values) {
            if self.exists(who)
                && let Err(why) = self.set_value(who, &name, value.as_deref())
            {
                self.wrong_in(&play, &why);
            }
        }
    }

    /// The cutscene of an entity as the server has it. `view` is the step that this computer shows.
    pub(super) fn sequence_as_told(&mut self, id: EntityId, told: Option<&Told>, view: f64) {
        let Some(told) = told else {
            if let Some(play) = self.sequences.playing.remove(&id) {
                let left = play.sequence.length() - play.head.time;
                let left = if play.head.speed < 0.0 {
                    play.head.time
                } else {
                    left
                };
                match play.over {
                    true => {}
                    false => self.finish_as_told(id, play, left < 2.0 * OFF),
                }
            }
            return;
        };
        let Some(sequence) = self.level.sequences.get(&told.sequence).cloned() else {
            return;
        };
        let length = sequence.length();
        let since = (view - f64::from(told.step)).max(0.0) * STEP;
        let mut now = told.time + since * told.speed;
        let old = self.sequences.playing.remove(&id);
        if told.over {
            now = told.time;
        } else if sequence.def().ends == Ends::Again && !(0.0..=length).contains(&now) {
            now = now.rem_euclid(length);
        }
        // Somebody else's numbers may be too large for one more.
        let now = if now.is_nan() { 0.0 } else { now };
        let now = now.clamp(0.0, length);
        let same = |play: &Play| play.name == told.sequence && !play.over;
        let (mut play, old) = match old {
            Some(play) if same(&play) => (play, None),
            old => {
                self.sequences.began += 1;
                let number = self.sequences.began;
                // Whoever comes right at the beginning hears it from there.
                let from = if (now - told.time).abs() < OFF {
                    told.time
                } else {
                    now
                };
                let roles = told.roles.clone();
                let play = Play::new(&told.sequence, sequence, from, told.speed, roles, number);
                (play, old)
            }
        };
        if let Some(old) = old.filter(|old| !old.over) {
            self.close(old, Some(id));
        }
        if (play.head.time - now).abs() > OFF {
            play.head = Playhead::new(now, told.speed);
            play.jumps = true;
        }
        play.head.speed = told.speed;
        play.roles.clone_from(&told.roles);
        if told.over {
            for (_, who) in play.cast() {
                if let Err(why) = self.let_go(&mut play, who, false) {
                    self.wrong_in(&play, &why);
                }
            }
            // The server says how they look.
            self.end_looks(&mut play, false);
            // Once more, as it is at the end.
            play.head.time = now;
            (play.over, play.begun) = (true, false);
            self.ended(id, &play, true);
        }
        self.sequences.playing.insert(id, play);
    }

    fn finish_as_told(&mut self, id: EntityId, play: Play, whole: bool) {
        self.ended(id, &play, whole);
        self.close(play, Some(id));
    }

    /// Scripts hear that a cutscene is over.
    fn ended(&mut self, id: EntityId, play: &Play, whole: bool) {
        let data = BTreeMap::from([
            ("sequence".to_owned(), ScriptValue::Text(play.name.clone())),
            ("finished".to_owned(), ScriptValue::Bool(whole)),
        ]);
        let event = Event {
            name: END.to_owned(),
            data: Some(ScriptValue::Map(data)),
            sender: None,
            everywhere: true,
        };
        self.sequences.news.push((id, event));
    }

    /// Goes on with a cutscene as a saved game has it.
    pub(super) fn restore_sequence(&mut self, id: EntityId, kept: &KeptSequence) {
        self.sequences.playing.remove(&id);
        let KeptSequence::Playing(kept) = kept else {
            return;
        };
        // The level may have been changed since.
        let Some(sequence) = self.level.sequences.get(&kept.sequence).cloned() else {
            return;
        };
        let mut roles = kept.roles.clone();
        // What it brought and is gone comes again.
        roles.retain(|_, who| !kept.made.contains(who) || self.exists(*who) || self.sleeps(*who));
        self.sequences.began += 1;
        let number = self.sequences.began;
        let mut play = Play::new(
            &kept.sequence,
            sequence,
            kept.time,
            kept.speed,
            roles,
            number,
        );
        let here = play.roles.values().copied().collect::<BTreeSet<_>>();
        play.made = kept.made.intersection(&here).copied().collect();
        play.places.clone_from(&kept.places);
        play.values.clone_from(&kept.values);
        play.over = kept.over;
        play.head.fresh = kept.time == 0.0;
        play.since = (self.party.step, kept.time);
        self.sequences.playing.insert(id, play);
    }

    /// Says what is wrong with a cutscene, once. The game goes on.
    fn wrong_in(&mut self, play: &Play, why: &str) {
        self.complain(&format!("sequence `{}`: {why}", play.name));
    }
}

/// Names a sound of one cutscene that plays. Never 0, which leaves it to chance.
fn seed_of(number: u64, sound: &str, began: f64) -> u64 {
    let mut hash = Fnv1a64Hasher::new();
    hash.update(&number.to_le_bytes());
    hash.update(sound.as_bytes());
    hash.update(&began.to_bits().to_le_bytes());
    hash.finish().max(1)
}

impl SequenceHost for World {
    fn play_sequence(&mut self, entity: EntityId, request: SequenceRequest) -> Result<(), String> {
        let known = self.known(entity)?;
        let parts = known.components.sequence.clone();
        let parts = parts.or_else(|| {
            let name = request.sequence.as_ref()?;
            Some(level_document::Sequence::new(name))
        });
        let parts = parts.ok_or_else(|| {
            let name = &known.name;
            format!("`{name}` has no `sequence` in the level, so it takes the name of one")
        })?;
        if !self.party.side.server && !self.is_local(entity) {
            // The server says so soon.
            return Ok(());
        }
        self.begin_sequence(entity, &parts, request)
    }

    fn stop_sequence(&mut self, entity: EntityId, finish: bool) -> Result<(), String> {
        self.known(entity)?;
        if self.party.side.server || self.is_local(entity) {
            self.end_sequence(entity, finish);
        }
        Ok(())
    }

    fn sequence(&self, entity: EntityId) -> Option<SequenceNow> {
        let play = self.sequences.playing.get(&entity)?;
        (!play.over).then(|| SequenceNow {
            time: play.head.time,
            speed: play.head.speed,
            length: play.sequence.length(),
        })
    }

    fn change_sequence(
        &mut self,
        entity: EntityId,
        time: Option<f64>,
        speed: Option<f64>,
    ) -> Result<(), String> {
        let known = self.known(entity)?.name.clone();
        if !self.party.side.server && !self.is_local(entity) {
            return Ok(());
        }
        let step = self.party.step;
        let playing = self.sequences.playing.get_mut(&entity);
        let play = playing.filter(|play| !play.over);
        let play = play.ok_or_else(|| format!("`{known}` plays no sequence"))?;
        let speed = speed.unwrap_or(play.head.speed);
        if let Some(time) = time {
            let time = time.clamp(0.0, play.sequence.length());
            play.head = Playhead::new(time, speed);
            play.jumps = true;
        }
        play.head.speed = speed;
        play.since = (step, play.head.time);
        self.note(entity);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn somebody_upright_only_turns_around() {
        for angle in [0.0_f32, 60.0, 100.0, 180.0, -135.0] {
            let turn = Quat::from_axis_angle(Vec3::Y, angle.to_radians());
            let [x, y, z] = degrees(turn);
            let off = (y - angle).rem_euclid(360.0);
            assert!(off < 0.01 || off > 359.99, "{angle} became {y}");
            assert!(x.abs() < 0.01 && z.abs() < 0.01, "{angle}: {x} {z}");
        }
        let turn = Quat::from_euler_xyz(0.3, 0.5, -0.2);
        let [x, y, z] = degrees(turn).map(f32::to_radians);
        assert!(Quat::from_euler_xyz(x, y, z).dot(turn).abs() > 0.9999);
    }
}
