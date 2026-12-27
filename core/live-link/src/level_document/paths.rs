//! Lines through the level: a `path` with its points, the road that lies on it, the things that
//! stand along it, and what moves along one. [`crate::curve`] has the shape that comes of it.

use std::fmt::Write as _;

use super::text::{Line, Read, number, numbers};
use super::validate::{
    Checked, at_least_zero, between, finite, is_identifier, limit, malformed, positive, range,
};
use super::{AssetKind, LevelDocument};
use crate::level::LevelError;

/// Points of one path.
pub const MAX_PATH_POINTS: usize = 4_096;
/// Kinds of things that stand along one path.
pub const MAX_PATH_ROWS: usize = 16;
/// Things that stand along one path, and pieces of its road, all together.
pub const MAX_ALONG_PATH: usize = 65_535;
/// The least distance between two things along a path.
pub const LEAST_STEP: f32 = 0.05;

/// A smooth line through points in the entity's own space.
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    /// Whether the last point leads back to the first.
    pub closed: bool,
    /// Metres from side to side where a point says nothing else.
    pub width: f32,
    pub points: Vec<PathPoint>,
    pub road: Option<Road>,
    pub rows: Vec<PathRow>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathPoint {
    pub at: [f32; 3],
    pub bend: Bend,
    pub width: Option<f32>,
    /// Degrees that the path leans to its right side here.
    pub roll: f32,
}

/// How a path goes through a point.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Bend {
    /// Smoothly, in the direction that suits the points before and after.
    #[default]
    Smooth,
    /// Straight to it and straight on.
    Corner,
    /// Towards these places, counted from the point. They are the handles of a cubic Bézier curve.
    Handles { before: [f32; 3], after: [f32; 3] },
}

/// What lies on a path.
#[derive(Clone, Debug, PartialEq)]
pub struct Road {
    pub lies: Lies,
    /// Metres beyond its sides that the ground is shaped and painted like below the road.
    pub wider: f32,
    /// The layer that covers the ground below it.
    pub paint: Option<String>,
    /// What it is made of. Without it the ground is all there is of it.
    pub surface: Option<RoadSurface>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lies {
    /// On the ground, wherever that is. The height of the points counts for nothing.
    Follow,
    /// The ground goes where the path is, and back to its own height this many metres further.
    Shape(f32),
    /// Where the path is, such as on a bridge.
    Free,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoadSurface {
    pub texture: Option<String>,
    pub normal: Option<String>,
    /// A material that takes the place of the pictures, the colour and the roughness. It is laid in
    /// the world and not along the path.
    pub material: Option<String>,
    /// Metres that the picture covers across and along. 0 across is the whole width of the road.
    pub tile: [f32; 2],
    /// Linear RGB, multiplied with the texture.
    pub color: [f32; 3],
    pub roughness: f32,
    /// How far down its sides go, in metres.
    pub thick: f32,
    pub friction: f32,
}

impl Default for RoadSurface {
    fn default() -> Self {
        Self {
            texture: None,
            normal: None,
            material: None,
            tile: [0.0, 4.0],
            color: [1.0; 3],
            roughness: 0.9,
            thick: 0.2,
            friction: 0.5,
        }
    }
}

impl Road {
    pub fn new(lies: Lies) -> Self {
        Self {
            lies,
            wider: 0.0,
            paint: None,
            surface: Some(RoadSurface::default()),
        }
    }

    fn write(&self) -> String {
        let mut line = match self.lies {
            Lies::Follow => "road follow".to_owned(),
            Lies::Shape(fade) => format!("road shape {}", number(fade)),
            Lies::Free => "road free".to_owned(),
        };
        if self.wider != 0.0 {
            let _ = write!(line, " wider {}", number(self.wider));
        }
        if let Some(layer) = &self.paint {
            let _ = write!(line, " paint {layer}");
        }
        let Some(surface) = &self.surface else {
            line.push_str(" bare");
            return line;
        };
        for (word, name) in [
            ("texture", &surface.texture),
            ("normal", &surface.normal),
            ("material", &surface.material),
        ] {
            if let Some(name) = name {
                let _ = write!(line, " {word} {name}");
            }
        }
        let _ = write!(
            line,
            " tile {} color {} roughness {} thick {} friction {}",
            numbers(&surface.tile),
            numbers(&surface.color),
            number(surface.roughness),
            number(surface.thick),
            number(surface.friction)
        );
        line
    }

    fn read(line: &mut Line<'_>) -> Read<Self> {
        let lies = match line.word("`follow`, `shape` or `free`")? {
            "follow" => Lies::Follow,
            "shape" => Lies::Shape(line.parse("the metres to the ground around it")?),
            "free" => Lies::Free,
            other => {
                return Err(line.error(format!(
                    "a road lies as `{}`, but it can only `follow` the ground, `shape` it or be \
                     `free` of it",
                    other.escape_debug()
                )));
            }
        };
        let mut road = Self::new(lies);
        if line.take("wider") {
            road.wider = line.parse("a distance")?;
        }
        if line.take("paint") {
            road.paint = Some(line.name("a layer of the ground")?);
        }
        if line.take("bare") {
            road.surface = None;
            return Ok(road);
        }
        let mut surface = RoadSurface::default();
        if line.take("texture") {
            surface.texture = Some(line.name("a texture asset")?);
        }
        if line.take("normal") {
            surface.normal = Some(line.name("a texture asset")?);
        }
        if line.take("material") {
            surface.material = Some(line.name("a material asset")?);
        }
        if line.take("tile") {
            surface.tile = line.floats("the metres of the picture across and along")?;
        }
        if line.take("color") {
            surface.color = line.floats("a colour")?;
        }
        if line.take("roughness") {
            surface.roughness = line.parse("a roughness")?;
        }
        if line.take("thick") {
            surface.thick = line.parse("a thickness")?;
        }
        if line.take("friction") {
            surface.friction = line.parse("a friction")?;
        }
        road.surface = Some(surface);
        Ok(road)
    }
}

/// The same thing over and over along a path.
#[derive(Clone, Debug, PartialEq)]
pub struct PathRow {
    pub what: InRow,
    /// A material that a model wears instead of its own.
    pub material: Option<String>,
    /// Metres from one to the next.
    pub every: f32,
    /// Metres that stay empty at the beginning and at the end of the path.
    pub gaps: [f32; 2],
    /// Metres to the right of the path.
    pub side: f32,
    /// Metres above it.
    pub up: f32,
    /// Degrees that each is turned around the axis up. Without them its -Z axis points along the
    /// path.
    pub turn: f32,
    pub size: f32,
    /// The distance between two is changed a little so that the last one ends with the path.
    pub fit: bool,
    /// Stands on the ground instead of the path.
    pub ground: bool,
    /// Stays upright on slopes.
    pub upright: bool,
    /// The model is bent like the path. Each one is as long as the distance to the next.
    pub bend: bool,
    /// How a model is in the way. A prefab knows that itself.
    pub solid: Solid,
}

/// What collides with the models along a path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Solid {
    /// Everything, on every triangle.
    #[default]
    Exact,
    /// Everything, but instead of a model that bends its box does, bent in the same way.
    Box,
    Not,
}

/// What stands along a path.
#[derive(Clone, Debug, PartialEq)]
pub enum InRow {
    /// A model from the asset table.
    Model(String),
    Prefab(String),
}

impl PathRow {
    pub fn new(what: InRow, every: f32) -> Self {
        Self {
            what,
            material: None,
            every,
            gaps: [0.0; 2],
            side: 0.0,
            up: 0.0,
            turn: 0.0,
            size: 1.0,
            fit: false,
            ground: false,
            upright: false,
            bend: false,
            solid: Solid::Exact,
        }
    }

    fn write(&self) -> String {
        let (word, name) = match &self.what {
            InRow::Model(name) => ("model", name),
            InRow::Prefab(name) => ("copy-of", name),
        };
        let mut line = format!("along {word} {name}");
        if let Some(material) = &self.material {
            let _ = write!(line, " material {material}");
        }
        let _ = write!(line, " every {}", number(self.every));
        if self.gaps != [0.0; 2] {
            let _ = write!(line, " gaps {}", numbers(&self.gaps));
        }
        for (word, value, usual) in [
            ("side", self.side, 0.0),
            ("up", self.up, 0.0),
            ("turn", self.turn, 0.0),
            ("size", self.size, 1.0),
        ] {
            if value != usual {
                let _ = write!(line, " {word} {}", number(value));
            }
        }
        for (word, on) in [
            ("fit", self.fit),
            ("ground", self.ground),
            ("upright", self.upright),
            ("bend", self.bend),
            ("not-solid", self.solid == Solid::Not),
            ("solid-box", self.solid == Solid::Box),
        ] {
            if on {
                let _ = write!(line, " {word}");
            }
        }
        line
    }

    fn read(line: &mut Line<'_>) -> Read<Self> {
        let what = match line.word("`model` or `copy-of`")? {
            "model" => InRow::Model(line.name("a model asset")?),
            "copy-of" => InRow::Prefab(line.name("a prefab")?),
            other => {
                return Err(line.error(format!(
                    "`{}` cannot stand along a path; it needs `model ASSET` or `copy-of PREFAB`",
                    other.escape_debug()
                )));
            }
        };
        let material = match line.take("material") {
            true => Some(line.name("a material asset")?),
            false => None,
        };
        line.keyword("every")?;
        let mut row = Self::new(what, line.parse("a distance")?);
        row.material = material;
        if line.take("gaps") {
            row.gaps = line.floats("the metres at the beginning and at the end")?;
        }
        for (word, slot) in [
            ("side", &mut row.side),
            ("up", &mut row.up),
            ("turn", &mut row.turn),
            ("size", &mut row.size),
        ] {
            if line.take(word) {
                *slot = line.parse(word)?;
            }
        }
        row.fit = line.take("fit");
        row.ground = line.take("ground");
        row.upright = line.take("upright");
        row.bend = line.take("bend");
        row.solid = match line.choose(["not-solid", "solid-box"]) {
            Some("not-solid") => Solid::Not,
            Some(_) => Solid::Box,
            None => Solid::Exact,
        };
        Ok(row)
    }

    fn check(&self, at: &str) -> Checked {
        finite(
            format_args!("{at} place next to the path"),
            &[self.side, self.up, self.turn],
        )?;
        at_least_zero(format_args!("{at} gaps"), &self.gaps)?;
        positive(
            format_args!("{at} distance and size"),
            &[self.every, self.size],
        )?;
        if self.every < LEAST_STEP {
            return Err(range(format!(
                "{at} has things every {} m along a path, at least {LEAST_STEP} m are needed",
                self.every
            )));
        }
        if self.bend && matches!(self.what, InRow::Prefab(_)) {
            return Err(malformed(format!(
                "{at} bends a prefab along a path, but only a model can bend"
            )));
        }
        if self.material.is_some() && matches!(self.what, InRow::Prefab(_)) {
            return Err(malformed(format!(
                "{at} gives a prefab along a path a material, which only its own models can have"
            )));
        }
        if self.solid == Solid::Box && !self.bend {
            return Err(malformed(format!(
                "{at} has `solid-box` along a path, which is only for what bends"
            )));
        }
        if self.solid == Solid::Not && matches!(self.what, InRow::Prefab(_)) {
            return Err(malformed(format!(
                "{at} has a prefab along a path that is `not-solid`; its own colliders say that"
            )));
        }
        Ok(())
    }
}

impl PathPoint {
    pub fn new(at: [f32; 3]) -> Self {
        Self {
            at,
            bend: Bend::Smooth,
            width: None,
            roll: 0.0,
        }
    }

    fn write(&self) -> String {
        let mut line = format!("point {}", numbers(&self.at));
        match &self.bend {
            Bend::Smooth => {}
            Bend::Corner => line.push_str(" corner"),
            Bend::Handles { before, after } => {
                let _ = write!(line, " in {} out {}", numbers(before), numbers(after));
            }
        }
        if let Some(width) = self.width {
            let _ = write!(line, " width {}", number(width));
        }
        if self.roll != 0.0 {
            let _ = write!(line, " roll {}", number(self.roll));
        }
        line
    }

    fn read(line: &mut Line<'_>) -> Read<Self> {
        let mut point = Self::new(line.floats("a place")?);
        match line.choose(["corner", "in"]) {
            Some("corner") => point.bend = Bend::Corner,
            Some(_) => {
                let before = line.floats("a place next to the point")?;
                line.keyword("out")?;
                let after = line.floats("a place next to the point")?;
                point.bend = Bend::Handles { before, after };
            }
            None => {}
        }
        if line.take("width") {
            point.width = Some(line.parse("a width")?);
        }
        if line.take("roll") {
            point.roll = line.parse("degrees")?;
        }
        Ok(point)
    }
}

impl Default for Path {
    fn default() -> Self {
        Self {
            closed: false,
            width: 4.0,
            points: Vec::new(),
            road: None,
            rows: Vec::new(),
        }
    }
}

impl Path {
    pub(super) fn lines(&self) -> impl Iterator<Item = String> + '_ {
        let closed = if self.closed { " closed" } else { "" };
        let first = format!("path{closed} width {}", number(self.width));
        let points = self.points.iter().map(PathPoint::write);
        let road = self.road.iter().map(Road::write);
        let rows = self.rows.iter().map(PathRow::write);
        std::iter::once(first).chain(points).chain(road).chain(rows)
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let mut path = Self {
            closed: line.take("closed"),
            ..Self::default()
        };
        if line.take("width") {
            path.width = line.parse("a width")?;
        }
        Ok(path)
    }

    pub(super) fn check(&self, at: &str, document: &LevelDocument) -> Checked {
        limit("points of a path", self.points.len(), MAX_PATH_POINTS)?;
        limit("rows along a path", self.rows.len(), MAX_PATH_ROWS)?;
        let least = if self.closed { 3 } else { 2 };
        if self.points.len() < least {
            return Err(malformed(format!(
                "{at} has a path of {} points, at least {least} are needed",
                self.points.len()
            )));
        }
        positive(format_args!("{at} path width"), &[self.width])?;
        for point in &self.points {
            finite(format_args!("{at} point"), &point.at)?;
            if let Bend::Handles { before, after } = &point.bend {
                finite(format_args!("{at} point"), &[*before, *after].concat())?;
            }
            positive(
                format_args!("{at} width of a point"),
                &[point.width.unwrap_or(1.0)],
            )?;
            between(
                format_args!("{at} roll of a point"),
                point.roll,
                -360.0,
                360.0,
            )?;
        }
        let points = self.points.iter().map(|point| point.at);
        let next = points.clone().cycle().skip(1);
        let pairs = self.points.len() - usize::from(!self.closed);
        if let Some((same, _)) = (points.zip(next).take(pairs)).find(|(a, b)| a == b) {
            return Err(malformed(format!(
                "{at} has two points next to each other at {}",
                numbers(&same)
            )));
        }
        if let Some(road) = &self.road {
            road.check(at, document)?;
        }
        for row in &self.rows {
            row.check(at)?;
            if let Some(material) = &row.material {
                document.check_asset(at, material, AssetKind::Material)?;
            }
            match &row.what {
                InRow::Model(name) => document.check_asset(at, name, AssetKind::Model)?,
                InRow::Prefab(name) if document.prefabs.contains_key(name) => {}
                InRow::Prefab(name) => {
                    return Err(malformed(format!(
                        "{at} has copies of `{name}` along a path, which is no prefab"
                    )));
                }
            }
        }
        Ok(())
    }

    /// The assets it uses.
    pub(super) fn assets(&self) -> impl Iterator<Item = &str> {
        let surface = self.road.iter().filter_map(|road| road.surface.as_ref());
        let surface = surface.flat_map(|s| [&s.texture, &s.normal, &s.material]);
        let materials = self.rows.iter().map(|row| &row.material);
        let models = self.rows.iter().filter_map(|row| match &row.what {
            InRow::Model(name) => Some(name),
            InRow::Prefab(_) => None,
        });
        let own = surface.chain(materials).flatten();
        own.chain(models).map(String::as_str)
    }

    /// Whether it puts things into the level: a road or what stands along it.
    pub fn lays(&self) -> bool {
        self.road
            .as_ref()
            .is_some_and(|road| road.surface.is_some())
            || !self.rows.is_empty()
    }

    /// Whether the ground has the shape of its road, or something of it has that of the ground.
    pub fn is_grounded(&self) -> bool {
        let road = self.road.as_ref();
        road.is_some_and(|road| road.lies != Lies::Free || road.paint.is_some())
            || self.rows.iter().any(|row| row.ground)
    }
}

impl Road {
    fn check(&self, at: &str, document: &LevelDocument) -> Checked {
        at_least_zero(format_args!("{at} road edges"), &[self.wider])?;
        if let Lies::Shape(fade) = self.lies {
            at_least_zero(format_args!("{at} road edges"), &[fade])?;
        }
        if let Some(layer) = &self.paint {
            let known = document.terrain.iter().flat_map(|terrain| &terrain.layers);
            if !known.clone().any(|known| known.name == *layer) {
                return Err(malformed(format!(
                    "{at} has a road that paints `{}`, which is no layer of the ground",
                    layer.escape_debug()
                )));
            }
        }
        if self.lies == Lies::Free && (self.paint.is_some() || self.wider != 0.0) {
            return Err(malformed(format!(
                "{at} has a `free` road, which leaves the ground as it is"
            )));
        }
        if self.surface.is_none() && self.paint.is_none() && !matches!(self.lies, Lies::Shape(_)) {
            return Err(malformed(format!(
                "{at} has a bare road that neither shapes nor paints the ground, so nothing is \
                 there"
            )));
        }
        let Some(surface) = &self.surface else {
            return Ok(());
        };
        for picture in [&surface.texture, &surface.normal].into_iter().flatten() {
            document.check_picture(at, picture)?;
        }
        if let Some(material) = &surface.material {
            document.check_asset(at, material, AssetKind::Material)?;
        }
        at_least_zero(format_args!("{at} road colour"), &surface.color)?;
        at_least_zero(
            format_args!("{at} road thickness and friction"),
            &[surface.thick, surface.friction],
        )?;
        at_least_zero(format_args!("{at} road picture"), &surface.tile[..1])?;
        positive(format_args!("{at} road picture"), &surface.tile[1..])?;
        between(
            format_args!("{at} road roughness"),
            surface.roughness,
            0.0,
            1.0,
        )
    }
}

/// Reads a line that belongs to the `path` line above it. Returns `false` for any other line.
pub(super) fn part(key: &str, line: &mut Line<'_>, path: &mut Option<Path>) -> Read<bool> {
    if !matches!(key, "point" | "road" | "along") {
        return Ok(false);
    }
    let missing = line.error(format!("`{key}` needs a `path` line above it"));
    let path = path.as_mut().ok_or(missing)?;
    match key {
        "point" => path.points.push(PathPoint::read(line)?),
        "road" => path.road = Some(Road::read(line)?),
        _ => path.rows.push(PathRow::read(line)?),
    }
    Ok(true)
}

/// Moves along the path of another entity.
#[derive(Clone, Debug, PartialEq)]
pub struct Rides {
    /// The entity with the path.
    pub path: u64,
    /// Metres in a second. Below zero it goes backwards.
    pub speed: f32,
    /// Metres from the beginning of the path where it starts.
    pub start: f32,
    pub end: AtEnd,
    /// Stays next to the nearest thing with this tag instead, at `speed` at most.
    pub near: Option<String>,
    pub turns: RideTurn,
}

/// How something turns that moves along a path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RideTurn {
    /// Not at all.
    #[default]
    No,
    /// Its -Z axis points along the path.
    Along,
    /// Its -Z axis points to what it stays near.
    Near,
}

/// What something does that has come to the end of an open path. A closed one has none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AtEnd {
    #[default]
    Stop,
    /// It begins again at the other end.
    Again,
    /// It turns around.
    Back,
}

impl Rides {
    pub fn new(path: u64, speed: f32) -> Self {
        Self {
            path,
            speed,
            start: 0.0,
            end: AtEnd::Stop,
            near: None,
            turns: RideTurn::No,
        }
    }

    pub(super) fn write(&self) -> String {
        let mut line = format!("rides {} speed {}", self.path, number(self.speed));
        if self.start != 0.0 {
            let _ = write!(line, " start {}", number(self.start));
        }
        line.push_str(match self.end {
            AtEnd::Stop => "",
            AtEnd::Again => " again",
            AtEnd::Back => " back",
        });
        if let Some(tag) = &self.near {
            let _ = write!(line, " near {tag}");
        }
        line.push_str(match self.turns {
            RideTurn::No => "",
            RideTurn::Along => " turned",
            RideTurn::Near => " facing",
        });
        line
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let path = line.parse("the entity with the path")?;
        line.keyword("speed")?;
        let mut rides = Self::new(path, line.parse("a speed")?);
        if line.take("start") {
            rides.start = line.parse("a distance")?;
        }
        rides.end = match line.choose(["again", "back"]) {
            Some("again") => AtEnd::Again,
            Some(_) => AtEnd::Back,
            None => AtEnd::Stop,
        };
        if line.take("near") {
            rides.near = Some(line.name("a tag")?);
        }
        rides.turns = match line.choose(["turned", "facing"]) {
            Some("turned") => RideTurn::Along,
            Some(_) => RideTurn::Near,
            None => RideTurn::No,
        };
        Ok(rides)
    }

    pub(super) fn check(&self, at: &str, entity_exists: &dyn Fn(u64) -> bool) -> Checked {
        finite(format_args!("{at} ride"), &[self.speed, self.start])?;
        if !entity_exists(self.path) {
            return Err(malformed(format!(
                "{at} rides along entity {}, which does not exist",
                self.path
            )));
        }
        let Some(tag) = &self.near else {
            return match self.turns {
                RideTurn::Near => Err(malformed(format!(
                    "{at} rides `facing` something, but it is `near` nothing"
                ))),
                _ => Ok(()),
            };
        };
        if !is_identifier(tag) {
            return Err(LevelError::InvalidName(format!(
                "{at} rides near `{}`, which cannot be a tag",
                tag.escape_debug()
            )));
        }
        if self.end != AtEnd::Stop || self.speed <= 0.0 {
            return Err(malformed(format!(
                "{at} rides near something, which needs a speed above zero and neither `again` \
                 nor `back`"
            )));
        }
        Ok(())
    }
}
