//! A rough look at a square of ground: which of its parts hang together, and where one can go
//! on from them into the squares beside it. It is made by the same rules as the tiles of a mesh,
//! from the same geometry, but no polygons come of it, so wider voxels and one large square are
//! cheap. With it a long way can be planned over ground that no mesh has been built for.

use std::collections::BTreeSet;

use foundation::vec::Vec3;
use rerecast::CompactHeightfield;

use crate::build::{Grid, Triangle, voxels};
use crate::mesh::{Sorted, add_triangles};
use crate::types::{AgentShape, BuildSettings, Filter, Geometry, Volume};

/// In [`Survey`]: no part.
const NONE: u16 = u16::MAX;
/// The longest stretch of a side that counts as one way out, in metres. A longer one is several,
/// so that a route does not have to go through the middle of a whole side.
const STRETCH: f32 = 16.0;
/// Voxels in a run of a row, at most, so that its height says something.
const RUN: usize = 32;
/// The neighbours of a voxel to the side, in Recast's order.
const SIDES: [(i32, i32); 4] = [(-1, 0), (0, 1), (1, 0), (0, -1)];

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
    /// The runs of walkable voxels of one part, and those of each row. Rows that are alike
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

    /// Looks at the square of `side` metres whose low corner is at `low`, with voxels of about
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
        // A ledge is told by the heights of the voxels on both sides of one, which are further
        // apart on a slope the wider the voxels are. Without this, a slope that the tiles take
        // would be no way on the map.
        let wider = (grid.cell / self.settings.cell_size).max(1.0);
        grid.ledge = (f32::from(grid.climb) * wider).round() as u16;
        let margin = grid.margin();
        let corner = (low[0] - margin, low[1] - margin);
        let high = [low[0] + side + margin, low[1] + side + margin];
        let triangles = self.triangles([corner.0, corner.1], high, ground);
        let volumes: Vec<&Volume> = self.volumes.iter().collect();
        let width = across + 2 * grid.border;
        let mut survey = Survey {
            low,
            cell: grid.cell,
            ..Survey::default()
        };
        if let Some(open) = voxels(corner, width, &grid, &triangles, &volumes)? {
            self.look(&open, &grid, &mut survey);
        }
        Ok(survey)
    }

    /// How far around its square a survey with voxels of `cell` metres looks.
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
        let mut found = BTreeSet::new();
        for source in &self.sources {
            found.clear();
            for (coord, indices) in source.within(first, last) {
                if (first[1]..=last[1]).contains(&coord.1) {
                    found.extend(indices.iter().copied());
                }
            }
            add_triangles(
                source.geometry(),
                found.iter().copied(),
                &mut bodies,
                &mut triangles,
            );
        }
        for geometry in ground {
            let all = 0..geometry.triangles.len() as u32;
            add_triangles(geometry, all, &mut bodies, &mut triangles);
        }
        triangles
    }

    /// Finds the parts of the voxels of a square, and the ways out of it.
    fn look(&self, open: &CompactHeightfield, grid: &Grid, survey: &mut Survey) {
        let (width, border) = (usize::from(open.width), usize::from(grid.border));
        let across = usize::from(grid.tile_cells);
        let passable = |span: usize| {
            let area = open.areas[span];
            area.is_walkable() && self.filter.allows(area.0 - 1)
        };
        let beside = |x: usize, z: usize, span: usize, side: usize| {
            let connection = open.spans[span].con(side as u8)?;
            let (dx, dz) = SIDES[side];
            let (x, z) = ((x as i32 + dx) as usize, (z as i32 + dz) as usize);
            let span = open.cells[z * width + x].index() as usize + usize::from(connection);
            passable(span).then_some((x, z, span))
        };
        let inside = |v: usize| (border..border + across).contains(&v);
        let height =
            |span: usize| open.aabb.min.y + f32::from(open.spans[span].y) * grid.cell_height;

        let mut parts = vec![NONE; open.spans.len()];
        let mut count = 0;
        let mut next = Vec::new();
        for z in border..border + across {
            for x in border..border + across {
                for span in open.cells[z * width + x].index_range() {
                    if parts[span] != NONE || !passable(span) || count == NONE {
                        continue;
                    }
                    parts[span] = count;
                    next.push((x, z, span));
                    while let Some((x, z, span)) = next.pop() {
                        for side in 0..4 {
                            if let Some((x, z, to)) = beside(x, z, span, side)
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

        for z in border..border + across {
            // The runs of this row that can still grow, by part.
            let start = survey.runs.len();
            for x in border..border + across {
                for span in open.cells[z * width + x].index_range() {
                    let part = parts[span];
                    if part == NONE {
                        continue;
                    }
                    let along = (x - border) as u16;
                    let grows = survey.runs[start..].iter_mut().rev().find(|run| {
                        run.part == part && run.to == along && usize::from(along - run.from) < RUN
                    });
                    match grows {
                        Some(run) => run.to += 1,
                        None => survey.runs.push(Run {
                            from: along,
                            to: along + 1,
                            part,
                            height: height(span),
                        }),
                    }
                }
            }
            survey.close_row(start);
        }

        let longest = ((STRETCH / grid.cell) as usize).max(1);
        let climb = f32::from(grid.climb) * grid.cell_height;
        for side in 0..4 {
            // The stretches that are open: where they begin and end, their part, and the
            // height at each voxel.
            let mut stretches: Vec<(usize, u16, Vec<f32>)> = Vec::new();
            for along in 0..across {
                let (x, z) = match side {
                    0 => (border, border + along),
                    1 => (border + along, border + across - 1),
                    2 => (border + across - 1, border + along),
                    _ => (border + along, border),
                };
                for span in open.cells[z * width + x].index_range() {
                    let part = parts[span];
                    if part == NONE || beside(x, z, span, side).is_none() {
                        continue;
                    }
                    let at = height(span);
                    let grows = stretches.iter_mut().rev().find(|(from, other, heights)| {
                        *other == part
                            && from + heights.len() == along
                            // Cut at the same places seen from either side.
                            && along % longest != 0
                            && heights.last().is_some_and(|last| (last - at).abs() <= climb)
                    });
                    match grows {
                        Some((_, _, heights)) => heights.push(at),
                        None => stretches.push((along, part, vec![at])),
                    }
                }
            }
            for (from, part, heights) in stretches {
                let line = |along: usize| {
                    let low = survey.low[usize::from(side % 2 == 0)];
                    low + along as f32 * grid.cell
                };
                let (from, to) = (line(from), line(from + heights.len()));
                let middle = (from + to) * 0.5;
                let height = heights[heights.len() / 2];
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
