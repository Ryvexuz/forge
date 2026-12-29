//! The server's end: who plays, what they said, and what each of them has to see.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashSet, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use foundation::vec::Vec3;
use game_net::{
    BitReader, BitWriter, Channel, Config, Endpoint, Event, Link, PeerId, PublicKey, Reason,
};
use game_script::{
    Call, CallTarget, EntityId, GameHost as _, GraphValue, LevelRequest, LogLevel, PlayerId,
    PlayerInfo, ScriptRuntime, ScriptValue, Side,
};
use live_link::level_document::FIRST_RUNTIME_ENTITY_ID;

use super::super::effects::change_request;
use super::super::goals;
use super::super::input::InputMap;
use super::super::map::{Area, Cell, Home, cell_of};
use super::super::project::LoadedLevel;
use super::super::state::{STEP, World};
use super::super::table::{Loosely, Scatter};
use super::apart::Apart;
use super::party::{Acting, FIRST_PLAYER, NewMusic, Party, Sleep};
use super::past::{Past, Sight};
use super::settings::NetSettings;
use super::slack::Slack;
use super::state::{
    Clip, EntityState, GraphKey, GraphKind, NameBook, NameWriter, Place, Prop, Seen, Step,
    write_id, write_motion, write_state,
};
use super::wire::{
    BlowLine, Command, Commands, DecalLine, EffectLine, FromPlayer, FromServer, Identity, Loose,
    MusicLine, PlayerLine, SnapshotHead, SoundLine, Steering, VERSION, clean_name, read_loose,
    start_loose, write_args,
};
use super::{HostOptions, fingerprint, take_first};

/// Whoever connects has this long to say who they are.
const HELLO_TIME: Duration = Duration::from_secs(5);
/// Between two lists of all players, for their pings.
const PLAYERS_EVERY: Step = 120;
/// Cleared places in one message.
const CLEARINGS_AT_ONCE: usize = 500;
/// Commands for steps further ahead than this are not kept.
const MOST_AHEAD: Step = 128;
/// Newest packets that may still be on their way when a later one has arrived.
const OUT_OF_ORDER: u32 = 3;
/// Packets that nobody has confirmed. Older ones count as lost.
const MOST_IN_FLIGHT: usize = 256;
/// Bytes that a packet costs on top of what is in it.
const PACKET_COST: f32 = 60.0;
/// Calls of a player per second, over all entities.
const CALLS_PER_SECOND: f64 = 240.0;
/// Bytes of calls of a player that may wait for their step.
const MOST_WAITING: usize = 128 * 1024;
/// Refused calls and broken messages, after which a player has to go. One is forgiven per second.
const MOST_STRIKES: f64 = 60.0;
/// Something that was seen stays until it is this much further away than what is just out of sight.
const STAY: f32 = 1.1;
/// Width of the squares in which groups are looked up, in metres.
const CELL: f32 = 64.0;
/// Distance at which entities count half as much as very near ones.
const HALF_WEIGHT: f32 = 20.0;
/// A player hears in every snapshot how things move that fall and are this near, in metres, or this
/// near to one that does, or still move and are not this far. The player's computer lets fewer of
/// them fall by itself, so what it needs to compare is always there.
const TOLD_NEAR: f32 = 4.0;
const TOLD_BESIDE: f32 = 1.0;
/// In seconds of its own speed.
const TOLD_AHEAD: f32 = 0.5;
const PUSHED_FAR: f32 = 40.0;
const MOST_PUSHED: usize = 32;
/// Whoever drives sees the cars of others this near ahead of the server like their own, in metres
/// and up to so many. One that they see like that stays so until it is a little further away.
const RIVAL_NEAR: f32 = 60.0;
const RIVAL_STAYS: f32 = 80.0;
const MOST_RIVALS: usize = 12;
/// How often more a full snapshot is looked through for something small that still fits.
const TRY_SMALLER: usize = 8;

/// Somebody who plays or may come back.
struct Seat {
    identity: Identity,
    peer: Option<PeerId>,
    /// When the connection broke.
    left: Duration,
    /// The round in which scripts have heard of the player.
    joined: Option<u32>,
}

/// An entity that is not, or no longer, as the level file or prefab has it.
struct Tracked {
    state: Rc<EntityState>,
    /// The step in which it began to change, if it has changed in every step since.
    since: Step,
    changed: Step,
    /// The step in which players last had to hear of it anew: it changed, or its owner did.
    touched: Step,
    /// The outermost entity it belongs to.
    root: EntityId,
    /// Whether every player has that from the start.
    fixed: bool,
    /// Whoever owns it or what it hangs on.
    owner: Option<PlayerId>,
    /// `control` moves it, so its owner predicts it.
    steered: bool,
    /// It falls and nothing but physics moves it, so whoever pushes it can foresee where it goes.
    loose: bool,
    at: Vec3,
}

/// Everything that hangs on one outermost entity. It is sent and taken away together.
struct Group {
    prefab: Option<u16>,
    alive: bool,
    missing: BTreeSet<EntityId>,
    /// Where the level has it.
    home: Option<Home>,
}

/// The outermost entities of groups by where they are, to find those near a player.
#[derive(Default)]
struct Near {
    cells: BTreeMap<Cell, BTreeSet<EntityId>>,
    of: Loosely<Cell>,
}

impl Near {
    fn put(&mut self, root: EntityId, cell: Option<Cell>) {
        let old = match cell {
            Some(cell) => self.of.insert(root, cell),
            None => self.of.remove(&root),
        };
        if old == cell {
            return;
        }
        if let Some(old) = old
            && let Some(all) = self.cells.get_mut(&old)
        {
            all.remove(&root);
            if all.is_empty() {
                self.cells.remove(&old);
            }
        }
        if let Some(cell) = cell {
            self.cells.entry(cell).or_default().insert(root);
        }
    }

    fn within(&self, reach: f32, eye: Vec3) -> impl Iterator<Item = EntityId> {
        let cells = Area::around(eye, reach).cells(CELL);
        cells
            .filter_map(|cell| self.cells.get(&cell))
            .flatten()
            .copied()
    }
}

/// What a client has of a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Presence {
    Here,
    /// Sent since this packet, but not confirmed.
    Coming(u32),
    /// Taken away since this packet, but not confirmed.
    Going(u32),
    Absent,
}

struct Sent {
    packet: u32,
    step: Step,
    state: Rc<EntityState>,
    owner: bool,
}

/// What a client has of an entity.
#[derive(Default)]
struct Known {
    /// The newest state that it has confirmed.
    base: Option<Sent>,
    flight: VecDeque<Sent>,
    /// Whether the newest one that was sent got lost.
    lost: bool,
    /// Grows while something waits to be sent.
    urgency: f32,
}

impl Known {
    /// Whether the newest that was sent is this very state.
    fn has(&self, state: &Rc<EntityState>, owner: bool) -> bool {
        let newest = self.flight.back().or(self.base.as_ref());
        newest.is_some_and(|sent| Rc::ptr_eq(&sent.state, state) && sent.owner == owner)
    }

    fn arrived(&mut self, packet: u32) {
        while let Some(sent) = take_first(&mut self.flight, |sent| sent.packet <= packet) {
            if sent.packet == packet {
                self.base = Some(sent);
            }
        }
    }

    fn got_lost(&mut self, packet: u32) {
        if self.flight.back().is_some_and(|sent| sent.packet == packet) {
            self.lost = true;
        }
        self.flight.retain(|sent| sent.packet != packet);
    }
}

/// Something that a player has to hear of, by how urgent it is. Among equals, the lower number
/// comes first.
struct Waiting(f32, EntityId);

impl Ord for Waiting {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.0.total_cmp(&other.0)).then(other.1.cmp(&self.1))
    }
}

impl PartialOrd for Waiting {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Waiting {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Waiting {}

/// What was in a packet that is not confirmed yet.
#[derive(Default)]
struct Packet {
    number: u32,
    entities: Vec<EntityId>,
    created: Vec<EntityId>,
    removed: Vec<EntityId>,
    names: Vec<u16>,
}

struct Guest {
    since: Duration,
    player: Option<PlayerId>,
    /// The round whose level is loaded.
    ready: Option<u32>,
    /// Number of the newest packet.
    number: u32,
    flight: VecDeque<Packet>,
    groups: Loosely<Presence>,
    known: Loosely<Known>,
    /// All that it may still have to hear of. Whatever else it can see, it has as it is now.
    open: HashSet<EntityId, Scatter>,
    /// The step of the last snapshot. What changed since then is not in `open` yet.
    looked: Option<Step>,
    names: BTreeSet<u16>,
    /// Bodies that the player pushes or may push soon. How they move is in every snapshot.
    pushed: BTreeSet<EntityId>,
    /// Cars that others drive near to that of the player. The same goes for them.
    rivals: BTreeSet<EntityId>,
    /// Groups of this level are there without being sent, unless they come and go.
    level: Rc<LoadedLevel>,
    commands: BTreeMap<Step, Command>,
    /// Calls for steps to come, with their size.
    waiting: VecDeque<(Step, usize, Call)>,
    last: Rc<Command>,
    before: Rc<Command>,
    /// The newest command, how early it was, and how far behind the player saw the others.
    newest: Step,
    margin: Option<i32>,
    behind: f32,
    /// Bytes that may be sent now.
    room: f32,
    strikes: f64,
    calls: f64,
    counted: Duration,
}

impl Guest {
    fn new(now: Duration, level: Rc<LoadedLevel>) -> Self {
        Self {
            since: now,
            level,
            player: None,
            ready: None,
            number: 0,
            flight: VecDeque::new(),
            groups: Loosely::default(),
            known: Loosely::default(),
            open: HashSet::default(),
            looked: None,
            names: BTreeSet::new(),
            pushed: BTreeSet::new(),
            rivals: BTreeSet::new(),
            commands: BTreeMap::new(),
            waiting: VecDeque::new(),
            last: Rc::default(),
            before: Rc::default(),
            newest: 0,
            margin: None,
            behind: 0.0,
            room: 0.0,
            strikes: 0.0,
            calls: CALLS_PER_SECOND,
            counted: now,
        }
    }

    fn forget_level(&mut self, next: Rc<LoadedLevel>) {
        self.level = next;
        self.ready = None;
        self.flight.clear();
        self.groups.clear();
        self.known.clear();
        self.open.clear();
        self.looked = None;
        // Clients forget them, too.
        self.names.clear();
        self.commands.clear();
        self.waiting.clear();
        self.last = Rc::default();
        self.before = Rc::default();
        self.newest = 0;
        self.margin = None;
    }

    fn presence(&self, root: EntityId) -> Presence {
        self.presence_of(root, || self.level.map.is_fixed(root))
    }

    /// The same where somebody knows whether the group is there from the start.
    fn presence_of(&self, root: EntityId, is_fixed: impl FnOnce() -> bool) -> Presence {
        let known = self.groups.get(&root).copied();
        known.unwrap_or_else(|| match is_fixed() {
            true => Presence::Here,
            false => Presence::Absent,
        })
    }

    /// Takes note of which packets have arrived.
    fn confirm(&mut self, seen: u32, mask: u32) {
        if seen > self.number {
            return;
        }
        let mut waiting = VecDeque::new();
        for packet in std::mem::take(&mut self.flight) {
            let age = seen.checked_sub(packet.number);
            let arrived = match age {
                Some(0) => true,
                Some(age @ 1..=32) => mask >> (age - 1) & 1 != 0,
                _ => false,
            };
            if arrived {
                for id in &packet.entities {
                    if let Some(known) = self.known.get_mut(id) {
                        known.arrived(packet.number);
                    }
                }
                for root in &packet.created {
                    if matches!(self.groups.get(root), Some(Presence::Coming(since)) if *since <= packet.number)
                    {
                        self.groups.insert(*root, Presence::Here);
                    }
                }
                for root in &packet.removed {
                    if matches!(self.groups.get(root), Some(Presence::Going(since)) if *since <= packet.number)
                    {
                        self.groups.insert(*root, Presence::Absent);
                    }
                }
                self.names.extend(packet.names);
            } else if age.is_some_and(|age| age > OUT_OF_ORDER) {
                self.lose(&packet);
            } else {
                waiting.push_back(packet);
            }
        }
        self.flight = waiting;
    }

    fn lose(&mut self, packet: &Packet) {
        for id in &packet.entities {
            if let Some(known) = self.known.get_mut(id) {
                known.got_lost(packet.number);
                self.open.insert(*id);
            }
        }
    }

    /// The command for a step. If it did not come in time, keys stay as they were, and what moves
    /// a mouse or wheel makes is over.
    fn command(&mut self, step: Step, movements: &[bool]) {
        while let Some(entry) = self.commands.first_entry()
            && *entry.key() < step
        {
            entry.remove();
        }
        self.before = self.last.clone();
        self.last = match self.commands.remove(&step) {
            Some(command) => Rc::new(command),
            None => {
                let mut command = (*self.last).clone();
                for (value, movement) in command.values.iter_mut().zip(movements) {
                    if *movement {
                        *value = 0;
                    }
                }
                Rc::new(command)
            }
        };
    }
}

pub struct Server {
    endpoint: Endpoint<Box<dyn Link>>,
    key: PublicKey,
    settings: NetSettings,
    guests: BTreeMap<PeerId, Guest>,
    seats: BTreeMap<PlayerId, Seat>,
    next_player: PlayerId,
    /// In the order of commands, and which of them come from the movement of a mouse or wheel.
    actions: Vec<String>,
    movements: Vec<bool>,
    places: Rc<BTreeMap<String, usize>>,
    names: NameBook,
    now: Duration,
    step: Step,
    round: u32,
    round_start: Step,
    level: FromServer,
    tracked: Loosely<Tracked>,
    /// Those of them that somebody drives, and those that their owner moves.
    driven: BTreeSet<EntityId>,
    steered: BTreeSet<EntityId>,
    /// Those that were touched in each of the last steps.
    touched: VecDeque<(Step, Vec<EntityId>)>,
    /// Those of them that belong to groups which every player has from the start.
    fixed: BTreeSet<EntityId>,
    /// Those of them that belong to another group, by its outermost entity.
    members: Loosely<BTreeSet<EntityId>>,
    /// All that come and go, and those from the start that lost something.
    groups: Loosely<Group>,
    /// Groups that count by distance alone. All others are in `special`.
    near: Near,
    special: BTreeSet<EntityId>,
    /// Groups that are gone, but not for everybody yet.
    ending: BTreeSet<EntityId>,
    /// How far away players see what has no rules of its own.
    reach: f32,
    layers: BTreeMap<String, bool>,
    /// Sounds that go on until they are stopped, for whoever joins later.
    loops: BTreeMap<u64, SoundLine>,
    /// Ongoing server-wide music, for whoever joins later.
    music: Option<MusicLine>,
    /// Global sound parameters & switch states set by the server, for late joiners.
    global_params: BTreeMap<String, f32>,
    global_states: BTreeMap<String, String>,
    /// Effects that go on in the same way, and who sees one of their own instead.
    effects: BTreeMap<u64, (EffectLine, Option<PlayerId>)>,
    outcome: Option<LevelRequest>,
    /// Properties that are too long to be sent were reported once.
    too_long: BTreeSet<(EntityId, String)>,
    players_due: Step,
}

/// What happened to a player since the last step.
enum Arrival {
    Joined(PlayerId),
    Left(PlayerId),
}

impl Server {
    /// Also returns the party that the world of a server starts with.
    pub fn new(
        options: HostOptions,
        settings: NetSettings,
        input: &InputMap,
    ) -> Result<(Self, Party), String> {
        let side = Side {
            server: true,
            shows: options.player.is_some(),
        };
        let name = clean_name(options.player.as_deref().unwrap_or_default());
        let party = Party::new(side, true, &name);
        let config = Config {
            // One more, who is told that there is no room.
            max_peers: settings.max_players + 4,
            min_send_rate: u64::from(settings.bytes_per_second) * 2,
            seed: options.seed,
            ..Config::default()
        };
        let endpoint = Endpoint::listen(options.link, &options.key, config);
        let endpoint = endpoint.map_err(|e| e.to_string())?;
        let actions: Vec<String> = input.actions().map(|(name, _)| name.to_owned()).collect();
        let places = actions.iter().cloned().zip(0..).collect();
        let movements = input.actions().map(|(_, bindings)| {
            let mut controls = bindings.iter().map(|binding| binding.control);
            controls.any(super::super::input::Control::is_movement)
        });
        let server = Self {
            endpoint,
            key: options.key.public(),
            settings,
            guests: BTreeMap::new(),
            seats: BTreeMap::new(),
            next_player: FIRST_PLAYER + 1,
            movements: movements.collect(),
            actions,
            places: Rc::new(places),
            names: NameBook::default(),
            now: Duration::ZERO,
            step: 0,
            round: 0,
            round_start: 0,
            level: FromServer::Players(Vec::new()),
            tracked: Loosely::default(),
            driven: BTreeSet::new(),
            steered: BTreeSet::new(),
            touched: VecDeque::new(),
            fixed: BTreeSet::new(),
            members: Loosely::default(),
            groups: Loosely::default(),
            near: Near::default(),
            special: BTreeSet::new(),
            ending: BTreeSet::new(),
            reach: settings.distance,
            layers: BTreeMap::new(),
            loops: BTreeMap::new(),
            music: None,
            global_params: BTreeMap::new(),
            global_states: BTreeMap::new(),
            effects: BTreeMap::new(),
            outcome: None,
            too_long: BTreeSet::new(),
            players_due: 0,
        };
        Ok((server, party))
    }

    pub fn address(&self) -> std::net::SocketAddr {
        self.endpoint.address()
    }

    pub fn most_players(&self) -> usize {
        self.settings.max_players
    }

    pub fn key(&self) -> PublicKey {
        self.key
    }

    pub fn past(&self) -> Past {
        let rewind = self.settings.rewind.as_secs_f64() * 60.0;
        Past::new(self.settings.interval(), rewind.round() as Step)
    }

    /// Seconds from the start of the level to the end of the current step.
    pub fn time(&self) -> f64 {
        f64::from(self.step - self.round_start) * STEP
    }

    pub fn stats(&self) -> game_net::PeerStats {
        let mut sum = game_net::PeerStats::default();
        for stats in self.guests.keys().filter_map(|p| self.endpoint.stats(*p)) {
            sum.round_trip = sum.round_trip.max(stats.round_trip);
            sum.packets_sent += stats.packets_sent;
            sum.packets_lost += stats.packets_lost;
            sum.bytes_sent += stats.bytes_sent;
            sum.bytes_received += stats.bytes_received;
        }
        sum
    }

    /// A level begins. Everybody has to load it.
    pub fn start_round(&mut self, world: &World) -> Result<(), String> {
        self.round += 1;
        self.round_start = self.step;
        self.tracked.clear();
        self.driven.clear();
        self.steered.clear();
        self.touched.clear();
        self.fixed.clear();
        self.members.clear();
        self.groups.clear();
        self.near = Near::default();
        self.special.clear();
        self.ending.clear();
        let parts = world.level.document.world.parts;
        let reach = parts.map_or(f32::INFINITY, |parts| parts.reach);
        self.reach = self.settings.distance.min(reach);
        self.layers = world.stream.layers.clone();
        self.loops.clear();
        self.music = None;
        self.global_params.clear();
        self.global_states.clear();
        self.effects.clear();
        self.too_long.clear();
        self.outcome = None;
        self.level = FromServer::Level {
            round: self.round,
            name: world.level.name.clone(),
            fingerprint: fingerprint(&world.level)?,
            start: self.round_start,
        };
        for seat in self.seats.values_mut() {
            seat.joined = None;
        }
        let peers: Vec<PeerId> = self.guests.keys().copied().collect();
        for peer in peers {
            if let Some(guest) = self.guests.get_mut(&peer) {
                guest.forget_level(world.level.clone());
                if guest.player.is_some() {
                    self.tell(peer, &self.level.clone());
                }
            }
        }
        Ok(())
    }

    fn tell(&mut self, peer: PeerId, message: &FromServer) {
        // Whoever is gone or does not keep up is reported by the next update.
        let _ = self
            .endpoint
            .send(peer, Channel::Reliable(0), &message.write());
    }

    fn tell_loosely(&mut self, peer: PeerId, message: &FromServer) {
        let mut out = start_loose(Loose::Message);
        out.raw(&message.write());
        let _ = self
            .endpoint
            .send(peer, Channel::Unreliable, out.as_bytes());
    }

    fn drop_guest(&mut self, peer: PeerId, why: &str) {
        self.endpoint.disconnect(self.now, peer, why);
        self.guests.remove(&peer);
    }

    /// Takes in what has arrived.
    pub fn receive(&mut self, now: Duration, world: &mut World, scripts: &mut ScriptRuntime) {
        self.now = now;
        let mut arrivals = Vec::new();
        for event in self.endpoint.update(now) {
            match event {
                Event::Connected { peer, .. } => {
                    self.guests
                        .insert(peer, Guest::new(now, world.level.clone()));
                }
                Event::Message {
                    peer,
                    channel,
                    data,
                } => {
                    let Some(guest) = self.guests.get_mut(&peer) else {
                        continue;
                    };
                    let since = (now.saturating_sub(guest.counted)).as_secs_f64();
                    guest.counted = now;
                    guest.strikes = (guest.strikes - since).max(0.0);
                    guest.calls = (guest.calls + since * CALLS_PER_SECOND).min(CALLS_PER_SECOND);
                    let result = match channel {
                        Channel::Reliable(_) => self.message(peer, &data, world, &mut arrivals),
                        Channel::Unreliable => self.loose(peer, &data, world, &mut arrivals),
                    };
                    if let Err(why) = result {
                        self.strike(peer, &why, world, &mut arrivals);
                    }
                }
                Event::Disconnected { peer, reason } => {
                    self.guests.remove(&peer);
                    let on_purpose = matches!(reason, Reason::Closed(_));
                    self.gone(peer, on_purpose, world, &mut arrivals);
                }
            }
        }
        let late: Vec<PeerId> = self
            .guests
            .iter()
            .filter(|(_, g)| g.player.is_none() && now.saturating_sub(g.since) > HELLO_TIME)
            .map(|(peer, _)| *peer)
            .collect();
        for peer in late {
            self.drop_guest(peer, "nothing was said");
        }
        self.give_up_seats(world, &mut arrivals);
        self.announce(arrivals, scripts);
    }

    fn announce(&mut self, arrivals: Vec<Arrival>, scripts: &mut ScriptRuntime) {
        for arrival in arrivals {
            match arrival {
                Arrival::Joined(player) => scripts.player_changed(player, true),
                Arrival::Left(player) => scripts.player_changed(player, false),
            }
            self.players_due = self.step;
        }
    }

    /// Somebody did what they may not do. Now and then that is a mistake or a message that crossed
    /// another one.
    fn strike(&mut self, peer: PeerId, why: &str, world: &mut World, arrivals: &mut Vec<Arrival>) {
        let Some(guest) = self.guests.get_mut(&peer) else {
            return;
        };
        guest.strikes += 1.0;
        if guest.strikes == 1.0 {
            let who = guest.player;
            let who = who.map_or("somebody".to_owned(), |player| format!("player {player}"));
            world.log(LogLevel::Warning, &format!("{who}: {why}"));
        }
        if guest.strikes > MOST_STRIKES {
            self.drop_guest(peer, "too many wrong messages");
            self.gone(peer, false, world, arrivals);
        }
    }

    /// The connection of a peer ended.
    fn gone(
        &mut self,
        peer: PeerId,
        on_purpose: bool,
        world: &mut World,
        arrivals: &mut Vec<Arrival>,
    ) {
        let seat = self.seats.iter_mut().find(|(_, s)| s.peer == Some(peer));
        let Some((&player, seat)) = seat else {
            return;
        };
        seat.peer = None;
        seat.left = self.now;
        world.party.sights.remove(&player);
        world.party.rivals.remove(&player);
        if let Some(info) = world.party.players.get_mut(&player) {
            info.connected = false;
        }
        self.players_due = self.step;
        if on_purpose {
            self.leave(player, world, arrivals);
        }
    }

    /// Players who did not come back in time.
    fn give_up_seats(&mut self, world: &mut World, arrivals: &mut Vec<Arrival>) {
        let over = |seat: &Seat| {
            seat.peer.is_none() && self.now.saturating_sub(seat.left) >= self.settings.rejoin
        };
        let over: Vec<PlayerId> = (self.seats.iter())
            .filter(|(_, seat)| over(seat))
            .map(|(player, _)| *player)
            .collect();
        for player in over {
            self.leave(player, world, arrivals);
        }
    }

    fn leave(&mut self, player: PlayerId, world: &mut World, arrivals: &mut Vec<Arrival>) {
        let seat = self.seats.remove(&player);
        world.party.players.remove(&player);
        let own = world.party.owners.iter();
        let own: Vec<EntityId> = (own.filter(|(_, owner)| **owner == player))
            .map(|(id, _)| *id)
            .collect();
        if seat.is_some_and(|seat| seat.joined == Some(self.round)) {
            arrivals.push(Arrival::Left(player));
        }
        // Scripts hear of it in the next step and can still tell whose it was by asking in
        // `on_player_left`, so the entities are given up only after that.
        world
            .party
            .leaving
            .extend(own.into_iter().map(|id| (id, player)));
    }

    fn message(
        &mut self,
        peer: PeerId,
        data: &[u8],
        world: &mut World,
        arrivals: &mut Vec<Arrival>,
    ) -> Result<(), String> {
        let message = FromPlayer::read(data).map_err(|e| e.to_string())?;
        let round = self.round;
        let Some(guest) = self.guests.get_mut(&peer) else {
            return Ok(());
        };
        match message {
            FromPlayer::Hello {
                version,
                name,
                identity,
            } => {
                if guest.player.is_some() {
                    return Err("it said hello twice".to_owned());
                }
                if version != VERSION {
                    let why = format!(
                        "this server runs version {VERSION} of the network protocol, not {version}"
                    );
                    self.drop_guest(peer, &why);
                    return Ok(());
                }
                self.welcome(peer, &name, identity, world);
            }
            FromPlayer::Ready { round: ready } => {
                let player = guest.player.ok_or("it is ready before it said hello")?;
                // It may have been on its way when the next level began.
                if ready != round || guest.ready == Some(round) {
                    return Ok(());
                }
                guest.ready = Some(round);
                if let Some(seat) = self.seats.get_mut(&player)
                    && seat.joined != Some(round)
                {
                    seat.joined = Some(round);
                    arrivals.push(Arrival::Joined(player));
                }
                for (name, value) in self.global_params.clone() {
                    self.tell(
                        peer,
                        &FromServer::SoundParam {
                            round,
                            handle: None,
                            name,
                            value,
                        },
                    );
                }
                for (name, value) in self.global_states.clone() {
                    self.tell(
                        peer,
                        &FromServer::SoundState {
                            round,
                            handle: None,
                            name,
                            value,
                        },
                    );
                }
                for line in self.loops.values().cloned().collect::<Vec<_>>() {
                    self.tell(peer, &FromServer::Sound(line));
                }
                if let Some(music) = self.music.clone() {
                    self.tell(peer, &FromServer::Music(music));
                }
                let effects = self.effects.values().map(|(line, _)| line.clone());
                for line in effects.collect::<Vec<_>>() {
                    self.tell(peer, &FromServer::Effect(line));
                }
                let marks = world.decals.for_everyone();
                let marks = marks.map(|(handle, stuck, age)| {
                    FromServer::Decal(DecalLine {
                        round,
                        handle,
                        step: self.step.saturating_sub((age / STEP).round() as Step),
                        stuck: stuck.clone(),
                    })
                });
                for mark in marks.collect::<Vec<_>>() {
                    self.tell(peer, &mark);
                }
                for places in world.planted.felled.chunks(CLEARINGS_AT_ONCE) {
                    let places = places.to_vec();
                    self.tell(
                        peer,
                        &FromServer::Clear {
                            round,
                            step: 0,
                            places,
                        },
                    );
                }
                if let Some(outcome) = self.outcome_message() {
                    self.tell(peer, &outcome);
                }
                if !self.layers.is_empty() {
                    self.tell(peer, &self.layers_message());
                }
            }
            FromPlayer::Call { round, step, call } => {
                guest.player.ok_or("it calls before it said hello")?;
                if round != self.round || guest.ready != Some(round) {
                    return Ok(());
                }
                if guest.calls < 1.0 {
                    return Err("it calls too often".to_owned());
                }
                guest.calls -= 1.0;
                let held: usize = guest.waiting.iter().map(|(_, bytes, _)| bytes).sum();
                if held + data.len() > MOST_WAITING {
                    return Err("it calls with too much at once".to_owned());
                }
                let step = step.min(self.step + MOST_AHEAD);
                guest.waiting.push_back((step, data.len(), call));
            }
        }
        Ok(())
    }

    fn loose(
        &mut self,
        peer: PeerId,
        data: &[u8],
        world: &mut World,
        arrivals: &mut Vec<Arrival>,
    ) -> Result<(), String> {
        let mut input = BitReader::new(data);
        match read_loose(&mut input).map_err(|e| e.to_string())? {
            Loose::Message => {
                let rest = input.raw(input.left() / 8).map_err(|e| e.to_string())?;
                match FromPlayer::read(&rest) {
                    Ok(FromPlayer::Call { .. }) => self.message(peer, &rest, world, arrivals),
                    _ => Err("a wrong message".to_owned()),
                }
            }
            Loose::Commands => {
                let commands = Commands::read(&mut input, self.actions.len());
                let commands = commands.map_err(|e| e.to_string())?;
                let next = self.step + 1;
                let Some(guest) = self.guests.get_mut(&peer) else {
                    return Ok(());
                };
                if guest.ready != Some(commands.round) {
                    return Ok(());
                }
                guest.confirm(commands.seen, commands.mask);
                if commands.newest > next + MOST_AHEAD {
                    // Its clock is off. It hears how much.
                    guest.newest = commands.newest;
                    guest.margin = Some((commands.newest - next) as i32);
                    return Ok(());
                }
                if commands.newest > guest.newest {
                    guest.newest = commands.newest;
                    let margin = i64::from(commands.newest) - i64::from(next);
                    let margin = margin.clamp(-10_000, 10_000) as i32;
                    guest.margin = Some(guest.margin.map_or(margin, |least| least.min(margin)));
                    guest.behind = commands.behind;
                }
                let count = commands.list.len() as Step;
                for (mut command, step) in
                    (commands.list.into_iter()).zip(commands.newest + 1 - count..)
                {
                    if step >= next {
                        command.limit(&self.movements);
                        guest.commands.entry(step).or_insert(command);
                    }
                }
                Ok(())
            }
            Loose::Snapshot => Err("a wrong message".to_owned()),
        }
    }

    fn welcome(&mut self, peer: PeerId, name: &str, who: Identity, world: &mut World) {
        let back = self.seats.iter().find(|(_, seat)| seat.identity == who);
        let back = back.map(|(player, _)| *player);
        let here = usize::from(world.party.me.is_some()) + self.seats.len();
        if back.is_none() && here >= self.settings.max_players {
            self.drop_guest(peer, "the server is full");
            return;
        }
        let player = back.unwrap_or_else(|| {
            self.next_player += 1;
            self.next_player - 1
        });
        let seat = self.seats.entry(player).or_insert(Seat {
            identity: who,
            peer: None,
            left: self.now,
            joined: None,
        });
        // Whoever starts the game again is back before the old connection has timed out.
        if let Some(old) = seat.peer.replace(peer) {
            self.drop_guest(old, "you joined again from somewhere else");
        }
        let info = PlayerInfo {
            name: clean_name(name),
            connected: true,
            ping: 0.0,
        };
        world.party.players.insert(player, info);
        if let Some(guest) = self.guests.get_mut(&peer) {
            guest.player = Some(player);
        }
        let welcome = FromServer::Welcome {
            player,
            interval: self.settings.interval() as u8,
            actions: self.actions.clone(),
        };
        self.tell(peer, &welcome);
        self.tell(peer, &self.level.clone());
        self.players_due = self.step;
    }

    /// Begins the next step: every player's command for it is the one that counts now.
    pub fn begin_step(&mut self, world: &mut World, scripts: &mut ScriptRuntime) {
        self.step += 1;
        world.party.step = self.step;
        let interval = self.settings.interval();
        for guest in self.guests.values_mut() {
            let Some(player) = guest.player.filter(|_| guest.ready == Some(self.round)) else {
                continue;
            };
            guest.command(self.step, &self.movements);
            let sight = Sight {
                step: f64::from(self.step) - f64::from(guest.behind),
                rest: rest_of(player, interval),
            };
            world.party.sights.insert(player, sight);
            (world.party.rivals).insert(player, guest.rivals.clone());
        }
        let mut arrivals = Vec::new();
        for (peer, player) in self.ready() {
            while let Some(guest) = self.guests.get_mut(&peer)
                && let Some((step, _, mut call)) =
                    take_first(&mut guest.waiting, |(step, _, _)| *step <= self.step)
            {
                let here = world.exists(call.entity) && !world.is_local(call.entity);
                let root = world.entities.outermost(call.entity);
                if !here || !matches!(guest.presence(root), Presence::Here | Presence::Coming(_)) {
                    // Destroyed in the meantime, most likely.
                    continue;
                }
                call.from = Some(player);
                call.late = self.step - step;
                let owner = world.owner(call.entity);
                let mut length = BitWriter::new();
                write_args(&mut length, &call.args);
                let taken = scripts.receive_call(call, length.len().div_ceil(8), owner);
                if let Err(why) = taken {
                    self.strike(peer, &why, world, &mut arrivals);
                }
            }
        }
        self.announce(arrivals, scripts);
    }

    /// Whose input steers something that belongs to `owner`.
    pub fn acting(&self, owner: Option<PlayerId>, me: Option<PlayerId>) -> Acting {
        let Some(player) = owner.filter(|owner| me != Some(*owner)) else {
            return if me.is_some() {
                Acting::Here
            } else {
                Acting::Nobody
            };
        };
        let peer = self.seats.get(&player).and_then(|seat| seat.peer);
        let guest = peer.and_then(|peer| self.guests.get(&peer));
        guest.map_or(Acting::Nobody, |guest| {
            let steering = Steering {
                places: self.places.clone(),
                now: guest.last.clone(),
                before: guest.before.clone(),
            };
            Acting::Player(player, steering)
        })
    }

    /// Ends a step: tells everybody what they have to know about it.
    pub fn end_step(&mut self, world: &mut World, scripts: &ScriptRuntime) {
        world.record_past(self.step);
        self.look(world, scripts);
        self.tell_news(world);
        self.tell_players(world);
        let interval = self.settings.interval();
        let peers: Vec<PeerId> = self.guests.keys().copied().collect();
        for peer in peers {
            let Some(mut guest) = self.guests.remove(&peer) else {
                continue;
            };
            if let Some(player) = guest.player
                && guest.ready == Some(self.round)
                && self.step % interval == rest_of(player, interval)
            {
                self.snapshot(peer, player, &mut guest, world);
            }
            self.guests.insert(peer, guest);
        }
        // Everybody knows that these are gone.
        let (guests, groups) = (&self.guests, &mut self.groups);
        self.ending.retain(|root| {
            let forgotten = |guest: &Guest| {
                guest.ready.is_none() || matches!(guest.presence(*root), Presence::Absent)
            };
            let over = guests.values().all(forgotten);
            if over {
                groups.remove(root);
            }
            !over
        });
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

    /// Everything that players can make grow: commands, calls that wait with their bytes, packets
    /// that nobody confirmed, and seats.
    #[cfg(test)]
    pub fn held(&self) -> [usize; 5] {
        let guests = || self.guests.values();
        [
            guests().map(|g| g.commands.len()).sum(),
            guests().map(|g| g.waiting.len()).sum(),
            guests().flat_map(|g| &g.waiting).map(|(_, n, _)| n).sum(),
            guests().map(|g| g.flight.len()).sum(),
            self.seats.len(),
        ]
    }

    /// Ends the game for everybody.
    pub fn close(&mut self, why: &str) {
        for peer in std::mem::take(&mut self.guests).into_keys() {
            self.endpoint.disconnect(self.now, peer, why);
        }
        self.endpoint.flush(self.now);
    }

    fn outcome_message(&self) -> Option<FromServer> {
        let (won, text) = match self.outcome.as_ref()? {
            LevelRequest::Win(text) => (true, text),
            LevelRequest::Lose(text) => (false, text),
            _ => return None,
        };
        Some(FromServer::Outcome {
            round: self.round,
            won,
            text: text.clone(),
        })
    }

    fn layers_message(&self) -> FromServer {
        let layers = self.layers.iter();
        FromServer::Layers {
            round: self.round,
            layers: layers.map(|(name, on)| (name.clone(), *on)).collect(),
        }
    }

    fn ready(&self) -> Vec<(PeerId, PlayerId)> {
        let guests = self.guests.iter();
        let ready = guests.filter(|(_, guest)| guest.ready == Some(self.round));
        ready
            .filter_map(|(peer, guest)| Some((*peer, guest.player?)))
            .collect()
    }

    /// Sends calls, sounds, effects and the end of the level.
    fn tell_news(&mut self, world: &mut World) {
        let ready = self.ready();
        for new in std::mem::take(&mut world.party.news.sounds) {
            let line = SoundLine {
                round: self.round,
                handle: new.handle,
                step: self.step,
                is_loop: new.is_loop,
                request: new.request,
            };
            let looping = line.is_loop;
            if looping {
                self.loops.insert(new.handle, line.clone());
            }
            let message = FromServer::Sound(line);
            for (peer, player) in &ready {
                if new.except == Some(*player) {
                    continue;
                }
                if looping {
                    self.tell(*peer, &message);
                } else {
                    self.tell_loosely(*peer, &message);
                }
            }
        }
        // What a sound hangs on may be gone, and the sound with it.
        for (handle, line) in &self.loops {
            if line.request.on.is_some_and(|id| !world.exists(id)) {
                world.party.news.silenced.push((*handle, None));
            }
        }
        for (handle, fade) in std::mem::take(&mut world.party.news.silenced) {
            if self.loops.remove(&handle).is_some() {
                let round = self.round;
                for (peer, _) in &ready {
                    self.tell(
                        *peer,
                        &FromServer::StopSound {
                            round,
                            handle,
                            fade,
                        },
                    );
                }
            }
        }
        for p in std::mem::take(&mut world.party.news.sound_params) {
            if let Some(h) = p.handle {
                if let Some(line) = self.loops.get_mut(&h) {
                    line.set_param(p.name.clone(), p.value);
                }
            } else {
                self.global_params.insert(p.name.clone(), p.value);
            }
            let message = FromServer::SoundParam {
                round: self.round,
                handle: p.handle,
                name: p.name,
                value: p.value,
            };
            for (peer, player) in &ready {
                if p.except == Some(*player) {
                    continue;
                }
                self.tell(*peer, &message);
            }
        }
        for st in std::mem::take(&mut world.party.news.sound_states) {
            if let Some(h) = st.handle {
                if let Some(line) = self.loops.get_mut(&h) {
                    line.set_state(st.name.clone(), st.value.clone());
                }
            } else {
                self.global_states.insert(st.name.clone(), st.value.clone());
            }
            let message = FromServer::SoundState {
                round: self.round,
                handle: st.handle,
                name: st.name,
                value: st.value,
            };
            for (peer, player) in &ready {
                if st.except == Some(*player) {
                    continue;
                }
                self.tell(*peer, &message);
            }
        }
        for music in std::mem::take(&mut world.party.news.music) {
            match music {
                NewMusic::Play(request) => {
                    let line = MusicLine {
                        round: self.round,
                        step: self.step,
                        request,
                    };
                    self.music = Some(line.clone());
                    let msg = FromServer::Music(line);
                    for (peer, _) in &ready {
                        self.tell(*peer, &msg);
                    }
                }
                NewMusic::Stop(fade) => {
                    self.music = None;
                    let msg = FromServer::StopMusic {
                        round: self.round,
                        fade,
                    };
                    for (peer, _) in &ready {
                        self.tell(*peer, &msg);
                    }
                }
            }
        }
        for request in std::mem::take(&mut world.party.news.stingers) {
            let msg = FromServer::Stinger {
                round: self.round,
                request,
            };
            for (peer, _) in &ready {
                self.tell(*peer, &msg);
            }
        }
        // What an effect hangs on may be gone, and the effect with it.
        for (handle, (line, _)) in &self.effects {
            let entity = line.request.entity;
            if entity.is_some_and(|id| !world.exists(id)) {
                world.party.news.ended.push(*handle);
            }
        }
        for new in std::mem::take(&mut world.party.news.effects) {
            let line = EffectLine {
                round: self.round,
                handle: new.handle,
                step: self.step,
                goes_on: new.goes_on,
                request: new.request,
            };
            if new.goes_on {
                self.effects.insert(new.handle, (line.clone(), new.except));
            }
            let message = FromServer::Effect(line);
            for (peer, player) in &ready {
                if new.except == Some(*player) {
                    continue;
                }
                if new.goes_on {
                    self.tell(*peer, &message);
                } else {
                    self.tell_loosely(*peer, &message);
                }
            }
        }
        let mut tuned = BTreeSet::new();
        for (handle, change) in std::mem::take(&mut world.party.news.tuned) {
            if let Some((line, _)) = self.effects.get_mut(&handle) {
                change_request(&mut line.request, &change);
                line.step = self.step;
                tuned.insert(handle);
            }
        }
        // The same handle again says how it goes on.
        for handle in tuned {
            let Some((line, except)) = self.effects.get(&handle).cloned() else {
                continue;
            };
            let message = FromServer::Effect(line);
            for (peer, player) in &ready {
                if except != Some(*player) {
                    self.tell(*peer, &message);
                }
            }
        }
        for handle in std::mem::take(&mut world.party.news.ended) {
            if self.effects.remove(&handle).is_some() {
                let round = self.round;
                for (peer, _) in &ready {
                    self.tell(*peer, &FromServer::StopEffect { round, handle });
                }
            }
        }
        for new in std::mem::take(&mut world.party.news.decals) {
            let mark = FromServer::Decal(DecalLine {
                round: self.round,
                handle: new.handle,
                step: self.step,
                stuck: new.stuck,
            });
            for (peer, player) in &ready {
                if new.except != Some(*player) {
                    self.tell(*peer, &mark);
                }
            }
        }
        let felled = std::mem::take(&mut world.party.news.felled);
        for places in felled.chunks(CLEARINGS_AT_ONCE) {
            let clear = FromServer::Clear {
                round: self.round,
                step: self.step,
                places: places.to_vec(),
            };
            for (peer, _) in &ready {
                self.tell(*peer, &clear);
            }
        }
        for handle in std::mem::take(&mut world.party.news.wiped) {
            let round = self.round;
            for (peer, _) in &ready {
                self.tell(*peer, &FromServer::RemoveDecal { round, handle });
            }
        }
        for (entity, blow) in std::mem::take(&mut world.party.news.blows) {
            let blow = FromServer::Blow(BlowLine {
                round: self.round,
                step: self.step,
                entity,
                blow,
            });
            for (peer, _) in &ready {
                self.tell_loosely(*peer, &blow);
            }
        }
        for new in std::mem::take(&mut world.party.news.calls) {
            let root = world.entities.outermost(new.call.entity);
            let message = FromServer::Call {
                round: self.round,
                call: new.call,
            };
            for (peer, player) in &ready {
                let meant = match new.to {
                    CallTarget::Player(to) => to == *player,
                    CallTarget::All => true,
                    CallTarget::Server => false,
                };
                // Something new is sent in this very step, just after this.
                let new_here = !world.level.map.is_fixed(root);
                let has = self.guests.get(peer).is_some_and(|guest| {
                    matches!(guest.presence(root), Presence::Here | Presence::Coming(_))
                        || (new_here && !guest.groups.contains_key(&root))
                });
                if !meant || !has {
                    continue;
                }
                if new.reliable {
                    self.tell(*peer, &message);
                } else {
                    self.tell_loosely(*peer, &message);
                }
            }
        }
        if self.layers != world.stream.layers {
            self.layers.clone_from(&world.stream.layers);
            for (peer, _) in &ready {
                self.tell(*peer, &self.layers_message());
            }
        }
        if self.outcome != world.outcome {
            self.outcome.clone_from(&world.outcome);
            if let Some(message) = self.outcome_message() {
                for (peer, _) in &ready {
                    self.tell(*peer, &message);
                }
            }
        }
    }

    /// Tells everybody who plays, at once after a change and now and then for the pings.
    fn tell_players(&mut self, world: &mut World) {
        if self.step < self.players_due {
            return;
        }
        self.players_due = self.step + PLAYERS_EVERY;
        for (player, seat) in &self.seats {
            let stats = seat.peer.and_then(|peer| self.endpoint.stats(peer));
            if let (Some(stats), Some(info)) = (stats, world.party.players.get_mut(player)) {
                info.ping = stats.round_trip.as_secs_f64();
            }
        }
        let lines = world.party.players.iter().map(|(player, info)| PlayerLine {
            player: *player,
            name: info.name.clone(),
            connected: info.connected,
            ping_ms: (info.ping * 1000.0).round().min(60_000.0) as u16,
        });
        let message = FromServer::Players(lines.collect());
        for (peer, _) in self.guests_with_player() {
            self.tell(peer, &message);
        }
    }

    fn guests_with_player(&self) -> Vec<(PeerId, PlayerId)> {
        let guests = self.guests.iter();
        guests
            .filter_map(|(peer, guest)| Some((*peer, guest.player?)))
            .collect()
    }

    /// Finds out what has changed.
    fn look(&mut self, world: &mut World, scripts: &ScriptRuntime) {
        let news = &mut world.party.news;
        for (root, prefab) in std::mem::take(&mut news.spawned) {
            let group = Group {
                prefab: Some(self.names.number(&prefab)),
                alive: true,
                missing: BTreeSet::new(),
                home: None,
            };
            self.groups.insert(root, group);
        }
        let sleep = std::mem::take(&mut news.sleep);
        let gone = std::mem::take(&mut news.gone);
        let changed = std::mem::take(&mut news.changed);
        for change in sleep {
            match change {
                Sleep::Woke(root, prefab, missing) => {
                    let group = Group {
                        prefab: prefab.map(|prefab| self.names.number(&prefab)),
                        alive: true,
                        missing,
                        home: world.level.map.group(root).map(|group| group.home),
                    };
                    self.ending.remove(&root);
                    self.groups.insert(root, group);
                }
                Sleep::PutAway(root) => self.end_group(root),
            }
        }
        for (id, root) in gone {
            let fixed = world.level.map.is_fixed(root);
            let known = fixed || self.groups.contains_key(&root);
            if !known {
                // It came and went without anybody else noticing.
                continue;
            }
            let group = self.groups.entry(root).or_insert_with(|| Group {
                prefab: None,
                alive: true,
                missing: BTreeSet::new(),
                home: None,
            });
            if id != root {
                group.missing.insert(id);
                world.party.news.changed.insert(root);
                let members = match fixed {
                    true => &self.fixed,
                    false => self.members.entry(root).or_default(),
                };
                let lost = members.iter().filter(|id| !world.exists(**id));
                for id in lost.copied().collect::<Vec<_>>() {
                    self.untrack(id);
                }
            } else if fixed {
                // Players who come later have to hear of it, too.
                group.alive = false;
                self.special.insert(root);
                self.untrack(root);
                let lost = self.fixed.iter().filter(|id| !world.exists(**id));
                for id in lost.copied().collect::<Vec<_>>() {
                    self.untrack(id);
                }
            } else {
                self.end_group(root);
            }
        }
        let changed: BTreeSet<EntityId> = changed
            .into_iter()
            .chain(std::mem::take(&mut world.party.news.changed))
            .collect();
        for id in changed {
            if !world.exists(id) {
                continue;
            }
            if scripts.is_waiting(id) {
                // It is not known yet which of its properties are for others.
                world.party.news.changed.insert(id);
            }
            self.look_at(id, world, scripts);
        }
        for (id, entity) in world.entities.moved() {
            let Some(tracked) = self.tracked.get_mut(&id) else {
                continue;
            };
            tracked.at = entity.world().translation;
            if let Some(cell) = self.near.of.get(&id) {
                let now = cell_of(tracked.at, CELL);
                if *cell != now {
                    self.near.put(id, Some(now));
                }
            }
        }
    }

    /// A group is not in the world any more.
    fn end_group(&mut self, root: EntityId) {
        let Some(group) = self.groups.get_mut(&root) else {
            return;
        };
        group.alive = false;
        self.ending.insert(root);
        self.near.put(root, None);
        self.special.remove(&root);
        for id in self.members.remove(&root).unwrap_or_default() {
            self.untrack(id);
        }
    }

    fn untrack(&mut self, id: EntityId) {
        let Some(tracked) = self.tracked.remove(&id) else {
            return;
        };
        self.driven.remove(&id);
        self.steered.remove(&id);
        if !self.fixed.remove(&id)
            && let Some(members) = self.members.get_mut(&tracked.root)
        {
            members.remove(&id);
        }
        for guest in self.guests.values_mut() {
            guest.known.remove(&id);
        }
    }

    /// Finds the place of a group in the lists that say who has to see it.
    fn sort_in(&mut self, root: EntityId, world: &World) {
        let (Some(group), Some(tracked)) = (self.groups.get(&root), self.tracked.get(&root)) else {
            return;
        };
        if self.fixed.contains(&root) {
            return;
        }
        let plain = matches!(group.home, None | Some(Home::Cell(_)))
            && tracked.owner.is_none()
            && !world.party.rules.contains_key(&root);
        let cell = plain.then(|| cell_of(tracked.at, CELL));
        self.near.put(root, cell);
        match plain {
            true => self.special.remove(&root),
            false => self.special.insert(root),
        };
    }

    /// Takes note that players have to hear of something.
    fn touched_now(&mut self, id: EntityId) {
        match self.touched.back_mut() {
            Some((step, all)) if *step == self.step => all.push(id),
            _ => {
                // Every player has had a snapshot since then.
                let old = self.step.saturating_sub(2 * self.settings.interval());
                let old = take_first(&mut self.touched, |(step, _)| *step < old);
                let mut all = old.map_or_else(Vec::new, |(_, all)| all);
                all.clear();
                all.push(id);
                self.touched.push_back((self.step, all));
            }
        }
    }

    fn look_at(&mut self, id: EntityId, world: &mut World, scripts: &ScriptRuntime) {
        let Some(entity) = world.entities.get(id) else {
            return;
        };
        let old = self.tracked.get(&id).map(|tracked| tracked.state.clone());
        let is_root = entity.parent.is_none();
        let root = world.entities.outermost(id);
        // What a frame moved is only for the eyes of the player here.
        let place = Place::new(world.place_next_to(id).unwrap_or_else(|| entity.stepped()));
        let mut state = EntityState {
            place,
            owner: world.party.owners.get(&id).copied(),
            clip: world.party.clips.get(&id).map(|played| Clip {
                name: self
                    .names
                    .number(played.request.clip.as_deref().unwrap_or("")),
                looping: played.request.looping,
                speed: played.request.speed,
                blend: played.request.blend,
                start: played.start,
                steered: played.steered,
            }),
            props: BTreeMap::new(),
            missing: BTreeSet::new(),
            apart: None,
            slack: None,
            tie: None,
            scene: None,
        };
        if let Some(told) = world.sequences.told(id) {
            let before = old.as_ref().and_then(|old| old.scene.as_ref());
            let same = before.filter(|before| ***before == told).cloned();
            state.scene = Some(same.unwrap_or_else(|| Rc::new(told)));
        }
        if let Some(outline) = world.bodies.outline(id) {
            let before = old.as_ref().and_then(|old| old.apart.as_ref());
            let apart = Apart::new(outline, before.map(|b| &**b), self.step);
            // The same allocation for the same thing, which makes it quick to compare.
            let same = before.filter(|before| ***before == apart).cloned();
            state.apart = Some(same.unwrap_or_else(|| Rc::new(apart)));
        }
        if let Some(tie) = entity.tie() {
            let before = old.as_ref().and_then(|old| old.tie.as_ref());
            let same = before.filter(|before| ***before == *tie).cloned();
            state.tie = Some(same.unwrap_or_else(|| Rc::new(tie.clone())));
        }
        let limbs = world.bodies.limps.limbs(id);
        let risen = world.party.risen.get(&id);
        if limbs.is_some() || risen.is_some() {
            let before = old.as_ref().and_then(|old| old.slack.as_ref());
            let blend = risen.copied().unwrap_or(0.0);
            // What is new lay there when the level began, or in a saved game.
            let step = if old.is_some() { self.step } else { 0 };
            let slack = Slack::new(limbs.unwrap_or(&[]), blend, before.map(|b| &**b), step);
            let same = before.filter(|before| ***before == slack).cloned();
            state.slack = Some(same.unwrap_or_else(|| Rc::new(slack)));
        }
        if is_root && let Some(group) = self.groups.get(&id) {
            state.missing.clone_from(&group.missing);
        }
        for (name, given) in world.party.graph_values.get(&id).into_iter().flatten() {
            let key = GraphKey {
                name,
                kind: match given.value {
                    GraphValue::Trigger => GraphKind::Trigger,
                    _ => GraphKind::Value,
                },
                steered: given.steered,
            };
            let value = match given.value {
                // As precise as anybody can see.
                GraphValue::Number(value) => ScriptValue::Number(f64::from(value as f32)),
                GraphValue::Switch(value) => ScriptValue::Bool(value),
                GraphValue::Trigger => ScriptValue::Number(f64::from(given.at)),
            };
            let prop = Prop {
                owner_only: false,
                value: Some(Rc::new(value)),
            };
            state.props.insert(self.names.number(&key.text()), prop);
        }
        for (name, (goal, steered)) in world.party.goals.get(&id).into_iter().flatten() {
            let own = (GraphKind::Goal, Some(goals::to_value(goal)));
            let place = (GraphKind::GoalPlace, goals::place_of(goal));
            for (kind, value) in [own, place] {
                let Some(value) = value else {
                    continue;
                };
                let steered = *steered;
                let key = GraphKey {
                    name,
                    kind,
                    steered,
                };
                let name = self.names.number(&key.text());
                // The same allocation for the same value, which makes it quick to compare.
                let before = old.as_ref().and_then(|old| old.props.get(&name));
                let before = before.and_then(|prop| prop.value.clone());
                let same = before.filter(|before| **before == value);
                let prop = Prop {
                    owner_only: false,
                    value: Some(same.unwrap_or_else(|| Rc::new(value))),
                };
                state.props.insert(name, prop);
            }
        }
        let (at, start) = (entity.world().translation, entity.start());
        let mut too_long = Vec::new();
        scripts.with_replicated(id, |keys| {
            for (key, audience) in keys {
                let now = entity.properties.get(key);
                let first = entity.components.properties.get(key).map(ScriptValue::from);
                if now == first.as_ref() {
                    continue;
                }
                if now.is_some_and(|value| bytes_of(value) > MAX_PROPERTY) {
                    too_long.push(key.clone());
                    continue;
                }
                let name = self.names.number(key);
                // The same allocation for the same value, which makes it quick to compare.
                let before = old.as_ref().and_then(|old| old.props.get(&name));
                let value = match before.and_then(|prop| prop.value.as_ref()) {
                    Some(before) if now == Some(&**before) => Some(before.clone()),
                    _ => now.cloned().map(Rc::new),
                };
                let owner_only = *audience == game_script::Audience::Owner;
                state.props.insert(name, Prop { owner_only, value });
            }
        });
        for key in too_long {
            if self.too_long.insert((id, key.clone())) {
                let name = world.entities.get(id).map_or("", |entity| &entity.name);
                let text = format!(
                    "property `{key}` of `{name}` is longer than {MAX_PROPERTY} bytes and is not sent to players"
                );
                world.log(LogLevel::Error, &text);
            }
        }
        let owner = world.owner(id);
        let falls = world.falls(id);
        let free = world.is_free(id);
        let steered = scripts.has_control(id) && (!falls || free);
        let loose = falls && free && foreseeable(id, world, scripts);
        let driven = falls
            && free
            && owner.is_some()
            && world.bodies.vehicles.has(id)
            && !scripts.has_step(id);
        let step = self.step;
        let fixed = world.level.map.is_fixed(root);
        match self.tracked.get_mut(&id) {
            Some(tracked) => {
                let mut news = tracked.owner != owner;
                tracked.owner = owner;
                tracked.steered = steered;
                tracked.loose = loose;
                if *tracked.state != state {
                    if tracked.changed + 1 < step {
                        tracked.since = step;
                    }
                    tracked.changed = step;
                    tracked.state = Rc::new(state);
                    news = true;
                }
                if news {
                    tracked.touched = step;
                    self.touched_now(id);
                }
            }
            None => {
                // The clients know as much themselves.
                let ruled = world.party.rules.contains_key(&id);
                let told = id < FIRST_RUNTIME_ENTITY_ID && (fixed || id != root);
                // Not of how a vehicle is held, which a player has to hear before one that
                // stands where the level has it can be pushed there.
                let held = world.bodies.vehicles.has(id);
                let usual = told && owner.is_none() && !ruled && !held;
                if usual && state == start_of(id, is_root, start) {
                    return;
                }
                let tracked = Tracked {
                    state: Rc::new(state),
                    since: step,
                    changed: step,
                    touched: step,
                    root,
                    fixed,
                    owner,
                    steered,
                    loose,
                    at,
                };
                self.tracked.insert(id, tracked);
                self.touched_now(id);
                match fixed {
                    true => self.fixed.insert(id),
                    false => self.members.entry(root).or_default().insert(id),
                };
            }
        }
        let moved = steered && owner.is_some();
        for (is, all) in [(driven, &mut self.driven), (moved, &mut self.steered)] {
            match is {
                true => all.insert(id),
                false => all.remove(&id),
            };
        }
        if id == root {
            self.sort_in(root, world);
        }
    }

    /// Puts together what one player has to see now.
    fn snapshot(&mut self, peer: PeerId, player: PlayerId, guest: &mut Guest, world: &World) {
        let interval = self.settings.interval();
        let share = self.settings.bytes_per_second as f32 * interval as f32 / 60.0;
        guest.room = (guest.room + share).min(3.0 * share);
        let (Some(room), Some(longest)) = (
            self.endpoint.packet_room(peer),
            self.endpoint.longest_unreliable(peer),
        ) else {
            return;
        };
        while guest.flight.len() > MOST_IN_FLIGHT {
            if let Some(packet) = guest.flight.pop_front() {
                guest.lose(&packet);
            }
        }
        // The player looks from what they steer, or else from anything of theirs.
        let owned = world.party.owners.iter();
        let owned = owned.filter(|(_, owner)| **owner == player);
        let mine: BTreeSet<EntityId> = owned
            .flat_map(|(id, _)| world.entities.subtree(*id))
            .collect();
        let mine = mine.iter().filter_map(|id| self.tracked.get(id));
        let mine = mine.filter(|tracked| tracked.owner == Some(player));
        let eye = mine.max_by_key(|t| t.steered).map(|tracked| tracked.at);
        self.decide_groups(player, guest, world, eye);
        guest.pushed = self.pushed_by(player, guest, world);
        guest.rivals = self.rivals_of(player, guest);

        let going = guest.groups.iter();
        let going = going.filter(|(_, presence)| matches!(presence, Presence::Going(_)));
        let going: BTreeSet<EntityId> = going.map(|(root, _)| *root).collect();
        let mut all = self.waiting(player, guest, world, eye);
        let mut first = true;
        while first || (!all.is_empty() && guest.room > 0.0) {
            first = false;
            let mut packet = Packet {
                number: guest.number + 1,
                ..Packet::default()
            };
            let mut out = start_loose(Loose::Snapshot);
            SnapshotHead {
                round: self.round,
                number: packet.number,
                step: self.step,
                newest: if guest.margin.is_some() {
                    guest.newest
                } else {
                    0
                },
                margin: guest.margin.take().unwrap_or(0),
            }
            .write(&mut out);
            for root in &going {
                if out.len() / 8 + 16 < room {
                    out.flag(true);
                    write_id(&mut out, *root);
                    packet.removed.push(*root);
                }
            }
            out.flag(false);
            let empty = out.len();
            let mut tried = 0;
            let mut put_off = Vec::new();
            while let Some(Waiting(urgency, id)) = all.pop() {
                // The rest waits until there is room again. What the player steers never waits.
                if urgency.is_finite() && out.len() as f32 / 8.0 + PACKET_COST > guest.room {
                    put_off.push(Waiting(urgency, id));
                    break;
                }
                let mut record = BitWriter::new();
                let mut names = NameWriter {
                    book: &self.names,
                    known: &guest.names,
                    told: Vec::new(),
                };
                let created = self.record(&mut record, &mut names, id, player, guest, world);
                let told = names.told;
                // The end needs a bit, and the last byte may not be full.
                let length = (out.len() + 1 + record.len() + 1).div_ceil(8);
                let alone = out.len() == empty && length <= longest;
                if length > room && !alone {
                    put_off.push(Waiting(urgency, id));
                    tried += 1;
                    if tried > TRY_SMALLER {
                        break;
                    }
                    continue;
                }
                out.flag(true);
                out.append(&record);
                packet.names.extend(told);
                packet.entities.push(id);
                if created {
                    packet.created.push(id);
                }
                if let Some(tracked) = self.tracked.get(&id) {
                    let known = guest.known.entry(id).or_default();
                    known.flight.push_back(Sent {
                        packet: packet.number,
                        step: self.step,
                        state: tracked.state.clone(),
                        owner: tracked.owner == Some(player),
                    });
                    known.lost = false;
                    known.urgency = 0.0;
                }
                if length > room {
                    break;
                }
            }
            out.flag(false);
            all.extend(put_off);
            guest.room -= out.len() as f32 / 8.0 + PACKET_COST;
            guest.number = packet.number;
            guest.flight.push_back(packet);
            let _ = self
                .endpoint
                .send(peer, Channel::Unreliable, out.as_bytes());
        }
    }

    /// All that a player has to hear of now.
    fn waiting(
        &self,
        player: PlayerId,
        guest: &mut Guest,
        world: &World,
        eye: Option<Vec3>,
    ) -> BinaryHeap<Waiting> {
        let mut open = std::mem::take(&mut guest.open);
        match guest.looked.replace(self.step) {
            Some(last) if last + 2 * self.settings.interval() >= self.step => {
                let since = self.touched.iter().rev();
                for (step, ids) in since.take_while(|(step, _)| *step > last) {
                    // What was touched again later is in that list, too.
                    let latest = |id: &&EntityId| {
                        let tracked = self.tracked.get(id);
                        tracked.is_some_and(|tracked| tracked.touched == *step)
                    };
                    open.extend(ids.iter().filter(latest));
                }
            }
            _ => open.extend(self.tracked.keys()),
        }
        // Every time, because the player's computer wants to compare.
        let steered = self.steered.iter().copied();
        let steered = steered.filter(|id| {
            let tracked = self.tracked.get(id);
            tracked.is_some_and(|tracked| tracked.owner == Some(player))
        });
        let always: BTreeSet<EntityId> = steered
            .chain(guest.pushed.iter().copied())
            .chain(guest.rivals.iter().copied())
            .collect();
        open.extend(&always);

        let mut all = Vec::with_capacity(open.len());
        open.retain(|id| {
            let Some(tracked) = self.tracked.get(id) else {
                return false;
            };
            match guest.presence_of(tracked.root, || tracked.fixed) {
                Presence::Here => {}
                Presence::Coming(_) if *id == tracked.root => {}
                // It waits until the group has arrived.
                Presence::Coming(_) => return true,
                Presence::Going(_) | Presence::Absent => return false,
            }
            if always.contains(id) {
                all.push(Waiting(f32::INFINITY, *id));
                return true;
            }
            let owner = tracked.owner == Some(player);
            let known = guest.known.entry(*id).or_default();
            if !known.lost && known.has(&tracked.state, owner) {
                return false;
            }
            let away = eye.map_or(0.0, |eye| (tracked.at - eye).length());
            let rules = world.party.rules.get(&tracked.root);
            let priority = rules.map_or(1.0, |rules| rules.priority);
            known.urgency += priority / (1.0 + away / HALF_WEIGHT);
            all.push(Waiting(known.urgency, *id));
            true
        });
        guest.open = open;
        debug_assert_eq!(self.missed(player, guest), None);
        all.into()
    }

    /// Something that a player can see and does not have as it is, though nobody knows of it.
    fn missed(&self, player: PlayerId, guest: &Guest) -> Option<EntityId> {
        let missed = self.tracked.iter().find(|(id, tracked)| {
            let there = match guest.presence_of(tracked.root, || tracked.fixed) {
                Presence::Here => true,
                Presence::Coming(_) => **id == tracked.root,
                Presence::Going(_) | Presence::Absent => false,
            };
            let owner = tracked.owner == Some(player);
            let has = |known: &Known| !known.lost && known.has(&tracked.state, owner);
            there && !guest.open.contains(id) && !guest.known.get(id).is_some_and(has)
        });
        missed.map(|(id, _)| *id)
    }

    /// What falls near to something that a player steers, and near to what of that still moves.
    fn pushed_by(&self, player: PlayerId, guest: &Guest, world: &World) -> BTreeSet<EntityId> {
        let owned = world.party.owners.iter();
        let owned = owned.filter(|(_, owner)| **owner == player);
        let steered: Vec<(EntityId, Vec3)> = owned
            .flat_map(|(id, _)| world.entities.subtree(*id))
            .filter_map(|id| {
                let tracked = self.tracked.get(&id)?;
                let own = tracked.steered && tracked.owner == Some(player);
                (own && world.bodies.kind(id).is_some()).then_some((id, tracked.at))
            })
            .collect();
        let away = |id: EntityId| {
            let at = self.tracked.get(&id).filter(|tracked| tracked.loose)?.at;
            let ways = steered.iter().map(|(_, own)| (at - *own).length());
            ways.min_by(f32::total_cmp)
        };
        let near = steered.iter();
        let near = near.flat_map(|(own, _)| {
            // What is ahead of something fast is soon beside it.
            let speed = world.bodies.velocity(*own).unwrap_or(Vec3::ZERO).length();
            world.bodies.near(*own, TOLD_NEAR + speed * TOLD_AHEAD)
        });
        // What rolls away is still on its way.
        let awake = guest.pushed.iter().copied();
        let awake = awake.filter(|id| world.bodies.is_awake(*id));
        let mut found: Vec<(f32, EntityId)> = near
            .chain(awake)
            .filter_map(|id| Some((away(id)?, id)))
            .filter(|(away, _)| *away <= PUSHED_FAR)
            .collect();
        found.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let mut out = BTreeSet::new();
        let mut moving = Vec::new();
        let mut take = |id: EntityId, moving: &mut Vec<EntityId>| {
            if out.len() < MOST_PUSHED && out.insert(id) && world.bodies.is_awake(id) {
                moving.push(id);
            }
        };
        for (_, id) in found {
            take(id, &mut moving);
        }
        // What moves may push others.
        let mut next = 0;
        while let Some(id) = moving.get(next).copied() {
            next += 1;
            for other in world.bodies.near(id, TOLD_BESIDE) {
                if away(other).is_some_and(|away| away <= PUSHED_FAR) {
                    take(other, &mut moving);
                }
            }
        }
        out
    }

    /// Cars that others drive near to one that the player drives.
    fn rivals_of(&self, player: PlayerId, guest: &Guest) -> BTreeSet<EntityId> {
        let driven = self.driven.iter();
        let driven = driven.filter_map(|id| Some((id, self.tracked.get(id)?)));
        let (own, others): (Vec<_>, Vec<_>) =
            driven.partition(|(_, tracked)| tracked.owner == Some(player));
        let own: Vec<Vec3> = (own.iter())
            .filter(|(_, tracked)| tracked.steered)
            .map(|(_, tracked)| tracked.at)
            .collect();
        let mut near: Vec<(f32, EntityId)> = (others.into_iter())
            .filter_map(|(id, tracked)| {
                let ways = own.iter().map(|own| (tracked.at - *own).length());
                let away = ways.min_by(f32::total_cmp)?;
                let reach = match guest.rivals.contains(id) {
                    true => RIVAL_STAYS,
                    false => RIVAL_NEAR,
                };
                (away <= reach).then_some((away, *id))
            })
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        near.into_iter()
            .take(MOST_RIVALS)
            .map(|(_, id)| id)
            .collect()
    }

    /// Which groups a player should have.
    fn decide_groups(&self, player: PlayerId, guest: &mut Guest, world: &World, eye: Option<Vec3>) {
        let next = guest.number + 1;
        let limited = self.settings.distance.is_finite();
        let in_parts = guest.level.document.world.parts.is_some();
        let nobody = BTreeSet::new();
        // What it has or had, and all else that it may have to get.
        let known = guest.groups.iter();
        let mut ids: Vec<(EntityId, Option<Presence>)> =
            known.map(|(root, has)| (*root, Some(*has))).collect();
        let mut more: BTreeSet<EntityId> = self.special.clone();
        // Whoever is far away sees the same picture then.
        let shown = world.sequences.shown();
        let shown: BTreeSet<EntityId> = shown.map(|id| world.entities.outermost(id)).collect();
        more.extend(&shown);
        let is_new = |id: &EntityId| !guest.groups.contains_key(id);
        match eye {
            Some(eye) if self.reach.is_finite() => {
                more.extend(self.near.within(self.reach, eye).filter(is_new));
            }
            // Whoever has nothing sees no parts of a world, but everything of a game without them.
            None if in_parts => {}
            _ => more.extend(self.near.of.keys().filter(|id| is_new(id))),
        }
        let is_outer = |id: &&EntityId| self.tracked.get(id).is_some_and(|t| t.root == **id);
        if limited {
            more.extend(self.fixed.iter().filter(is_outer));
        } else {
            let ruled = world.party.rules.keys();
            more.extend(ruled.filter(|id| self.fixed.contains(id)).filter(is_outer));
        }
        ids.extend(more.into_iter().filter(is_new).map(|id| (id, None)));
        for (root, presence) in ids {
            let fixed = guest.level.map.is_fixed(root);
            let alive = self.groups.get(&root).is_none_or(|group| group.alive);
            let presence = presence.unwrap_or(match fixed {
                true => Presence::Here,
                false => Presence::Absent,
            });
            let there = matches!(presence, Presence::Here | Presence::Coming(_));
            let wanted = alive && {
                let rules = world.party.rules.get(&root);
                let tracked = self.tracked.get(&root);
                let home = self.groups.get(&root).and_then(|group| group.home);
                let own = tracked.is_some_and(|tracked| tracked.owner == Some(player));
                let seen = rules
                    .and_then(|rules| rules.visible_to.as_ref())
                    .is_none_or(|players| players.contains(&player));
                let reach = rules
                    .and_then(|rules| rules.distance)
                    .unwrap_or(match home {
                        Some(Home::Always) => self.settings.distance,
                        _ if fixed => self.settings.distance,
                        _ => self.reach,
                    });
                let reach = if there { reach * STAY } else { reach };
                let away = eye.and_then(|eye| match home {
                    Some(Home::Wide(area)) => Some(area.distance(eye)),
                    _ => tracked.map(|tracked| (tracked.at - eye).length()),
                });
                // See above.
                let lost = eye.is_none() && self.near.of.contains_key(&root);
                let away = away.or(lost.then_some(f32::INFINITY).filter(|_| in_parts));
                let in_scene = shown.contains(&root);
                own || in_scene || (seen && away.is_none_or(|away| away <= reach))
            };
            if wanted == there {
                continue;
            }
            let members = match fixed {
                true => &self.fixed,
                false => self.members.get(&root).unwrap_or(&nobody),
            };
            for id in members {
                if self.tracked.get(id).is_some_and(|t| t.root == root) {
                    guest.known.remove(id);
                    guest.open.insert(*id);
                }
            }
            guest.known.remove(&root);
            let now = if wanted {
                Presence::Coming(next)
            } else {
                Presence::Going(next)
            };
            // Nobody has to be told that something is gone that they never had.
            if !wanted && presence == Presence::Absent {
                continue;
            }
            guest.groups.insert(root, now);
        }
        // What came and went, or whose group is forgotten.
        let map = &guest.level.map;
        guest.groups.retain(|root, presence| {
            let told = *root >= FIRST_RUNTIME_ENTITY_ID && self.groups.contains_key(root);
            *presence != Presence::Absent || told || map.is_fixed(*root)
        });
    }

    /// Writes one entity. Returns whether the client has to make it first.
    fn record(
        &self,
        out: &mut BitWriter,
        names: &mut NameWriter<'_>,
        id: EntityId,
        player: PlayerId,
        guest: &Guest,
        world: &World,
    ) -> bool {
        let Some(tracked) = self.tracked.get(&id) else {
            return false;
        };
        write_id(out, id);
        let created = id == tracked.root && matches!(guest.presence(id), Presence::Coming(_));
        out.flag(created);
        if created && let Some(prefab) = self.groups.get(&id).and_then(|group| group.prefab) {
            names.write(out, prefab);
        }
        let known = guest.known.get(&id);
        let base = known.and_then(|known| known.base.as_ref());
        let next = guest.number + 1;
        out.varint(base.map_or(0, |base| u64::from(next - base.packet)), 4);
        // If it stood still until a moment ago, it does not drift there from its last place.
        // That is said until it surely has arrived: without it, it would jump most of the way.
        let still = known.and_then(|known| base.or(known.flight.front()));
        let still = !created && still.is_none_or(|sent| sent.step + 1 < tracked.since);
        out.flag(still);
        if still {
            out.varint(u64::from(self.step - tracked.since), 2);
        }
        let owner = tracked.owner == Some(player);
        let start;
        let base = match base {
            Some(base) => Seen {
                state: &base.state,
                owner: base.owner,
            },
            None => {
                let entity = world.entities.get(id);
                let is_root = id == tracked.root;
                start = start_of(
                    id,
                    is_root,
                    entity.map_or_else(Default::default, |e| e.start()),
                );
                Seen {
                    state: &start,
                    owner,
                }
            }
        };
        let now = Seen {
            state: &tracked.state,
            owner,
        };
        write_state(out, now, base, names);
        let steers = owner && tracked.steered;
        let motion = (steers || guest.pushed.contains(&id) || guest.rivals.contains(&id))
            .then(|| world.motion(id))
            .flatten();
        out.flag(motion.is_some());
        if let Some(motion) = motion {
            write_motion(out, &motion, steers);
        }
        created
    }
}

/// Whether physics alone decides where something that falls goes, once it is pushed. A vehicle in
/// which nobody sits rolls on with the pedals as they are.
pub fn foreseeable(id: EntityId, world: &World, scripts: &ScriptRuntime) -> bool {
    let parked = world.bodies.vehicles.has(id) && world.owner(id).is_none();
    !scripts.has_step(id) && (parked || !scripts.has_control(id))
}

/// Bytes of a property that can be sent.
const MAX_PROPERTY: usize = 8 * 1024;

fn bytes_of(value: &ScriptValue) -> usize {
    match value {
        ScriptValue::Bool(_) | ScriptValue::Number(_) | ScriptValue::Entity(_) => 8,
        ScriptValue::Vec3(_) => 12,
        ScriptValue::Text(text) => text.len() + 2,
        ScriptValue::List(items) => items.iter().map(bytes_of).sum::<usize>() + 2,
        ScriptValue::Map(map) => {
            let entries = map
                .iter()
                .map(|(key, value)| key.len() + 2 + bytes_of(value));
            entries.sum::<usize>() + 2
        }
    }
}

/// Players take turns, so that not everybody's snapshot is made in the same step.
pub fn rest_of(player: PlayerId, interval: Step) -> Step {
    player % interval
}

/// How an entity is before anything is said about it. Copies of prefabs start in the middle of the
/// world, because only the server knows where they were made.
pub fn start_of(
    id: EntityId,
    is_root: bool,
    start: foundation::transform::Transform,
) -> EntityState {
    if is_root && id >= FIRST_RUNTIME_ENTITY_ID {
        EntityState::start(foundation::transform::Transform::IDENTITY)
    } else {
        EntityState::start(start)
    }
}
