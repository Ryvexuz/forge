//! A player's end: shows what the server says, and runs ahead of it for what the player steers.
//!
//! What others do is shown a little late, between two snapshots that have both arrived. The own
//! character moves at once. When the server's word on a step comes back and differs from what was
//! expected, the character is put where the server saw it and the steps since then run again.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_net::{BitReader, Channel, Config, Endpoint, Event, Link, PeerId, PublicKey};
use game_script::{
    AnimationRequest, Call, EntityId, GameHost as _, Goal, GraphValue, LevelRequest, Pedals,
    PlayerInfo, ScriptRuntime, ScriptValue, Side,
};
use live_link::level_document::{
    Body, Clearing, FIRST_RUNTIME_ENTITY_ID, MAX_CLEARINGS, ResolvedEntity, entity_in_file,
};

use super::super::assets::Need;
use super::super::effects::change_to;
use super::super::entities::Entity;
use super::super::goals;
use super::super::models::GraphSaid;
use super::super::solid::Wait;
use super::super::state::{STEP, World};
use super::super::stream::{copy_of, needs_of, start_scripts};
use super::clock::Clock;
use super::party::{Acting, NewCall, Party};
use super::pushed::{Pushed, is_rival, reach_out};
use super::server::start_of;
use super::state::{
    EntityState, GraphKey, GraphKind, Motion, MotionBody, Names, Place, Prop, Read, Step, read_id,
    read_motion, read_name, read_state,
};
use super::wire::{
    BlowLine, Command, Commands, DecalLine, EffectLine, FromPlayer, FromServer, Loose,
    MAX_COMMANDS, SnapshotHead, SoundLine, Steering, VERSION, clean_name, read_loose, start_loose,
};
use super::{JoinOptions, NetReport, fingerprint, identity, take_first};

/// Steps of the own player that are remembered.
const HISTORY: usize = 240;
/// Steps for which the places of others are remembered, to play own steps again among them.
const TRAIL: f64 = 90.0;
/// States of an entity that may be waiting to be referred to.
const MOST_STATES: usize = 512;
/// Calls and sounds that wait for their time or their entity.
const MOST_WAITING: usize = 1024;
const MOST_DECALS: usize = 2 * decals::MAX_MARKS as usize;
/// How long a call waits for an entity that has not arrived.
const CALL_WAITS: f64 = 120.0;
/// Steps after which something that falls here is given back to a server that says nothing of it.
const PUSHED_SILENCE: Step = 45;
/// Seconds after which an animation graph is not told of a trigger any more.
const TRIGGER_WAITS: f64 = 1.0;
/// Steps after which something that broke is no news any more, but was found like that.
const NEWS_STAYS: f64 = 60.0;
/// Whatever moves more metres than this in a step was put there and did not walk.
const LEAP: f32 = 3.0;
/// The part that is left after a step when something slides to where it should be: half of it is
/// gone after four.
const SLIDE: f32 = 0.84;
/// The same for a car that somebody else drives, which is corrected more often, and for one that
/// comes many metres nearer to the present or goes back: half is gone after 9 and 23.
const SLIDE_RIVAL: f32 = 0.93;
const SLIDE_FAR: f32 = 0.97;
/// The same for a car that is shown ahead of the server from now on, or not any more.
const LONG_LEAP: f32 = 60.0;
/// Differences that are not worth a correction: metres, and metres per second.
const CLOSE: f32 = 0.005;
const SLOW: f32 = 0.05;
/// The same for things that the player pushes. What touches several others never goes exactly as at
/// the server, and nobody sees this little.
const PUSHED_CLOSE: f32 = 0.02;
const PUSHED_SLOW: f32 = 0.25;
/// In radians, and radians per second.
const PUSHED_TURNED: f32 = 0.04;
const PUSHED_SPIN: f32 = 0.5;
/// The same for a car that somebody else drives.
const RIVAL_CLOSE: f32 = 0.1;
const RIVAL_SLOW: f32 = 0.5;
const RIVAL_SPIN: f32 = 0.3;
/// The same for one that rests, which is a little more than the rounding of its place.
const REST_CLOSE: f32 = 0.004;
const REST_TURNED: f32 = 0.006;
/// Moving things this near to the own character are put back in time for steps that run again.
const NEAR: f32 = 12.0;
/// The same for something fast, in seconds of its speed.
const NEAR_AHEAD: f32 = 0.5;

/// What a server says about an entity at some time.
#[derive(Clone, Debug)]
struct Sample {
    step: Step,
    state: Rc<EntityState>,
}

/// What is known about an entity.
#[derive(Debug)]
pub(super) struct Known {
    /// The outermost entity it belongs to.
    root: EntityId,
    /// The step of the server that brought it here, or 0 if the level did.
    made: Step,
    /// By packet, to read later ones against.
    bases: VecDeque<(u32, Rc<EntityState>)>,
    start: Rc<EntityState>,
    /// In the order of steps. The first ones are over.
    samples: VecDeque<Sample>,
    /// What the world shows.
    shown: Rc<EntityState>,
    /// The number of samples has changed, or the last one is not reached yet.
    busy: bool,
    /// What the driver of a vehicle did when the server last said so.
    pub(super) pedals: Option<Pedals>,
}

impl Known {
    fn new(root: EntityId, start: EntityState, made: Step) -> Self {
        let start = Rc::new(start);
        Self {
            root,
            made,
            bases: VecDeque::new(),
            shown: start.clone(),
            start,
            samples: VecDeque::new(),
            busy: false,
            pedals: None,
        }
    }

    fn add(&mut self, sample: Sample) {
        let later = self.samples.iter().rev();
        let after = later.take_while(|other| other.step > sample.step).count();
        let at = self.samples.len() - after;
        self.samples.insert(at, sample);
        self.busy = true;
    }

    /// The sample at or before `view`, the one after it, and how far the way between them is gone.
    fn around(&self, view: f64) -> (&Rc<EntityState>, Option<(&Rc<EntityState>, f32)>) {
        let is_over = |sample: &&Sample| f64::from(sample.step) <= view;
        let over = self.samples.iter().take_while(is_over).count();
        let now = over
            .checked_sub(1)
            .and_then(|index| self.samples.get(index));
        let Some(now) = now else {
            return (&self.start, None);
        };
        let next = self.samples.get(over).map(|next| {
            let length = f64::from(next.step - now.step).max(1.0);
            let part = ((view - f64::from(now.step)) / length) as f32;
            (&next.state, part)
        });
        (&now.state, next)
    }

    /// Whether the newest word on it is that it stands where it is shown.
    pub(super) fn rests(&self) -> bool {
        let newest = self.samples.back();
        newest.is_none_or(|newest| newest.state.place == self.shown.place)
    }

    /// How fast it is shown to move, in metres per second next to its parent.
    pub(super) fn speed(&self, view: f64) -> Vec3 {
        let (now, next) = self.around(view);
        let Some((next, _)) = next else {
            return Vec3::ZERO;
        };
        let way = next.place.transform().translation - now.place.transform().translation;
        if way.length() > LEAP * self.gap(view) {
            return Vec3::ZERO;
        }
        way * (1.0 / (self.gap(view) * STEP as f32))
    }

    /// Where it is shown at that time, next to its parent.
    pub(super) fn place(&self, view: f64) -> Transform {
        let (now, next) = self.around(view);
        let from = now.place.transform();
        // Next to something else is another place altogether.
        let goes_on = |next: &EntityState| next.place != now.place && next.tie == now.tie;
        let Some((next, part)) = next.filter(|(next, _)| goes_on(next)) else {
            return from;
        };
        let to = next.place.transform();
        // The gap is at most a few steps, so a leap is easy to tell from running.
        if (to.translation - from.translation).length() > LEAP * self.gap(view) {
            return from;
        }
        Transform::new(
            from.translation.lerp(to.translation, part),
            from.rotation.slerp(to.rotation, part),
            from.scale.lerp(to.scale, part),
        )
    }

    /// The same, unless it was next to something else then than it is shown to be now.
    fn place_here(&self, view: f64) -> Option<Transform> {
        let same = self.around(view).0.tie == self.shown.tie;
        same.then(|| self.place(view))
    }

    /// Where the parts of something broken are at that time, or `None` if they are where they were
    /// `shown`. Those that were not there then jump.
    fn parts(&self, view: f64) -> Option<BTreeMap<usize, (Transform, bool)>> {
        let (now, next) = self.around(view);
        let now = now.apart.as_ref()?;
        let next = next.and_then(|(next, part)| Some((next.apart.as_ref()?, part)));
        let before = self.shown.apart.as_ref();
        let moves = next.is_some_and(|(next, _)| next.parts != now.parts);
        if !moves && before.is_some_and(|before| before.parts == now.parts) {
            return None;
        }
        let far = LEAP * self.gap(view);
        let place = |(piece, place): (&u32, &Place)| {
            let from = place.transform();
            let to = next.and_then(|(next, part)| Some((next.parts.get(piece)?.transform(), part)));
            let to = to.filter(|(to, _)| (to.translation - from.translation).length() <= far);
            let at = to.map_or(from, |(to, part)| {
                let middle = from.translation.lerp(to.translation, part);
                Transform::new(middle, from.rotation.slerp(to.rotation, part), Vec3::ONE)
            });
            let new = before.is_none_or(|before| !before.parts.contains_key(piece));
            (*piece as usize, (at, new))
        };
        Some(now.parts.iter().map(place).collect())
    }

    /// Where the limbs of something limp are at that time, or `None` if they are where they were
    /// `shown`.
    fn limbs(&self, view: f64) -> Option<Vec<Transform>> {
        let (now, next) = self.around(view);
        let now = now.slack.as_ref().filter(|slack| slack.is_limp())?;
        let next = next.and_then(|(next, part)| Some((next.slack.as_ref()?, part)));
        let next = next.filter(|(next, _)| next.is_limp() && next.moved_from(now));
        let shown = self.shown.slack.as_ref();
        if next.is_none() && shown.is_some_and(|shown| !shown.moved_from(now)) {
            return None;
        }
        let far = LEAP * self.gap(view);
        let mut limbs: Vec<Transform> = now.limbs().collect();
        if let Some((next, part)) = next {
            for (limb, to) in limbs.iter_mut().zip(next.limbs()) {
                if (to.translation - limb.translation).length() <= far {
                    limb.translation = limb.translation.lerp(to.translation, part);
                    limb.rotation = limb.rotation.slerp(to.rotation, part);
                }
            }
        }
        Some(limbs)
    }

    /// Steps between the samples around `view`.
    fn gap(&self, view: f64) -> f32 {
        let next = self.samples.iter().position(|s| f64::from(s.step) > view);
        let Some(next) = next.filter(|next| *next > 0) else {
            return 1.0;
        };
        (self.samples[next].step - self.samples[next - 1].step) as f32
    }
}

/// Something that comes into being or goes when its time is shown.
enum Change {
    Make(EntityId, Vec<ResolvedEntity>),
    Remove(EntityId),
}

/// The last word of the server on something the player steers.
struct Word {
    step: Step,
    motion: Motion,
    state: Rc<EntityState>,
    fresh: bool,
}

/// An own entity after a step.
#[derive(Clone)]
struct Kept {
    motion: Motion,
    props: Vec<(Rc<str>, Option<ScriptValue>)>,
}

/// A step of the own player.
struct Frame {
    step: Step,
    steering: Steering,
    /// The time in which the others were.
    view: f64,
    kept: BTreeMap<EntityId, Kept>,
    /// What the animation graphs of own entities said when `control` ran.
    said: BTreeMap<EntityId, GraphSaid>,
}

/// What the server saw differently.
#[derive(Clone, Copy, Debug, Default)]
struct Wrong {
    own: bool,
    pushed: bool,
    rival: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Stage {
    Joining,
    Playing,
    Ended(String),
}

/// What the game has to do after messages came in.
pub enum Wish {
    /// Load this level and call [`Client::entered`].
    Enter(String),
}

struct NextLevel {
    round: u32,
    name: String,
    fingerprint: [u8; 32],
    start: Step,
}

pub struct Client {
    endpoint: Endpoint<Box<dyn Link>>,
    server: PeerId,
    key: Option<PublicKey>,
    name: String,
    secret: [u8; 32],
    stage: Stage,
    now: Duration,
    next_level: Option<NextLevel>,
    round: u32,
    round_start: Step,
    interval: Step,
    /// In the order of commands.
    actions: Vec<String>,
    places: Rc<BTreeMap<String, usize>>,
    names: Names,
    /// The step of the first snapshot in this level, and the one it is shown as. Scripts start with
    /// it instead of with the level file.
    first: Option<(Step, Step)>,
    clock: Clock,
    speed: f64,
    /// Number of the newest packet, and which of the 32 before it have arrived.
    seen: u32,
    mask: u32,
    /// The newest command that the server has.
    has: Step,
    known: BTreeMap<EntityId, Known>,
    /// Groups of runtime entities, and those from the level that are not as in the file: the packet
    /// that made or removed them last, and whether they are there.
    groups: BTreeMap<EntityId, (u32, bool)>,
    changes: VecDeque<(Step, Change)>,
    /// Groups whose time has come, but not all their files.
    held: BTreeMap<EntityId, (Vec<ResolvedEntity>, Vec<Need>)>,
    words: BTreeMap<EntityId, Word>,
    /// What falls here ahead of the server.
    pushed: BTreeMap<EntityId, Pushed>,
    /// The step of the newest snapshot.
    newest: Step,
    history: VecDeque<Frame>,
    /// The moment of the server that is on the screen.
    drawn: f64,
    /// Calls to the server, with the step they belong to.
    said: Vec<(Step, NewCall)>,
    /// When a command was sent, for the clock.
    left_at: VecDeque<(Step, f64)>,
    last: Rc<Command>,
    calls: Vec<(f64, Call)>,
    sounds: Vec<SoundLine>,
    effects: Vec<EffectLine>,
    decals: Vec<DecalLine>,
    /// Places where plants go away, and when.
    felled: Vec<(Step, Clearing)>,
    /// Blows that are still to come.
    blows: Vec<BlowLine>,
    /// Sounds that go on, by their handle at the server, with the one here.
    loops: BTreeMap<u64, (SoundLine, u64)>,
    /// Effects that go on, by their handle at the server, with the one here.
    fires: BTreeMap<u64, (EffectLine, u64)>,
    report: NetReport,
}

impl Client {
    pub fn new(options: JoinOptions) -> Result<(Self, Party), String> {
        let config = Config {
            seed: options.seed,
            // The server says how fast it sends. This only stops nonsense.
            max_receive_rate: 4.0 * 1024.0 * 1024.0,
            ..Config::default()
        };
        let mut endpoint = Endpoint::dial(options.link, config).map_err(|e| e.to_string())?;
        let server = endpoint.connect(Duration::ZERO, options.server, options.key);
        let server = server.map_err(|e| e.to_string())?;
        endpoint.flush(Duration::ZERO);
        let side = Side {
            server: false,
            shows: true,
        };
        let client = Self {
            endpoint,
            server,
            key: options.key,
            name: clean_name(&options.name),
            secret: options.secret,
            stage: Stage::Joining,
            now: Duration::ZERO,
            next_level: None,
            round: 0,
            round_start: 0,
            interval: 1,
            actions: Vec::new(),
            places: Rc::default(),
            names: Names::new(),
            first: None,
            clock: Clock::new(1),
            speed: 1.0,
            seen: 0,
            mask: 0,
            has: 0,
            known: BTreeMap::new(),
            groups: BTreeMap::new(),
            changes: VecDeque::new(),
            held: BTreeMap::new(),
            words: BTreeMap::new(),
            pushed: BTreeMap::new(),
            newest: 0,
            history: VecDeque::new(),
            drawn: 0.0,
            said: Vec::new(),
            left_at: VecDeque::new(),
            last: Rc::default(),
            calls: Vec::new(),
            sounds: Vec::new(),
            effects: Vec::new(),
            decals: Vec::new(),
            felled: Vec::new(),
            blows: Vec::new(),
            fires: BTreeMap::new(),
            loops: BTreeMap::new(),
            report: NetReport::default(),
        };
        Ok((client, Party::new(side, true, "")))
    }

    pub fn connection(&self) -> super::Connection {
        match &self.stage {
            Stage::Joining => super::Connection::Joining,
            Stage::Playing => super::Connection::Playing,
            Stage::Ended(why) => super::Connection::Ended(why.clone()),
        }
    }

    /// How long the server has said nothing.
    pub fn silence(&self) -> Duration {
        self.endpoint.silence(self.server).unwrap_or_default()
    }

    pub fn is_playing(&self) -> bool {
        self.stage == Stage::Playing && self.clock.is_running()
    }

    /// Seconds from the start of the level to the end of a step.
    fn time(&self, step: Step) -> f64 {
        f64::from(step.saturating_sub(self.round_start)) * STEP
    }

    /// Now, in steps.
    fn steps(&self) -> f64 {
        self.now.as_secs_f64() / STEP
    }

    pub fn report(&self) -> NetReport {
        let stats = self.endpoint.stats(self.server).unwrap_or_default();
        NetReport {
            ping: stats.round_trip,
            ahead: f64::from(self.clock.step) - f64::from(self.newest_step()),
            behind: f64::from(self.newest_step()) - self.clock.view,
            received: stats.bytes_received,
            sent: stats.bytes_sent,
            ..self.report
        }
    }

    fn newest_step(&self) -> Step {
        self.words
            .values()
            .map(|word| word.step)
            .max()
            .unwrap_or(self.clock.view as Step)
    }

    fn end(&mut self, why: String) {
        if !matches!(self.stage, Stage::Ended(_)) {
            self.endpoint.disconnect(self.now, self.server, "");
            self.stage = Stage::Ended(why);
        }
    }

    pub fn leave(&mut self) {
        self.end("you left".to_owned());
        self.endpoint.flush(self.now);
    }

    fn tell(&mut self, message: &FromPlayer) {
        // If the server is gone, the next update says so.
        let _ = self
            .endpoint
            .send(self.server, Channel::Reliable(0), &message.write());
    }

    /// Takes in what has arrived.
    pub fn receive(&mut self, now: Duration, world: &mut World) -> Option<Wish> {
        self.now = now;
        let mut wish = None;
        for event in self.endpoint.update(now) {
            if matches!(self.stage, Stage::Ended(_)) {
                break;
            }
            match event {
                Event::Connected { key, .. } => {
                    let Some(key) = key.or(self.key) else {
                        self.end("the server did not say who it is".to_owned());
                        break;
                    };
                    let hello = FromPlayer::Hello {
                        version: VERSION,
                        name: self.name.clone(),
                        identity: identity(&self.secret, &key),
                    };
                    self.tell(&hello);
                }
                Event::Message { channel, data, .. } => {
                    let read = match channel {
                        Channel::Reliable(_) => self.message(&data, world, &mut wish),
                        Channel::Unreliable => self.loose(&data, world, &mut wish),
                    };
                    if read.is_err() {
                        self.end("the server sent something that makes no sense".to_owned());
                    }
                }
                Event::Disconnected { reason, .. } => {
                    if !matches!(self.stage, Stage::Ended(_)) {
                        self.stage = Stage::Ended(reason.to_string());
                    }
                }
            }
        }
        wish
    }

    fn message(&mut self, data: &[u8], world: &mut World, wish: &mut Option<Wish>) -> Read<()> {
        match FromServer::read(data)? {
            FromServer::Welcome {
                player,
                interval,
                actions,
            } => {
                world.party.me = Some(player);
                self.interval = Step::from(interval).clamp(1, 60);
                self.places = Rc::new(actions.iter().cloned().zip(0..).collect());
                self.actions = actions;
            }
            FromServer::Level {
                round,
                name,
                fingerprint,
                start,
            } => {
                self.stage = Stage::Joining;
                *wish = Some(Wish::Enter(name.clone()));
                self.next_level = Some(NextLevel {
                    round,
                    name,
                    fingerprint,
                    start,
                });
            }
            FromServer::Players(lines) => {
                world.party.players = lines
                    .into_iter()
                    .map(|line| {
                        let info = PlayerInfo {
                            name: line.name,
                            connected: line.connected,
                            ping: f64::from(line.ping_ms) / 1000.0,
                        };
                        (line.player, info)
                    })
                    .collect();
            }
            FromServer::Outcome { round, won, text } => {
                if round == self.round {
                    world.outcome = Some(if won {
                        LevelRequest::Win(text)
                    } else {
                        LevelRequest::Lose(text)
                    });
                }
            }
            FromServer::Call { round, call } => {
                if round == self.round && self.calls.len() < MOST_WAITING {
                    self.calls.push((self.steps(), call));
                }
            }
            FromServer::Sound(line) => {
                if line.round == self.round && self.sounds.len() < MOST_WAITING {
                    self.sounds.push(line);
                }
            }
            FromServer::Layers { round, layers } => {
                if round == self.round {
                    world.stream.layers = layers.into_iter().collect();
                }
            }
            FromServer::StopSound {
                round,
                handle,
                fade,
            } => {
                if round == self.round {
                    self.sounds.retain(|line| line.handle != handle);
                    if let Some((_, here)) = self.loops.remove(&handle) {
                        world.stop_sound(here, fade);
                    }
                }
            }
            FromServer::SoundParam {
                round,
                handle,
                name,
                value,
            } => {
                if round == self.round {
                    match handle {
                        Some(h) => {
                            if let Some((line, here)) = self.loops.get_mut(&h) {
                                let _ = world.set_sound_param(&name, value, Some(*here), false);
                                line.set_param(name, value);
                            } else if let Some(pending) =
                                self.sounds.iter_mut().find(|line| line.handle == h)
                            {
                                pending.set_param(name, value);
                            }
                        }
                        None => {
                            let _ = world.set_sound_param(&name, value, None, false);
                        }
                    }
                }
            }
            FromServer::SoundState {
                round,
                handle,
                name,
                value,
            } => {
                if round == self.round {
                    match handle {
                        Some(h) => {
                            if let Some((line, here)) = self.loops.get_mut(&h) {
                                let _ = world.set_sound_state(&name, &value, Some(*here), false);
                                line.set_state(name, value);
                            } else if let Some(pending) =
                                self.sounds.iter_mut().find(|line| line.handle == h)
                            {
                                pending.set_state(name, value);
                            }
                        }
                        None => {
                            let _ = world.set_sound_state(&name, &value, None, false);
                        }
                    }
                }
            }
            FromServer::Music(line) => {
                if line.round == self.round {
                    let mut req = line.request;
                    req.everyone = false;
                    let _ = world.play_music(req);
                }
            }
            FromServer::StopMusic { round, fade } => {
                if round == self.round {
                    let _ = world.stop_music(fade, false);
                }
            }
            FromServer::Stinger { round, mut request } => {
                if round == self.round {
                    request.everyone = false;
                    let _ = world.play_stinger(request);
                }
            }
            FromServer::Effect(line) => {
                if line.round == self.round && self.effects.len() < MOST_WAITING {
                    self.effects.push(line);
                }
            }
            FromServer::Decal(line) => {
                // Those who come late hear of all at once.
                if line.round == self.round && self.decals.len() < MOST_DECALS {
                    self.decals.push(line);
                }
            }
            FromServer::Clear {
                round,
                step,
                places,
            } => {
                if round == self.round && self.felled.len() + places.len() <= MAX_CLEARINGS {
                    self.felled
                        .extend(places.into_iter().map(|place| (step, place)));
                }
            }
            FromServer::RemoveDecal { round, handle } => {
                if round == self.round {
                    self.decals.retain(|line| line.handle != handle);
                    world.decals.remove_told(handle);
                }
            }
            FromServer::Blow(line) => {
                if line.round == self.round && self.blows.len() < MOST_WAITING {
                    self.blows.push(line);
                }
            }
            FromServer::StopEffect { round, handle } => {
                if round == self.round {
                    self.effects.retain(|line| line.handle != handle);
                    if let Some((_, here)) = self.fires.remove(&handle) {
                        world.stop_effect(here);
                    }
                }
            }
        }
        Ok(())
    }

    fn loose(&mut self, data: &[u8], world: &mut World, wish: &mut Option<Wish>) -> Read<()> {
        let mut input = BitReader::new(data);
        match read_loose(&mut input)? {
            Loose::Snapshot => self.snapshot(&mut input, world),
            Loose::Message => {
                let rest = input.raw(input.left() / 8)?;
                self.message(&rest, world, wish)
            }
            Loose::Commands => Err(game_net::OutOfBits),
        }
    }

    /// The level that the server is in was loaded and the world has entered it, or not.
    pub fn entered(&mut self, world: &mut World, result: Result<(), String>) {
        let Some(next) = self.next_level.take() else {
            return;
        };
        let checked = result.and_then(|()| {
            if fingerprint(&world.level)? == next.fingerprint {
                Ok(())
            } else {
                Err("it differs from the one of the server; both need the same version".to_owned())
            }
        });
        if let Err(why) = checked {
            self.end(format!("level `{}`: {why}", next.name));
            return;
        }
        self.round = next.round;
        self.round_start = next.start;
        self.clock = Clock::new(self.interval);
        self.speed = 1.0;
        self.seen = 0;
        self.mask = 0;
        self.has = 0;
        self.names.clear();
        self.first = None;
        self.known.clear();
        self.groups.clear();
        self.changes.clear();
        self.held.clear();
        self.words.clear();
        self.pushed.clear();
        self.newest = 0;
        self.history.clear();
        self.left_at.clear();
        self.said.clear();
        self.last = Rc::default();
        self.calls.clear();
        self.sounds.clear();
        self.loops.clear();
        self.effects.clear();
        self.decals.clear();
        self.felled.clear();
        self.blows.clear();
        self.fires.clear();
        self.stage = Stage::Playing;
        self.tell(&FromPlayer::Ready { round: next.round });
    }

    // ------------------------------------------------------------ snapshots

    fn snapshot(&mut self, input: &mut BitReader<'_>, world: &World) -> Read<()> {
        let head = SnapshotHead::read(input)?;
        if head.round != self.round || self.stage != Stage::Playing {
            return Ok(());
        }
        if head.number > self.seen {
            let by = head.number - self.seen;
            self.mask = self.mask.checked_shl(by).unwrap_or(0);
            if self.seen != 0 && by <= 32 {
                self.mask |= 1 << (by - 1);
            }
            self.seen = head.number;
        } else {
            let age = self.seen - head.number;
            // Seen before, or so late that the server has given it up.
            if age == 0 || age > 32 || self.mask >> (age - 1) & 1 != 0 {
                return Ok(());
            }
            self.mask |= 1 << (age - 1);
        }
        self.report.snapshots += 1;
        self.newest = self.newest.max(head.step);
        let now = self.steps();
        let stats = self.endpoint.stats(self.server).unwrap_or_default();
        self.clock
            .snapshot(now, head.step, stats.round_trip.as_secs_f64() / STEP);
        if head.newest != 0 {
            self.has = self.has.max(head.newest);
            let sent = self.left_at.iter().find(|(step, _)| *step == head.newest);
            if let Some((step, sent)) = sent {
                self.clock.margin(now, *sent, *step, head.margin);
            }
        }
        let (first, shown) = *self
            .first
            .get_or_insert((head.step, self.clock.view as Step));
        let shown = if head.step == first { shown } else { head.step };
        while input.flag()? {
            let root = read_id(input)?;
            self.group_gone(world, root, head.number, shown);
        }
        while input.flag()? {
            self.record(input, head, shown, world)?;
        }
        Ok(())
    }

    fn group_gone(&mut self, world: &World, root: EntityId, number: u32, shown: Step) {
        let (packet, there) = self.group(world, root);
        if packet >= number || !there {
            return;
        }
        self.groups.insert(root, (number, false));
        self.known.retain(|_, known| known.root != root);
        self.words.remove(&root);
        self.changes.push_back((shown, Change::Remove(root)));
    }

    fn group(&self, world: &World, root: EntityId) -> (u32, bool) {
        let usual = (0, world.level.map.is_fixed(root));
        self.groups.get(&root).copied().unwrap_or(usual)
    }

    fn record(
        &mut self,
        input: &mut BitReader<'_>,
        head: SnapshotHead,
        shown: Step,
        world: &World,
    ) -> Read<()> {
        let id = read_id(input)?;
        if input.flag()? {
            let prefab = if id >= FIRST_RUNTIME_ENTITY_ID {
                let name = read_name(input, &mut self.names)?;
                self.names.get(&name).cloned()
            } else {
                None
            };
            let (packet, there) = self.group(world, id);
            if !there && packet < head.number {
                let made = make_group(world, id, prefab.as_deref()).ok_or(game_net::OutOfBits)?;
                for entity in &made {
                    let start = start_of(entity.id, entity.id == id, entity.transform);
                    self.known
                        .insert(entity.id, Known::new(id, start, head.step));
                }
                self.groups.insert(id, (head.number, true));
                self.changes.push_back((shown, Change::Make(id, made)));
            }
        }
        // The start is known from the level.
        if !self.known.contains_key(&id)
            && id < FIRST_RUNTIME_ENTITY_ID
            && let Some((root, transform)) = in_level(world, id)
            && self.group(world, root).1
        {
            let start = start_of(id, root == id, transform);
            self.known.insert(id, Known::new(root, start, 0));
        }

        let since = u32::try_from(input.varint(4)?).map_err(|_| game_net::OutOfBits)?;
        let still = match input.flag()? {
            true => Some(u32::try_from(input.varint(2)?).map_err(|_| game_net::OutOfBits)?),
            false => None,
        };
        let known = self.known.get_mut(&id);
        let base = known.as_ref().and_then(|known| {
            if since == 0 {
                return Some(known.start.clone());
            }
            let packet = head.number.checked_sub(since)?;
            let bases = known.bases.iter();
            let (_, base) = bases.rev().find(|(number, _)| *number == packet)?;
            Some(base.clone())
        });
        // Even something that is gone has to be read to get to what comes after it.
        let missing = base.is_none();
        let base = base.unwrap_or_else(|| Rc::new(EntityState::start(Transform::IDENTITY)));
        let state = Rc::new(read_state(input, &base, &mut self.names)?);
        let motion = match input.flag()? {
            true => Some(read_motion(input, &state.place)?),
            false => None,
        };
        let Some(known) = known.filter(|_| !missing) else {
            return Ok(());
        };
        if since != 0 {
            // Nothing older will be referred to by packets that are sent from now on. One that is
            // still on its way is not worth waiting for.
            let base = head.number - since;
            while take_first(&mut known.bases, |(number, _)| *number < base).is_some() {}
        }
        if known.bases.len() >= MOST_STATES {
            known.bases.pop_front();
        }
        known.bases.push_back((head.number, state.clone()));
        if let Some(motion) = motion {
            if let MotionBody::Loose { pedals, .. } = motion.body {
                known.pedals = pedals;
            }
            let newer = self.words.get(&id).is_none_or(|word| word.step < head.step);
            if newer {
                let word = Word {
                    step: head.step,
                    motion,
                    state: state.clone(),
                    fresh: true,
                };
                self.words.insert(id, word);
            }
        }
        if let Some(ago) = still {
            let step = head.step.saturating_sub(ago + 1);
            let last = known.samples.back().map(|sample| sample.step);
            // Nothing is known of what it did before it was here.
            let begun = known.made.max(self.first.map_or(0, |(step, _)| step));
            if last.is_none_or(|last| last < step) && step >= begun {
                let state = known
                    .samples
                    .back()
                    .map_or(&known.start, |sample| &sample.state);
                let state = state.clone();
                known.add(Sample { step, state });
            }
        }
        known.add(Sample { step: shown, state });
        Ok(())
    }

    // ------------------------------------------------------------ steps

    /// How much time passes for the game in a frame of `seconds`.
    pub fn pace(&mut self, seconds: f64, rest: f64) -> f64 {
        if !self.is_playing() {
            return seconds;
        }
        let pace = self.clock.pace(self.steps(), rest / STEP);
        self.speed = pace.speed;
        seconds * pace.speed + pace.jump * STEP
    }

    /// Plays one step. `rest` seconds of this frame are left after it.
    pub fn step(
        &mut self,
        world: &mut World,
        scripts: &mut ScriptRuntime,
        rest: f64,
    ) -> Result<(), String> {
        world.begin_step();
        if !self.is_playing() {
            // Nobody listens yet.
            world.party.news.calls.clear();
            return Ok(());
        }
        self.compare(world, scripts)?;
        self.clock.step += 1;
        let step = self.clock.step;
        self.reach_out(world, scripts, step)?;

        // The same rounding as on the server, so that both see the same input.
        let input = &world.input;
        let value = |action: &String| input.state(action).map_or(0.0, |state| state.now);
        let command = Rc::new(Command::new(self.actions.iter().map(value)));
        let steering = Steering {
            places: self.places.clone(),
            now: command.clone(),
            before: std::mem::replace(&mut self.last, command),
        };
        // The server does not wait, so this computer cannot either.
        let looks = world.stream.is_time_to_look();
        world.follow_ground(scripts, looks, Wait::Needed);
        self.control(world, scripts, step, &steering, false)?;
        let said = world.predicted_graphs();
        self.collect_calls(world, step);

        let due = self.steps() - rest / STEP;
        let before = self.clock.view;
        self.clock.advance_view(due, 1.0 / self.speed);
        let view = self.clock.view;
        world.assets.collect();
        self.show(world, scripts, view)?;
        world.assets.end_step();
        world.step_sequences(scripts, (view - before) * STEP);
        let contacts = world.simulate()?;
        for (id, event) in world.splashes() {
            scripts.send_event(Some(id), event);
        }
        let kept = self.keep(world, scripts);
        self.history.push_back(Frame {
            step,
            steering,
            view,
            kept,
            said,
        });
        if self.history.len() > HISTORY {
            self.history.pop_front();
        }
        self.deliver(world, scripts);
        for id in world.grow_old() {
            scripts.destroy(id);
        }
        scripts.client_update(world, (self.time(step), STEP), &contacts);
        self.collect_calls(world, step + 1);
        self.send();
        Ok(())
    }

    fn control(
        &self,
        world: &mut World,
        scripts: &mut ScriptRuntime,
        step: Step,
        steering: &Steering,
        replay: bool,
    ) -> Result<(), String> {
        world.wade(self.time(step))?;
        let Some(me) = world.party.me else {
            return Ok(());
        };
        world.party.acting = Acting::Player(me, steering.clone());
        world.party.steering = true;
        for id in world.party.predicted.clone() {
            scripts.control(world, id, (self.time(step), STEP), replay);
        }
        world.party.steering = false;
        world.party.acting = Acting::Here;
        Ok(())
    }

    fn keep(&self, world: &World, scripts: &ScriptRuntime) -> BTreeMap<EntityId, Kept> {
        let pushed = self.pushed.keys();
        let pushed = pushed.filter_map(|id| {
            let motion = world.motion(*id)?;
            let props = Vec::new();
            Some((*id, Kept { motion, props }))
        });
        let ids = world.party.predicted.iter();
        ids.filter_map(|id| {
            let motion = world.motion(*id)?;
            let props = scripts.with_replicated(*id, |keys| {
                let keys = keys.keys();
                keys.map(|key| (Rc::from(key.as_str()), world.property(*id, key)))
                    .collect()
            });
            let props = props.unwrap_or_default();
            Some((*id, Kept { motion, props }))
        })
        .chain(pushed)
        .collect()
    }

    /// Lets what the player is about to push fall here, and gives back to the server what is far
    /// away again.
    fn reach_out(
        &mut self,
        world: &mut World,
        scripts: &ScriptRuntime,
        step: Step,
    ) -> Result<(), String> {
        self.pushed.retain(|id, _| world.exists(*id));
        let view = self.clock.view;
        let change = reach_out(world, scripts, &self.known, &mut self.pushed, view);
        for (id, speed, touched) in change.new {
            let local = world.entities.get(id).map(Entity::local);
            let Some(local) = local else {
                continue;
            };
            let body = MotionBody::Loose {
                velocity: speed,
                spin: Vec3::ZERO,
                pedals: self.known.get(&id).and_then(|known| known.pedals),
                rolls: None,
            };
            let from = Motion { local, body };
            world.let_fall(id, true)?;
            world.set_motion(id, &from)?;
            self.pushed.insert(id, Pushed::new(step, from, touched));
            // It goes on as it did, if it moves.
            self.words.remove(&id);
        }
        for id in &change.settled {
            self.rest_exactly(world, *id)?;
        }
        let silent = |id: &EntityId, pushed: &Pushed| {
            let word = self.words.get(id).map_or(0, |word| word.step);
            self.newest > word.max(pushed.since) + PUSHED_SILENCE
        };
        let over: Vec<EntityId> = (self.pushed.iter())
            .filter(|(id, pushed)| {
                let settled = change.settled.contains(id);
                (settled && change.far.contains(id))
                    || (!settled && silent(id, pushed))
                    || !world.is_free(**id)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in over {
            self.let_go(world, id)?;
        }
        Ok(())
    }

    /// What came to rest here as at the server, but not in quite the same place, slides there.
    fn rest_exactly(&self, world: &mut World, id: EntityId) -> Result<(), String> {
        let view = self.clock.view;
        let there = self.known.get(&id).map(|known| known.place(view));
        let entity = world.entities.get(id);
        let (Some(there), Some(entity)) = (there, entity) else {
            return Ok(());
        };
        let here = entity.local();
        let off = (here.translation - there.translation).length();
        let turned = here.rotation.angular_distance(there.rotation);
        if world.bodies.is_awake(id) || off <= REST_CLOSE && turned <= REST_TURNED {
            return Ok(());
        }
        let drawn = entity.drawn(1.0);
        let body = MotionBody::Loose {
            velocity: Vec3::ZERO,
            spin: Vec3::ZERO,
            pedals: None,
            rolls: None,
        };
        world.set_motion(id, &Motion { local: there, body })?;
        slide(world, id, drawn, SLIDE);
        Ok(())
    }

    /// Something is shown as the server says again.
    fn let_go(&mut self, world: &mut World, id: EntityId) -> Result<(), String> {
        self.pushed.remove(&id);
        self.words.remove(&id);
        let drawn = world.entities.get(id).map(|entity| entity.drawn(1.0));
        world.let_fall(id, false)?;
        let place = match self.known.get_mut(&id) {
            Some(known) => {
                known.busy = true;
                known.place_here(self.clock.view)
            }
            None => world.entities.get(id).map(Entity::start),
        };
        if let Some(place) = place {
            world.put_as_told(id, place, true);
        }
        if let Some(drawn) = drawn {
            let far = is_rival(world, id);
            slide(world, id, drawn, if far { SLIDE_FAR } else { SLIDE });
        }
        Ok(())
    }

    /// Compares what the server says about own entities with what they did here, and plays the
    /// steps since then again if it differs.
    fn compare(&mut self, world: &mut World, scripts: &mut ScriptRuntime) -> Result<(), String> {
        let me = world.party.me;
        let mut began = false;
        let mut met = Vec::new();
        for id in self.words.keys().copied().collect::<Vec<_>>() {
            let own = world.exists(id) && world.owner(id) == me && scripts.has_control(id);
            let falls = world
                .entities
                .get(id)
                .and_then(|e| e.components.collider.as_ref());
            let falls = falls.is_some_and(|c| matches!(c.body, Body::Dynamic { .. }));
            // Something limp, carried or in a cutscene only goes where the server says, and so does
            // what falls and is held by a joint.
            let elsewhere = world.is_limp(id) || world.is_carried(id) || world.sequences.is_led(id);
            let held = falls && !world.is_free(id);
            let ahead = own && !held && !elsewhere;
            let was_ahead = world.party.predicted.contains(&id);
            began |= ahead && !was_ahead;
            if ahead {
                // Somebody took the wheel of what they pushed before.
                self.pushed.remove(&id);
                world.party.pushed.remove(&id);
            }
            world.predict(id, ahead)?;
            if was_ahead && !ahead && world.exists(id) {
                self.fall_back(world, scripts, id)?;
            }
            if world.exists(id) && world.owner(id) != me && !self.pushed.contains_key(&id) {
                match is_rival(world, id) {
                    true => met.push(id),
                    false => drop(self.words.remove(&id)),
                }
            }
        }
        self.pushed.retain(|id, _| world.exists(*id));
        let own = world.party.predicted.iter();
        let mut ids: Vec<EntityId> = own.chain(self.pushed.keys()).copied().collect();
        let fresh = |id: &EntityId| self.words.get(id).filter(|word| word.fresh);
        let Some(step) = ids.iter().filter_map(fresh).map(|word| word.step).max() else {
            return Ok(());
        };
        // Others who drive near to the player are at the same time as the player from now on.
        met.retain(|id| self.words.get(id).is_some_and(|word| word.step == step));
        for id in &met {
            let (drawn, motion) = match (world.entities.get(*id), world.motion(*id)) {
                (Some(entity), Some(motion)) => (entity.drawn(1.0), motion),
                _ => continue,
            };
            world.let_fall(*id, true)?;
            world.entities.slide(*id, drawn, SLIDE_FAR);
            self.pushed
                .insert(*id, Pushed::new(self.clock.step, motion, true));
            ids.push(*id);
        }
        let frame = self.history.iter().position(|frame| frame.step == step);
        // Of the time before the first command there is nothing to compare.
        let early = self.history.front().is_some_and(|frame| step < frame.step);
        let mut wrong = Wrong {
            own: began || (frame.is_none() && !early),
            pushed: false,
            rival: !met.is_empty(),
        };
        let mut foreign = Vec::new();
        if let Some(frame) = frame.and_then(|index| self.history.get(index)) {
            self.report.compared += 1;
            for id in &ids {
                let Some(word) = self.words.get(id).filter(|word| word.step == step) else {
                    continue;
                };
                if let Some(pushed) = self.pushed.get(id) {
                    let kept = frame.kept.get(id).map_or(&pushed.from, |kept| &kept.motion);
                    if is_rival(world, *id) {
                        self.report.rivals_compared += 1;
                        wrong.rival |= !agrees_roughly(kept, &word.motion)
                            || rests_elsewhere(kept, &word.motion);
                        continue;
                    }
                    self.report.pushed_compared += 1;
                    if !agrees(kept, &word.motion) {
                        match pushed.touched {
                            true => wrong.pushed = true,
                            // Somebody else moves it. That looks best where they are shown.
                            false => foreign.push(*id),
                        }
                    }
                    continue;
                }
                let same = frame.kept.get(id).is_some_and(|kept| {
                    agrees(&kept.motion, &word.motion)
                        && !rests_elsewhere(&kept.motion, &word.motion)
                        && self.props_agree(world, *id, &kept.props, &word.state)
                });
                wrong.own |= !same;
            }
        }
        for id in &foreign {
            self.let_go(world, *id)?;
        }
        ids.retain(|id| !foreign.contains(id));
        if wrong.own || wrong.pushed || wrong.rival {
            self.play_again(world, scripts, &ids, step, frame)?;
            self.report.corrections += u64::from(wrong.own && !began);
            self.report.pushed_corrections += u64::from(wrong.pushed);
            self.report.rivals_corrections += u64::from(wrong.rival && met.is_empty());
        }
        for word in self.words.values_mut() {
            word.fresh = false;
        }
        while take_first(&mut self.history, |frame| frame.step < step).is_some() {}
        Ok(())
    }

    /// Something is not steered here any more, so it goes back to what the server says.
    fn fall_back(
        &self,
        world: &mut World,
        scripts: &mut ScriptRuntime,
        id: EntityId,
    ) -> Result<(), String> {
        let Some(known) = self.known.get(&id) else {
            return Ok(());
        };
        world.put_as_told(id, known.place(self.clock.view), true);
        let state = known.around(self.clock.view).0;
        let keys = scripts.with_replicated(id, |keys| keys.keys().cloned().collect::<Vec<_>>());
        for key in keys.unwrap_or_default() {
            let value = self.value(world, id, &key, state);
            let old = world.property(id, &key);
            if old != value {
                world.set_property(id, &key, value)?;
                scripts.value_changed(id, key, old);
            }
        }
        Ok(())
    }

    /// What a state says that a head or a hand follows.
    fn goal(&self, state: &EntityState, name: &str) -> Option<Goal> {
        let find = |kind: GraphKind| {
            state.props.iter().find_map(|(number, prop)| {
                let key = GraphKey::parse(self.names.get(number)?)?;
                let same = key.kind == kind && key.name == name;
                prop.value.as_deref().filter(|_| same)
            })
        };
        let goal = goals::from_value(find(GraphKind::Goal)?, find(GraphKind::GoalPlace))?;
        // It goes by what it is and not by what it is called.
        (goal.how.key() == name).then_some(goal)
    }

    /// The value that a state gives a property.
    fn value(
        &self,
        world: &World,
        id: EntityId,
        key: &str,
        state: &EntityState,
    ) -> Option<ScriptValue> {
        let prop = state
            .props
            .iter()
            .find(|(name, _)| self.names.get(name).is_some_and(|name| **name == *key));
        match prop {
            Some((_, Prop { value, .. })) => value.as_deref().cloned(),
            None => {
                let entity = world.entities.get(id)?;
                entity.components.properties.get(key).map(ScriptValue::from)
            }
        }
    }

    fn props_agree(
        &self,
        world: &World,
        id: EntityId,
        kept: &[(Rc<str>, Option<ScriptValue>)],
        state: &EntityState,
    ) -> bool {
        let mut kept = kept.iter();
        kept.all(|(key, value)| *value == self.value(world, id, key, state))
    }

    /// Puts own entities where the server saw them after `step` and plays the steps since then.
    fn play_again(
        &mut self,
        world: &mut World,
        scripts: &mut ScriptRuntime,
        ids: &[EntityId],
        step: Step,
        frame: Option<usize>,
    ) -> Result<(), String> {
        // Where each is, and where it is drawn.
        let place = |id: &EntityId| {
            let entity = world.entities.get(*id)?;
            let usual = match is_rival(world, *id) {
                true => SLIDE_RIVAL,
                false => SLIDE,
            };
            let kept = world.entities.slides(*id).max(usual);
            Some((entity.world().translation, entity.drawn(1.0), kept))
        };
        let before: Vec<Option<(Vec3, Transform, f32)>> = ids.iter().map(place).collect();
        let props = self.keep(world, scripts);

        // The others go back to where they were at that time, if they are near enough to matter.
        let first = frame.map_or(0, |index| index + 1);
        let view = frame
            .and_then(|index| self.history.get(index))
            .map(|frame| frame.view);
        let near = self.near(world, ids, view);
        for id in &near {
            let known = view.zip(self.known.get(id));
            if let Some(place) = known.and_then(|(view, known)| known.place_here(view)) {
                world.put_as_told(*id, place, true);
            }
        }
        let mut waiting = Vec::new();
        for id in ids {
            let word = self.words.get(id).filter(|word| word.step == step);
            if let Some(word) = word {
                let keys: Vec<Rc<str>> = props
                    .get(id)
                    .into_iter()
                    .flat_map(|kept| kept.props.iter().map(|(key, _)| key.clone()))
                    .collect();
                for key in keys {
                    let value = self.value(world, *id, &key, &word.state);
                    world.set_property(*id, &key, value)?;
                }
                if let Err(why) = world.set_motion(*id, &word.motion) {
                    world.complain(&format!("entity {id} cannot move like that: {why}"));
                }
            } else if let Some(kept) = frame
                .and_then(|index| self.history.get(index))
                .and_then(|frame| frame.kept.get(id))
            {
                world.set_motion(*id, &kept.motion)?;
            } else if let Some(pushed) = self.pushed.get(id) {
                // It did not fall here yet.
                world.set_motion(*id, &pushed.from)?;
                waiting.push((*id, pushed.clone()));
            }
        }

        let mut loose = world.bodies.loose();
        loose.retain(|(id, _)| !ids.contains(id));
        let mut again: VecDeque<Frame> = self.history.split_off(first.min(self.history.len()));
        // Before the first command arrived, the server went on without any.
        let begin = again.iter().map(|frame| frame.step).find(|at| *at > step);
        for missing in step + 1..begin.unwrap_or(0) {
            let nothing = Steering {
                places: self.places.clone(),
                ..Steering::default()
            };
            self.control(world, scripts, missing, &nothing, true)?;
            world.simulate()?;
            self.report.replayed += 1;
        }
        for frame in &mut again {
            if frame.step <= step {
                continue;
            }
            world.party.said.clone_from(&frame.said);
            self.control(world, scripts, frame.step, &frame.steering, true)?;
            for id in &near {
                let known = self.known.get(id);
                if let Some(place) = known.and_then(|known| known.place_here(frame.view)) {
                    world.put_as_told(*id, place, false);
                }
            }
            for (id, pushed) in &waiting {
                if frame.step <= pushed.since {
                    world.set_motion(*id, &pushed.from)?;
                }
            }
            world.simulate()?;
            frame.kept = self.keep(world, scripts);
            self.report.replayed += 1;
        }
        world.party.said.clear();
        self.history.append(&mut again);
        world.bodies.put_back(&loose)?;
        for id in &near {
            // They are where they were before, and nobody sees the way there again.
            world.entities.arrive(*id);
        }

        for (id, before) in ids.iter().zip(before) {
            // Drawn where it was, and from there it slides to where it should be.
            let now = world
                .entities
                .get(*id)
                .map(|entity| entity.world().translation);
            world.entities.arrive(*id);
            if let (Some((before, drawn, kept)), Some(now)) = (before, now) {
                let length = f64::from((before - now).length());
                let report = &mut self.report;
                let (sum, worst) = match self.pushed.contains_key(id) {
                    true if is_rival(world, *id) => {
                        (&mut report.rivals_corrected, &mut report.rivals_worst)
                    }
                    true => (&mut report.pushed_corrected, &mut report.pushed_worst),
                    false => (&mut report.corrected, &mut report.worst),
                };
                if kept < SLIDE_FAR {
                    *sum += length;
                    *worst = worst.max(length);
                }
                slide(world, *id, drawn, kept);
            }
        }
        for (id, kept) in props {
            for (key, old) in kept.props {
                if world.property(id, &key) != old {
                    scripts.value_changed(id, key.to_string(), old);
                }
            }
        }
        Ok(())
    }

    /// Things with a collider that others move, near to something of the own player.
    fn near(&self, world: &World, ids: &[EntityId], view: Option<f64>) -> Vec<EntityId> {
        let Some(view) = view else {
            return Vec::new();
        };
        let place = |id: &EntityId| {
            let speed = world.bodies.velocity(*id).unwrap_or(Vec3::ZERO).length();
            let at = world.entities.get(*id)?.world().translation;
            Some((at, NEAR + speed * NEAR_AHEAD))
        };
        let places: Vec<(Vec3, f32)> = ids.iter().filter_map(place).collect();
        let known = self.known.iter().filter(|(id, known)| {
            let moved = known
                .samples
                .back()
                .is_some_and(|last| f64::from(last.step) > view);
            moved
                && !world.party.predicted.contains(id)
                && !self.pushed.contains_key(id)
                && world.bodies.kind(**id).is_some()
                && world.entities.get(**id).is_some_and(|entity| {
                    let at = entity.world().translation;
                    let mut places = places.iter();
                    entity.parent.is_none()
                        && places.any(|(place, reach)| (*place - at).length() < *reach)
                })
        });
        known.map(|(id, _)| *id).collect()
    }

    /// Shows the world of the server as it was at `view`.
    fn show(
        &mut self,
        world: &mut World,
        scripts: &mut ScriptRuntime,
        view: f64,
    ) -> Result<(), String> {
        world.looks.clock = view;
        let mut made = BTreeSet::new();
        // Packets that came in another order leave them out of order here, too.
        self.changes
            .make_contiguous()
            .sort_by_key(|(step, _)| *step);
        let due = |(step, _): &(Step, Change)| f64::from(*step) <= view;
        while let Some((_, change)) = take_first(&mut self.changes, due) {
            match change {
                Change::Make(root, entities) => {
                    remove(world, scripts, root);
                    let needs = needs_of(&entities);
                    self.held.insert(root, (entities, needs));
                }
                Change::Remove(root) => {
                    // It may be on its way back already.
                    self.held.remove(&root);
                    remove(world, scripts, root);
                    if let Some(group) = world.level.map.group(root) {
                        world.stream.lay_down(root, group.home);
                    }
                }
            }
        }

        for root in self.held.keys().copied().collect::<Vec<_>>() {
            let ready = |(_, needs): &(_, Vec<Need>)| world.files_ready(needs);
            match self.held.get(&root).map_or(Ok(false), ready) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    // The game goes on without it.
                    world.log(game_script::LogLevel::Error, &error);
                    self.held.remove(&root);
                    continue;
                }
            }
            if let Some((entities, _)) = self.held.remove(&root) {
                made.extend(entities.iter().map(|entity| entity.id));
                start_scripts(scripts, world.add(entities)?);
                world.stream.pick_up(root);
            }
        }
        world.stream.held = self.held.len();

        let ahead = world.party.predicted.iter().chain(self.pushed.keys());
        let wheels = ahead.flat_map(|id| world.bodies.vehicles.wheels(*id));
        let wheels: BTreeSet<EntityId> = wheels.copied().collect();
        let mut moved: Vec<(usize, EntityId, Transform, bool)> = Vec::new();
        let mut told: Vec<(EntityId, Rc<EntityState>, Rc<EntityState>)> = Vec::new();
        let mut parts = Vec::new();
        let mut limbs = Vec::new();
        for (id, known) in &mut self.known {
            let new = made.contains(id);
            if !known.busy && !new || !world.exists(*id) {
                continue;
            }
            let state = known.around(view).0.clone();
            if !Rc::ptr_eq(&state, &known.shown) || new {
                let before = if new {
                    known.start.clone()
                } else {
                    known.shown.clone()
                };
                told.push((*id, before, state.clone()));
            }
            if new {
                known.shown = known.start.clone();
            }
            parts.extend(known.parts(view).map(|parts| (*id, parts)));
            limbs.extend(known.limbs(view).map(|limbs| (*id, limbs)));
            // What a cutscene leads goes where this computer works it out.
            let ours =
                self.pushed.contains_key(id) || wheels.contains(id) || world.sequences.is_led(*id);
            if !world.party.predicted.contains(id) && !ours {
                let place = known.place(view);
                let old = world.entities.get(*id).map(Entity::local);
                let leap =
                    old.is_none_or(|old| (old.translation - place.translation).length() > LEAP);
                let same = known.shown.place == state.place
                    && known
                        .around(view)
                        .1
                        .is_none_or(|(next, _)| next.place == state.place);
                // It is put next to something else then.
                let tied = known.shown.tie != state.tie;
                if !same || new || tied {
                    moved.push((world.depth(*id), *id, place, leap || new || tied));
                }
            }
            known.shown = state;
            let end = known.samples.back().map(|sample| f64::from(sample.step));
            known.busy = end.is_some_and(|end| end + TRAIL > view);
            while known
                .samples
                .get(1)
                .is_some_and(|sample| f64::from(sample.step) < view - TRAIL)
            {
                known.samples.pop_front();
            }
        }
        let mut up = Vec::new();
        for (id, before, now) in told {
            self.tell_world(world, scripts, id, &before, &now)?;
            if let Some(slack) = now.slack.as_ref().filter(|_| now.slack != before.slack) {
                let late = self.clock.view - f64::from(slack.since);
                match slack.is_limp() {
                    true => world.fall_as_told(id, late > NEWS_STAYS),
                    false => up.push((id, slack.blend())),
                }
            }
        }
        for id in world.sequences.take_freed() {
            if let Some(known) = self.known.get(&id).filter(|_| world.exists(id)) {
                moved.push((world.depth(id), id, known.place(view), true));
            }
        }
        moved.sort_by_key(|(depth, id, _, _)| (*depth, *id));
        for (_, id, place, jump) in moved {
            world.put_as_told(id, place, jump);
        }
        for (id, parts) in parts {
            world.bodies.guide(id, &parts)?;
        }
        for (id, limbs) in limbs {
            world.bodies.guide_limbs(id, &limbs)?;
        }
        // Where they stand up is known by now.
        for (id, blend) in up {
            world.rise(id, blend)?;
        }
        Ok(())
    }

    /// Everything about an entity but its place.
    fn tell_world(
        &mut self,
        world: &mut World,
        scripts: &mut ScriptRuntime,
        id: EntityId,
        before: &EntityState,
        now: &EntityState,
    ) -> Result<(), String> {
        if now.owner != before.owner {
            match now.owner {
                Some(owner) => world.party.owners.insert(id, owner),
                None => world.party.owners.remove(&id),
            };
        }
        // Own ones have the newest properties already.
        let ahead = world.party.predicted.contains(&id);
        if now.props != before.props {
            let names: BTreeSet<u16> = (before.props.keys())
                .chain(now.props.keys())
                .copied()
                .collect();
            let mut goals = BTreeSet::new();
            for name in names {
                if before.props.get(&name) == now.props.get(&name) {
                    continue;
                }
                let Some(key) = self.names.get(&name).map(ToString::to_string) else {
                    continue;
                };
                if let Some(graph) = GraphKey::parse(&key) {
                    if matches!(graph.kind, GraphKind::Goal | GraphKind::GoalPlace) {
                        if !(ahead && graph.steered) {
                            goals.insert(graph.name.to_owned());
                        }
                        continue;
                    }
                    let given = now.props.get(&name).and_then(|prop| prop.value.as_deref());
                    let value = match given {
                        // Somebody who comes later has not missed anything.
                        Some(ScriptValue::Number(step)) if graph.kind == GraphKind::Trigger => {
                            let late = (self.clock.view - step) * STEP;
                            (late < TRIGGER_WAITS).then_some(GraphValue::Trigger)
                        }
                        Some(ScriptValue::Number(value)) => Some(GraphValue::Number(*value)),
                        Some(ScriptValue::Bool(value)) => Some(GraphValue::Switch(*value)),
                        _ => None,
                    };
                    if let Some(value) = value.filter(|_| !(ahead && graph.steered)) {
                        world.set_graph_value(id, graph.name, value, false)?;
                    }
                    continue;
                }
                if ahead {
                    continue;
                }
                let value = self.value(world, id, &key, now);
                let old = world.property(id, &key);
                if old != value {
                    world.set_property(id, &key, value)?;
                    scripts.value_changed(id, key, old);
                }
            }
            for name in goals {
                match self.goal(now, &name) {
                    Some(goal) => world.goal_as_told(id, goal, false, false),
                    None => world.end_goal_as_told(id, &name),
                }
            }
        }
        if let Some(clip) = now
            .clip
            .filter(|clip| Some(*clip) != before.clip && !(ahead && clip.steered))
        {
            let name = self.names.get(&clip.name).map(ToString::to_string);
            let request = AnimationRequest {
                clip: name.filter(|name| !name.is_empty()),
                looping: clip.looping,
                speed: clip.speed,
                blend: clip.blend,
                everyone: false,
            };
            world.play_animation(id, request)?;
            let late = (self.clock.view - f64::from(clip.start)).max(0.0) * STEP;
            if let Some(animation) = world.animations.get_mut(&id) {
                animation.advance(late);
            }
        }
        if now.scene != before.scene {
            world.sequence_as_told(id, now.scene.as_deref(), self.clock.view);
        }
        if now.tie != before.tie {
            if self.pushed.contains_key(&id) {
                self.let_go(world, id)?;
            }
            world.tie_as_told(id, now.tie.as_deref(), now.place.transform());
        }
        if let Some(apart) = now.apart.as_ref().filter(|_| now.apart != before.apart) {
            if self.pushed.contains_key(&id) {
                // Its parts go where the server says.
                self.let_go(world, id)?;
            }
            let late = self.clock.view - f64::from(apart.since);
            world.come_apart_as_told(id, apart, before.apart.as_deref(), late > NEWS_STAYS)?;
        }
        for gone in now.missing.difference(&before.missing) {
            remove(world, scripts, *gone);
            self.known.remove(gone);
        }
        Ok(())
    }

    /// Hands over calls whose entity is here, and sounds and effects whose time has come.
    fn deliver(&mut self, world: &mut World, scripts: &mut ScriptRuntime) {
        let now = self.steps();
        let me = world.party.me;
        self.calls.retain(|(since, call)| {
            if !world.exists(call.entity) || scripts.is_waiting(call.entity) {
                return now - since < CALL_WAITS;
            }
            // What the script does not know is a mistake in the script, which the server runs too.
            if let Err(why) = scripts.receive_call(call.clone(), 0, me) {
                world.log(game_script::LogLevel::Warning, &why);
            }
            false
        });
        let view = self.clock.view;
        // What a sound or an effect hung on may have gone out of sight. If it goes on, it waits for
        // that to be back.
        let waiting = &mut self.sounds;
        self.loops.retain(|_, (line, _)| {
            let here = line.request.on.is_none_or(|entity| world.exists(entity));
            if !here {
                waiting.push(line.clone());
            }
            here
        });
        for line in std::mem::take(&mut self.sounds) {
            let here = line.request.on.is_none_or(|entity| world.exists(entity));
            if f64::from(line.step) > view || (line.is_loop && !here) {
                self.sounds.push(line);
                continue;
            }
            // The level has the same sounds, or the fingerprint would differ.
            let mut request = line.request.clone();
            request.everyone = false;
            // Otherwise it is heard where the server says that the entity was.
            request.on = request.on.filter(|_| here);
            if let Ok(here) = world.play_sound(request)
                && line.is_loop
            {
                self.loops.insert(line.handle, (line, here));
            }
        }
        self.decals.retain(|line| {
            let age = view - f64::from(line.step);
            // What it is on may still be out of sight. It shows up together with that.
            if age >= 0.0
                && let Some(loaded) = world.level.decals.get(&line.stuck.decal)
            {
                let (handle, stuck) = (line.handle, line.stuck.clone());
                world.decals.told(handle, loaded, stuck, age * STEP);
            }
            age < 0.0
        });
        let now = self
            .felled
            .iter()
            .take_while(|(step, _)| f64::from(*step) <= view);
        let now = now.count();
        for (_, place) in self.felled.drain(..now) {
            if world.planted.felled.len() < MAX_CLEARINGS
                && let Err(error) = world.clear_ground(place)
            {
                world.log(game_script::LogLevel::Error, &format!("plants: {error}"));
            }
        }
        self.blows.retain(|line| {
            let waits = f64::from(line.step) > view;
            // Whoever is not here yet is over it when they come.
            if !waits && world.exists(line.entity) {
                world.sway_as_told(line.entity, &line.blow);
            }
            waits
        });
        let waiting = &mut self.effects;
        self.fires.retain(|_, (line, _)| {
            let entity = line.request.entity;
            let here = entity.is_none_or(|entity| world.exists(entity));
            if !here {
                // Changes to it come after it.
                waiting.insert(0, line.clone());
            }
            here
        });
        for line in std::mem::take(&mut self.effects) {
            let here = (line.request.entity).is_none_or(|entity| world.exists(entity));
            if f64::from(line.step) > view || !here {
                if f64::from(line.step) <= view {
                    // What it was like before does not matter any more.
                    self.effects.retain(|old| old.handle != line.handle);
                }
                // The entity may be on its way. What does not go on is over soon.
                if line.goes_on || f64::from(line.step) + CALL_WAITS > view {
                    self.effects.push(line);
                }
                continue;
            }
            if let Some((old, here)) = self.fires.get_mut(&line.handle) {
                world.effects.tune(*here, &change_to(&line.request));
                *old = line;
                continue;
            }
            if let Ok(here) = world.play_effect(line.request.clone())
                && line.goes_on
            {
                self.fires.insert(line.handle, (line, here));
            }
        }
    }

    /// Calls made until now belong to the command of `step`, because the player saw the same as when
    /// deciding on that.
    fn collect_calls(&mut self, world: &mut World, step: Step) {
        let calls = std::mem::take(&mut world.party.news.calls);
        self.said.extend(calls.into_iter().map(|call| (step, call)));
    }

    /// Sends the newest commands, and those before that the server may not have.
    fn send(&mut self) {
        let newest = self.clock.step;
        self.left_at.push_back((newest, self.steps()));
        if self.left_at.len() > HISTORY {
            self.left_at.pop_front();
        }
        let has = self.has;
        let frames = self.history.iter().rev();
        let missing = frames
            .take_while(|frame| frame.step > has)
            .take(MAX_COMMANDS);
        let mut list: Vec<Command> = missing.map(|frame| (*frame.steering.now).clone()).collect();
        list.reverse();
        let behind = f64::from(newest) - self.drawn;
        let commands = Commands {
            round: self.round,
            seen: self.seen,
            mask: self.mask,
            newest,
            behind: behind as f32,
            list,
        };
        let bytes = commands.write(self.actions.len());
        let _ = self.endpoint.send(self.server, Channel::Unreliable, &bytes);
        for (step, new) in std::mem::take(&mut self.said) {
            let message = FromPlayer::Call {
                round: self.round,
                step,
                call: new.call,
            };
            if new.reliable {
                self.tell(&message);
            } else {
                let mut out = start_loose(Loose::Message);
                out.raw(&message.write());
                let _ = self
                    .endpoint
                    .send(self.server, Channel::Unreliable, out.as_bytes());
            }
        }
    }

    /// A picture is made, `part` of the way from the step before to the last one. What the player
    /// does from now on is about that.
    pub fn draws(&mut self, part: f32) {
        let mut views = self.history.iter().rev().map(|frame| frame.view);
        let last = views.next().unwrap_or(self.clock.view);
        let before = views.next().unwrap_or(last);
        self.drawn = before + (last - before) * f64::from(part);
    }

    /// Repeats the goodbye to whoever has not heard it and goes on talking.
    pub fn fade(&mut self, now: Duration) {
        self.endpoint.update(now);
        self.endpoint.flush(now);
    }

    pub fn flush(&mut self, now: Duration) {
        self.now = now;
        self.endpoint.flush(now);
    }
}

/// Whether the outcome of a step here is as good as that of the server.
fn agrees(here: &Motion, there: &Motion) -> bool {
    let close = |a: Vec3, b: Vec3, most: f32| (a - b).length() <= most;
    if let (
        MotionBody::Loose { velocity, spin, .. },
        MotionBody::Loose {
            velocity: other_velocity,
            spin: other_spin,
            ..
        },
    ) = (&here.body, &there.body)
    {
        let turned = here.local.rotation.angular_distance(there.local.rotation);
        return turned <= PUSHED_TURNED
            && close(
                here.local.translation,
                there.local.translation,
                PUSHED_CLOSE,
            )
            && close(*velocity, *other_velocity, PUSHED_SLOW)
            && close(*spin, *other_spin, PUSHED_SPIN);
    }
    let turned = here.local.rotation.dot(there.local.rotation).abs() < 0.999_99;
    if turned || !close(here.local.scale, there.local.scale, 1e-4) {
        return false;
    }
    match (&here.body, &there.body) {
        (
            MotionBody::Character {
                motion: a,
                ride: ride_a,
            },
            MotionBody::Character {
                motion: b,
                ride: ride_b,
            },
        ) => {
            // Something that moves is at another place here, because it is shown later.
            let places = match (ride_a, ride_b) {
                (Some(ride_a), Some(ride_b)) if a.ground == b.ground => (*ride_a, *ride_b),
                _ => (a.position, b.position),
            };
            close(places.0, places.1, CLOSE)
                && close(a.walk, b.walk, SLOW)
                && a.grounded == b.grounded
                && (a.rise - b.rise).abs() <= SLOW
                && a.vertical == b.vertical
        }
        (MotionBody::Kinematic { velocity: a }, MotionBody::Kinematic { velocity: b }) => {
            close(here.local.translation, there.local.translation, CLOSE) && close(*a, *b, SLOW)
        }
        (MotionBody::None, MotionBody::None) => {
            close(here.local.translation, there.local.translation, CLOSE)
        }
        _ => false,
    }
}

/// Something is somewhere else now. It is drawn where it was and gets there soon.
fn slide(world: &mut World, id: EntityId, drawn: Transform, kept: f32) {
    let now = world.entities.get(id).map(Entity::world);
    let most = if kept < SLIDE_FAR { LEAP } else { LONG_LEAP };
    if now.is_some_and(|now| (drawn.translation - now.translation).length() <= most) {
        world.entities.slide(id, drawn, kept);
    }
}

/// Whether something came to rest here as at the server, but not in quite the same place. Nothing
/// moves it there any more.
fn rests_elsewhere(here: &Motion, there: &Motion) -> bool {
    let rests = |motion: &Motion| {
        matches!(motion.body, MotionBody::Loose { velocity, spin, .. }
            if velocity == Vec3::ZERO && spin == Vec3::ZERO)
    };
    let off = (here.local.translation - there.local.translation).length();
    let turned = here.local.rotation.angular_distance(there.local.rotation);
    rests(here) && rests(there) && (off > REST_CLOSE || turned > REST_TURNED)
}

/// Where somebody else drives is guessed from what they did last, which often is a little off.
fn agrees_roughly(here: &Motion, there: &Motion) -> bool {
    let close = |a: Vec3, b: Vec3, most: f32| (a - b).length() <= most;
    let (
        MotionBody::Loose { velocity, spin, .. },
        MotionBody::Loose {
            velocity: other_velocity,
            spin: other_spin,
            ..
        },
    ) = (&here.body, &there.body)
    else {
        return false;
    };
    let turned = here.local.rotation.angular_distance(there.local.rotation);
    turned <= PUSHED_TURNED
        && close(here.local.translation, there.local.translation, RIVAL_CLOSE)
        && close(*velocity, *other_velocity, RIVAL_SLOW)
        && close(*spin, *other_spin, RIVAL_SPIN)
}

fn remove(world: &mut World, scripts: &mut ScriptRuntime, id: EntityId) {
    if world.exists(id) {
        for id in world.subtree(id) {
            scripts.detach(id);
        }
        world.destroy(id);
    }
}

/// The outermost entity that something of the level belongs to, and where the level has it next to
/// its parent.
fn in_level(world: &World, id: EntityId) -> Option<(EntityId, Transform)> {
    let level = &world.level;
    let root = level.map.root_of(&level.document, id)?;
    let inside = level.document.resolve_one(entity_in_file(id)?).ok()?;
    let entity = inside.iter().find(|entity| entity.id == id)?;
    Some((root, entity.transform))
}

/// The entities of a group as they start.
fn make_group(world: &World, root: EntityId, prefab: Option<&str>) -> Option<Vec<ResolvedEntity>> {
    let level = &world.level;
    match prefab {
        Some(prefab) => copy_of(&level.document, root, prefab).ok(),
        None => {
            level.map.group(root)?;
            level.map.resolve(&level.document, root).ok()
        }
    }
}
