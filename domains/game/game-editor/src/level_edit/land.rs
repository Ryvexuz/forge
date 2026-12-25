//! Work on ground that is too large for the text of a level. Brushes see a window of it that moves
//! along with them, and everything else goes from tile to tile.

use foundation::intersect::DRay;
use foundation::vec::DVec3;
use live_link::land::{Land, Patch, Rect, TILE, TILE_POINTS, TileId};
use live_link::level::TerrainHeightfield;

use super::paint::{Painting, to_bytes};
use super::shapes::without_cracks;
use super::terrain::{Grid, Points, Ramp, Stroke, Tool};

/// Points beside a brush that it looks at. The widest is smoothing, with 16.
const BESIDE: f64 = 18.0;
/// Points by which a window is larger than it has to be, so that it does not move with every step.
const SPARE: usize = 48;
/// Most tiles for which a layer can be painted everywhere in one step. More would not fit into the
/// memory of a small computer.
const MOST_TILES: usize = 1024;

/// A part of the land while a stroke works on it, finer than the land keeps it. Otherwise a slow
/// brush would never get over the first step.
pub(super) struct Window {
    patch: Patch,
    work: Work,
}

enum Work {
    Heights(TerrainHeightfield),
    Shares(Painting),
    Holes,
}

/// Where the points of a part of the land are.
fn points_of(rect: &Rect, cells: usize, cell: f64) -> Points {
    let half = cells as f64 * cell * 0.5;
    let sides = [&rect.columns, &rect.rows];
    Points {
        counts: sides.map(|side| side.end() + 1 - side.start()),
        start: sides.map(|side| *side.start() as f64 * cell - half),
        cell: [cell; 2],
    }
}

/// The points between two places and `beside` more on each side, as far as they are on the land.
fn around(low: [f64; 2], high: [f64; 2], beside: f64, cells: usize, cell: f64) -> Option<Rect> {
    let half = cells as f64 * cell * 0.5;
    let side = |axis: usize| {
        let first = ((low[axis] + half) / cell).floor() - beside;
        let last = ((high[axis] + half) / cell).ceil() + beside;
        (last >= 0.0 && first <= cells as f64)
            .then(|| first.max(0.0) as usize..=(last as usize).min(cells))
    };
    Some(Rect {
        columns: side(0)?,
        rows: side(1)?,
    })
}

fn wider(rect: &Rect, by: usize, cells: usize) -> Rect {
    let [columns, rows] = [&rect.columns, &rect.rows]
        .map(|side| side.start().saturating_sub(by)..=(side.end() + by).min(cells));
    Rect { columns, rows }
}

fn holds(outer: &Rect, inner: &Rect) -> bool {
    [(&outer.columns, &inner.columns), (&outer.rows, &inner.rows)]
        .iter()
        .all(|(outer, inner)| outer.contains(inner.start()) && outer.contains(inner.end()))
}

fn field_of(patch: &Patch) -> TerrainHeightfield {
    TerrainHeightfield {
        ncols: patch.columns(),
        nrows: patch.rows(),
        heights: patch.heights.clone(),
    }
}

/// Which values of two lists belong to the same points, a row at a time: where they start in
/// each, and how many there are.
fn shared<'a>(a: &'a Rect, b: &'a Rect) -> impl Iterator<Item = (usize, usize, usize)> + 'a {
    let first = *a.columns.start().max(b.columns.start());
    let last = *a.columns.end().min(b.columns.end());
    let rows = *a.rows.start().max(b.rows.start())..=*a.rows.end().min(b.rows.end());
    let at = move |rect: &Rect, row: usize| {
        let wide = rect.columns.end() + 1 - rect.columns.start();
        (row - rect.rows.start()) * wide + first - rect.columns.start()
    };
    rows.filter(move |_| first <= last)
        .map(move |row| (at(a, row), at(b, row), last + 1 - first))
}

impl Window {
    /// Bring the brush over all of `dabs`, each for so many seconds, and what it does into the
    /// land.
    pub fn stroke(
        stroke: &mut Stroke,
        land: &mut Land,
        cell: f64,
        dabs: &[[f64; 2]],
        seconds: f64,
    ) -> Result<(), String> {
        let (cells, radius) = (land.cells(), stroke.brush.radius);
        // A few at a time, so that a long way across needs no window over all of it.
        for dabs in dabs.chunks(8) {
            let end = |pick: fn(f64, f64) -> f64, from: f64, by: f64| {
                [0, 1].map(|axis| dabs.iter().map(|at| at[axis]).fold(from, pick) + by)
            };
            let low = end(f64::min, f64::INFINITY, -radius);
            let high = end(f64::max, f64::NEG_INFINITY, radius);
            let Some(need) = around(low, high, BESIDE, cells, cell) else {
                continue;
            };
            let mut window = match stroke.window.take() {
                Some(window) if holds(&window.patch.rect, &need) => window,
                old => Self::cut(land, wider(&need, SPARE, cells), old, &stroke.tool, cell)?,
            };
            window.dab(stroke, dabs, seconds, [cells as f64, cell]);
            // Rain and slides move ground between neighbours.
            if let Some(changed) = around(low, high, 2.0, cells, cell) {
                land.put(&window.part(&changed))?;
            }
            stroke.window = Some(window);
        }
        Ok(())
    }

    fn cut(
        land: &Land,
        rect: Rect,
        old: Option<Self>,
        tool: &Tool,
        cell: f64,
    ) -> Result<Self, String> {
        let points = points_of(&rect, land.cells(), cell);
        let patch = land.patch(rect)?;
        let mut work = match tool {
            Tool::Hole { .. } => Work::Holes,
            Tool::Paint { .. } | Tool::Blend { .. } => Work::Shares(Painting {
                points,
                layers: land.layers(),
                shares: patch.shares.iter().map(|&s| f32::from(s) / 255.0).collect(),
            }),
            _ => Work::Heights(field_of(&patch)),
        };
        if let Some(old) = old {
            for (to, from, count) in shared(&patch.rect, &old.patch.rect) {
                match (&mut work, &old.work) {
                    (Work::Heights(new), Work::Heights(old)) => {
                        let old = &old.heights[from..from + count];
                        new.heights[to..to + count].copy_from_slice(old);
                    }
                    (Work::Shares(new), Work::Shares(old)) => {
                        let n = new.layers;
                        let old = &old.shares[from * n..(from + count) * n];
                        new.shares[to * n..(to + count) * n].copy_from_slice(old);
                    }
                    _ => {}
                }
            }
        }
        Ok(Self { patch, work })
    }

    fn dab(
        &mut self,
        stroke: &mut Stroke,
        dabs: &[[f64; 2]],
        seconds: f64,
        [cells, cell]: [f64; 2],
    ) {
        let points = points_of(&self.patch.rect, cells as usize, cell);
        for &at in dabs {
            match &mut self.work {
                Work::Heights(field) => Grid::at(field, points).dab(stroke, at, seconds),
                Work::Shares(painting) => painting.dab(&stroke.brush, &stroke.tool, at, seconds),
                Work::Holes => {
                    let open = matches!(stroke.tool, Tool::Hole { open: true });
                    let radius = stroke.brush.radius;
                    // Cells are where their middle is, half a cell after their first point.
                    let middle = at.map(|v| v - cell * 0.5);
                    let [columns, rows] = points.near(middle, radius);
                    for row in rows {
                        for column in columns.clone() {
                            let place = points.place(column, row);
                            let away = (place[0] - middle[0]).hypot(place[1] - middle[1]);
                            if away < radius {
                                self.patch.holes[row * points.counts[0] + column] = open;
                            }
                        }
                    }
                }
            }
        }
    }

    /// A part of the window as the land keeps it.
    fn part(&self, rect: &Rect) -> Patch {
        let layers = self.patch.shares.len() / self.patch.heights.len();
        let mut out = Patch {
            rect: rect.clone(),
            heights: Vec::new(),
            shares: Vec::new(),
            holes: Vec::new(),
        };
        for (from, _, count) in shared(&self.patch.rect, rect) {
            let here = from..from + count;
            let heights = match &self.work {
                Work::Heights(field) => &field.heights,
                _ => &self.patch.heights,
            };
            out.heights.extend(&heights[here.clone()]);
            out.holes.extend(&self.patch.holes[here.clone()]);
            let shares = here.start * layers..here.end * layers;
            if let Work::Shares(painting) = &self.work {
                for point in painting.shares[shares].chunks(layers) {
                    let start = out.shares.len();
                    out.shares.resize(start + layers, 0);
                    to_bytes(point, &mut out.shares[start..]);
                }
            } else {
                out.shares.extend(&self.patch.shares[shares]);
            }
        }
        out
    }
}

/// Each point of the land in exactly one rectangle, and those of one tile together.
fn tiles(land: &Land) -> impl Iterator<Item = Rect> + use<> {
    let (tiles, cells) = (land.tiles(), land.cells());
    (0..tiles * tiles).map(move |i| {
        let [columns, rows] = [i % tiles, i / tiles].map(|tile| {
            let first = tile * TILE;
            let last = if tile + 1 == tiles {
                cells
            } else {
                first + TILE - 1
            };
            first..=last
        });
        Rect { columns, rows }
    })
}

/// Give every point other shares. `change` gets the ground around it, its place, and the shares of
/// all layers there.
pub(super) fn paint(
    land: &mut Land,
    size: f64,
    change: impl Fn(&Grid, [f64; 2], &mut [f32]),
) -> Result<(), String> {
    if land.tiles() * land.tiles() > MOST_TILES {
        let side = MOST_TILES.isqrt() * TILE;
        return Err(format!(
            "this works on ground of up to {side} by {side} points, but a brush can paint more"
        ));
    }
    let (layers, cells) = (land.layers(), land.cells());
    let cell = size / cells as f64;
    for rect in tiles(land) {
        // Slopes need the points around.
        let mut patch = land.patch(wider(&rect, 1, cells))?;
        let mut field = field_of(&patch);
        let grid = Grid::at(&mut field, points_of(&patch.rect, cells, cell));
        let mut shares = vec![0.0; layers];
        for (i, point) in patch.shares.chunks_mut(layers).enumerate() {
            for (share, byte) in shares.iter_mut().zip(&*point) {
                *share = f32::from(*byte) / 255.0;
            }
            let columns = grid.points.counts[0];
            change(
                &grid,
                grid.points.place(i % columns, i / columns),
                &mut shares,
            );
            to_bytes(&shares, point);
        }
        let own = Window {
            patch,
            work: Work::Holes,
        };
        land.put(&own.part(&rect))?;
    }
    Ok(())
}

impl Ramp {
    pub fn lay_on_land(&self, land: &mut Land, size: f64) -> Result<(), String> {
        let cells = land.cells();
        let cell = size / cells as f64;
        // From the middle of a tile to a corner.
        let far = TILE as f64 * cell * std::f64::consts::FRAC_1_SQRT_2;
        for rect in tiles(land) {
            let points = points_of(&rect, cells, cell);
            let end = points.end();
            let middle = [0, 1].map(|axis| (points.start[axis] + end[axis]) * 0.5);
            let (_, aside) = self.along(middle);
            if aside > self.width * 0.5 + self.blend + far + cell {
                continue;
            }
            let mut patch = land.patch(rect)?;
            let mut field = field_of(&patch);
            self.lay(&mut Grid::at(&mut field, points));
            if field.heights != patch.heights {
                patch.heights = field.heights;
                land.put(&patch)?;
            }
        }
        Ok(())
    }
}

/// The share of every layer at a place, 0 to 1.
pub(super) fn shares_at(land: &Land, size: f64, at: [f64; 2]) -> Result<Vec<f32>, String> {
    let whole = Rect {
        columns: 0..=land.cells(),
        rows: 0..=land.cells(),
    };
    let cell = size / land.cells() as f64;
    let ([x, z], part) = points_of(&whole, land.cells(), cell).cell_at(at);
    let patch = land.patch(Rect {
        columns: x..=x + 1,
        rows: z..=z + 1,
    })?;
    let mut out = vec![0.0; land.layers()];
    for ([x, z], share) in Grid::corners([0, 0], part) {
        let start = (z * 2 + x) * out.len();
        for (sum, &byte) in out.iter_mut().zip(&patch.shares[start..]) {
            *sum += share as f32 * f32::from(byte) / 255.0;
        }
    }
    Ok(out)
}

/// Where a ray first meets the land. `closed` is for one without its holes.
pub(super) fn meet_land(land: &Land, size: f64, ray: DRay, closed: bool) -> Option<DVec3> {
    let tiles = land.tiles();
    let side = size / tiles as f64;
    let all = Points::new([tiles + 1; 2], size);
    let hit = |ray: DRay| {
        all.walk(ray, |[column, row], [enter, leave]| {
            let id = TileId {
                level: 0,
                column,
                row,
            };
            // Most tiles on the way are far below the ray, and need not be read.
            let [low, high] = land.span(id).map(f64::from);
            let [a, b] = [enter, leave].map(|t| ray.origin.y + ray.dir.y * t);
            if a.min(b) > high + 0.01 || a.max(b) < low - 0.01 {
                return None;
            }
            // Where the ground is drawn, somebody says that a file cannot be read.
            let tile = land.tile(id).ok()?;
            let points = Points {
                counts: [TILE + 1; 2],
                start: all.place(column, row),
                cell: [side / TILE as f64; 2],
            };
            let height = |x: usize, z: usize| tile.heights[(z + 1) * TILE_POINTS + x + 1];
            points.walk(ray, |cell, _| {
                if !closed && tile.is_hole(cell[0], cell[1]) {
                    return None;
                }
                points.hit(ray, cell, height)
            })
        })
    };
    without_cracks(ray, hit).map(|t| ray.at(t))
}
