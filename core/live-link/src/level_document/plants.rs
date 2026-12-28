//! What grows on the ground by itself: grass, trees, stones.
//!
//! A level names kinds of plants and where each likes to be, and no single one. Whoever shows the
//! ground works out from that where they stand, always at the same places.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::Terrain;
use super::text::{Line, Read, materials, number, numbers, wear};
use super::validate::{
    Checked, at_least_zero, finite, identifier, limit, malformed, positive, range,
};

/// Most kinds of plants a level can have.
pub const MAX_PLANTS: usize = 32;
/// No two places of a kind are nearer to each other than this many metres on average.
pub const LEAST_SPACING: f32 = 0.05;
/// The same for those that something can run into.
pub const LEAST_SOLID_SPACING: f32 = 0.5;
/// A kind reaches at most as far as this many times the distance between two of them, which keeps
/// the number in view below about three million.
pub const MAX_PLANT_ROWS: f32 = 1_000.0;

/// Most places of a level that plants are kept away from.
pub const MAX_CLEARINGS: usize = 16_384;
/// Metres to the edge of the largest one.
pub const MAX_CLEARING: f32 = 500.0;

/// A round place where no plant has its foot.
#[derive(Clone, Debug, PartialEq)]
pub struct Clearing {
    /// Along x and z.
    pub at: [f32; 2],
    pub radius: f32,
    /// Only for the kind of this name.
    pub of: Option<String>,
}

impl Clearing {
    pub(super) fn write(&self) -> String {
        let mut line = format!("clear {} radius {}", numbers(&self.at), number(self.radius));
        if let Some(plant) = &self.of {
            let _ = write!(line, " of {plant}");
        }
        line
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let at = line.floats("where it is clear")?;
        if !line.take("radius") {
            return Err(line.error("`radius` is missing"));
        }
        let radius = line.parse("a radius")?;
        let of = if line.take("of") {
            Some(line.name("a plant")?)
        } else {
            None
        };
        Ok(Self { at, radius, of })
    }
}

/// The part of a plant that is in the way: an upright capsule that begins at the ground.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Trunk {
    /// In metres, for a plant of size 1.
    pub radius: f32,
    pub height: f32,
}

/// One kind of plant.
#[derive(Clone, Debug, PartialEq)]
pub struct Plant {
    pub name: String,
    /// A model from the asset table. Blades of grass without one.
    pub model: Option<String>,
    /// What it wears in place of the materials of its model, by their names there, and by an empty
    /// one for all others. Blades of grass cannot.
    pub materials: BTreeMap<String, String>,
    /// The layer of the ground it grows on: as many of its places are taken as the layer has
    /// shares there. Without one it grows on all.
    pub on: Option<String>,
    /// Metres between two of them where they are as close as they get.
    pub every: f32,
    /// Smallest and largest: height in metres for blades, and a factor for models.
    pub size: [f32; 2],
    /// Where the ground is as steep as this, in degrees.
    pub slope: [f32; 2],
    /// Where the ground is as high as this, in metres.
    pub heights: Option<[f32; 2]>,
    /// Grows in groups of about so many metres.
    pub groups: f32,
    /// The part of the ground that the groups leave empty.
    pub gaps: f32,
    /// How far it leans with the ground: 0 stands upright, 1 stands square to it.
    pub leans: f32,
    /// Metres it stands in the ground, for size 1.
    pub sink: f32,
    /// Linear RGB: of the tips of blades, and multiplied with the colours of a model.
    pub color: [f32; 3],
    /// How much darker some are than others.
    pub varied: f32,
    /// How far the wind moves it.
    pub sway: f32,
    /// Metres from the camera at which the last ones end.
    pub reach: f32,
    pub shadows: bool,
    /// What walkers, bodies and rays run into.
    pub solid: Option<Trunk>,
}

impl Plant {
    /// What to say to somebody who wants to put a material on blades of grass.
    pub const NO_MATERIAL: &str =
        "blades of grass wear no material: give them a `color`, or a model";

    /// Grass, one blade at a time.
    pub fn blades(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            model: None,
            materials: BTreeMap::new(),
            on: None,
            every: 0.16,
            size: [0.15, 0.4],
            slope: [0.0, 40.0],
            heights: None,
            groups: 0.0,
            gaps: 0.0,
            leans: 0.0,
            sink: 0.0,
            color: [0.22, 0.34, 0.09],
            varied: 0.3,
            sway: 1.0,
            reach: 60.0,
            shadows: false,
            solid: None,
        }
    }

    /// Copies of a model.
    pub fn of(name: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            model: Some(model.into()),
            every: 6.0,
            size: [0.8, 1.25],
            color: [1.0; 3],
            varied: 0.15,
            sway: 0.0,
            reach: 250.0,
            shadows: true,
            ..Self::blades(name)
        }
    }

    pub(super) fn write(&self) -> String {
        let usual = match &self.model {
            Some(model) => Self::of("", model.as_str()),
            None => Self::blades(""),
        };
        let mut line = format!("plant {}", self.name);
        if let Some(model) = &self.model {
            let _ = write!(line, " model {model}");
        }
        if let Some(layer) = &self.on {
            let _ = write!(line, " on {layer}");
        }
        let _ = write!(
            line,
            " every {} size {}",
            number(self.every),
            numbers(&self.size)
        );
        if self.slope != usual.slope {
            let _ = write!(line, " slope {}", numbers(&self.slope));
        }
        if let Some(heights) = &self.heights {
            let _ = write!(line, " heights {}", numbers(heights));
        }
        if self.groups != 0.0 || self.gaps != 0.0 {
            let _ = write!(line, " groups {}", numbers(&[self.groups, self.gaps]));
        }
        for (word, value) in [("leans", self.leans), ("sink", self.sink)] {
            if value != 0.0 {
                let _ = write!(line, " {word} {}", number(value));
            }
        }
        let _ = write!(
            line,
            " color {} varied {} sway {} reach {}",
            numbers(&self.color),
            number(self.varied),
            number(self.sway),
            number(self.reach)
        );
        if self.shadows != usual.shadows {
            line.push_str(if self.shadows {
                " shadows"
            } else {
                " no-shadows"
            });
        }
        if let Some(trunk) = &self.solid {
            let _ = write!(line, " solid {}", numbers(&[trunk.radius, trunk.height]));
        }
        wear(&mut line, &self.materials);
        line
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let name = line.name("the name of a plant")?;
        let mut plant = if line.take("model") {
            Self::of(name, line.name("a model asset")?)
        } else {
            Self::blades(name)
        };
        if line.take("on") {
            plant.on = Some(line.name("a layer of the ground")?);
        }
        if line.take("every") {
            plant.every = line.parse("a distance")?;
        }
        if line.take("size") {
            plant.size = line.floats("the smallest and the largest size")?;
        }
        if line.take("slope") {
            plant.slope = line.floats("the least and the most degrees")?;
        }
        if line.take("heights") {
            plant.heights = Some(line.floats("the lowest and the highest ground")?);
        }
        if line.take("groups") {
            [plant.groups, plant.gaps] = line.floats("metres and a share of gaps")?;
        }
        if line.take("leans") {
            plant.leans = line.parse("a share")?;
        }
        if line.take("sink") {
            plant.sink = line.parse("a depth")?;
        }
        if line.take("color") {
            plant.color = line.floats("a colour")?;
        }
        if line.take("varied") {
            plant.varied = line.parse("a share")?;
        }
        if line.take("sway") {
            plant.sway = line.parse("how far it sways")?;
        }
        if line.take("reach") {
            plant.reach = line.parse("a distance")?;
        }
        if line.take("shadows") {
            plant.shadows = true;
        } else if line.take("no-shadows") {
            plant.shadows = false;
        }
        if line.take("solid") {
            let [radius, height] = line.floats("a radius and a height")?;
            plant.solid = Some(Trunk { radius, height });
        }
        plant.materials = materials(line)?;
        Ok(plant)
    }
}

/// Everything about plants that does not need the asset table.
pub(super) fn check(terrain: &Terrain) -> Checked {
    limit("plants", terrain.plants.len(), MAX_PLANTS)?;
    for (i, plant) in terrain.plants.iter().enumerate() {
        identifier("plant", &plant.name)?;
        let at = format!("plant `{}`", plant.name);
        if terrain.plants[..i].iter().any(|p| p.name == plant.name) {
            return Err(malformed(format!("{at} is given twice")));
        }
        if let Some(on) = &plant.on
            && !terrain.layers.iter().any(|layer| layer.name == *on)
        {
            return Err(malformed(format!(
                "{at} grows on `{on}`, which is no layer of the ground"
            )));
        }
        if plant.model.is_none() && !plant.materials.is_empty() {
            return Err(malformed(format!("{at}: {}", Plant::NO_MATERIAL)));
        }
        positive(format_args!("{at} distance"), &[plant.every])?;
        positive(format_args!("{at} size"), &plant.size)?;
        positive(format_args!("{at} reach"), &[plant.reach])?;
        at_least_zero(format_args!("{at} slope"), &plant.slope)?;
        at_least_zero(format_args!("{at} groups"), &[plant.groups])?;
        at_least_zero(format_args!("{at} depth"), &[plant.sink])?;
        at_least_zero(format_args!("{at} colour"), &plant.color)?;
        at_least_zero(format_args!("{at} sway"), &[plant.sway])?;
        let heights = plant.heights.unwrap_or_default();
        finite(format_args!("{at} heights"), &heights)?;
        let pairs = [plant.size, plant.slope, heights];
        if pairs.iter().any(|[low, high]| low > high) {
            return Err(range(format!(
                "{at} has a largest value that is smaller than the smallest"
            )));
        }
        let shares = [plant.gaps, plant.leans, plant.varied];
        if !shares.iter().all(|share| (0.0..=1.0).contains(share)) {
            return Err(range(format!(
                "gaps, leaning and variation of {at} must be 0 to 1"
            )));
        }
        let least = if let Some(trunk) = &plant.solid {
            positive(format_args!("{at} trunk"), &[trunk.radius, trunk.height])?;
            LEAST_SOLID_SPACING
        } else {
            LEAST_SPACING
        };
        if plant.every < least || plant.reach > plant.every * MAX_PLANT_ROWS {
            return Err(range(format!(
                "{at} must be at least {least} m apart and reach at most {MAX_PLANT_ROWS} times that"
            )));
        }
    }
    limit("clearings", terrain.clearings.len(), MAX_CLEARINGS)?;
    for clearing in &terrain.clearings {
        finite("a clearing", &clearing.at)?;
        positive("the radius of a clearing", &[clearing.radius])?;
        if clearing.radius > MAX_CLEARING {
            return Err(range(format!(
                "a clearing has a radius of at most {MAX_CLEARING} m"
            )));
        }
        if let Some(of) = &clearing.of
            && !terrain.plants.iter().any(|plant| plant.name == *of)
        {
            return Err(malformed(format!(
                "a clearing is for `{of}`, which is no plant of the ground"
            )));
        }
    }
    Ok(())
}
