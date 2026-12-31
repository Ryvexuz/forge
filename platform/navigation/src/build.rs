//! Builds one tile: columns from triangles, the room around each place in them, outlines where
//! that is the agent's radius, and polygons within those. A tile depends on nothing but what is
//! handed in here, so tiles can be built in any order and on any thread.

use std::sync::Arc;

use foundation::vec::Vec3;

use crate::again::{self, Part, Workings};
use crate::field::Field;
use crate::outline::{Frame, Outlines, UNIT};
use crate::polygons::{Relief, surface};
use crate::room::Room;
use crate::tile::TileData;
use crate::types::{AgentShape, BuildSettings, Volume};

/// A triangle with the area type it gives to the ground on it.
#[derive(Clone, Copy)]
pub(crate) struct Triangle {
    pub corners: [Vec3; 3],
    pub area: u8,
    /// Which of the tile's solid bodies it closes, counted from 1. 0 is none of them.
    pub solid: u32,
}

/// Metres that an agent needs beside itself, up to a fiftieth of its radius. Where it has none at
/// all, rounding decides whether it gets through, and the bodies that walk keep a hair's breadth
/// to walls.
const SPARE: f32 = 0.005;

/// The settings of a tile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Grid {
    pub cell: f32,
    pub cell_height: f32,
    pub tile_cells: u16,
    pub border: u16,
    /// The room that the agent needs, in metres: its radius and [`SPARE`].
    pub agent_radius: f32,
    pub min_slope_normal: f32,
    /// The highest step and the height of the agent in metres.
    pub max_climb: f32,
    pub tall: f32,
    /// Whether several steps of a stair may lie in one column.
    pub coarse: bool,
}

impl Grid {
    pub(crate) fn new(shape: &AgentShape, settings: &BuildSettings) -> Self {
        let radius = (shape.radius / settings.cell_size - 1.0e-3).ceil().max(0.0) as u16;
        Self {
            cell: settings.cell_size,
            cell_height: settings.cell_height,
            tile_cells: settings.tile_cells,
            // As far as what is in the way of somebody at the edge can be, and a column each for the
            // outline beside it and for the faces that reach into that.
            border: radius + 2,
            agent_radius: shape.radius + SPARE.min(0.02 * shape.radius),
            min_slope_normal: libm::cosf(shape.max_slope),
            max_climb: shape.max_climb,
            tall: shape.height,
            coarse: false,
        }
    }

    pub(crate) fn tile_size(&self) -> f32 {
        f32::from(self.tile_cells) * self.cell
    }

    /// How far outside itself a tile looks.
    pub(crate) fn margin(&self) -> f32 {
        f32::from(self.border) * self.cell
    }
}

/// For a tile that play changes: how it was built before, if that is known, and then how it was
/// built now.
pub(crate) struct Remembered<'a> {
    /// The sources that the triangles come from, one after the other.
    pub parts: &'a [Part],
    pub workings: &'a mut Option<Arc<Workings>>,
}

pub(crate) fn build_tile(
    coord: (i32, i32),
    grid: &Grid,
    settings: &BuildSettings,
    triangles: &[Triangle],
    volumes: &[&Volume],
    remembered: Option<Remembered>,
) -> Result<TileData, String> {
    let origin = [coord.0, coord.1].map(|at| at as f32 * grid.tile_size());
    let width = usize::from(grid.tile_cells + 2 * grid.border);
    let low = origin.map(|v| v - grid.margin());
    let (mut field, mut room) = if let Some(Remembered { parts, workings }) = remembered {
        let before = workings.take();
        let before = before.as_deref();
        let (field, room, now) = again::lay(low, width, grid, triangles, parts, volumes, before);
        *workings = Some(Arc::new(now));
        (field, room)
    } else {
        let field = Field::new(low, width, grid, triangles, volumes);
        let blocked: Vec<&Volume> = volumes
            .iter()
            .copied()
            .filter(|volume| volume.area.is_none())
            .collect();
        let room = Room::new(&field, grid, grid.agent_radius, triangles, &blocked);
        (field, room)
    };
    if field.spots.is_empty() {
        return Ok(TileData::default());
    }
    room.squeeze(&field, grid.agent_radius, false);
    for volume in volumes {
        if let Some(area) = volume.area {
            field.mark(volume, area + 1, grid);
        }
    }
    // How each side of a line may differ from the outline: hardly any of it may go through what
    // is in the way, while a little free ground is no great loss.
    let stray = settings.max_simplification_error * UNIT as f32;
    let frame = Frame {
        border: usize::from(grid.border),
        cells: usize::from(grid.tile_cells),
        radius: grid.agent_radius,
        least: usize::from(settings.min_region_cells),
        into: 0.15 * stray,
        cut: 0.7 * stray,
        off: 0.5 * stray,
        between: 0.6 * stray,
    };
    let relief = Relief {
        error: settings.detail_max_error,
        spacing: settings.detail_sample_distance,
        step: grid.max_climb + grid.cell_height,
        floor: 0.5 * grid.tall,
    };
    let outlines = Outlines::new(&field, &room, &frame);
    surface(&field, &outlines, &frame, &relief, origin)
}
