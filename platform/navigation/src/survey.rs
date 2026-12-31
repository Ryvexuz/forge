//! A rough look at a square of ground: which of its parts hang together, and where one can go
//! on from them into the squares beside it. It is made by the same rules as the tiles of a mesh,
//! from the same geometry, but no polygons come of it, so wider columns and one large square are
//! cheap. With it a long way can be planned over ground that no mesh has been built for.

use foundation::vec::Vec3;

use crate::build::{Grid, Triangle};
use crate::field::{Field, NONE as NOWHERE, SIDES};
use crate::mesh::{Sorted, add_triangles};
use crate::room::Room;
use crate::types::{AgentShape, BuildSettings, Filter, Geometry, Volume};

/// In [`Survey`]: no part.
const NONE: u16 = u16::MAX;
/// The longest stretch of a side that counts as one way out, in metres. A longer one is several,
/// so that a route does not have to go through the middle of a whole side.
const STRETCH: f32 = 16.0;
/// Columns in a run of a row, at most, so that its height says something.
const RUN: usize = 32;

/// Everything of a mesh that a survey needs, to be used on any thread.
pub struct Surveyor {
    shape: AgentShape,
    settings: BuildSettings,
    /// The tiles of the mesh, by which its geometry is sorted.
    tiles: Grid,
    sources: Vec<Sorted>,
    volumes: Vec<Volume>,
    filter: Filter,
}

/// A stretch of a side of a surveyed square through which one can leave it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Way {
    /// 0 to 3 for the side towards -X, +Z, +X and -Z.
    pub side: u8,
    /// From where to where along the side it is open: Z for the sides towards -X and +X, X for
    /// the others.
    pub from: f32,
    pub to: f32,
    /// Its middle, on the side.
    pub at: Vec3,
    /// Which part of the square it belongs to. Ways of one part can reach each other within the
    /// square.
    pub part: u16,
}

#[derive(Debug, Clone, Copy)]
struct Run {
    from: u16,
    to: u16,
    part: u16,
    height: f32,
}

/// What a survey found.
#[derive(Debug, Clone, Default)]
pub struct Survey {
    pub ways: Vec<Way>,
    low: [f32; 2],
    cell: f32,
    /// The runs of walkable columns of one part, and those of each row. Rows that are alike
    /// share them, as most are on open ground.
    runs: Vec<Run>,
    rows: Vec<[u32; 2]>,
}

impl Survey {
    /// The part that a place is on, or that is within `reach` metres of it.
    pub fn part_at(&self, at: Vec3, reach: f32) -> Option<u16> {
        let cells = self.rows.len() as i64;
        let cell = |v: f32, low: f32| (((v - low) / self.cell).floor() as i64).clamp(0, cells - 1);
        if cells == 0 {
            return None;
        }
        let (x, z) = (cell(at.x, self.low[0]), cell(at.z, self.low[1]));
        let around = (reach / self.cell).ceil() as i64;
        let mut best: Option<(f32, u16)> = None;
        for row in (z - around).max(0)..=(z + around).min(cells - 1) {
            let [first, end] = self.rows[row as usize];
            for run in &self.runs[first as usize..end as usize] {
                let near = x.clamp(i64::from(run.from), i64::from(run.to) - 1);
                let aside = (near - x).abs().max((row - z).abs());
                if aside > around {
                    continue;
                }
                // A floor above or below weighs as much as ground that far aside.
                let off = aside as f32 * self.cell + (run.height - at.y).abs();
                if best.is_none_or(|(least, _)| off < least) {
                    best = Some((off, run.part));
                }
            }
        }
        best.map(|(_, part)| part)
    }

    /// Ends the row whose runs begin at `start`. If they are those of the row before, to within
    /// a metre of height, that row's serve for both.
    fn close_row(&mut self, start: usize) {
        if let Some(&[first, end]) = self.rows.last() {
            let before = &self.runs[first as usize..end as usize];
            let alike = |(a, b): (&Run, &Run)| {
                (a.from, a.to, a.part) == (b.from, b.to, b.part)
                    && (a.height - b.height).abs() < 1.0
            };
            let row = &self.runs[start..];
            if before.len() == row.len() && before.iter().zip(row).all(alike) {
                self.runs.truncate(start);
                self.rows.push([first, end]);
                return;
            }
        }
        self.rows.push([start as u32, self.runs.len() as u32]);
    }

    /// Bytes that it takes.
    pub fn bytes(&self) -> usize {
        self.ways.len() * size_of::<Way>()
            + self.runs.len() * size_of::<Run>()
            + self.rows.len() * size_of::<[u32; 2]>()
    }
}

impl Surveyor {
    pub(crate) fn new(
        shape: AgentShape,
        settings: BuildSettings,
        tiles: Grid,
        sources: Vec<Sorted>,
        volumes: Vec<Volume>,
        filter: Filter,
    ) -> Self {
        Self {
            shape,
            settings,
            tiles,
            sources,
            volumes,
            filter,
        }
    }

    /// Looks at the square of `side` metres whose low corner is at `low`, with columns of about
    /// `cell` metres. `ground` is geometry of the square and of what is [`Surveyor::margin`]
    /// around it that the mesh does not have.
    pub fn survey(
        &self,
        low: [f32; 2],
        side: f32,
        cell: f32,
        ground: &[Geometry],
    ) -> Result<Survey, String> {
        let across = (side / cell).ceil().clamp(1.0, 4096.0) as u16;
        let settings = BuildSettings {
            cell_size: side / f32::from(across),
            tile_cells: across,
            ..self.settings.clone()
        };
        let mut grid = Grid::new(&self.shape, &settings);
        grid.coarse = true;
        let margin = grid.margin();
        let corner = low.map(|v| v - margin);
        let high = [low[0] + side + margin, low[1] + side + margin];
        let triangles = self.triangles(corner, high, ground);
        let volumes: Vec<&Volume> = self.volumes.iter().collect();
        let width = usize::from(across + 2 * grid.border);
        let mut survey = Survey {
            low,
            cell: grid.cell,
            ..Survey::default()
        };
        let mut field = Field::new(corner, width, &grid, &triangles, &volumes);
        let blocked: Vec<&Volume> = volumes
            .iter()
            .copied()
            .filter(|volume| volume.area.is_none())
            .collect();
        let mut room = Room::new(&field, &grid, grid.agent_radius, &triangles, &blocked);
        room.squeeze(&field, grid.agent_radius, true);
        for volume in &volumes {
            if let Some(area) = volume.area {
                field.mark(volume, area + 1, &grid);
            }
        }
        self.look(&field, &room, &grid, &mut survey);
        Ok(survey)
    }

    /// How far around its square a survey with columns of `cell` metres looks.
    pub fn margin(&self, cell: f32) -> f32 {
        let settings = BuildSettings {
            cell_size: cell,
            ..self.settings.clone()
        };
        Grid::new(&self.shape, &settings).margin()
    }

    fn triangles(&self, low: [f32; 2], high: [f32; 2], ground: &[Geometry]) -> Vec<Triangle> {
        let size = self.tiles.tile_size();
        let tile = |v: f32| (v / size).floor() as i32;
        let (first, last) = (low.map(tile), high.map(tile));
        let mut triangles = Vec::new();
        let mut bodies = 0;
        let mut found = Vec::new();
        for source in &self.sources {
            found.clear();
            for (coord, indices) in source.within(first, last) {
                if (first[1]..=last[1]).contains(&coord.1) {
                    found.extend_from_slice(indices);
                }
            }
            // One that lies over several tiles is there several times.
            found.sort_unstable();
            found.dedup();
            triangles.reserve(found.len());
            add_triangles(
                source.geometry(),
                found.iter().copied(),
                &mut bodies,
                &mut triangles,
            );
        }
        for geometry in ground {
            let all = 0..geometry.triangles.len() as u32;
            triangles.reserve(all.len());
            add_triangles(geometry, all, &mut bodies, &mut triangles);
        }
        triangles
    }

    /// Finds the parts of the ground of a square, and the ways out of it.
    fn look(&self, field: &Field, room: &Room, grid: &Grid, survey: &mut Survey) {
        let border = usize::from(grid.border);
        let across = usize::from(grid.tile_cells);
        let passable: Vec<bool> = field
            .spots
            .iter()
            .zip(&room.away)
            .map(|(spot, &away)| {
                spot.area != 0 && away >= grid.agent_radius && self.filter.allows(spot.area - 1)
            })
            .collect();
        let beside = |x: usize, z: usize, spot: usize, side: usize| {
            let to = field.spots[spot].links[side];
            let (dx, dz) = SIDES[side];
            let next = [(x as i32 + dx) as usize, (z as i32 + dz) as usize];
            let fits = to != NOWHERE
                && passable[to as usize]
                && ([spot, to as usize]
                    .iter()
                    .all(|&at| room.aside[at] == [0; 2])
                    || room.fits(field, grid.agent_radius, [x, z], spot, side));
            fits.then_some((next[0], next[1], to as usize))
        };
        let inside = |v: usize| (border..border + across).contains(&v);

        let mut parts = vec![NONE; field.spots.len()];
        let mut count = 0;
        let mut next = Vec::new();
        for z in border..border + across {
            for x in border..border + across {
                for spot in field.column(x, z) {
                    if parts[spot] != NONE || !passable[spot] || count == NONE {
                        continue;
                    }
                    parts[spot] = count;
                    next.push((x, z, spot));
                    while let Some((x, z, spot)) = next.pop() {
                        for side in 0..4 {
                            if let Some((x, z, to)) = beside(x, z, spot, side)
                                && inside(x)
                                && inside(z)
                                && parts[to] == NONE
                            {
                                parts[to] = count;
                                next.push((x, z, to));
                            }
                        }
                    }
                    count += 1;
                }
            }
        }

        let mut ends: Vec<usize> = Vec::new();
        for z in border..border + across {
            let start = survey.runs.len();
            // The place that each run of this row ends at.
            ends.clear();
            for x in border..border + across {
                for spot in field.column(x, z) {
                    let part = parts[spot];
                    if part == NONE {
                        continue;
                    }
                    let along = (x - border) as u16;
                    // Ends of runs further back are not beside this place.
                    let grows = ends.iter().rposition(|&end| {
                        field.spots[end].links[2] == spot as u32 && parts[end] == part
                    });
                    let grows = grows
                        .filter(|&run| usize::from(along - survey.runs[start + run].from) < RUN);
                    if let Some(run) = grows {
                        survey.runs[start + run].to += 1;
                        ends[run] = spot;
                    } else {
                        survey.runs.push(Run {
                            from: along,
                            to: along + 1,
                            part,
                            height: field.spots[spot].y,
                        });
                        ends.push(spot);
                    }
                }
            }
            survey.close_row(start);
        }

        let longest = ((STRETCH / grid.cell) as usize).max(1);
        for side in 0..4 {
            // The stretches that are open: where they begin and end, their part, and the
            // places in each column.
            let next = if side % 2 == 0 { 1 } else { 2 };
            let mut stretches: Vec<(usize, u16, Vec<usize>)> = Vec::new();
            for along in 0..across {
                let (x, z) = match side {
                    0 => (border, border + along),
                    1 => (border + along, border + across - 1),
                    2 => (border + across - 1, border + along),
                    _ => (border + along, border),
                };
                for spot in field.column(x, z) {
                    let part = parts[spot];
                    if part == NONE || beside(x, z, spot, side).is_none() {
                        continue;
                    }
                    let grows = stretches.iter_mut().rev().find(|(_, _, places)| {
                        // Cut at the same places seen from either side.
                        along % longest != 0
                            && places
                                .last()
                                .is_some_and(|&last| field.spots[last].links[next] == spot as u32)
                    });
                    match grows {
                        Some((_, _, places)) => places.push(spot),
                        None => stretches.push((along, part, vec![spot])),
                    }
                }
            }
            for (from, part, places) in stretches {
                let line = |along: usize| {
                    let low = survey.low[usize::from(side % 2 == 0)];
                    low + along as f32 * grid.cell
                };
                let (from, to) = (line(from), line(from + places.len()));
                let middle = (from + to) * 0.5;
                let height = field.spots[places[places.len() / 2]].y;
                let far = across as f32 * grid.cell;
                let at = match side {
                    0 => Vec3::new(survey.low[0], height, middle),
                    1 => Vec3::new(middle, height, survey.low[1] + far),
                    2 => Vec3::new(survey.low[0] + far, height, middle),
                    _ => Vec3::new(middle, height, survey.low[1]),
                };
                survey.ways.push(Way {
                    side: side as u8,
                    from,
                    to,
                    at,
                    part,
                });
            }
        }
    }
}
