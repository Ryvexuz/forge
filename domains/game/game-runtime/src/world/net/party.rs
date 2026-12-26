//! Who plays, who owns what, and what other computers have to hear about.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use game_script::{
    AnimationRequest, Blow, Call, CallTarget, EffectChange, EffectRequest, EntityId, Goal,
    GraphValue, MusicRequest, NetRules, PlayerId, PlayerInfo, Side, SoundRequest, StingerRequest,
};

use live_link::level_document::Clearing;

use super::super::decals::Stuck;
use super::super::models::GraphSaid;
use super::past::{Past, Sight};
use super::state::Step;
use super::wire::Steering;

/// The player at the server, or the only one.
pub const FIRST_PLAYER: PlayerId = 1;

/// Whose input scripts read.
#[derive(Clone, Debug, Default)]
pub enum Acting {
    /// Of the player at this computer, with keys and sticks as they are.
    #[default]
    Here,
    /// Of this player, as sent.
    Player(PlayerId, Steering),
    Nobody,
}

/// A sound that others should hear.
#[derive(Clone, Debug)]
pub struct NewSound {
    pub handle: u64,
    pub request: SoundRequest,
    /// True if the sound or bank event loops and must be sent to late joiners.
    pub is_loop: bool,
    /// Whoever hears it already, because their own computer played it.
    pub except: Option<PlayerId>,
}

/// Particles that others should see.
#[derive(Clone, Debug)]
pub struct NewEffect {
    pub handle: u64,
    pub request: EffectRequest,
    /// Whether it goes on until it is stopped.
    pub goes_on: bool,
    /// As in [`NewSound`].
    pub except: Option<PlayerId>,
}

/// A mark that others should see.
#[derive(Clone, Debug)]
pub struct NewDecal {
    pub handle: u64,
    pub stuck: Stuck,
    /// As in [`NewSound`].
    pub except: Option<PlayerId>,
}

#[derive(Clone, Debug)]
pub struct NewSoundParam {
    pub name: String,
    pub value: f32,
    pub handle: Option<u64>,
    pub except: Option<PlayerId>,
}

#[derive(Clone, Debug)]
pub struct NewSoundState {
    pub name: String,
    pub value: String,
    pub handle: Option<u64>,
    pub except: Option<PlayerId>,
}

#[derive(Clone, Debug)]
pub enum NewMusic {
    Play(MusicRequest),
    Stop(Option<f32>),
}

#[derive(Clone, Debug)]
pub struct NewCall {
    pub call: Call,
    pub to: CallTarget,
    pub reliable: bool,
}

#[derive(Clone, Debug)]
pub struct PlayedClip {
    pub request: AnimationRequest,
    pub start: Step,
    pub steered: bool,
}

/// What happened to a group of a world that is loaded in parts.
#[derive(Clone, Debug)]
pub enum Sleep {
    /// With the prefab if it was spawned, and what was destroyed of it before.
    Woke(EntityId, Option<String>, BTreeSet<EntityId>),
    PutAway(EntityId),
}

/// The last value that an animation graph got under a name.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GivenValue {
    pub value: GraphValue,
    pub at: Step,
    pub steered: bool,
}

/// What happened since the last snapshot was put together.
#[derive(Debug, Default)]
pub struct News {
    /// Entities that may differ from what was known.
    pub changed: BTreeSet<EntityId>,
    /// Copies of prefabs, by their outermost entity.
    pub spawned: Vec<(EntityId, String)>,
    /// Groups that came into the world or were put away, in this order.
    pub sleep: Vec<Sleep>,
    /// What was destroyed, together with the outermost entity it belonged to.
    pub gone: Vec<(EntityId, EntityId)>,
    pub sounds: Vec<NewSound>,
    pub silenced: Vec<(u64, Option<f32>)>,
    pub sound_params: Vec<NewSoundParam>,
    pub sound_states: Vec<NewSoundState>,
    pub music: Vec<NewMusic>,
    pub stingers: Vec<StingerRequest>,
    pub effects: Vec<NewEffect>,
    /// Changes to effects that go on, by handle.
    pub tuned: Vec<(u64, EffectChange)>,
    /// Effects that were stopped.
    pub ended: Vec<u64>,
    pub decals: Vec<NewDecal>,
    /// Places where plants were taken away.
    pub felled: Vec<Clearing>,
    /// Marks that were removed.
    pub wiped: Vec<u64>,
    /// Blows on those who stood.
    pub blows: Vec<(EntityId, Blow)>,
    pub calls: Vec<NewCall>,
}

#[derive(Debug)]
pub struct Party {
    pub side: Side,
    /// Whether other computers take part, so that somebody reads the news.
    pub linked: bool,
    pub me: Option<PlayerId>,
    pub players: BTreeMap<PlayerId, PlayerInfo>,
    /// Without the children, which belong to the owner of what they hang on.
    pub owners: BTreeMap<EntityId, PlayerId>,
    pub rules: BTreeMap<EntityId, NetRules>,
    pub acting: Acting,
    /// Whether `control` runs.
    pub steering: bool,
    /// Entities that this computer moves ahead of the server.
    pub predicted: BTreeSet<EntityId>,
    /// Bodies of the server that fall here as well, because the own player pushes them or may do so
    /// soon.
    pub pushed: BTreeSet<EntityId>,
    /// While a step is played again: what the animation graphs said when it was played first.
    pub said: BTreeMap<EntityId, GraphSaid>,
    /// The last step of the server.
    pub step: Step,
    pub news: News,
    /// The last clip that the game chose for each entity.
    pub clips: BTreeMap<EntityId, PlayedClip>,
    /// Values of animation graphs, by name.
    pub graph_values: BTreeMap<EntityId, BTreeMap<String, GivenValue>>,
    /// What heads and hands follow, by the key of the goal, and whether `control` says so.
    pub goals: BTreeMap<EntityId, BTreeMap<String, (Goal, bool)>>,
    /// What was limp and got up, with the seconds in which its figure did.
    pub risen: BTreeMap<EntityId, f32>,
    pub past: Past,
    pub sights: BTreeMap<PlayerId, Sight>,
    /// Cars that a player sees at the same time as their own, and not later.
    pub rivals: BTreeMap<PlayerId, BTreeSet<EntityId>>,
    /// Entities of players who left for good. They are nobody's once scripts have heard of it.
    pub leaving: Vec<(EntityId, PlayerId)>,
}

impl Party {
    /// One player alone.
    pub fn alone() -> Self {
        let side = Side {
            server: true,
            shows: true,
        };
        let mut out = Self::new(side, false, "Player");
        out.me = Some(FIRST_PLAYER);
        out
    }

    pub fn new(side: Side, linked: bool, name: &str) -> Self {
        let mut players = BTreeMap::new();
        let plays = side.server && side.shows;
        if plays {
            let info = PlayerInfo {
                name: name.to_owned(),
                connected: true,
                ping: 0.0,
            };
            players.insert(FIRST_PLAYER, info);
        }
        Self {
            side,
            linked,
            me: plays.then_some(FIRST_PLAYER),
            players,
            owners: BTreeMap::new(),
            rules: BTreeMap::new(),
            said: BTreeMap::new(),
            acting: Acting::Here,
            steering: false,
            predicted: BTreeSet::new(),
            pushed: BTreeSet::new(),
            step: 0,
            news: News::default(),
            clips: BTreeMap::new(),
            graph_values: BTreeMap::new(),
            goals: BTreeMap::new(),
            risen: BTreeMap::new(),
            past: Past::default(),
            sights: BTreeMap::new(),
            rivals: BTreeMap::new(),
            leaving: Vec::new(),
        }
    }

    /// Whether what happens here has to be told to others.
    pub fn tells(&self) -> bool {
        self.linked && self.side.server
    }

    /// Another level begins, with other entities.
    pub fn forget_entities(&mut self, past: Past) {
        self.owners.clear();
        self.rules.clear();
        self.predicted.clear();
        self.pushed.clear();
        self.rivals.clear();
        self.clips.clear();
        self.graph_values.clear();
        self.goals.clear();
        self.risen.clear();
        self.news = News::default();
        self.past = past;
        self.acting = Acting::Here;
        self.leaving.clear();
    }

    pub fn give_up_entities(&mut self) {
        for (id, player) in std::mem::take(&mut self.leaving) {
            if self.owners.get(&id) == Some(&player) {
                self.owners.remove(&id);
                self.news.changed.insert(id);
            }
        }
    }

    pub fn forget(&mut self, id: EntityId) {
        self.owners.remove(&id);
        self.rules.remove(&id);
        self.predicted.remove(&id);
        self.pushed.remove(&id);
        self.clips.remove(&id);
        self.graph_values.remove(&id);
        self.goals.remove(&id);
        self.risen.remove(&id);
        self.news.changed.remove(&id);
        self.past.forget(id);
    }

    /// The player whose input is read, if it is not the one here.
    pub fn guest(&self) -> Option<PlayerId> {
        match &self.acting {
            Acting::Player(player, _) => Some(*player),
            _ => None,
        }
    }

    /// The value of an action now and one step ago. `None` leaves it to the devices here.
    pub fn action(&self, action: &str) -> Option<(f32, f32)> {
        let steering = match &self.acting {
            Acting::Here if self.me.is_some() => return None,
            Acting::Here | Acting::Nobody => return Some((0.0, 0.0)),
            Acting::Player(_, steering) => steering,
        };
        let Some(place) = steering.places.get(action) else {
            return Some((0.0, 0.0));
        };
        let value = |command: &Rc<super::wire::Command>| command.value(*place);
        Some((value(&steering.now), value(&steering.before)))
    }
}
