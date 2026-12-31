//! Gameplay scripts in Luau, sandboxed and repeatable.
//!
//! A game implements [`GameHost`] and drives a [`ScriptRuntime`]. The runtime knows nothing about
//! rendering, physics or files: it runs the hooks of every scripted entity in a fixed order and
//! passes what scripts ask for to the host. [`headless::HeadlessGame`] is a small in-memory host
//! for tests and tools.
//!
//! See `README.md` for the script API, the order inside a frame and the rules for replays.

mod aim;
mod api;
mod breaking;
mod carry;
mod clock;
#[cfg(feature = "debugger")]
pub mod debug;
mod decals;
mod entity;
mod fault;
mod forces;
pub mod headless;
mod host;
mod interface;
mod joints;
mod language;
mod limp;
mod look;
mod meet;
mod minds;
mod nav;
mod net;
mod paths;
mod plants;
mod quick;
mod runtime;
mod safepoint;
mod sequence;
mod shared;
mod sight;
pub mod space;
mod thread_time;
mod tool;
mod value;
mod vm;
mod water;

pub use aim::{AimHost, Goal, How, Mark};
pub use breaking::{BreakCause, BreakEvent, BreakHost};
pub use carry::CarryHost;
pub use clock::ClockHost;
pub use decals::{DecalHost, DecalRequest, TrackRequest};
pub use fault::{Fault, FaultKind};
pub use host::{
    AnimationRequest, EffectRequest, EntityId, FIRST_LOCAL_ID, GameHost, GraphMotion, GraphValue,
    LevelRequest, LoadCenter, LoadPoint, LogLevel, Menu, MusicRequest, MusicSync, Ray, RayHit,
    ScreenOptions, ScreenPlace, ScreenText, ScriptBinding, Shove, SoundRequest, Spawned,
    StingerRequest, WarpTo,
};
pub use joints::{JointBreak, JointHost, JointReport, Pedals, VehicleReport, WheelReport};
pub use language::{LanguageInfo, WordHost};
pub use limp::{Blow, Fall, LimbHit, LimpHost, LyingOn, Push};
pub use look::{
    CameraChange, Coloring, EffectChange, LightChange, LightNow, Look, LookHost, MaterialChange,
};
pub use meet::{FoundGame, HostWish, Invitation, MeetHost, Standing};
pub use minds::{MindHost, Sensed, TaskState};
pub use nav::{NavHost, NavPath, WalkEvent, WalkOptions, WalkTarget, Walking};
pub use net::{Audience, Call, CallTarget, NetRules, PlayerId, PlayerInfo, Side};
pub use paths::{PathHost, PathSpot, RideRequest, Riding};
pub use plants::{PlantFound, PlantHost};
pub use runtime::{
    Contact, ContactKind, Event, KeptScript, ReloadReport, ScriptCost, ScriptRuntime,
};
pub use sequence::{SequenceHost, SequenceNow, SequenceRequest};
pub use shared::ScriptLimits;
pub use sight::{ControlName, Daylight, Device, SightHost};
pub use thread_time::thread_time;
pub use tool::{
    TOOL_FOLDER, Tool, ToolHost, command_definitions, is_tool, run_tool, tool_definitions,
};
pub use value::ScriptValue;
pub use vm::{HOOKS, REMOVED, required_path, requires};
pub use water::{InWater, WaterHost, WaterSpot};

/// Whether the game calls the function of a script with this name by itself.
pub fn is_hook(name: &str) -> bool {
    vm::HOOKS.contains(&name)
}

/// Type definitions of the script API for editors, in the format `luau-lsp` reads.
pub const TYPE_DEFINITIONS: &str = include_str!("../types/forge.d.luau");
