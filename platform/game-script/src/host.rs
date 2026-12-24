//! What a game provides to its scripts.

use std::collections::BTreeMap;

use foundation::transform::Transform;
use foundation::vec::Vec3;

use crate::value::ScriptValue;

/// Stable id of an entity. Ids must stay below 2^53, which every id of a level file and
/// [`live_link::level_document::FIRST_RUNTIME_ENTITY_ID`] upwards does.
pub type EntityId = u64;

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
pub struct RayHit {
    pub entity: EntityId,
    pub point: Vec3,
    pub normal: Vec3,
    pub distance: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SoundRequest {
    /// Asset name of the sound.
    pub sound: String,
    /// Where it plays. `None` plays it everywhere at the same volume.
    pub at: Option<Vec3>,
    pub volume: f32,
    pub pitch: f32,
    pub looping: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnimationRequest {
    pub clip: String,
    pub looping: bool,
    pub speed: f32,
    /// Seconds to blend from the clip that plays now.
    pub blend: f32,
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
    fn property(&self, entity: EntityId, key: &str) -> Option<ScriptValue>;
    /// `None` removes the property.
    fn set_property(
        &mut self,
        entity: EntityId,
        key: &str,
        value: Option<ScriptValue>,
    ) -> Result<(), String>;

    /// Creates a copy of a prefab at once, so that the script can go on with it. New ids must rise
    /// from one spawn to the next. The scripts it brings start at the next fixed step.
    fn spawn(
        &mut self,
        prefab: &str,
        transform: Transform,
        properties: BTreeMap<String, ScriptValue>,
    ) -> Result<Spawned, String>;
    /// Called at the end of a fixed step, after `on_destroy` ran.
    fn destroy(&mut self, entity: EntityId);

    /// The nearest hit. `direction` has length one. `ignore` and its children are not hit.
    fn raycast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        ignore: Option<EntityId>,
    ) -> Option<RayHit>;

    /// Returns a handle for [`GameHost::stop_sound`].
    fn play_sound(&mut self, request: SoundRequest) -> Result<u64, String>;
    fn stop_sound(&mut self, handle: u64);
    fn play_animation(&mut self, entity: EntityId, request: AnimationRequest)
    -> Result<(), String>;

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

    fn save_value(&mut self, key: &str, value: Option<ScriptValue>) -> Result<(), String>;
    fn load_value(&self, key: &str) -> Option<ScriptValue>;

    /// Win, lose, restart or go to another level. Remember the request and act on it after the
    /// runtime call returns.
    fn level_request(&mut self, request: LevelRequest) -> Result<(), String>;

    /// Output of `print` and `warn`, and every fault.
    fn log(&mut self, level: LogLevel, text: &str);
}
