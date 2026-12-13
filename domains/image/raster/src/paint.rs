//! Hard lines and pressure-sensitive round strokes on sparse tiles.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use brush_engine::dab::RoundDab;
use brush_engine::pressure::PressureCurve;

use crate::blend::source_over;
use crate::layer::Document;
use crate::tile::{Tile, TileError, TileStore, TILE_PIXEL_COUNT, TILE_SIZE};

/// Paints the closed capsule around an integer-coordinate line segment.
///
/// Pixels are sampled at integer coordinates; points at exactly `radius` are
/// included. A zero-length segment is a disk, and zero radius includes samples
/// on the segment. Colour is normalized premultiplied RGBA, validated before any
/// mutation. Each covered pixel receives source-over exactly once.
///
/// Returns only coordinates whose stored pixels changed. Integer endpoints and
/// radius bound geometry to the `i32`/`u32` domains; differences are computed in
/// `i64` before conversion to `f64`, so neither subtraction nor squared distance
/// can overflow. Work is proportional to the capsule's bounding-box area.
pub fn stamp_line(
    store: &mut TileStore,
    from: (i32, i32),
    to: (i32, i32),
    radius: u32,
    colour: [f32; 4],
) -> Result<BTreeSet<(i32, i32)>, TileError> {
    // Use the tile's public validator rather than duplicate its channel rules.
    let mut validation = Tile::default();
    validation.set_pixel(0, 0, colour)?;
    let mut dirty = BTreeSet::new();
    if colour[3] == 0.0 {
        return Ok(dirty);
    }

    let radius = i64::from(radius);
    let min_x = i64::from(from.0.min(to.0)) - radius;
    let max_x = i64::from(from.0.max(to.0)) + radius;
    let min_y = i64::from(from.1.min(to.1)) - radius;
    let max_y = i64::from(from.1.max(to.1)) + radius;
    let size = TILE_SIZE as i64;
    let dx = i64::from(to.0) - i64::from(from.0);
    let dy = i64::from(to.1) - i64::from(from.1);
    // Integer dot and cross products preserve cancellation even at the ends of
    // the coordinate domain. Only the final squared comparison uses f64.
    let length_squared = i128::from(dx) * i128::from(dx) + i128::from(dy) * i128::from(dy);
    let radius_squared = (radius as f64) * (radius as f64);

    for ty in min_y.div_euclid(size)..=max_y.div_euclid(size) {
        for tx in min_x.div_euclid(size)..=max_x.div_euclid(size) {
            // Expanded i32 pixel coordinates still fit i32 tile coordinates.
            let coord = (tx as i32, ty as i32);
            let mut tile = store.tile_at(coord.0, coord.1).cloned().unwrap_or_default();
            let mut changed = false;
            for y in min_y.max(ty * size)..=max_y.min((ty + 1) * size - 1) {
                for x in min_x.max(tx * size)..=max_x.min((tx + 1) * size - 1) {
                    let px = i128::from(x - i64::from(from.0));
                    let py = i128::from(y - i64::from(from.1));
                    let dot = px * i128::from(dx) + py * i128::from(dy);
                    let distance_squared = if dot <= 0 {
                        (px * px + py * py) as f64
                    } else if dot >= length_squared {
                        let qx = px - i128::from(dx);
                        let qy = py - i128::from(dy);
                        (qx * qx + qy * qy) as f64
                    } else {
                        let cross = (px * i128::from(dy) - py * i128::from(dx)) as f64;
                        cross * cross / length_squared as f64
                    };
                    if distance_squared <= radius_squared {
                        let local_x = x.rem_euclid(size) as usize;
                        let local_y = y.rem_euclid(size) as usize;
                        let old = tile.pixel(local_x, local_y)?;
                        let new = source_over(old, colour);
                        if old != new {
                            tile.set_pixel(local_x, local_y, new)?;
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                store.write_tile(coord.0, coord.1, tile);
                dirty.insert(coord);
            }
        }
    }
    Ok(dirty)
}

/// A single pressure sample in document pixels. Integer coordinates address
/// pixel centres, matching the brush engine's replay convention.
#[derive(Clone, Copy, Debug)]
pub struct PressureDab {
    pub center: [f64; 2],
    pub pressure: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaintError {
    MissingLayer,
    EmptyStroke,
    InvalidCenter,
    InvalidPressure,
    InvalidHardness,
    InvalidPixel(TileError),
    HistoryLimit,
}

/// Re-upload these slots after a successful stroke, undo or redo. A slot
/// absent from the document after undo must be uploaded as transparent.
#[derive(Debug, PartialEq, Eq)]
pub struct PaintChange {
    pub layer: usize,
    pub tiles: BTreeSet<(i32, i32)>,
}

const TILE_BYTES: usize = TILE_PIXEL_COUNT * size_of::<[f32; 4]>();

struct Revision {
    layer: usize,
    tiles: BTreeMap<(i32, i32), Tile>,
}

impl Revision {
    /// Each slot holds exactly one side of the edit. Swapping it with the
    /// document restores sparse absence via TileStore's empty-write rule.
    fn swap(&mut self, document: &mut Document) -> PaintChange {
        let store = document.layer_tiles_mut(self.layer);
        for (&(x, y), slot) in &mut self.tiles {
            let previous = store.tile_at(x, y).cloned().unwrap_or_default();
            store.write_tile(x, y, std::mem::replace(slot, previous));
        }
        PaintChange {
            layer: self.layer,
            tiles: self.tiles.keys().copied().collect(),
        }
    }
}

/// A pressure-aware editor over an existing raster layer stack. History is
/// charged one full RGBA32F tile per changed slot, including transparent and
/// shared snapshots. The budget covers undo and redo pixel payload together,
/// excluding metadata, active document pixels and transient staging.
pub struct PaintSurface {
    document: Document,
    history: VecDeque<Revision>,
    cursor: usize,
    capacity: usize,
    used: usize,
}

impl PaintSurface {
    pub fn new(document: Document, history_bytes: usize) -> Self {
        Self {
            document,
            history: VecDeque::new(),
            cursor: 0,
            capacity: history_bytes / TILE_BYTES,
            used: 0,
        }
    }

    pub fn document(&self) -> &Document {
        &self.document
    }

    pub fn history_bytes(&self) -> usize {
        self.used * TILE_BYTES
    }

    /// Stamp a sequence of round dabs with linear premultiplied ink as one
    /// undoable edit. Centres must be in bounds. Footprints clip at the canvas.
    /// A rejected or unchanged stroke preserves both history directions.
    pub fn stroke(
        &mut self,
        layer: usize,
        dabs: &[PressureDab],
        colour: [f32; 4],
        hardness: f64,
    ) -> Result<PaintChange, PaintError> {
        let store = self
            .document
            .layers()
            .get(layer)
            .ok_or(PaintError::MissingLayer)?
            .tiles();
        if dabs.is_empty() {
            return Err(PaintError::EmptyStroke);
        }
        Tile::default()
            .set_pixel(0, 0, colour)
            .map_err(PaintError::InvalidPixel)?;
        let width = self.document.width();
        let height = self.document.height();
        let mut edit = Revision {
            layer,
            tiles: BTreeMap::new(),
        };
        for sample in dabs {
            let [cx, cy] = sample.center;
            if !(0.0..f64::from(width)).contains(&cx) || !(0.0..f64::from(height)).contains(&cy) {
                return Err(PaintError::InvalidCenter);
            }
            let response = PressureCurve
                .sample(sample.pressure)
                .map_err(|_| PaintError::InvalidPressure)?;
            let diameter = f64::from(response.size);
            // PressureCurve already evaluated both diameter and opacity.
            let dab = RoundDab::new(diameter, 1.0, hardness, f64::from(response.opacity))
                .map_err(|_| PaintError::InvalidHardness)?;
            if response.opacity == 0.0 || colour[3] == 0.0 {
                continue;
            }
            let bounds = |center: f64, extent: u32| {
                let radius = diameter * 0.5;
                let min = (center - radius).ceil().max(0.0) as u32;
                let max = (center + radius).floor().min(f64::from(extent - 1)) as u32;
                (min, max)
            };
            let (x0, x1) = bounds(cx, width);
            let (y0, y1) = bounds(cy, height);
            let side = TILE_SIZE as u32;
            for ty in y0 / side..=y1 / side {
                for tx in x0 / side..=x1 / side {
                    let key = (tx as i32, ty as i32);
                    let pending = edit.tiles.remove(&key);
                    let mut changed = pending.is_some();
                    let mut tile = pending
                        .or_else(|| store.tile_at(key.0, key.1).cloned())
                        .unwrap_or_default();
                    let left = tx * side;
                    let top = ty * side;
                    for y in y0.max(top)..=y1.min(top + (side - 1)) {
                        for x in x0.max(left)..=x1.min(left + (side - 1)) {
                            let alpha = dab.alpha_at(f64::from(x) - cx, f64::from(y) - cy) as f32;
                            if alpha == 0.0 {
                                continue;
                            }
                            let u = (x - left) as usize;
                            let v = (y - top) as usize;
                            let old = tile.pixel(u, v).map_err(PaintError::InvalidPixel)?;
                            let next = source_over(old, colour.map(|channel| channel * alpha));
                            if old != next {
                                if edit.tiles.len() >= self.capacity {
                                    return Err(PaintError::HistoryLimit);
                                }
                                tile.set_pixel(u, v, next)
                                    .map_err(PaintError::InvalidPixel)?;
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        edit.tiles.insert(key, tile);
                    }
                }
            }
        }
        if edit.tiles.is_empty() {
            return Ok(PaintChange {
                layer,
                tiles: BTreeSet::new(),
            });
        }
        while self.history.len() > self.cursor {
            self.used -= self.history.pop_back().expect("redo entry").tiles.len();
        }
        while self.used + edit.tiles.len() > self.capacity {
            self.used -= self.history.pop_front().expect("oldest entry").tiles.len();
        }
        self.used += edit.tiles.len();
        let change = edit.swap(&mut self.document);
        self.history.push_back(edit);
        self.cursor = self.history.len();
        Ok(change)
    }

    pub fn undo(&mut self) -> Option<PaintChange> {
        self.cursor = self.cursor.checked_sub(1)?;
        Some(self.history[self.cursor].swap(&mut self.document))
    }

    pub fn redo(&mut self) -> Option<PaintChange> {
        let edit = self.history.get_mut(self.cursor)?;
        self.cursor += 1;
        Some(edit.swap(&mut self.document))
    }
}
