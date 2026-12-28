//! Level format version 2 (`BSLEVEL 2`): levels that bring their own models, sounds and scripts.
//!
//! Version 1 ([`crate::level`]) describes one built-in game: four kinds of entity, three biomes.
//! A [`LevelDocument`] instead lists the asset files it uses, gives every entity optional
//! components, and lets entities be placed copies of a [`Prefab`]. [`LevelDocument::from_text`]
//! also reads version 1 files and converts them.
//!
//! The text form is described in `docs/LEVEL2.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;

use crate::land::Land;
use crate::level::{LevelError, SculptStamp, TerrainHeightfield};

mod assets;
mod catalog;
mod convert;
mod expand;
mod grips;
mod moving;
mod paths;
mod plants;
mod refresh;
mod scene;
mod text;
mod thinking;
mod uses;
mod validate;
mod water;

pub use assets::{Asset, AssetKind};
pub use catalog::LevelFormat;
pub use expand::{ResolvedEntity, entity_in_file, prefab_child_id};
pub use grips::{Grip, Grips};
pub use moving::{BallLimits, Drive, Falling, Guide, Joint, JointKind, Ragdoll, Vehicle, Wheel};
pub use paths::{
    AtEnd, Bend, InRow, LEAST_STEP, Lies, MAX_ALONG_PATH, MAX_PATH_POINTS, MAX_PATH_ROWS, Path,
    PathPoint, PathRow, RideTurn, Rides, Road, RoadSurface, Solid,
};
pub use plants::{
    Clearing, LEAST_SOLID_SPACING, LEAST_SPACING, MAX_CLEARING, MAX_CLEARINGS, MAX_PLANT_ROWS,
    MAX_PLANTS, Plant, Trunk,
};
pub use refresh::Refreshed;
pub use scene::Sequence;
pub use thinking::Senses;
pub use validate::is_identifier;
pub use water::{STEEPEST_WAVES, Water, WaterKind, Waves};

pub const LEVEL_DOCUMENT_HEADER: &str = "BSLEVEL 2";
pub const MAX_DOCUMENT_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_DOCUMENT_ASSETS: usize = 16_384;
pub const MAX_DOCUMENT_PREFABS: usize = 4_096;
pub const MAX_PREFAB_NODES: usize = 1_000;
pub const MAX_DOCUMENT_ENTITIES: usize = 100_000;
/// Entities after every prefab has been unfolded.
pub const MAX_RESOLVED_ENTITIES: usize = 400_000;
pub const MAX_PARENT_DEPTH: usize = 64;
/// Hands and feet that hold on to one thing.
pub const MAX_GRIPS: usize = 16;
pub const MAX_HEIGHTFIELD_SIDE: usize = 1_025;
pub const MAX_GROUND_LAYERS: usize = 8;
pub const MAX_WORLD_LAYERS: usize = 64;
/// Pieces that one object breaks into in the end.
pub const MAX_BREAK_PIECES: u32 = 5_000;
/// Smaller ones that each piece can break into.
pub const MAX_BREAK_AGAIN: u32 = 64;
/// Sizes of walker in one level, each with a surface of its own.
pub const MAX_NAV_SIZES: usize = 4;
/// Ground areas besides `ground`.
pub const MAX_NAV_AREAS: usize = 63;
/// The finest squares a surface is measured in, in metres.
pub const MIN_NAV_CELL: f32 = 0.05;
/// What ordinary ground is called.
pub const NAV_GROUND: &str = "ground";
/// Smallest side of a [`Parts::cell`] in metres.
pub const MIN_CELL: f32 = 8.0;
/// How many cells [`Parts::reach`] may span, so that one step can look at all of them.
pub const MAX_REACH_CELLS: f32 = 32.0;

/// Largest id a level file may give an entity. Larger ids belong to prefab children
/// ([`prefab_child_id`]) and to entities a game creates while it runs
/// ([`FIRST_RUNTIME_ENTITY_ID`] and up). All of them fit a double exactly, so scripts can hold them.
pub const MAX_AUTHORED_ENTITY_ID: u64 = u32::MAX as u64;
/// Largest id of a node inside a prefab.
pub const MAX_PREFAB_NODE_ID: u32 = u16::MAX as u32;
/// First id free for entities created while the game runs.
pub const FIRST_RUNTIME_ENTITY_ID: u64 = 1 << 50;

/// A typed value for script parameters and free-form properties.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Number(f64),
    Text(String),
    Vec3([f32; 3]),
    /// Another entity of the level. Inside a prefab it names a node of that prefab.
    Entity(u64),
    /// An entry of the asset table.
    Asset(String),
}

impl Value {
    /// The type word used in the text form.
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Bool(_) => "bool",
            Self::Number(_) => "number",
            Self::Text(_) => "text",
            Self::Vec3(_) => "vec3",
            Self::Entity(_) => "entity",
            Self::Asset(_) => "asset",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LevelDocument {
    pub name: String,
    pub world: WorldSettings,
    pub terrain: Option<Terrain>,
    /// Files the level uses, by the short name the rest of the level refers to.
    pub assets: BTreeMap<String, Asset>,
    pub prefabs: BTreeMap<String, Prefab>,
    /// Entities by their stable id.
    pub entities: BTreeMap<u64, Entity>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorldSettings {
    /// Playable area in metres: width, height and depth, centred on the origin in x and z.
    pub size: [f32; 3],
    /// Metres per second squared.
    pub gravity: [f32; 3],
    /// Metres per second. It carries smoke and other particles along.
    pub wind: [f32; 3],
    pub sky: Sky,
    pub sun: Option<Sun>,
    pub fog: Option<Fog>,
    pub mist: Option<Mist>,
    pub look: Look,
    pub finish: Finish,
    /// The asset with the colours of [`Finish::table`].
    pub color_table: Option<String>,
    /// `None` keeps the whole level loaded.
    pub parts: Option<Parts>,
    /// Groups of entities that scripts switch on and off, and whether they are on at the start.
    pub layers: BTreeMap<String, bool>,
    /// What changes in the level is kept in the saved game.
    pub remember: bool,
    /// The sizes that walkers can have, each with a surface of its own. The first is the one a
    /// walker gets that names none. Empty means the level has no navigation.
    pub navigation: Vec<NavSize>,
    /// What a metre costs in the ground areas that `nav-volume` and `nav-link` lines name.
    /// Ordinary ground is `ground` and costs 1.
    pub nav_areas: BTreeMap<String, f32>,
    pub properties: BTreeMap<String, Value>,
}

/// How a level is loaded piece by piece. The pieces are squares on the ground, and an entity
/// belongs to the one it stands in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parts {
    /// Side of a square in metres.
    pub cell: f32,
    /// Everything within this many metres of a player is loaded.
    pub reach: f32,
    /// Beyond `reach` and up to here, simple stand-ins are drawn. Zero draws none.
    pub far: f32,
    /// Models and sounds that nothing uses at the moment stay in memory until all of them together
    /// need more than this many MiB.
    pub memory: u32,
}

impl Parts {
    pub const DEFAULT_MEMORY: u32 = 1024;

    pub fn new(cell: f32) -> Self {
        Self {
            cell,
            reach: 3.0 * cell,
            far: 0.0,
            memory: Self::DEFAULT_MEMORY,
        }
    }
}

impl Default for WorldSettings {
    fn default() -> Self {
        Self {
            size: [100.0, 100.0, 100.0],
            gravity: [0.0, -9.81, 0.0],
            wind: [0.0; 3],
            sky: Sky::default(),
            sun: Some(Sun::default()),
            fog: None,
            mist: None,
            look: Look::default(),
            finish: Finish::default(),
            color_table: None,
            parts: None,
            layers: BTreeMap::new(),
            remember: false,
            navigation: Vec::new(),
            nav_areas: BTreeMap::new(),
            properties: BTreeMap::new(),
        }
    }
}

/// Colours are linear RGB.
#[derive(Clone, Debug, PartialEq)]
pub struct Sky {
    pub top: [f32; 3],
    pub horizon: [f32; 3],
    /// Strength of the light the sky itself gives.
    pub ambient: f32,
    /// Panorama from the asset table, drawn instead of the two colours.
    pub texture: Option<String>,
    /// Works the colours out from where the sun stands, unless there is a panorama.
    pub air: Option<Air>,
    /// How much of the light that falls on them surfaces pass on to others: one as they are. With
    /// zero light does not bounce, and the sky lights rooms like open land.
    pub bounce: f32,
    /// How much of what stands around smooth surfaces mirror, from 0 to 1. Otherwise they mirror the
    /// sky and the light around.
    pub mirrors: f32,
}

impl Default for Sky {
    fn default() -> Self {
        Self {
            top: [0.18, 0.36, 0.72],
            horizon: [0.62, 0.74, 0.88],
            ambient: 0.3,
            texture: None,
            air: None,
            bounce: 0.0,
            mirrors: 0.0,
        }
    }
}

/// The air around the planet. The colour of the sun is then what it sends to the top of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Air {
    /// How much dust and moisture it has: one on a clear day, and ten make it hazy.
    pub dust: f32,
    /// How much air there is, one as on Earth.
    pub density: f32,
    /// How much of the sky is behind clouds, from 0 to 1.
    pub clouds: f32,
    /// Metres from the height zero of the level to where clouds begin, and from there to the top of the highest.
    pub clouds_from: f32,
    pub clouds_high: f32,
    /// Metres from the sea to the height zero of the level.
    pub above: f32,
    /// How bright stars are at night, one as they look to eyes that are used to the dark.
    pub stars: f32,
    /// How much of each colour the land around sends back.
    pub land: [f32; 3],
}

impl Default for Air {
    fn default() -> Self {
        Self {
            dust: 1.0,
            density: 1.0,
            clouds: 0.25,
            clouds_from: 1200.0,
            clouds_high: 1400.0,
            above: 100.0,
            stars: 1.0,
            land: [0.2, 0.19, 0.17],
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sun {
    /// The way the light travels. Need not have length one.
    pub direction: [f32; 3],
    pub color: [f32; 3],
    pub intensity: f32,
    pub shadows: bool,
}

impl Default for Sun {
    fn default() -> Self {
        Self {
            direction: [-0.4, -1.0, -0.3],
            color: [1.0, 0.96, 0.9],
            intensity: 3.0,
            shadows: true,
        }
    }
}

/// How light of any strength becomes a colour on the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Curve {
    /// Colours of things in plain light come out as they are.
    #[default]
    Neutral,
    /// Like film: soft in bright parts, and pale in deep colours.
    Film,
    /// For lamps, fire and sun: what is bright keeps most of its colour.
    Natural,
}

impl Curve {
    pub const ALL: [(Self, &'static str); 3] = [
        (Self::Neutral, "neutral"),
        (Self::Film, "film"),
        (Self::Natural, "natural"),
    ];
}

/// The temperature in kelvin of light that is white without a change.
const DAYLIGHT: f32 = 6500.0;

/// The least and most that light can have to look white.
pub(crate) const WHITES: [f32; 2] = [1700.0, 20_000.0];

/// How the picture gets from light to the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub curve: Curve,
    /// Stops by which the picture is brighter than its light. All there is without `adapt`, and on top of that
    /// with it.
    pub exposure: f32,
    /// The temperature in kelvin of light that looks white, 6500 for daylight and 2700 for a light bulb.
    pub white: f32,
    /// How far exposure goes on the way to an even brightness when the picture gets darker or brighter,
    /// from 0 to 1.
    pub adapt: f32,
    /// How many stops it may go down and up.
    pub stops: [f32; 2],
    /// How far dark and bright parts of a picture go on the way to middle grey, from 0 to 1.
    pub even: [f32; 2],
}

impl Default for Look {
    fn default() -> Self {
        Self {
            curve: Curve::Neutral,
            exposure: 0.0,
            white: DAYLIGHT,
            adapt: 0.0,
            stops: [-3.0, 2.0],
            even: [0.0; 2],
        }
    }
}

/// What is done to a picture at the end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Finish {
    pub exposure: f32,
    /// The temperature in kelvin of light that looks white, on top of [`Look::white`]: with 6500 that alone
    /// counts. See [`Self::white_after`].
    pub white: f32,
    pub saturation: f32,
    pub contrast: f32,
    /// How far bright light spills over what is beside it.
    pub bloom: f32,
    /// How much darker corners are.
    pub vignette: f32,
    /// From -1 for cold to 1 for warm.
    pub warmth: f32,
    /// From -1 for green to 1 for pink.
    pub tint: f32,
    /// How far colours go to those that the color table of the level has for them.
    pub table: f32,
    /// As on film.
    pub grain: f32,
    /// How far colours come apart towards the corners, as in a simple lens.
    pub fringe: f32,
    /// For how much of the time between two pictures the shutter of the camera is open. What moves in that
    /// time is blurred.
    pub shutter: f32,
    /// What the light of dark parts of the picture, of those in the middle and of bright ones is multiplied by.
    pub dark: [f32; 3],
    pub middle: [f32; 3],
    pub bright: [f32; 3],
}

impl Default for Finish {
    fn default() -> Self {
        Self {
            exposure: 1.0,
            white: DAYLIGHT,
            saturation: 1.0,
            contrast: 1.0,
            bloom: 0.05,
            vignette: 0.0,
            warmth: 0.0,
            tint: 0.0,
            table: 1.0,
            grain: 0.0,
            fringe: 0.0,
            shutter: 0.0,
            dark: [1.0; 3],
            middle: [1.0; 3],
            bright: [1.0; 3],
        }
    }
}

impl Finish {
    /// All single numbers with their names and the least and most that they can be.
    pub fn numbers(&mut self) -> [(&'static str, &mut f32, [f32; 2]); 12] {
        [
            ("exposure", &mut self.exposure, [0.0, 16.0]),
            ("white", &mut self.white, WHITES),
            ("saturation", &mut self.saturation, [0.0, 4.0]),
            ("contrast", &mut self.contrast, [0.0, 4.0]),
            ("bloom", &mut self.bloom, [0.0, 1.0]),
            ("vignette", &mut self.vignette, [0.0, 1.0]),
            ("warmth", &mut self.warmth, [-1.0, 1.0]),
            ("tint", &mut self.tint, [-1.0, 1.0]),
            ("table", &mut self.table, [0.0, 1.0]),
            ("grain", &mut self.grain, [0.0, 1.0]),
            ("fringe", &mut self.fringe, [0.0, 1.0]),
            ("shutter", &mut self.shutter, [0.0, 1.0]),
        ]
    }

    /// The same for colours. No part of them is above [`Self::MOST_COLOR`].
    pub fn colors(&mut self) -> [(&'static str, &mut [f32; 3]); 3] {
        [
            ("dark", &mut self.dark),
            ("middle", &mut self.middle),
            ("bright", &mut self.bright),
        ]
    }

    pub const MOST_COLOR: f32 = 8.0;

    /// The white of a look and that of this together, in kelvin. Equal steps of one over the temperature look
    /// equal, so those add up.
    #[must_use]
    pub fn white_after(&self, look: &Look) -> f32 {
        if self.white == DAYLIGHT {
            return look.white;
        }
        let [least, most] = WHITES.map(f32::recip);
        let both = look.white.recip() + (self.white.recip() - DAYLIGHT.recip());
        both.clamp(most, least).recip()
    }

    /// This part of the way to another one.
    #[must_use]
    pub fn mixed(mut self, mut to: Self, part: f32) -> Self {
        let between = |a: &mut f32, b: f32| *a += (b - *a) * part;
        for ((_, a, _), (_, b, _)) in self.numbers().into_iter().zip(to.numbers()) {
            between(a, *b);
        }
        for ((_, a), (_, b)) in self.colors().into_iter().zip(to.colors()) {
            a.iter_mut().zip(b).for_each(|(a, b)| between(a, *b));
        }
        self
    }
}

/// Fine drops or dust in the air, in which the light of lamps and the sun can be seen on its way.
#[derive(Clone, Debug, PartialEq)]
pub struct Mist {
    /// Share of light lost per metre at the floor.
    pub density: f32,
    /// Metres above the floor at which a third of it is left. Zero for the same everywhere.
    pub height: f32,
    pub floor: f32,
    /// What is left of the light that it scatters.
    pub color: [f32; 3],
    /// How much of the light goes on the way it came rather than to all sides, below one.
    pub forward: f32,
}

impl Default for Mist {
    fn default() -> Self {
        Self {
            density: 0.02,
            height: 0.0,
            floor: 0.0,
            color: [1.0; 3],
            forward: 0.5,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fog {
    pub color: [f32; 3],
    /// Share of light lost per metre.
    pub density: f32,
    /// Distance in metres at which fog begins.
    pub start: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Terrain {
    /// Side of the square terrain in metres.
    pub size: f32,
    pub height_scale: f32,
    /// Name of the ground look, chosen by the game. Version 1 biomes land here.
    pub surface: String,
    pub heightfield: Option<TerrainHeightfield>,
    pub stamps: Vec<SculptStamp>,
    /// What the ground is made of. Without any, the game chooses by `surface`.
    pub layers: Vec<GroundLayer>,
    /// How the layers are mixed. Without it, the first layer covers everything.
    pub mix: Option<LayerMix>,
    /// What grows on it by itself.
    pub plants: Vec<Plant>,
    /// Where it does not.
    pub clearings: Vec<Clearing>,
    /// An asset with the heights, the mix and the holes, for ground that is too large to be here.
    pub file: Option<String>,
    /// What is in that file, once somebody has opened it, and what an editor has made of it.
    pub land: Option<Land>,
}

impl Terrain {
    /// Points along a side of ground that has no heights yet.
    pub(crate) const PLAIN_SIDE: usize = 257;

    /// Flat ground with a look the game chooses.
    pub fn flat(size: f32) -> Self {
        Self {
            size,
            height_scale: 1.0,
            surface: "default".to_owned(),
            heightfield: None,
            stamps: Vec::new(),
            layers: Vec::new(),
            mix: None,
            plants: Vec::new(),
            clearings: Vec::new(),
            file: None,
            land: None,
        }
    }

    /// Gives a layer another name, also where plants say that they grow on it.
    pub fn rename_layer(&mut self, index: usize, name: &str) {
        let Some(layer) = self.layers.get_mut(index) else {
            return;
        };
        let old = std::mem::replace(&mut layer.name, name.to_owned());
        for on in self.plants.iter_mut().filter_map(|plant| plant.on.as_mut()) {
            if *on == old {
                name.clone_into(on);
            }
        }
    }

    /// Gives a kind of plants another name, also where only it is kept away.
    pub fn rename_plant(&mut self, index: usize, name: &str) {
        let Some(plant) = self.plants.get_mut(index) else {
            return;
        };
        let old = std::mem::replace(&mut plant.name, name.to_owned());
        for of in (self.clearings.iter_mut()).filter_map(|clearing| clearing.of.as_mut()) {
            if *of == old {
                name.clone_into(of);
            }
        }
    }

    /// Turns the round strokes into heights, later ones on top of earlier ones. Ground without
    /// heights of its own gets a fine flat grid first.
    pub fn settle(&mut self) -> &mut TerrainHeightfield {
        let field = self.heightfield.get_or_insert_with(|| TerrainHeightfield {
            ncols: Self::PLAIN_SIDE,
            nrows: Self::PLAIN_SIDE,
            heights: vec![0.0; Self::PLAIN_SIDE * Self::PLAIN_SIDE],
        });
        let size = f64::from(self.size);
        let cell = [field.ncols, field.nrows].map(|n| size / (n - 1) as f64);
        for stamp in self.stamps.drain(..) {
            let radius = f64::from(stamp.radius);
            let away = |index: usize, axis: usize| {
                let centre = f64::from(stamp.center[axis * 2]);
                (index as f64 * cell[axis] - size * 0.5 - centre) / radius
            };
            for (row, heights) in field.heights.chunks_exact_mut(field.ncols).enumerate() {
                let z = away(row, 1);
                for (column, height) in heights.iter_mut().enumerate() {
                    let near = 1.0 - away(column, 0).powi(2) - z * z;
                    if near > 0.0 {
                        let to = f64::from(*height) + f64::from(stamp.delta_y) * near * near;
                        *height = to as f32;
                    }
                }
            }
        }
        field
    }
}

/// One material of the ground, such as grass or rock.
#[derive(Clone, Debug, PartialEq)]
pub struct GroundLayer {
    pub name: String,
    /// Colour picture from the asset table, repeated every `tile` metres.
    pub texture: Option<String>,
    /// Normal map from the asset table.
    pub normal: Option<String>,
    /// Material of nodes from the asset table whose pictures it has in the place of these two, laid
    /// as they are there, with its roughness. What it is like to touch counts where the layer says
    /// nothing itself.
    pub material: Option<String>,
    pub tile: f32,
    /// Linear RGB, multiplied with the texture.
    pub color: [f32; 3],
    /// 0 is a mirror, 1 is chalk.
    pub roughness: f32,
    /// How hard it is to slide on it, as [`Collider::friction`]. Where layers mix, this and the next
    /// two mix as well.
    pub friction: f32,
    /// 0 stops dead, 1 throws back at full speed.
    pub bounce: f32,
    /// How well tyres hold on it, 1 as on a dry road. `None` goes by the friction.
    pub grip: Option<f32>,
    /// Sounds from the asset table, or events of its sound banks, for scripts: of a foot, and of
    /// something that hits it.
    pub step: Option<String>,
    pub hit: Option<String>,
    /// Effect from the asset table of what flies up, for scripts.
    pub dust: Option<String>,
}

impl GroundLayer {
    /// What is usual for [`Self::friction`].
    pub const FRICTION: f32 = 0.5;

    /// How well tyres hold on it.
    #[must_use]
    pub fn tyre_grip(&self) -> f32 {
        self.grip.unwrap_or(self.friction / Self::FRICTION)
    }

    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            texture: None,
            normal: None,
            material: None,
            tile: 4.0,
            color: [1.0; 3],
            roughness: 0.9,
            friction: Self::FRICTION,
            bounce: 0.0,
            grip: None,
            step: None,
            hit: None,
            dust: None,
        }
    }
}

/// The share of every layer at a grid of points that spans the terrain like the heights do. The
/// two grids can have different numbers of points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerMix {
    pub ncols: usize,
    pub nrows: usize,
    /// Row by row, and at each point one byte for every layer. They add up to 255.
    pub shares: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entity {
    pub name: String,
    pub parent: Option<u64>,
    /// Relative to the parent, or to the world without one.
    pub transform: Transform,
    /// Loaded wherever the players are. This and `layer` count for the outermost entity, and what
    /// hangs on it goes with it.
    pub always: bool,
    /// One of [`WorldSettings::layers`].
    pub layer: Option<String>,
    pub content: Content,
}

impl Entity {
    pub fn new(name: impl Into<String>, components: Components) -> Self {
        Self {
            name: name.into(),
            parent: None,
            transform: Transform::IDENTITY,
            always: false,
            layer: None,
            content: Content::Own(Box::new(components)),
        }
    }

    #[must_use]
    pub fn at(mut self, position: [f32; 3]) -> Self {
        self.transform.translation = Vec3::from_array(position);
        self
    }
}

/// An entity either carries its own components or is a placed copy of a prefab.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    Own(Box<Components>),
    Instance(PrefabInstance),
}

/// A reusable group of entities. Exactly one node has no parent: the root. The root carries no
/// transform of its own, because the instance places it.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Prefab {
    pub nodes: BTreeMap<u32, PrefabNode>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PrefabNode {
    pub name: String,
    pub parent: Option<u32>,
    pub transform: Transform,
    pub components: Components,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct PrefabInstance {
    pub prefab: String,
    /// Changes for this copy only, by prefab node id.
    pub overrides: BTreeMap<u32, Override>,
}

/// What one copy of a prefab changes on one node.
///
/// Removals apply first. A component in `set` replaces the prefab's whole component, while tags,
/// properties and `params` are added to the prefab's own and win where both name the same key.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Override {
    pub position: Option<[f32; 3]>,
    pub rotation: Option<Quat>,
    pub scale: Option<[f32; 3]>,
    pub remove: BTreeSet<ComponentKind>,
    pub set: Components,
    pub params: BTreeMap<String, Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ComponentKind {
    Model,
    Collider,
    Falling,
    Breakable,
    Light,
    Effect,
    Decal,
    Sound,
    Reverb,
    Camera,
    Finish,
    Walker,
    NavLink,
    NavVolume,
    Joint,
    Vehicle,
    Wheel,
    Ragdoll,
    ParentJoint,
    Grips,
    Path,
    Rides,
    Water,
    Sequence,
    Spawn,
    Mind,
    Senses,
    Script,
    Tags,
    Properties,
}

impl ComponentKind {
    pub const ALL: [Self; 30] = [
        Self::Model,
        Self::Collider,
        Self::Falling,
        Self::Breakable,
        Self::Light,
        Self::Effect,
        Self::Decal,
        Self::Sound,
        Self::Reverb,
        Self::Camera,
        Self::Finish,
        Self::Walker,
        Self::NavLink,
        Self::NavVolume,
        Self::Joint,
        Self::Vehicle,
        Self::Wheel,
        Self::Ragdoll,
        Self::ParentJoint,
        Self::Grips,
        Self::Path,
        Self::Rides,
        Self::Water,
        Self::Sequence,
        Self::Spawn,
        Self::Mind,
        Self::Senses,
        Self::Script,
        Self::Tags,
        Self::Properties,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Collider => "collider",
            Self::Falling => "falling",
            Self::Breakable => "breakable",
            Self::Light => "light",
            Self::Effect => "effect",
            Self::Decal => "decal",
            Self::Sound => "sound",
            Self::Reverb => "reverb",
            Self::Camera => "camera",
            Self::Finish => "finish",
            Self::Walker => "walker",
            Self::NavLink => "nav-link",
            Self::NavVolume => "nav-volume",
            Self::Joint => "joint",
            Self::Vehicle => "vehicle",
            Self::Wheel => "wheel",
            Self::Ragdoll => "ragdoll",
            Self::ParentJoint => "parent-joint",
            Self::Grips => "grip",
            Self::Path => "path",
            Self::Rides => "rides",
            Self::Water => "water",
            Self::Sequence => "sequence",
            Self::Spawn => "spawn",
            Self::Mind => "mind",
            Self::Senses => "senses",
            Self::Script => "script",
            Self::Tags => "tags",
            Self::Properties => "properties",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Components {
    pub model: Option<Model>,
    pub collider: Option<Collider>,
    pub falling: Option<Falling>,
    pub breakable: Option<Breakable>,
    pub light: Option<Light>,
    pub effect: Option<Effect>,
    pub decal: Option<Decal>,
    pub sound: Option<Sound>,
    pub reverb: Option<ReverbZone>,
    pub camera: Option<Camera>,
    pub finish: Option<FinishZone>,
    pub walker: Option<Walker>,
    pub nav_link: Option<NavLink>,
    pub nav_volume: Option<NavVolume>,
    pub joint: Option<Joint>,
    pub vehicle: Option<Vehicle>,
    pub wheel: Option<Wheel>,
    pub ragdoll: Option<Ragdoll>,
    /// A joint in the model of its parent that it hangs on, instead of the parent as a whole.
    pub parent_joint: Option<String>,
    /// Where the hands of whoever carries it go.
    pub grips: Option<Grips>,
    /// A line through the level that starts here, and what lies and stands on it.
    pub path: Option<Path>,
    /// The path of another entity that it moves along.
    pub rides: Option<Rides>,
    /// Its surface is as high as the entity, or as its path.
    pub water: Option<Water>,
    pub sequence: Option<Sequence>,
    /// Name of the group that starts here, for example `player`.
    pub spawn: Option<String>,
    /// The asset that says what it does by itself.
    pub mind: Option<String>,
    pub senses: Option<Senses>,
    pub script: Option<Script>,
    pub tags: BTreeSet<String>,
    /// Free-form data that scripts and tools can read.
    pub properties: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub asset: String,
    /// How it moves from the start.
    pub animation: Option<Animation>,
    /// Assets that take the place of its own materials, by the name of the material in the file. The
    /// one under `""` is on all that are not named.
    pub materials: BTreeMap<String, String>,
}

impl Model {
    /// One as it is in its file, that does not move.
    pub fn new(asset: impl Into<String>) -> Self {
        Self {
            asset: asset.into(),
            animation: None,
            materials: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Animation {
    /// A clip of the model, over and over.
    Clip(String),
    /// An animation graph from the asset table. Scripts give it its values.
    Graph(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Collider {
    pub shape: Shape,
    pub body: Body,
    /// Centre of the shape in the entity's own space.
    pub offset: [f32; 3],
    pub friction: f32,
    /// 0 stops dead, 1 bounces back at full speed.
    pub bounce: f32,
}

impl Collider {
    pub fn new(shape: Shape, body: Body) -> Self {
        Self {
            shape,
            body,
            offset: [0.0; 3],
            friction: 0.5,
            bounce: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    /// Full side lengths.
    Box([f32; 3]),
    Sphere {
        radius: f32,
    },
    /// Upright capsule. `height` includes both round ends.
    Capsule {
        radius: f32,
        height: f32,
    },
    /// Triangles of a model from the asset table.
    Mesh(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Body {
    Static,
    /// Moved by physics.
    Dynamic {
        mass: f32,
    },
    /// Moved by the game, pushes others.
    Kinematic,
    /// An upright capsule that walks: it never tips over, climbs steps and slopes, falls, and
    /// pushes what `mass` allows. Its velocity is where it wants to go.
    Character {
        mass: f32,
    },
    /// Reports overlaps, blocks nothing.
    Sensor,
}

/// Comes apart where it is hit hard enough. It needs a model that encloses a solid, and a static or
/// dynamic collider, which it has until the first blow that counts.
#[derive(Clone, Debug, PartialEq)]
pub struct Breakable {
    pub pattern: BreakPattern,
    /// How many smaller ones each of those pieces breaks into in turn, under stronger blows. 1
    /// leaves them whole.
    pub again: u32,
    /// Newton seconds per square metre that part two pieces.
    pub strength: f32,
    /// Kilograms per cubic metre. What has a dynamic collider weighs what that says.
    pub density: f32,
    /// Pascals that a joint bears under the object's own weight. `None` lets everything stand that
    /// still hangs together.
    pub bears: Option<f32>,
    pub held: Held,
    /// Another number breaks it another way.
    pub seed: u32,
    /// Picture on the faces that breaking lays open, once per metre.
    pub inside: Option<String>,
    /// Colour of those faces, linear, multiplied with the picture.
    pub inside_color: [f32; 3],
    /// Particles where it breaks.
    pub dust: Option<String>,
    /// Sound asset, or event of a sound bank.
    pub sound: Option<String>,
}

impl Breakable {
    pub const DEFAULT_STRENGTH: f32 = 600.0;
    pub const DEFAULT_DENSITY: f32 = 2400.0;

    /// Like weak concrete, and loose.
    pub fn new(pattern: BreakPattern) -> Self {
        Self {
            pattern,
            again: 1,
            strength: Self::DEFAULT_STRENGTH,
            density: Self::DEFAULT_DENSITY,
            bears: None,
            held: Held::Loose,
            seed: 1,
            inside: None,
            inside_color: [0.5; 3],
            dust: None,
            sound: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BreakPattern {
    /// Lumps of about the same size, as stone breaks. How many.
    Chunks(u32),
    /// Small in the middle and larger further out, as glass breaks. How many.
    Shards(u32),
    /// Boards along the longest side, broken into lengths.
    Planks { width: f32, length: f32 },
    /// Courses of bricks: length, height and depth of one.
    Bricks([f32; 3]),
}

/// What keeps an object that does not fall in its place.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Held {
    /// Nothing. It needs a dynamic collider.
    #[default]
    Loose,
    /// It stands on its lowest pieces.
    Bottom,
    /// It hangs from its highest pieces.
    Top,
    /// It sits in a frame, like a pane of glass.
    Edges,
}

impl Held {
    pub const ALL: [Self; 4] = [Self::Loose, Self::Bottom, Self::Top, Self::Edges];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Loose => "loose",
            Self::Bottom => "bottom",
            Self::Top => "top",
            Self::Edges => "edges",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Light {
    pub kind: LightKind,
    pub color: [f32; 3],
    pub intensity: f32,
    /// How wide what glows is, in metres: small lamps throw sharp shadows and wide ones soft ones.
    pub size: f32,
    pub shadows: bool,
}

impl Light {
    /// A bulb.
    pub const SIZE: f32 = 0.1;
}

/// Lights shine along the entity's -Z axis, as in glTF.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LightKind {
    Directional,
    Point {
        range: f32,
    },
    /// Half angles in degrees: full brightness inside `inner`, none outside `outer`.
    Spot {
        range: f32,
        inner: f32,
        outer: f32,
    },
}

/// Particles that come from here from the start.
#[derive(Clone, Debug, PartialEq)]
pub struct Effect {
    pub asset: String,
    /// Changes to the effect in this place. 1 leaves everything as it is.
    pub amount: f32,
    pub size: f32,
    pub speed: f32,
    /// Linear red, green and blue, and opacity.
    pub tint: [f32; 4],
}

impl Effect {
    pub fn new(asset: impl Into<String>) -> Self {
        Self {
            asset: asset.into(),
            amount: 1.0,
            size: 1.0,
            speed: 1.0,
            tint: [1.0; 4],
        }
    }
}

/// A mark on everything within a box around the entity, seen from its +Y side.
#[derive(Clone, Debug, PartialEq)]
pub struct Decal {
    pub asset: String,
    /// Times the width and height that its file gives.
    pub size: f32,
    /// Which picture of a file with several, from 0.
    pub picture: u32,
    /// Linear red, green and blue, and opacity. Times what its file gives.
    pub tint: [f32; 4],
}

impl Decal {
    pub fn new(asset: impl Into<String>) -> Self {
        Self {
            asset: asset.into(),
            size: 1.0,
            picture: 0,
            tint: [1.0; 4],
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    /// Sound asset name, event name in a sound bank, or bank asset name when `event` is set.
    pub asset: String,
    /// Event name inside the sound bank named by `asset`.
    pub event: Option<String>,
    pub volume: f32,
    pub pitch: f32,
    /// Distance in metres at which it falls silent. Zero plays it everywhere.
    pub range: f32,
    pub looping: bool,
    pub autoplay: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoneShape {
    Sphere {
        radius: f32,
    },
    /// Full side lengths in metres.
    Box([f32; 3]),
}

/// Pictures taken from within are finished in a way of their own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FinishZone {
    pub shape: ZoneShape,
    /// Those with higher ones come on top of others.
    pub priority: i32,
    /// Metres outside over which it fades.
    pub fade: f32,
    /// In place of that of the level.
    pub finish: Finish,
}

impl Default for FinishZone {
    fn default() -> Self {
        Self {
            shape: ZoneShape::Box([10.0, 4.0, 10.0]),
            priority: 0,
            fade: 2.0,
            finish: Finish::default(),
        }
    }
}

impl FinishZone {
    /// How much of it there is at a place, from 0 to 1. The place is seen from the middle of the zone and
    /// turned with it, but in metres of the world. `scale` is that of the entity.
    pub fn share(&self, at: [f32; 3], scale: [f32; 3]) -> f32 {
        let scale = scale.map(f32::abs);
        let long = |v: [f32; 3]| v.iter().map(|v| v * v).sum::<f32>().sqrt();
        let outside = match self.shape {
            ZoneShape::Sphere { radius } => {
                long(at) - radius * scale[0].max(scale[1]).max(scale[2])
            }
            ZoneShape::Box(sides) => long(std::array::from_fn(|i| {
                (at[i].abs() - 0.5 * sides[i] * scale[i]).max(0.0)
            })),
        };
        if outside <= 0.0 {
            1.0
        } else {
            (1.0 - outside / self.fade.max(1e-6)).max(0.0)
        }
    }
}

/// Environmental reverb room/zone picked up by the listener.
#[derive(Clone, Debug, PartialEq)]
pub struct ReverbZone {
    pub shape: ZoneShape,
    /// Higher priority wins when zones overlap.
    pub priority: i32,
    /// Fade distance in metres outside the zone boundary.
    pub fade: f32,
    /// RT60 decay time in seconds.
    pub decay: f32,
    /// High-frequency damping (`0..=1`).
    pub damping: f32,
    /// Wet return mix (`0..=1`).
    pub wet: f32,
    /// Extra reverb send for voices inside the zone (`0..=1`).
    pub send: f32,
}

impl Default for ReverbZone {
    fn default() -> Self {
        Self {
            shape: ZoneShape::Box([10.0, 4.0, 10.0]),
            priority: 0,
            fade: 2.0,
            decay: 2.0,
            damping: 0.35,
            wet: 0.35,
            send: 0.5,
        }
    }
}

/// Looks along the entity's -Z axis, as in glTF.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// Vertical field of view in degrees.
    pub fov: f32,
    pub near: f32,
    pub far: f32,
    /// How many metres away things are sharp. Without it all are.
    pub focus: Option<f32>,
    /// The stop of the lens. The smaller it is, the more is blurred before and behind the focus.
    pub stop: f32,
    /// How many edges spots out of focus have. They are round with less than three.
    pub blades: u32,
    /// The camera the level starts with.
    pub active: bool,
}

impl Camera {
    pub const STOPS: std::ops::RangeInclusive<f32> = 0.7..=64.0;
    pub const BLADES: std::ops::RangeInclusive<u32> = 0..=12;
    /// One as a level has it that says nothing else.
    pub const USUAL: Self = Self {
        fov: 60.0,
        near: 0.1,
        far: 1000.0,
        focus: None,
        stop: 2.8,
        blades: 0,
        active: false,
    };
}

impl Default for Camera {
    fn default() -> Self {
        Self::USUAL
    }
}

/// A size of walker, and how its surface is built.
#[derive(Clone, Debug, PartialEq)]
pub struct NavSize {
    /// What walkers and scripts call it. Only the first may go without.
    pub name: Option<String>,
    pub radius: f32,
    pub height: f32,
    /// Highest step it walks up.
    pub climb: f32,
    /// Steepest ground it walks on, in degrees.
    pub slope: f32,
    /// Width of the squares the ground is measured in. `None` takes half the radius.
    pub cell: Option<f32>,
}

impl NavSize {
    /// The width of the squares the ground is measured in.
    pub fn cell_size(&self) -> f32 {
        self.cell
            .unwrap_or_else(|| (self.radius * 0.5).clamp(MIN_NAV_CELL, 0.25))
    }
}

/// An entity that finds its own way and walks it. It needs a character or kinematic collider.
#[derive(Clone, Debug, PartialEq)]
pub struct Walker {
    /// Metres per second.
    pub speed: f32,
    /// Metres per second squared.
    pub acceleration: f32,
    /// Others give way to a higher number.
    pub priority: u8,
    /// Which of the world's `navigation` sizes it is. `None` is the first.
    pub size: Option<String>,
}

impl Walker {
    pub const DEFAULT_ACCELERATION: f32 = 12.0;

    pub fn new(speed: f32) -> Self {
        Self {
            speed,
            acceleration: Self::DEFAULT_ACCELERATION,
            priority: 0,
            size: None,
        }
    }
}

/// A way that walking alone does not take: a jump, a ladder, a door to open. It starts where the
/// entity is.
#[derive(Clone, Debug, PartialEq)]
pub struct NavLink {
    /// Where it leads, in the entity's own space.
    pub end: [f32; 3],
    /// Only from the start to the end.
    pub one_way: bool,
    /// The area type of the crossing. `None` is ordinary ground.
    pub area: Option<String>,
    /// Added to the cost of its length.
    pub cost: f32,
}

/// A box that changes what the ground inside it counts as.
#[derive(Clone, Debug, PartialEq)]
pub struct NavVolume {
    /// Full side lengths, centred on the entity.
    pub size: [f32; 3],
    /// `None` means that nobody can walk there.
    pub area: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Script {
    pub asset: String,
    pub params: BTreeMap<String, Value>,
}

impl LevelDocument {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            world: WorldSettings::default(),
            terrain: None,
            assets: BTreeMap::new(),
            prefabs: BTreeMap::new(),
            entities: BTreeMap::new(),
        }
    }

    /// The smallest id above every entity, for an editor to give to a new one.
    pub fn next_entity_id(&self) -> Option<u64> {
        let next = self.entities.keys().next_back().map_or(1, |id| id + 1);
        (next <= MAX_AUTHORED_ENTITY_ID).then_some(next)
    }

    /// Writes the level next to `path` first and then renames it, so that a crash or a full disk
    /// never leaves half a level.
    pub fn save_to_path(&self, path: &std::path::Path) -> Result<(), LevelError> {
        write_level(path, &self.to_text()?)
    }

    /// Reads a version 1 or version 2 level.
    pub fn load_from_path(path: &std::path::Path) -> Result<Self, LevelError> {
        let io = |e: std::io::Error| LevelError::Io(format!("{}: {e}", path.display()));
        let bytes = assets::read_limited(path, MAX_DOCUMENT_BYTES as u64)?;
        let text = String::from_utf8(bytes)
            .map_err(|e| io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
        Self::from_text(&text)
    }
}

/// Replaces a level in one go, so that nobody ever sees half of it.
pub fn write_level(path: &std::path::Path, text: &str) -> Result<(), LevelError> {
    let io = |e: std::io::Error| LevelError::Io(format!("{}: {e}", path.display()));
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(io)?;
    }
    let mut staged = path.as_os_str().to_owned();
    staged.push(format!(".{}.tmp", std::process::id()));
    let staged = std::path::Path::new(&staged);
    let written = fs::File::create(staged)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(staged, path));
    if written.is_err() {
        // The first error is the one to report; the staged file may not exist at all.
        let _ = fs::remove_file(staged);
    }
    written.map_err(io)
}
