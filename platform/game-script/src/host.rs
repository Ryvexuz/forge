//! What a game provides to its scripts.

use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;

use live_link::level_document::GroundLayer;

use crate::net::{Call, CallTarget, NetRules, PlayerId, PlayerInfo, Side};
use crate::runtime::Event;
use crate::value::ScriptValue;

/// Stable id of an entity. Ids must stay below 2^53, which every id of a level file and
/// [`live_link::level_document::FIRST_RUNTIME_ENTITY_ID`] upwards does.
pub type EntityId = u64;

/// Entities that only one computer has, such as sparks, get ids from here on.
pub const FIRST_LOCAL_ID: EntityId = 1 << 52;

/// The script of an entity and the parameters its level gives it.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ScriptBinding {
    /// Path of the script, as given to [`crate::ScriptRuntime::add_script`].
    pub script: String,
    pub params: BTreeMap<String, ScriptValue>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Spawned {
    pub root: EntityId,
    /// Every new entity that has a script, the root included if it has one.
    pub scripts: Vec<(EntityId, ScriptBinding)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ray {
    pub origin: Vec3,
    /// Has length one.
    pub direction: Vec3,
    pub max_distance: f32,
    /// Not hit, and neither are its children.
    pub ignore: Option<EntityId>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    pub entity: EntityId,
    pub point: Vec3,
    pub normal: Vec3,
    pub distance: f32,
}

/// Something that keeps its surroundings loaded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoadPoint {
    pub at: LoadCenter,
    /// In metres. `None` is as far as around a player.
    pub reach: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LoadCenter {
    Place(Vec3),
    /// Goes along with the entity.
    Entity(EntityId),
}

#[derive(Clone, Debug, PartialEq)]
pub struct SoundRequest {
    /// Asset name of a plain sound or event name inside a sound bank.
    pub sound: String,
    /// Where it plays. `None` plays it everywhere at the same volume (unless `on` is set).
    pub at: Option<Vec3>,
    /// Entity the sound follows until stopped or the entity is destroyed.
    pub on: Option<EntityId>,
    pub volume: f32,
    pub pitch: f32,
    pub looping: bool,
    /// How many seconds into the sound it begins.
    pub start: f64,
    /// Initial per-instance numeric parameters (sorted by name for determinism).
    pub params: Vec<(String, f32)>,
    /// Initial per-instance switch states (sorted by name for determinism).
    pub states: Vec<(String, String)>,
    /// Deterministic seed drawn from the script RNG (never the wall clock).
    pub seed: u64,
    /// Asked for by what decides the game, so every player hears it. Otherwise only the one here.
    pub everyone: bool,
}

/// Musical sync point for transitions and stingers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MusicSync {
    #[default]
    Immediate,
    NextBeat,
    NextBar,
    Grid(u32),
    Marker(u32),
    SegmentEnd,
}

/// Request to start or switch interactive music.
#[derive(Clone, Debug, PartialEq)]
pub struct MusicRequest {
    /// Segment, playlist or state name defined in a sound bank.
    pub name: String,
    /// Optional crossfade duration in seconds.
    pub fade: Option<f32>,
    /// Optional sync override; `None` uses the bank's transition rule.
    pub sync: Option<MusicSync>,
    /// Optional one-shot stinger sound/event played on the transition.
    pub stinger: Option<String>,
    /// Music is per computer unless the server sets `everyone = true`.
    pub everyone: bool,
}

/// Request to trigger a musical stinger on the next sync point.
#[derive(Clone, Debug, PartialEq)]
pub struct StingerRequest {
    /// Sound asset or event name to play.
    pub sound: String,
    pub sync: MusicSync,
    pub volume: f32,
    /// Stingers are per computer unless the server sets `everyone = true`.
    pub everyone: bool,
}

/// Particles from an effect file.
#[derive(Clone, Debug, PartialEq)]
pub struct EffectRequest {
    /// Asset name of the effect.
    pub effect: String,
    /// What it goes along with. When that is gone, no new particles appear.
    pub entity: Option<EntityId>,
    /// In the space of `entity`, or of the level without one.
    pub at: Vec3,
    pub rotation: Quat,
    /// Changes to the effect in this place. 1 leaves everything as it is.
    pub amount: f32,
    pub size: f32,
    pub speed: f32,
    /// Linear red, green and blue, and opacity.
    pub tint: [f32; 4],
    /// As in [`SoundRequest`].
    pub everyone: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnimationRequest {
    /// `None` goes back to what the animation graph of the entity says.
    pub clip: Option<String>,
    pub looping: bool,
    pub speed: f32,
    /// Seconds to blend from the clip that plays now.
    pub blend: f32,
    /// As in [`SoundRequest`].
    pub everyone: bool,
}

/// What a script gives an animation graph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GraphValue {
    Number(f64),
    Switch(bool),
    /// Stays set until the graph has used it.
    Trigger,
}

/// Where a movement is to end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WarpTo {
    /// In world space.
    pub place: Vec3,
    /// Degrees about the upright axis, as in rotations.
    pub facing: Option<f32>,
}

/// How an animation graph moves its entity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphMotion {
    /// Metres per second, in world space.
    pub velocity: Vec3,
    /// Radians per second about the upright axis.
    pub turn: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScreenText {
    pub text: String,
    /// Position on the screen from 0 (left, top) to 1 (right, bottom).
    pub x: f32,
    pub y: f32,
    /// Height of a line as a share of the screen height.
    pub size: f32,
    /// Red, green, blue and opacity, 0 to 1.
    pub color: [f32; 4],
}

/// When the player picks an item, the game sends the event `menu` with `{ menu = id, choice = n }`
/// (counted from 1) through [`crate::ScriptRuntime::send_event`].
#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    pub title: String,
    pub items: Vec<String>,
}

/// How a screen of a script lies in the picture.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScreenOptions {
    /// Higher ones are in front.
    pub layer: i32,
    /// It gets all input, and the game none.
    pub modal: bool,
    /// It goes along with something in the level instead of lying over the whole picture.
    pub place: Option<ScreenPlace>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenPlace {
    pub entity: Option<EntityId>,
    /// In the space of `entity`, or of the level without one.
    pub at: Vec3,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LevelRequest {
    Win(String),
    Lose(String),
    Load(String),
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warning,
    Error,
}

/// What pushes something that falls.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shove {
    /// Newton seconds, or newtons of what lasts.
    pub push: Vec3,
    /// Where in the world. Without it at the centre of mass, which does not turn it.
    pub at: Option<Vec3>,
    /// Newton metre seconds about the axes of the world, or newton metres of what lasts.
    pub turn: Vec3,
    /// It goes on all through a step, the next one that physics makes, instead of being a blow.
    pub lasts: bool,
}

/// The game as scripts see it.
///
/// The runtime calls these methods only while the game is inside a [`crate::ScriptRuntime`] call
/// and hands the host over for exactly that long. An `Err` text becomes a script error with file
/// and line. Methods that return lists or pick one of several entities must do so in a fixed
/// order, or replays drift apart: ascending ids.
pub trait GameHost {
    /// False for ids that never existed or were destroyed.
    fn exists(&self, entity: EntityId) -> bool;
    fn name(&self, entity: EntityId) -> Option<String>;
    fn has_tag(&self, entity: EntityId, tag: &str) -> bool;
    /// Gives an entity a tag or takes it away, for everybody. It may be so already.
    fn set_tag(&mut self, entity: EntityId, tag: &str, on: bool) -> Result<(), String>;
    fn parent(&self, entity: EntityId) -> Option<EntityId>;
    /// The entity with that name, the lowest id if several share it.
    fn find_by_name(&self, name: &str) -> Option<EntityId>;
    /// Ascending ids.
    fn find_by_tag(&self, tag: &str) -> Vec<EntityId>;
    /// `entity` and everything attached to it, which [`GameHost::destroy`] removes together.
    fn subtree(&self, entity: EntityId) -> Vec<EntityId>;

    /// In world space.
    fn transform(&self, entity: EntityId) -> Option<Transform>;
    fn set_transform(&mut self, entity: EntityId, transform: Transform) -> Result<(), String>;
    /// Metres per second. `None` if the entity cannot move by physics.
    fn velocity(&self, entity: EntityId) -> Option<Vec3>;
    fn set_velocity(&mut self, entity: EntityId, velocity: Vec3) -> Result<(), String>;
    /// How something falling turns, in radians per second about the axes of the world. `None` for
    /// everything else.
    fn spin(&self, _entity: EntityId) -> Option<Vec3> {
        None
    }
    fn set_spin(&mut self, _entity: EntityId, _spin: Vec3) -> Result<(), String> {
        Err("nothing turns by itself in this game".to_owned())
    }
    /// Kilograms of what falls or walks.
    fn mass(&self, _entity: EntityId) -> Option<f32> {
        None
    }
    /// Pushes something that falls by itself.
    fn push(&mut self, _entity: EntityId, _push: &Shove) -> Result<(), String> {
        Err("nothing falls by itself in this game".to_owned())
    }
    fn property(&self, entity: EntityId, key: &str) -> Option<ScriptValue>;
    /// `None` removes the property.
    fn set_property(
        &mut self,
        entity: EntityId,
        key: &str,
        value: Option<ScriptValue>,
    ) -> Result<(), String>;

    /// Creates a copy of a prefab at once, so that the script can go on with it. New ids must rise
    /// from one spawn to the next. The scripts it brings start at the next fixed step. Copies that
    /// are not for `everyone` exist on this computer only, with ids from [`FIRST_LOCAL_ID`] on.
    fn spawn(
        &mut self,
        prefab: &str,
        transform: Transform,
        properties: BTreeMap<String, ScriptValue>,
        everyone: bool,
    ) -> Result<Spawned, String>;
    /// Something that was just spawned is to end after so many seconds of steps. The host has
    /// [`ScriptRuntime::destroy`](crate::ScriptRuntime::destroy) do it then.
    fn set_lifetime(&mut self, entity: EntityId, seconds: f32);
    /// Called at the end of a fixed step, after `on_destroy` ran.
    fn destroy(&mut self, entity: EntityId);

    /// The nearest hit.
    fn raycast(&self, ray: Ray) -> Option<RayHit>;
    /// The layer that is most of the ground at a place. With `of` only if the place is where
    /// something touched that entity, and the entity is the ground.
    fn ground_material(&self, _at: Vec3, _of: Option<EntityId>) -> Option<GroundLayer> {
        None
    }

    /// Returns a handle for [`GameHost::stop_sound`].
    fn play_sound(&mut self, request: SoundRequest) -> Result<u64, String>;
    fn stop_sound(&mut self, handle: u64, fade: Option<f32>);
    /// Sets a sound parameter globally (`handle = None`) or on a playing sound (`handle = Some`).
    fn set_sound_param(
        &mut self,
        _name: &str,
        _value: f32,
        _handle: Option<u64>,
        _everyone: bool,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Sets a switch state globally (`handle = None`) or on a playing sound (`handle = Some`).
    fn set_sound_state(
        &mut self,
        _name: &str,
        _value: &str,
        _handle: Option<u64>,
        _everyone: bool,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Starts or switches interactive music.
    fn play_music(&mut self, _request: MusicRequest) -> Result<(), String> {
        Ok(())
    }
    /// Stops interactive music with an optional fade in seconds.
    fn stop_music(&mut self, _fade: Option<f32>, _everyone: bool) -> Result<(), String> {
        Ok(())
    }
    /// Plays a musical stinger synced to the current music grid.
    fn play_stinger(&mut self, _request: StingerRequest) -> Result<(), String> {
        Ok(())
    }
    /// Sets a mixer bus volume (`0.0` upwards) with an optional fade in seconds.
    fn set_bus_volume(
        &mut self,
        _bus: &str,
        _volume: f32,
        _fade: Option<f32>,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Applies a named mixer snapshot defined in a sound bank.
    fn apply_snapshot(&mut self, _name: &str, _fade: Option<f32>) -> Result<(), String> {
        Ok(())
    }
    /// Chooses how much work a picture is on this computer: `low`, `medium`, `high` or `best`.
    fn set_quality(&mut self, _level: &str) -> Result<(), String> {
        Ok(())
    }
    /// Chooses how edges get smooth on this computer: `temporal` or `samples`. With `None` the quality
    /// says it.
    fn set_smoothing(&mut self, _way: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    /// Whether this computer blurs what moves (`motion`), and what a camera is not focused at
    /// (`focus`). With `None` the quality says it.
    fn set_blur(&mut self, _what: &str, _on: Option<bool>) -> Result<(), String> {
        Ok(())
    }
    /// How many milliseconds the graphics card may take for a picture before it gets fewer pixels.
    /// `None` is no limit.
    fn set_gpu_time(&mut self, _ms: Option<f64>) -> Result<(), String> {
        Ok(())
    }
    /// Returns a handle for [`GameHost::stop_effect`].
    fn play_effect(&mut self, request: EffectRequest) -> Result<u64, String>;
    /// Lets no new particles appear. Those that are there live on.
    fn stop_effect(&mut self, handle: u64);
    fn play_animation(&mut self, entity: EntityId, request: AnimationRequest)
    -> Result<(), String>;
    /// Gives a value to the animation graph of an entity. `everyone` is as in [`SoundRequest`].
    fn set_graph_value(
        &mut self,
        entity: EntityId,
        name: &str,
        value: GraphValue,
        everyone: bool,
    ) -> Result<(), String>;
    /// Sets how much there is of a shape of the entity's model, such as a smile, whatever its
    /// animation does. `None` leaves it to the animation again. `everyone` is as in
    /// [`SoundRequest`].
    fn set_shape(
        &mut self,
        entity: EntityId,
        name: &str,
        weight: Option<f32>,
        everyone: bool,
    ) -> Result<(), String>;
    /// How much there is of each shape now.
    fn shapes(&self, entity: EntityId) -> Result<BTreeMap<String, f32>, String>;
    /// The state that a machine of the entity's animation graph is in or going to.
    fn graph_state(&self, entity: EntityId, machine: &str) -> Result<Option<String>, String>;
    /// Says where the figure is to be at the end of a stretch of a clip that its animation graph has
    /// a name for. It counts once, in [`Self::graph_motion`]. `None` takes it back.
    fn warp(&mut self, entity: EntityId, name: &str, to: Option<WarpTo>) -> Result<(), String>;
    /// `None` if the entity has no animation graph.
    fn graph_motion(&self, entity: EntityId) -> Option<GraphMotion>;

    /// State of an input action at this step, 0 to 1 for buttons and -1 to 1 for axes. Unknown
    /// actions are an error, so that typing mistakes show up. For replays the game records these.
    fn action(&self, action: &str) -> Result<f32, String>;
    /// State of the same action at the step before.
    fn previous_action(&self, action: &str) -> Result<f32, String>;

    /// Shows or replaces the text with that id.
    fn show_text(&mut self, id: &str, text: ScreenText);
    /// `None` clears every text.
    fn clear_text(&mut self, id: Option<&str>);
    fn show_menu(&mut self, id: &str, menu: Menu);
    fn close_menu(&mut self, id: &str);

    /// Shows a screen, or changes the one with that name. When the player uses it, the game passes
    /// the number of the handler to [`crate::ScriptRuntime::screen_used`].
    fn show_screen(
        &mut self,
        name: &str,
        node: game_ui::Node,
        options: ScreenOptions,
    ) -> Result<(), String>;
    fn close_screen(&mut self, name: &str);
    /// A screen of the level that was made in an editor. The files in it are named as the level
    /// names them.
    fn screen_file(&self, asset: &str) -> Result<Arc<game_ui::ScreenDef>, String>;

    /// Hides the mouse and keeps it in the window while the game has the input, so that turning a
    /// view never ends at the edge of the screen.
    fn hold_mouse(&mut self, held: bool);

    fn save_value(&mut self, key: &str, value: Option<ScriptValue>) -> Result<(), String>;
    fn load_value(&self, key: &str) -> Option<ScriptValue>;

    /// Win, lose, restart or go to another level. Remember the request and act on it after the
    /// runtime call returns.
    fn level_request(&mut self, request: LevelRequest) -> Result<(), String>;

    /// Output of `print` and `warn`, and every fault.
    fn log(&mut self, level: LogLevel, text: &str);

    // What follows is for worlds that are loaded in parts. Without it everything is always there.

    /// Whether the entity is still part of the game but not loaded, so that
    /// [`GameHost::exists`] is false.
    fn is_asleep(&self, _entity: EntityId) -> bool {
        false
    }

    /// Keeps an event for an entity that is not loaded and sends it again when it is. False if
    /// there is no such entity.
    fn keep_event(&mut self, _entity: EntityId, _event: &Event) -> bool {
        false
    }

    /// Loads what is around a place or an entity as if a player were there, under a name that a
    /// later call replaces. `None` ends it. It also ends with the entity `by`.
    fn load_around(
        &mut self,
        _by: EntityId,
        _name: &str,
        _around: Option<LoadPoint>,
    ) -> Result<(), String> {
        Ok(())
    }

    /// Whether everything within `reach` metres of a place is loaded.
    fn is_loaded(&self, _at: Vec3, _reach: f32) -> bool {
        true
    }

    /// Whether an entity stays loaded wherever the players are.
    fn keep_loaded(&mut self, _entity: EntityId, _keep: bool) -> Result<(), String> {
        Ok(())
    }

    /// Reads what a prefab needs, so that spawning it later does not have to wait for files.
    /// Returns whether everything is there.
    fn preload(&mut self, _prefab: &str) -> Result<bool, String> {
        Ok(true)
    }

    /// Whether a layer of the level is on.
    fn layer(&self, name: &str) -> Result<bool, String> {
        Err(format!("the level has no layer `{name}`"))
    }

    fn set_layer(&mut self, name: &str, _on: bool) -> Result<(), String> {
        Err(format!("the level has no layer `{name}`"))
    }

    // What follows is for games that several people play. Without it one player plays alone.

    fn side(&self) -> Side {
        Side {
            server: true,
            shows: true,
        }
    }

    /// Who plays at this computer.
    fn local_player(&self) -> Option<PlayerId> {
        self.side().shows.then_some(1)
    }

    /// In ascending order.
    fn players(&self) -> Vec<PlayerId> {
        self.local_player().into_iter().collect()
    }

    fn player(&self, player: PlayerId) -> Option<PlayerInfo> {
        (self.local_player() == Some(player)).then(|| PlayerInfo {
            name: "Player".to_owned(),
            connected: true,
            ping: 0.0,
        })
    }

    /// Whose entity it is. Children belong to the owner of what they hang on.
    fn owner(&self, _entity: EntityId) -> Option<PlayerId> {
        None
    }

    fn set_owner(&mut self, _entity: EntityId, _player: Option<PlayerId>) -> Result<(), String> {
        Err("this game does not know owners".to_owned())
    }

    fn set_net_rules(&mut self, _entity: EntityId, _rules: NetRules) -> Result<(), String> {
        Ok(())
    }

    /// Whether only this computer has the entity.
    fn is_local(&self, entity: EntityId) -> bool {
        entity >= FIRST_LOCAL_ID
    }

    /// Like [`GameHost::raycast`], with other things where a player saw them, `late` steps before
    /// the current one.
    fn raycast_seen_by(&self, _player: Option<PlayerId>, _late: u32, ray: Ray) -> Option<RayHit> {
        self.raycast(ray)
    }

    /// Sends a call to other computers. The runtime itself runs those for this one.
    fn send_call(
        &mut self,
        _call: &Call,
        _to: CallTarget,
        _reliable: bool,
        _max_bytes: usize,
    ) -> Result<(), String> {
        Ok(())
    }

    /// Things that come apart, for `entity:strike`, `world.blast` and `on_break`. A game without
    /// them answers `None`.
    fn breaking(&mut self) -> Option<&mut dyn crate::BreakHost> {
        None
    }

    /// Joints and vehicles, for `entity:join`, `entity:drive` and `on_joint_break`. A game without
    /// them answers `None`.
    fn joints(&mut self) -> Option<&mut dyn crate::JointHost> {
        None
    }

    /// What moves along with something else, for `entity:attach_to`. A game without it answers
    /// `None`.
    fn carrying(&mut self) -> Option<&mut dyn crate::CarryHost> {
        None
    }

    /// Cutscenes, for `entity:play_sequence`. A game without them answers `None`.
    fn sequences(&mut self) -> Option<&mut dyn crate::SequenceHost> {
        None
    }

    /// Paths and what moves along them, for `entity:path_at` and `entity:ride`. A game without them
    /// answers `None`.
    fn paths(&mut self) -> Option<&mut dyn crate::PathHost> {
        None
    }

    /// Marks on things, for the library `decals`. A game without them answers `None`.
    fn decals(&mut self) -> Option<&mut dyn crate::DecalHost> {
        None
    }

    /// What grows on the ground, for the library `plants`. A game without it answers `None`.
    fn plants(&mut self) -> Option<&mut dyn crate::PlantHost> {
        None
    }

    /// Water, for the library `water` and `entity.swimming`. A game without it answers `None`.
    fn water(&mut self) -> Option<&mut dyn crate::WaterHost> {
        None
    }

    /// Joints that follow things, for `entity:aim` and `entity:reach`. A game without them answers
    /// `None`.
    fn aiming(&mut self) -> Option<&mut dyn crate::AimHost> {
        None
    }

    /// Figures that fall down, for `entity:go_limp`. A game without them answers `None`.
    fn limp(&mut self) -> Option<&mut dyn crate::LimpHost> {
        None
    }

    /// Hosting and joining, for `net.host`, `net.join` and `net.state`. A game that is always played
    /// alone answers `None`.
    fn meeting(&mut self) -> Option<&mut dyn crate::MeetHost> {
        None
    }

    /// Lights, colours and what is seen, for `entity:set_light`, `entity.visible` and the like. A game
    /// that shows nothing answers `None`.
    fn looks(&mut self) -> Option<&mut dyn crate::LookHost> {
        None
    }

    /// Pausing, the speed of time and the end of the program. Without it time always goes on.
    fn clock(&mut self) -> Option<&mut dyn crate::ClockHost> {
        None
    }

    /// Texts in several languages, for the `text` library. A game with only one answers `None`.
    fn words(&mut self) -> Option<&mut dyn crate::WordHost> {
        None
    }

    /// The mouse, the devices and the picture of the player here. A game that nobody sees answers
    /// `None`.
    fn sight(&mut self) -> Option<&mut dyn crate::SightHost> {
        None
    }

    /// Characters that decide by themselves, for `entity:notice`, `world.noise` and the like. A game
    /// without them answers `None`.
    fn minds(&mut self) -> Option<&mut dyn crate::MindHost> {
        None
    }

    /// Walkers and the ground they walk on, for `entity:walk_to`, `nav.path` and the hooks of
    /// walkers. A game without them answers `None`.
    fn navigation(&mut self) -> Option<&mut dyn crate::NavHost> {
        None
    }
}
