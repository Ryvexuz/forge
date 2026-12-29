//! Plays version 2 levels: entities, physics, scripts, input, sound, screens and saves.
//!
//! [`Project::open`] finds the files that belong to a level and [`Game::new`] starts it. A game
//! takes window events with [`Game::event`], lets time pass with [`Game::frame`], and then says
//! what to show ([`Game::picture`]) and what to play ([`Game::take_sounds`]) as plain data.
//! [`Show`] hands the one to `gpu::scene` and [`Speaker`] the other to `game-audio`.
//!
//! Steps have a fixed length, frames do not. What is drawn lies between the last two steps.

mod assets;
mod bank;
mod bodies;
mod breaking;
mod carry;
mod clock;
mod costs;
mod cover;
mod crew;
mod decals;
mod effects;
mod entities;
mod far;
mod feet;
mod floor;
mod game;
mod goals;
mod greenery;
mod grips;
mod ground;
mod input;
mod joints;
mod kept;
mod laid;
mod languages;
mod limp;
mod lives;
mod look;
mod looks;
mod loose;
mod map;
mod marks;
mod materials;
mod meet;
mod memory;
mod minds;
mod models;
mod nav_picture;
mod nearby;
mod net;
mod online;
mod overlay;
mod package;
mod picture;
mod planted;
mod plants;
mod pools;
mod project;
mod puffs;
mod refresh;
mod rehearse;
mod rides;
mod run;
mod saves;
mod screen;
mod sequences;
mod show;
mod sight;
pub use sight::finish_at;
mod solid;
mod sound;
mod speaker;
mod state;
mod stream;
mod table;
mod touch;
mod translating;
mod vehicles;
mod walk;
mod water;
mod window;

pub use bank::{
    BANK_DESCRIPTION, BUSES, BankPart, BusSnapshot, LevelSoundBanks, MusicBank, MusicLayerDef,
    MusicPlaylistDef, MusicSegmentDef, MusicStart, MusicStateDef, MusicTransitionDef, SnapshotDef,
    SoundBank,
};
pub use breaking::{CutLine, CutPreview, Cuts};
pub use costs::{CostReport, LongStep};
pub use cover::CoverScreen;
pub use decals::{LoadedDecal, ShownDecal, ShownTrack, hung};
pub use effects::{LoadedEffect, Surroundings, air, place_of, tuning_of};
pub use entities::{Entities, Entity};
pub use game::{Game, GameOptions, Outcome};
pub use game_net::{Conditions, Link, PublicKey, ServerKey, Shaped, SimLink, SimNet, UdpLink};
pub use game_physics::Mesh;
/// What a parameter of a material is on one thing.
pub use gpu::scene::GraphValue as MaterialValue;
pub use ground::Ground;
pub use input::{ActionState, Binding, Control, INPUT_FILE, Input, InputMap};
pub use laid::{LaidThing, PathInLevel, PathPreview, PathScene, ShownPaths};
pub use languages::{LanguageChoice, Languages, WORDS_ENDING, WORDS_FOLDER};
pub use look::{SCENE_MATERIAL, SceneDress, materials_named, scene_looks};
pub use looks::{Blurs, GpuTime, Looks, smoothing};
pub use materials::{GroundPicture, LaidMaterial, LoadedMaterial, ShownDress, Wardrobe};
pub use meet::Doors;
pub use minds::MindReport;
pub use models::{Animation, GraphEvent, Model, ReadyGraph, Rig, Rows, ShownPose, ToldClip};
pub use nav_picture::{NAV_AREA_COLORS, nav_area_color};
pub use net::{Connection, HostOptions, JoinOptions, NETWORK_FILE, NetReport, NetSettings, Role};
pub use online::{Company, Online, USUAL_PORT, attend, invitation, serve};
pub use overlay::{Overlay, draw_paint};
pub use package::{PACKAGE_MANIFEST, Package, Player, export, is_package};
pub use picture::{
    Lens, Picture, ShownEffect, ShownLight, ShownModel, View, lamps_of, looking, seen_by,
};
pub use pools::ShownWater;
pub use project::{LoadedLevel, Project, is_level};
pub use refresh::refresh;
pub use rehearse::{Audience, Rehearsed, rehearse, rehearse_for};
pub use run::{SmokeReport, Source, smoke};
pub use saves::{Saves, user_folder};
pub use screen::{Choice, Screen};
pub use sequences::{Cover, Rest, degrees, has_place, next_to};
pub use show::{Show, keep_pipelines};
pub use solid::GroundAround;
pub use sound::{SCRIPT_RANGE, SoundCommand, Voice};
pub use speaker::Speaker;
pub use state::{STEP, TERRAIN_ENTITY, World};
pub use stream::PartsReport;
pub use translating::{
    check_words, export_words, find_uses, import_and_save, import_words, save_table, uses_of,
    words_report,
};
pub use vfx::Air;
pub use walk::{GoalTo, NavDrawing, NavPreview, WalkGoal};
pub use window::play;
