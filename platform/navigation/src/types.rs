//! What a game hands to navigation.

use std::fmt;

use foundation::vec::Vec3;
use threads::Pool;

/// Coordinates further from the origin than this are refused: beyond it a
/// `f32` cannot tell two points a centimetre apart.
pub const MAX_COORDINATE: f32 = 100_000.0;

/// How many area types there are, numbered from 0.
pub const AREA_COUNT: u8 = 64;

/// The area type of ground that nothing else was said about.
pub const GROUND: u8 = 0;

/// The space one kind of agent needs. Each kind needs its own [`crate::NavMesh`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AgentShape {
    pub radius: f32,
    pub height: f32,
    /// Highest step it walks up.
    pub max_climb: f32,
    /// Steepest ground it walks on, in radians.
    pub max_slope: f32,
}

impl Default for AgentShape {
    fn default() -> Self {
        Self {
            radius: 0.4,
            height: 1.8,
            max_climb: 0.35,
            max_slope: 50f32.to_radians(),
        }
    }
}

/// Whose way of finding the ground that can be walked on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Method {
    #[default]
    Recast,
    Own,
}

/// How finely a surface is built.
#[derive(Debug, Clone, PartialEq)]
pub struct BuildSettings {
    /// Width of the voxels, along x and z. The surface keeps an agent's radius to
    /// walls; at a corner its straight edges can cut up to 1.5 voxels into it.
    pub cell_size: f32,
    /// Height of the voxels. Steps are exact to one of these.
    pub cell_height: f32,
    /// Voxels along each side of a tile. A change rebuilds whole tiles.
    pub tile_cells: u16,
    /// Patches of ground of fewer voxels than this are left out, unless they
    /// reach the edge of a tile.
    pub min_region_cells: u16,
    /// Regions smaller than this many voxels are joined to a neighbour.
    pub merge_region_cells: u16,
    /// Longest edge along a wall, in metres.
    pub max_edge_length: f32,
    /// How far an edge may stray from the voxels, in voxels.
    pub max_simplification_error: f32,
    /// Spacing of the points that follow uneven ground, in metres. 0 leaves the
    /// polygons flat between their corners.
    pub detail_sample_distance: f32,
    /// How far the surface may stray from the voxels, in metres.
    pub detail_max_error: f32,
    pub method: Method,
    /// Who builds tiles. The result does not depend on it.
    pub pool: Pool,
}

impl Default for BuildSettings {
    fn default() -> Self {
        Self {
            cell_size: 0.2,
            cell_height: 0.05,
            tile_cells: 64,
            min_region_cells: 32,
            merge_region_cells: 400,
            max_edge_length: 12.0,
            max_simplification_error: 1.3,
            detail_sample_distance: 1.2,
            detail_max_error: 0.1,
            method: Method::default(),
            pool: Pool::one(),
        }
    }
}

/// In [`Geometry::bodies`]: closes no body.
pub const LOOSE: u32 = u32::MAX;

/// Triangles that shape the surface, in world space. Their front is the side
/// from which they run counter-clockwise; only fronts that face up are walked on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Geometry {
    pub vertices: Vec<Vec3>,
    pub triangles: Vec<[u32; 3]>,
    /// The area type of each triangle. Empty means all are [`GROUND`].
    pub areas: Vec<u8>,
    /// The triangles close a convex body, such as a box or a ball, and nothing walks inside
    /// it. Its faces alone do not say so: without this, a box higher than an agent has ground
    /// within it.
    pub solid: bool,
    /// Which body each triangle belongs to, in ascending order, if a `solid` geometry is made of
    /// several, such as the pieces of a broken wall. Empty for one. Those of [`LOOSE`] belong to
    /// none, such as the ground that the bodies stand on.
    pub bodies: Vec<u32>,
}

/// An upright prism that gives the ground inside it an area type, or takes it
/// away.
#[derive(Debug, Clone, PartialEq)]
pub struct Volume {
    /// Corners of a convex outline, as `[x, z]`.
    pub outline: Vec<[f32; 2]>,
    pub min_y: f32,
    pub max_y: f32,
    /// `None` makes the ground inside impassable.
    pub area: Option<u8>,
}

impl Volume {
    pub fn boxed(min: Vec3, max: Vec3, area: Option<u8>) -> Self {
        Self {
            outline: vec![
                [min.x, min.z],
                [max.x, min.z],
                [max.x, max.z],
                [min.x, max.z],
            ],
            min_y: min.y,
            max_y: max.y,
            area,
        }
    }
}

/// A way between two places that walking does not cover: a jump, a ladder, a
/// door.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Link {
    pub start: Vec3,
    pub end: Vec3,
    /// How far from `start` and `end` the ground may be.
    pub snap_radius: f32,
    /// Also from `end` to `start`.
    pub bidirectional: bool,
    /// Area type of the crossing, for costs and for agents that may not use it.
    pub area: u8,
    /// Added to the cost of its length, such as the time to open a door.
    pub extra_cost: f32,
}

impl Link {
    pub fn new(start: Vec3, end: Vec3) -> Self {
        Self {
            start,
            end,
            snap_radius: 0.6,
            bidirectional: true,
            area: GROUND,
            extra_cost: 0.0,
        }
    }
}

/// What a kind of agent thinks of each area type.
#[derive(Debug, Clone, PartialEq)]
pub struct Filter {
    costs: [f32; AREA_COUNT as usize],
    allowed: u64,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            costs: [1.0; AREA_COUNT as usize],
            allowed: u64::MAX,
        }
    }
}

impl Filter {
    /// The price of a metre in `area`. Ordinary ground costs 1. Ignored for
    /// area types that do not exist and prices that are not above 0.
    pub fn set_cost(&mut self, area: u8, cost: f32) {
        if area < AREA_COUNT && cost.is_finite() && cost > 0.0 {
            self.costs[usize::from(area)] = cost.clamp(0.001, 1.0e6);
        }
    }

    pub fn set_allowed(&mut self, area: u8, allowed: bool) {
        if area < AREA_COUNT {
            if allowed {
                self.allowed |= 1 << area;
            } else {
                self.allowed &= !(1 << area);
            }
        }
    }

    pub fn cost(&self, area: u8) -> f32 {
        self.costs[usize::from(area % AREA_COUNT)]
    }

    /// The allowed areas, one bit each.
    pub(crate) fn allowed(&self) -> u64 {
        self.allowed
    }

    pub fn allows(&self, area: u8) -> bool {
        self.allowed & (1 << (area % AREA_COUNT)) != 0
    }

    /// The lowest price of any allowed area, for the search's estimate.
    pub(crate) fn cheapest(&self) -> f32 {
        (0..AREA_COUNT)
            .filter(|&area| self.allows(area))
            .map(|area| self.cost(area))
            .fold(1.0, f32::min)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Something handed in is not usable; the text says what.
    Invalid(&'static str),
    /// Saved bytes that are not a surface this version can read.
    Load(&'static str),
    /// A tile could not be built.
    Build(String),
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(what) => write!(out, "invalid {what}"),
            Self::Load(why) => write!(out, "cannot load the surface: {why}"),
            Self::Build(why) => write!(out, "cannot build the surface: {why}"),
        }
    }
}

impl std::error::Error for Error {}

pub(crate) fn usable_point(point: Vec3) -> bool {
    point.is_finite()
        && point.x.abs() <= MAX_COORDINATE
        && point.y.abs() <= MAX_COORDINATE
        && point.z.abs() <= MAX_COORDINATE
}
